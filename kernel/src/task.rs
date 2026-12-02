//! Agentes (lado kernel) y el planificador.
//!
//! Un agente del kernel es: un dominio (AddrSpace en TTBR0), una pila de
//! kernel con su contexto, y un estado. El planificador es round-robin,
//! expropiado por el timer: en cada tick, el agente en curso pierde la CPU
//! si hay otro listo.
//!
//! Convención de concurrencia (un solo core): TODO acceso al planificador
//! ocurre con las IRQ enmascaradas — ya sea porque venimos de una excepción
//! (la CPU las enmascara sola) o porque schedule() las apaga él mismo.

use crate::aspace::{AddrSpace, Perms};
use crate::trap::TrapFrame;
use crate::{cpu, FRAMES};
use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, Ordering};
use kernel::mm::{pa_to_va, PAGE_SIZE};

pub const MAX_AGENTS: usize = 64;
const KSTACK_PAGES: usize = 4; // 16 KB de pila de kernel por agente

/// Identidad estable de un agente (índice en la tabla, generación aparte).
pub type AgentId = usize;

/// Contexto callee-saved para cpu_switch_to. Layout pactado con vectors.s.
#[repr(C)]
#[derive(Default)]
pub struct Context {
    pub x19_x28: [u64; 10],
    pub fp: u64,
    pub lr: u64,
    pub sp: u64,
}

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum State {
    Ready,
    Running,
    Dead,
}

pub struct Agent {
    pub id: AgentId,
    pub state: State,
    pub ctx: Context,
    pub aspace: Option<AddrSpace>,
    /// VA (kernel) de la base de la pila de kernel, para liberarla un día.
    kstack_pa: u64,
}

extern "C" {
    fn cpu_switch_to(prev: *mut Context, next: *const Context);
    fn ret_to_user();
}

/// La tabla de agentes. Slot 0 es el "idle": el contexto de arranque.
/// SAFETY: ver la convención de concurrencia del módulo.
static mut AGENTS: [Option<Box<Agent>>; MAX_AGENTS] = [const { None }; MAX_AGENTS];
static mut CURRENT: AgentId = 0;

/// ¿El timer pidió replanificar?
pub static NEED_RESCHED: AtomicBool = AtomicBool::new(false);

fn agents() -> &'static mut [Option<Box<Agent>>; MAX_AGENTS] {
    // SAFETY: single-core + IRQs enmascaradas en todos los llamadores.
    unsafe { &mut *core::ptr::addr_of_mut!(AGENTS) }
}

pub fn current_id() -> AgentId {
    unsafe { CURRENT }
}

/// Registra el contexto de arranque como agente 0 (idle, sin dominio).
pub fn init_idle() {
    agents()[0] = Some(Box::new(Agent {
        id: 0,
        state: State::Running,
        ctx: Context::default(),
        aspace: None,
        kstack_pa: 0,
    }));
}

/// Crea un agente listo para correr `code` en EL0.
///
/// `entry_frame` fija los registros iniciales visibles para el agente.
pub fn spawn(aspace: AddrSpace, entry: u64, user_sp: u64, x0: u64, x8: u64) -> AgentId {
    let slot = agents()
        .iter()
        .position(|a| a.is_none())
        .expect("tabla de agentes llena");

    // Pila de kernel con un TrapFrame fabricado en la cima.
    let kstack_pa =
        FRAMES.lock().alloc_contiguous(KSTACK_PAGES).expect("sin memoria para kstack");
    let kstack_top = pa_to_va(kstack_pa) + (KSTACK_PAGES as u64 * PAGE_SIZE);
    let frame_va = kstack_top - core::mem::size_of::<TrapFrame>() as u64;
    let frame = frame_va as *mut TrapFrame;
    unsafe {
        frame.write(TrapFrame {
            x: [0; 30],
            x30: 0,
            sp_el0: user_sp,
            elr: entry,
            spsr: 0, // EL0t, interrupciones abiertas
        });
        (*frame).x[0] = x0;
        (*frame).x[8] = x8;
    }

    let mut ctx = Context::default();
    ctx.sp = frame_va;
    ctx.lr = ret_to_user as usize as u64;

    agents()[slot] = Some(Box::new(Agent {
        id: slot,
        state: State::Ready,
        ctx,
        aspace: Some(aspace),
        kstack_pa,
    }));
    slot
}

/// Elige el siguiente Ready (round-robin) y salta a él.
/// Debe llamarse con IRQs enmascaradas; al volver (cuando alguien nos
/// re-planifique) seguimos con ellas igual que estaban.
pub fn schedule() {
    let (prev_ptr, next_ptr) = {
        let table = agents();
        let cur = unsafe { CURRENT };

        // Buscar el siguiente listo, empezando tras el actual.
        let mut next = None;
        for off in 1..=MAX_AGENTS {
            let cand = (cur + off) % MAX_AGENTS;
            if let Some(a) = table[cand].as_ref() {
                if a.state == State::Ready {
                    next = Some(cand);
                    break;
                }
            }
        }
        let Some(next) = next else { return }; // nadie más: seguimos

        // El que sale: si corría, vuelve a la cola de listos.
        let prev_ptr: *mut Context = {
            let prev = table[cur].as_mut().unwrap();
            if prev.state == State::Running {
                prev.state = State::Ready;
            }
            &mut prev.ctx as *mut Context
        };

        // El que entra: estado, TTBR0 (con su ASID) y contexto.
        let next_ptr: *const Context = {
            let next_agent = table[next].as_mut().unwrap();
            next_agent.state = State::Running;
            if let Some(asp) = next_agent.aspace.as_ref() {
                let asid = (next as u64) & 0xff;
                let ttbr0 = asp.l0_pa | (asid << 48);
                crate::cpu::write_sysreg!(ttbr0_el1, ttbr0);
                cpu::isb();
            }
            &next_agent.ctx as *const Context
        };

        unsafe { CURRENT = next };
        (prev_ptr, next_ptr)
    };

    unsafe { cpu_switch_to(prev_ptr, next_ptr) };
    // Aquí "despertamos" cuando otro agente nos devuelve la CPU.
}

/// Hook del timer: pide replanificación (se materializa al volver a EL0).
pub fn on_tick() {
    NEED_RESCHED.store(true, Ordering::Relaxed);
}

/// Si el tick lo pidió, replanifica. Se llama al final de una IRQ de EL0.
pub fn maybe_resched() {
    if NEED_RESCHED.swap(false, Ordering::Relaxed) {
        schedule();
    }
}

/// Marca al agente actual como muerto y cede la CPU para siempre.
pub fn exit_current() -> ! {
    {
        let table = agents();
        let cur = unsafe { CURRENT };
        if let Some(a) = table[cur].as_mut() {
            a.state = State::Dead;
            // El AddrSpace se libera aquí; la kstack la reusamos cuando
            // haya un recolector (los Dead no vuelven a correr).
            a.aspace = None;
        }
    }
    schedule();
    unreachable!("un agente muerto no despierta");
}

/// El bucle del agente 0: ceder la CPU y dormir hasta la próxima IRQ.
pub fn idle_loop() -> ! {
    loop {
        cpu::disable_irqs();
        schedule();
        cpu::enable_irqs();
        unsafe { core::arch::asm!("wfi") };
    }
}

/// Demo del capítulo 5: dos agentes en EL0 que hacen SVC en bucle.
pub fn spawn_demo(letter: u8) -> AgentId {
    // El programa de usuario, escrito a mano en ensamblador más abajo.
    extern "C" {
        static user_demo_start: u8;
        static user_demo_end: u8;
    }
    let (start, end) = unsafe {
        (&user_demo_start as *const _ as usize, &user_demo_end as *const _ as usize)
    };
    let code = unsafe { core::slice::from_raw_parts(start as *const u8, end - start) };

    const CODE_VA: u64 = 0x40_0000;
    const STACK_TOP: u64 = 0x8000_0000;

    let mut asp = AddrSpace::new();
    asp.alloc_map(CODE_VA, code.len() as u64, Perms::UserCode);
    asp.write(CODE_VA, code);
    asp.alloc_map(STACK_TOP - PAGE_SIZE, PAGE_SIZE, Perms::UserData);

    // x0 = la letra que imprime; x8 = nº de "syscall" de depuración.
    spawn(asp, CODE_VA, STACK_TOP, letter as u64, 1000)
}

// El programa de usuario de la demo: pide al kernel imprimir la letra de
// x0 (svc con x8=1000) y quema ciclos. Enteramente independiente de la
// posición: solo saltos relativos.
core::arch::global_asm!(
    r#"
.global user_demo_start, user_demo_end
user_demo_start:
1:
    svc     #0
    movz    x1, #0x0100, lsl #16    // ~16M iteraciones de pausa
2:
    subs    x1, x1, #1
    b.ne    2b
    b       1b
user_demo_end:
"#
);
