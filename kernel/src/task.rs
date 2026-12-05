//! Agentes (lado kernel) y el planificador.
//!
//! Un agente del kernel es: un dominio (AddrSpace en TTBR0), una pila de
//! kernel con su contexto, y un estado. El planificador es round-robin,
//! expropiado por el timer: en cada tick, el agente en curso pierde la CPU
//! si hay otro listo.
//!
//! Convención de concurrencia (cap. 19, SMP con Big Kernel Lock): TODO
//! el código del kernel corre bajo el BKL (adquirido al entrar por una
//! excepción, soltado al volver a EL0 — la propiedad viaja con la CPU a
//! través de los cambios de contexto). Dentro del kernel, además, las
//! IRQ están enmascaradas (el propio lock las apaga en este core). Cada
//! CPU tiene su CURRENT y su agente idle; la tabla de agentes es una.

use crate::aspace::{AddrSpace, Perms};
use crate::trap::TrapFrame;
use crate::{cpu, FRAMES};
use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, Ordering};
use kernel::mm::{pa_to_va, PAGE_SIZE};

pub const MAX_AGENTS: usize = 64;
pub use crate::grant::MAX_GRANTS as MAX_GRANTS_PER;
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
    /// Esperando un mensaje (con este filtro: ANY o un AgentId).
    RecvBlocked(u64),
    /// Esperando sitio en el buzón de este destinatario.
    SendBlocked(AgentId),
    Dead,
}

pub struct Agent {
    pub id: AgentId,
    pub state: State,
    pub ctx: Context,
    pub aspace: Option<AddrSpace>,
    /// El buzón: cola acotada de mensajes + bits de notificación del kernel.
    pub mbox: alloc::collections::VecDeque<kos_abi::Message>,
    pub notif: u64,
    /// ¿Agente del boot image? (puede map_phys y otras llamadas delicadas)
    pub privileged: bool,
    /// Fin actual del heap POSIX (brk); 0 si no aplica.
    pub brk: u64,
    /// Cursor de la región mmap (asignaciones anónimas de musl).
    pub mmap_next: u64,
    /// Estado FP/SIMD de EL0 (q0-q31 + fpsr/fpcr): el kernel es softfloat,
    /// así que solo se salva/restaura al cambiar de agente.
    pub fp: Box<FpState>,
    /// TPIDR_EL0: el puntero TLS del agente. musl lo escribe desde EL0 y
    /// el kernel DEBE conmutarlo con el agente — la cicatriz del cap. 12:
    /// sin esto, el errno de un proceso aterriza en el TLS de otro.
    pub tpidr: u64,
    /// Señales pendientes (bit N = señal N) y la tabla de handlers:
    /// 0 = acción por defecto, 1 = ignorar, otro valor = dirección EL0.
    pub sig_pending: u64,
    pub sig_handlers: Box<[u64; 64]>,
    /// Bit N = el handler de la señal N pidió SA_RESTART (cap. 25):
    /// la syscall interrumpida se reejecuta en vez de devolver EINTR.
    pub sig_restart: u64,
    /// Máscara de señales BLOQUEADAS (cap. 42): una señal con su bit
    /// encendido queda pendiente sin entregarse hasta que la desbloqueen.
    /// Durante años sigprocmask devolvió 0 sin hacer nada; libc-test
    /// convirtió esa mentira en factura. SIGKILL no se bloquea jamás.
    pub sig_mask: u64,
    /// La máscara que sigsuspend dejó en prenda (cap. 42): la entrega de
    /// la señal la congela en el marco de pila y sigreturn la restaura —
    /// el handler corre bajo la máscara temporal, como manda el estándar.
    pub sig_saved_mask: Option<u64>,
    /// ITIMER_REAL (cap. 42): plazo en ciclos CNTPCT para un SIGALRM
    /// (0 = sin alarma) y periodo de repetición en ciclos (0 = una vez).
    /// Es el motor de alarm(): el perro guardián de medio POSIX.
    pub alarm_at: u64,
    pub alarm_interval: u64,
    /// Hilos (cap. 44): 0 = soy un proceso normal (o el líder); otro
    /// valor = soy un HILO y ese es el slot de mi líder, dueño del
    /// dominio que yo solo tengo prestado. El ASID, el brk, el mmap y
    /// los fds son del líder; el buzón, la pila y el TLS son míos.
    pub tgid_leader: u32,
    /// CLONE_CHILD_CLEARTID: al morir este hilo, escribir un 0 aquí —
    /// pthread_join espera (con el futex de sondeo) ese cero.
    pub clear_ctid: u64,
    /// sigaltstack (cap. 42): la pila de emergencia del proceso
    /// (0 = sin configurar), el bitmask de handlers con SA_ONSTACK,
    /// y si AHORA MISMO corremos sobre ella (SS_ONSTACK).
    pub ss_sp: u64,
    pub ss_size: u64,
    pub ss_active: bool,
    pub sig_onstack: u64,
    /// Grants vigentes (cap. 15): permisos de copia sobre mi memoria.
    pub grants: [Option<crate::grant::Grant>; MAX_GRANTS_PER],
    /// Despertador (cap. 27): ciclos CNTPCT a los que encender el bit 63
    /// de notificaciones (0 = sin alarma).
    pub timer_deadline: u64,
    /// Lock de memoria (cap. 24): serializa las mutaciones del aspace
    /// que pueden venir de OTRO core — el break_cow sin BKL del dueño
    /// contra el gcopy de un tercero. Orden pactado: BKL → mm → SHARED
    /// → FRAMES (el fast path entra en mm sin BKL y jamás lo toma luego).
    pub mm: crate::sync::SpinLock<()>,
    /// VA (kernel) de la base de la pila de kernel, para liberarla un día.
    kstack_pa: u64,
}

#[repr(C, align(16))]
pub struct FpState {
    pub q: [u128; 32],
    pub fpsr: u64,
    pub fpcr: u64,
}

impl FpState {
    fn zeroed() -> Box<FpState> {
        Box::new(FpState { q: [0; 32], fpsr: 0, fpcr: 0 })
    }

    /// Para buffers temporales en la pila del kernel (señales).
    pub fn zeroed_inline() -> FpState {
        FpState { q: [0; 32], fpsr: 0, fpcr: 0 }
    }
}

/// Instantánea de los registros FP/SIMD vivos (pertenecen al EL0 actual:
/// el kernel es softfloat y no los toca).
pub fn fp_snapshot(out: &mut FpState) {
    unsafe { fp_save(out) };
}

/// Restaura unos registros FP/SIMD guardados (el sigreturn del cap. 14).
pub fn fp_install(src: &FpState) {
    unsafe { fp_restore(src) };
}

extern "C" {
    fn cpu_switch_to(prev: *mut Context, next: *const Context);
    fn first_ret_to_user();
    fn fp_save(state: *mut FpState);
    fn fp_restore(state: *const FpState);
}

/// Cuántos cores soportamos (QEMU arranca con -smp 4).
pub const MAX_CPUS: usize = 4;

/// El slot del agente idle de cada core: el 0 para el core 0 (historia),
/// y los últimos de la tabla para los demás (63, 62, 61).
pub fn idle_slot(cpu: usize) -> AgentId {
    if cpu == 0 {
        0
    } else {
        MAX_AGENTS - cpu
    }
}

fn is_idle_slot(slot: AgentId) -> bool {
    slot == 0 || slot > MAX_AGENTS - MAX_CPUS
}

/// La tabla de agentes (una sola, compartida bajo el BKL). Los slots
/// idle de cada core están reservados (ver idle_slot).
static mut AGENTS: [Option<Box<Agent>>; MAX_AGENTS] = [const { None }; MAX_AGENTS];
static mut CURRENT: [AgentId; MAX_CPUS] = [0; MAX_CPUS];

/// ¿El timer pidió replanificar? (uno por core: cada cual su tick)
const FLAG: AtomicBool = AtomicBool::new(false);
pub static NEED_RESCHED: [AtomicBool; MAX_CPUS] = [FLAG; MAX_CPUS];

pub(crate) fn agents() -> &'static mut [Option<Box<Agent>>; MAX_AGENTS] {
    // SAFETY: todos los llamadores sostienen el BKL (convención cap. 19).
    unsafe { &mut *core::ptr::addr_of_mut!(AGENTS) }
}

pub fn current_id() -> AgentId {
    unsafe { (*core::ptr::addr_of!(CURRENT))[cpu::cpu_id()] }
}

/// Diagnóstico (caza de la cuña post-fork_procs): syscalls por agente
/// desde el último volcado. Escritura racy al propio slot — es un
/// contador forense, no contabilidad.
static mut SYS_COUNT: [u64; MAX_AGENTS] = [0; MAX_AGENTS];

pub fn count_syscall() {
    unsafe {
        let c = &mut *core::ptr::addr_of_mut!(SYS_COUNT);
        c[current_id()] = c[current_id()].wrapping_add(1);
    }
}

/// Imprime la tabla de agentes vivos: slot, estado, líder y cuántas
/// syscalls hizo desde el último volcado (y pone el contador a cero).
pub fn agent_dump() {
    let counts = unsafe { &mut *core::ptr::addr_of_mut!(SYS_COUNT) };
    let table = agents();
    crate::println!("[kernel] === agentes vivos ===");
    for (i, a) in table.iter().enumerate() {
        let Some(a) = a.as_ref() else { continue };
        let estado = match a.state {
            State::Ready => "listo",
            State::Running => "corre",
            State::RecvBlocked(f) if f == kos_abi::ANY => "recv(*)",
            State::RecvBlocked(_) => "recv(1)",
            State::SendBlocked(_) => "send!",
            State::Dead => "MUERTO",
        };
        crate::println!(
            "[kernel]  {:2} {:8} lider={:2} buzon={:2} sys={}",
            i, estado, a.tgid_leader, a.mbox.len(), counts[i]
        );
        counts[i] = 0;
    }
    crate::println!("[kernel] === fin ===");
}

fn set_current(id: AgentId) {
    unsafe { (*core::ptr::addr_of_mut!(CURRENT))[cpu::cpu_id()] = id };
}

/// Busca un slot libre que NO sea un idle reservado.
fn free_slot() -> Option<AgentId> {
    let table = agents();
    (1..=MAX_AGENTS - MAX_CPUS).find(|&i| table[i].is_none())
}

/// Registra el contexto de arranque de cada core como su agente idle
/// (sin dominio). Los secundarios aún duermen; sus slots los esperan.
pub fn init_idle() {
    for cpu in 0..MAX_CPUS {
        unsafe { (*core::ptr::addr_of_mut!(CURRENT))[cpu] = idle_slot(cpu) };
        agents()[idle_slot(cpu)] = Some(Box::new(Agent {
            id: idle_slot(cpu),
            state: State::Running,
        ctx: Context::default(),
        aspace: None,
        mbox: alloc::collections::VecDeque::new(),
        notif: 0,
        privileged: true,
        brk: 0,
        mmap_next: 0,
        fp: FpState::zeroed(),
        tpidr: 0,
        sig_pending: 0,
        sig_handlers: Box::new([0; 64]),
        sig_restart: 0,
        sig_mask: 0,
        sig_saved_mask: None,
        tgid_leader: 0,
        clear_ctid: 0,
        alarm_at: 0,
        alarm_interval: 0,
        ss_sp: 0,
        ss_size: 0,
        ss_active: false,
        sig_onstack: 0,
        grants: [None; MAX_GRANTS_PER],
        timer_deadline: 0,
        mm: crate::sync::SpinLock::new(()),
        kstack_pa: 0,
        }));
    }
}

/// Crea un agente listo para correr `code` en EL0.
///
/// `entry_frame` fija los registros iniciales visibles para el agente.
pub fn spawn(aspace: AddrSpace, entry: u64, user_sp: u64, x0: u64, x8: u64) -> AgentId {
    let slot = free_slot().expect("tabla de agentes llena");
    spawn_at(slot, aspace, entry, user_sp, x0, 0, x8, false)
}

/// Como spawn, pero en un slot concreto (las identidades bien conocidas
/// del boot image) y con el nivel de privilegio elegido.
pub fn spawn_at(
    slot: AgentId,
    aspace: AddrSpace,
    entry: u64,
    user_sp: u64,
    x0: u64,
    x1: u64,
    x8: u64,
    privileged: bool,
) -> AgentId {
    assert!(agents()[slot].is_none(), "slot {slot} ya ocupado");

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
        (*frame).x[1] = x1;
        (*frame).x[8] = x8;
    }

    let mut ctx = Context::default();
    ctx.sp = frame_va;
    ctx.lr = first_ret_to_user as usize as u64;

    agents()[slot] = Some(Box::new(Agent {
        id: slot,
        state: State::Ready,
        ctx,
        aspace: Some(aspace),
        mbox: alloc::collections::VecDeque::new(),
        notif: 0,
        privileged,
        brk: 0,
        mmap_next: 0x10_0000_0000,
        fp: FpState::zeroed(),
        tpidr: 0,
        sig_pending: 0,
        sig_handlers: Box::new([0; 64]),
        sig_restart: 0,
        sig_mask: 0,
        sig_saved_mask: None,
        tgid_leader: 0,
        clear_ctid: 0,
        alarm_at: 0,
        alarm_interval: 0,
        ss_sp: 0,
        ss_size: 0,
        ss_active: false,
        sig_onstack: 0,
        grants: [None; MAX_GRANTS_PER],
        timer_deadline: 0,
        mm: crate::sync::SpinLock::new(()),
        kstack_pa,
    }));
    slot
}

/// fork(): duplica al agente actual — dominio compartido copy-on-write,
/// TrapFrame idéntico salvo x0 = 0 (así el hijo "retorna 0" del clone).
/// `child_sp` != 0 (cap. 42): el hijo despega con esa pila — es el
/// contrato de clone(2) que musl usa en posix_spawn: el padre dejó en
/// esa pila la función y el argumento que el hijo debe recoger.
pub fn fork_current(parent_frame: &TrapFrame, child_sp: u64) -> Option<AgentId> {
    let (child_asp, brk, mmap_next) = {
        let table = agents();
        let p = table[current_id()].as_mut().unwrap();
        (p.aspace.as_mut().expect("fork sin dominio").duplicate(), p.brk, p.mmap_next)
    };

    // Tabla llena o sin RAM para la pila de kernel: fork devuelve
    // EAGAIN, como manda POSIX. kill08 de LTP forkea en manada y la
    // tabla de 64 se llena DE VERDAD — eso no es un pánico (cap. 43).
    let slot = free_slot()?;
    let kstack_pa = FRAMES.lock().alloc_contiguous(KSTACK_PAGES)?;
    let kstack_top = pa_to_va(kstack_pa) + (KSTACK_PAGES as u64 * PAGE_SIZE);
    let frame_va = kstack_top - core::mem::size_of::<TrapFrame>() as u64;
    unsafe {
        let frame = frame_va as *mut TrapFrame;
        frame.write(TrapFrame {
            x: parent_frame.x,
            x30: parent_frame.x30,
            sp_el0: parent_frame.sp_el0,
            elr: parent_frame.elr,
            spsr: parent_frame.spsr,
        });
        (*frame).x[0] = 0; // el hijo ve 0
        if child_sp != 0 {
            (*frame).sp_el0 = child_sp; // clone con pila: posix_spawn
        }
    }

    let mut ctx = Context::default();
    ctx.sp = frame_va;
    ctx.lr = first_ret_to_user as usize as u64;

    // El hijo hereda también el estado FP del padre, tal cual.
    let fp = {
        let table = agents();
        let p = table[current_id()].as_ref().unwrap();
        Box::new(FpState { q: p.fp.q, fpsr: p.fp.fpsr, fpcr: p.fp.fpcr })
    };

    agents()[slot] = Some(Box::new(Agent {
        id: slot,
        state: State::Ready,
        ctx,
        aspace: Some(child_asp),
        mbox: alloc::collections::VecDeque::new(),
        notif: 0,
        privileged: false,
        brk,
        mmap_next,
        fp,
        // El hijo hereda el TLS vivo del padre (el valor del registro, no
        // el campo: el campo del padre está rancio mientras corre).
        tpidr: crate::cpu::read_sysreg!(tpidr_el0),
        // Hereda los handlers de señal; lo pendiente NO se hereda (POSIX).
        sig_pending: 0,
        sig_handlers: {
            let table = agents();
            Box::new(*table[current_id()].as_ref().unwrap().sig_handlers)
        },
        sig_restart: {
            let table = agents();
            table[current_id()].as_ref().unwrap().sig_restart
        },
        // La máscara de bloqueo SÍ se hereda (POSIX manda, cap. 42).
        sig_mask: {
            let table = agents();
            table[current_id()].as_ref().unwrap().sig_mask
        },
        sig_saved_mask: None,
        tgid_leader: 0, // un fork crea un PROCESO, aunque forkee un hilo
        clear_ctid: 0,
        alarm_at: 0, // las alarmas no se heredan (POSIX)
        alarm_interval: 0,
        // La pila alterna y sus SA_ONSTACK sí se heredan en fork (POSIX).
        ss_sp: {
            let table = agents();
            table[current_id()].as_ref().unwrap().ss_sp
        },
        ss_size: {
            let table = agents();
            table[current_id()].as_ref().unwrap().ss_size
        },
        ss_active: false,
        sig_onstack: {
            let table = agents();
            table[current_id()].as_ref().unwrap().sig_onstack
        },
        // Los grants son transitorios (viven dentro de una syscall):
        // el hijo no hereda ninguno.
        grants: [None; MAX_GRANTS_PER],
        timer_deadline: 0,
        mm: crate::sync::SpinLock::new(()),
        kstack_pa,
    }));
    Some(slot)
}

/// El slot que posee la memoria del grupo: yo, o mi líder (cap. 44).
pub fn vm_leader(slot: AgentId) -> AgentId {
    let table = agents();
    match table.get(slot).and_then(|a| a.as_ref()) {
        Some(a) if a.tgid_leader != 0 => a.tgid_leader as usize,
        _ => slot,
    }
}

/// pthread_create, mitad mecanismo (cap. 44): un contexto nuevo sobre
/// el dominio del líder. La vista del aspace es PRESTADA (su Drop no
/// libera nada), el ASID es el del líder (así el TLB es coherente entre
/// hilos sin flushes cruzados), y el TrapFrame nace como el del padre
/// con x0=0, la pila que pide clone y el TLS de CLONE_SETTLS.
pub fn spawn_thread(parent_frame: &TrapFrame, stack: u64, tls: u64) -> Option<AgentId> {
    let cur = current_id();
    let leader = vm_leader(cur);
    let view = {
        let table = agents();
        table[leader].as_ref()?.aspace.as_ref()?.borrow_view()
    };

    let slot = free_slot()?;
    let kstack_pa = FRAMES.lock().alloc_contiguous(KSTACK_PAGES)?;
    let kstack_top = pa_to_va(kstack_pa) + (KSTACK_PAGES as u64 * PAGE_SIZE);
    let frame_va = kstack_top - core::mem::size_of::<TrapFrame>() as u64;
    unsafe {
        let frame = frame_va as *mut TrapFrame;
        frame.write(TrapFrame {
            x: parent_frame.x,
            x30: parent_frame.x30,
            sp_el0: stack,
            elr: parent_frame.elr,
            spsr: parent_frame.spsr,
        });
        (*frame).x[0] = 0; // el hilo nuevo ve 0 del clone
    }

    let mut ctx = Context::default();
    ctx.sp = frame_va;
    ctx.lr = first_ret_to_user as usize as u64;

    let fp = {
        let table = agents();
        let p = table[cur].as_ref().unwrap();
        Box::new(FpState { q: p.fp.q, fpsr: p.fp.fpsr, fpcr: p.fp.fpcr })
    };

    agents()[slot] = Some(Box::new(Agent {
        id: slot,
        state: State::Ready,
        ctx,
        aspace: Some(view),
        mbox: alloc::collections::VecDeque::new(),
        notif: 0,
        privileged: false,
        brk: 0,      // el brk es del líder
        mmap_next: 0, // y el mmap también
        fp,
        tpidr: tls, // CLONE_SETTLS: cada hilo su TLS
        sig_pending: 0,
        // Los handlers son DEL PROCESO en POSIX; aquí cada hilo lleva su
        // copia hecha al nacer. Si un hilo cambia un handler después, los
        // demás no lo ven — divergencia confesada del cap. 44.
        sig_handlers: {
            let table = agents();
            Box::new(*table[cur].as_ref().unwrap().sig_handlers)
        },
        sig_restart: {
            let table = agents();
            table[cur].as_ref().unwrap().sig_restart
        },
        sig_mask: {
            let table = agents();
            table[cur].as_ref().unwrap().sig_mask
        },
        sig_saved_mask: None,
        tgid_leader: leader as u32,
        clear_ctid: 0, // lo fija el puente si CLONE_CHILD_CLEARTID
        alarm_at: 0,
        alarm_interval: 0,
        ss_sp: 0,
        ss_size: 0,
        ss_active: false,
        sig_onstack: 0,
        grants: [None; MAX_GRANTS_PER],
        timer_deadline: 0,
        mm: crate::sync::SpinLock::new(()),
        kstack_pa,
    }));
    Some(slot)
}

/// execve(): sustituye el dominio del agente actual por una imagen nueva.
/// El TrapFrame se reescribe entero; al eret, el programa nuevo despega.
pub fn exec_current(
    frame: &mut TrapFrame,
    aspace: AddrSpace,
    entry: u64,
    sp: u64,
    brk: u64,
) {
    let cur = current_id();
    {
        let table = agents();
        let a = table[cur].as_mut().unwrap();
        a.aspace = Some(aspace); // el viejo se libera aquí
        a.brk = brk;
        a.mmap_next = 0x10_0000_0000;
        // Las señales no sobreviven a la metamorfosis: handlers a la
        // acción por defecto y nada pendiente (POSIX manda). La MÁSCARA,
        // en cambio, sí atraviesa el exec — también manda POSIX, y es lo
        // que permite a un shell lanzar hijos con señales bloqueadas.
        a.sig_pending = 0;
        *a.sig_handlers = [0; 64];
        a.sig_restart = 0;
        a.sig_saved_mask = None;
        a.ss_sp = 0; // la pila alterna no sobrevive al exec (POSIX)
        a.ss_size = 0;
        a.ss_active = false;
        a.sig_onstack = 0;
        a.grants = [None; MAX_GRANTS_PER];
        // TTBR0 apunta aún a las tablas viejas (¡ya liberadas!): cargar
        // las nuevas y purgar lo que el TLB recuerde de este ASID.
        let asid = (cur as u64) & 0xff;
        let ttbr0 = a.aspace.as_ref().unwrap().l0_pa | (asid << 48);
        crate::cpu::write_sysreg!(ttbr0_el1, ttbr0);
        // Broadcast (is): otro core pudo cachear traducciones de este ASID.
        unsafe { core::arch::asm!("tlbi vmalle1is", "dsb ish", "isb") };
    }
    frame.x = [0; 30];
    frame.x30 = 0;
    frame.sp_el0 = sp;
    frame.elr = entry;
    frame.spsr = 0;
    // El TLS del programa anterior no debe sobrevivir a la metamorfosis.
    crate::cpu::write_sysreg!(tpidr_el0, 0);
}

/// Elige el siguiente Ready (round-robin) y salta a él.
/// Debe llamarse con IRQs enmascaradas; al volver (cuando alguien nos
/// re-planifique) seguimos con ellas igual que estaban.
pub fn schedule() {
    let (prev_ptr, next_ptr, prev_fp, next_fp) = {
        let table = agents();
        let cpu = cpu::cpu_id();
        let cur = current_id();

        // Buscar el siguiente listo, empezando tras el actual. Los idle
        // (uno por core) no compiten: son el plan B cuando no hay nadie.
        let mut next = None;
        for off in 1..=MAX_AGENTS {
            let cand = (cur + off) % MAX_AGENTS;
            if is_idle_slot(cand) {
                continue;
            }
            if let Some(a) = table[cand].as_ref() {
                if a.state == State::Ready {
                    next = Some(cand);
                    break;
                }
            }
        }
        let next = match next {
            Some(n) => n,
            None => {
                let cur_runnable = matches!(
                    table[cur].as_ref().map(|a| a.state),
                    Some(State::Running) | Some(State::Ready)
                );
                if cur_runnable {
                    return; // nadie más: seguimos nosotros
                }
                if cur == idle_slot(cpu) {
                    return; // el idle no puede cederse a sí mismo
                }
                idle_slot(cpu) // todos duermen: que entre MI idle
            }
        };

        // El que sale: si corría, vuelve a la cola de listos.
        let (prev_ptr, prev_fp): (*mut Context, *mut FpState) = {
            let prev = table[cur].as_mut().unwrap();
            if prev.state == State::Running {
                prev.state = State::Ready;
            }
            // El TLS pertenece al EL0 del saliente: salvarlo con él.
            prev.tpidr = crate::cpu::read_sysreg!(tpidr_el0);
            (&mut prev.ctx as *mut Context, &mut *prev.fp as *mut FpState)
        };

        // El que entra: estado, TTBR0 (con su ASID) y contexto.
        let (next_ptr, next_fp): (*const Context, *const FpState) = {
            let next_agent = table[next].as_mut().unwrap();
            next_agent.state = State::Running;
            if let Some(asp) = next_agent.aspace.as_ref() {
                // Hilos (cap. 44): el ASID es el del LÍDER del grupo —
                // mismas tablas, mismas entradas de TLB, coherencia
                // gratis entre hermanos.
                let asid_slot = if next_agent.tgid_leader != 0 {
                    next_agent.tgid_leader as u64
                } else {
                    next as u64
                };
                let asid = asid_slot & 0xff;
                let ttbr0 = asp.l0_pa | (asid << 48);
                crate::cpu::write_sysreg!(ttbr0_el1, ttbr0);
                cpu::isb();
            }
            crate::cpu::write_sysreg!(tpidr_el0, next_agent.tpidr);
            (&next_agent.ctx as *const Context, &*next_agent.fp as *const FpState)
        };

        set_current(next);
        (prev_ptr, next_ptr, prev_fp, next_fp)
    };

    // El kernel es softfloat: los registros q pertenecen por completo al
    // EL0 del agente saliente. Se salvan solo aquí, al cambiar de dueño.
    unsafe {
        fp_save(prev_fp);
        fp_restore(next_fp);
        cpu_switch_to(prev_ptr, next_ptr)
    };
    // Aquí "despertamos" cuando otro agente nos devuelve la CPU.
}

/// timer_set(ms): el despertador de los agentes (cap. 27). El tick de
/// cualquier core revisa los plazos y enciende el bit 63.
pub fn sys_timer_set(ms: u64) -> i64 {
    let cur = current_id();
    let table = agents();
    let Some(a) = table[cur].as_mut() else { return kos_abi::EINVAL };
    a.timer_deadline = if ms == 0 {
        0
    } else {
        let frq = crate::cpu::read_sysreg!(cntfrq_el0);
        crate::cpu::read_sysreg!(cntpct_el0) + ms * frq / 1000
    };
    0
}

/// Revisa los despertadores: llamado desde el tick (bajo el BKL).
pub fn check_timers() {
    let now = crate::cpu::read_sysreg!(cntpct_el0);
    // Los SIGALRM vencidos se anotan y se ejecutan DESPUÉS del bucle:
    // post() vuelve a pedir la tabla de agentes, y dos préstamos a la
    // vez es exactamente la clase de alias que no se perdona.
    let mut alarmas = [0usize; 8];
    let mut na = 0;
    {
        let table = agents();
        for (i, slot) in table.iter_mut().enumerate() {
            let Some(a) = slot.as_mut() else { continue };
            if a.state == State::Dead {
                continue;
            }
            if a.timer_deadline != 0 && now >= a.timer_deadline {
                a.timer_deadline = 0;
                a.notif |= kos_abi::NOTIF_TIMER;
                if let State::RecvBlocked(filter) = a.state {
                    if filter == kos_abi::ANY || filter == kos_abi::FROM_KERNEL as u64 {
                        a.state = State::Ready;
                    }
                }
            }
            // ITIMER_REAL (cap. 42): vence → SIGALRM; con periodo, se rearma.
            if a.alarm_at != 0 && now >= a.alarm_at {
                a.alarm_at = if a.alarm_interval != 0 { now + a.alarm_interval } else { 0 };
                if na < alarmas.len() {
                    alarmas[na] = i;
                    na += 1;
                }
            }
        }
    }
    for &s in &alarmas[..na] {
        let _ = crate::signal::post(s, 14); // SIGALRM
    }
}

/// setitimer(ITIMER_REAL): programa el SIGALRM. Devuelve lo que quedaba
/// (valor, periodo) en ms, para el `old` del llamador y para alarm().
pub fn itimer_set(value_ms: u64, interval_ms: u64) -> (u64, u64) {
    let frq = crate::cpu::read_sysreg!(cntfrq_el0).max(1);
    let now = crate::cpu::read_sysreg!(cntpct_el0);
    let cur = current_id();
    let table = agents();
    let Some(a) = table[cur].as_mut() else { return (0, 0) };
    let prev_ms = if a.alarm_at > now { (a.alarm_at - now) * 1000 / frq } else { 0 };
    let prev_int = a.alarm_interval * 1000 / frq;
    a.alarm_at = if value_ms == 0 { 0 } else { now + value_ms * frq / 1000 };
    a.alarm_interval = interval_ms * frq / 1000;
    (prev_ms, prev_int)
}

/// getitimer: consulta sin tocar nada. (valor, periodo) restantes en ms.
pub fn itimer_get() -> (u64, u64) {
    let frq = crate::cpu::read_sysreg!(cntfrq_el0).max(1);
    let now = crate::cpu::read_sysreg!(cntpct_el0);
    let cur = current_id();
    let table = agents();
    let Some(a) = table[cur].as_ref() else { return (0, 0) };
    let prev_ms = if a.alarm_at > now { (a.alarm_at - now) * 1000 / frq } else { 0 };
    (prev_ms, a.alarm_interval * 1000 / frq)
}

/// Hook del timer: pide replanificación (se materializa al volver a EL0).
pub fn on_tick() {
    NEED_RESCHED[cpu::cpu_id()].store(true, Ordering::Relaxed);
    check_timers();
    crate::ipc::postal_retry(); // el cartero de las cartas muertas (cap. 44)
}

/// Si el tick lo pidió, replanifica. Se llama al final de una IRQ de EL0.
pub fn maybe_resched() {
    if NEED_RESCHED[cpu::cpu_id()].swap(false, Ordering::Relaxed) {
        schedule();
    }
}

/// reap(slot): libera el slot y la pila de kernel de un agente MUERTO.
/// El recolector que el comentario de exit_current llevaba prometiendo:
/// lo invoca el PEA (privilegiado) cuando un wait recoge al difunto.
pub fn sys_reap(slot: u64) -> i64 {
    let table = agents();
    if !table[current_id()].as_ref().map(|a| a.privileged).unwrap_or(false) {
        return kos_abi::EPERM;
    }
    let slot = slot as usize;
    if slot >= MAX_AGENTS || is_idle_slot(slot) {
        return kos_abi::EINVAL;
    }
    match table[slot].as_ref().map(|a| a.state) {
        Some(State::Dead) => {
            // Regla de la casa (cap. 44): a un LIDER no se le entierra
            // con hilos vivos — sus tablas de paginas son el suelo que
            // los hermanos pisan. Se les acuchilla y el PEA reintenta
            // la tumba en su proxima vuelta (need_reap).
            let huerfanos: alloc::vec::Vec<usize> = (0..MAX_AGENTS)
                .filter(|&i| {
                    table[i]
                        .as_ref()
                        .map(|a| a.tgid_leader as usize == slot && a.state != State::Dead)
                        .unwrap_or(false)
                })
                .collect();
            if !huerfanos.is_empty() {
                for h in huerfanos {
                    crate::signal::post(h, 9); // SIGKILL
                }
                return -11; // EAGAIN: la tumba espera a los hermanos
            }
            let a = table[slot].take().unwrap();
            // La kstack por fin se recicla: el muerto ya no corre en ella.
            let mut fa = FRAMES.lock();
            for i in 0..KSTACK_PAGES as u64 {
                fa.free(a.kstack_pa + i * PAGE_SIZE);
            }
            0
        }
        _ => kos_abi::EINVAL, // vivo o inexistente: no se cosecha
    }
}

/// COW por el carril rápido (cap. 24): SIN el candado gigante. Es
/// seguro porque el agente está Running en ESTE core (nadie muta su
/// Agent: kill se difiere en Running, reap exige Dead), y su aspace
/// solo puede tocarlo desde fuera un gcopy — que toma este mismo
/// lock de memoria.
pub fn try_cow_fast(far: u64) -> bool {
    // Hilos (cap. 44): la copia COW debe anotarse en el inventario del
    // LÍDER — la vista prestada del hilo no posee marcos y los fugaría.
    let owner = vm_leader(current_id());
    let table = agents();
    let Some(a) = table[owner].as_mut() else { return false };
    let _mm = a.mm.lock();
    match a.aspace.as_mut() {
        Some(asp) => asp.break_cow(far),
        None => false,
    }
}

/// Intenta resolver un fault de escritura de EL0 como copy-on-write.
/// Devuelve true si la página era COW y quedó lista para reintentar.
pub fn try_cow(far: u64) -> bool {
    let table = agents();
    if let Some(a) = table[vm_leader(current_id())].as_mut() {
        if let Some(asp) = a.aspace.as_mut() {
            return asp.break_cow(far);
        }
    }
    false
}

/// Mata a un agente DESDE FUERA (una señal fatal del cap. 14): manda los
/// avisos póstumos en su nombre — el difunto ya no puede hablar — y lo
/// marca muerto. Para el agente actual se usa el camino normal
/// (notify_exit + exit_current), nunca este.
pub fn kill_agent(slot: AgentId, code: u64) {
    use kos_abi::{agents as ids, tag, Message};
    debug_assert!(slot != current_id());
    {
        let table = agents();
        match table[slot].as_mut() {
            Some(a) if a.state != State::Dead => {
                a.state = State::Dead;
                a.aspace = None;
            }
            _ => return,
        }
    }
    let mut m = Message::new(tag::PROC_EXIT);
    m.data[0] = code & 0xff;
    // kill_agent solo ejecuta sentencias de señal (cap. 42): la causa
    // viaja para que wait4 diga WIFSIGNALED y no un exit disfrazado.
    m.data[1] = if code >= 128 { code - 128 } else { 0 };
    crate::ipc::ksend_from(slot, ids::PEA as usize, m);
    crate::ipc::ksend_from(slot, ids::VFS as usize, Message::new(tag::FD_EXIT));
}

/// Diagnóstico: volcar el walk de `va` en el dominio del agente actual.
pub fn dump_current_walk(va: u64) {
    let table = agents();
    if let Some(a) = table[current_id()].as_ref() {
        if let Some(asp) = a.aspace.as_ref() {
            asp.dump_walk(va);
        }
    }
}

/// Marca al agente actual como muerto y cede la CPU para siempre.
pub fn exit_current() -> ! {
    {
        let table = agents();
        let cur = current_id();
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

/// El bucle del agente idle de cada core: ofrecer la CPU bajo el BKL y
/// dormir hasta la próxima IRQ. El lock se suelta ANTES del wfi — dormir
/// con el lock gigante sería estrangular a los demás cores.
pub fn idle_loop() -> ! {
    loop {
        crate::bkl_acquire();
        schedule();
        crate::bkl_release();
        cpu::enable_irqs();
        unsafe { core::arch::asm!("wfi") };
    }
}

/// Demo del capítulo 6: una pareja ping-pong a mensajes.
/// `pong` responde a quien sea; `ping` (x0 = id de pong) cuenta vueltas
/// e imprime un punto cada 16384 ida-y-vueltas.
pub fn spawn_pingpong() -> (AgentId, AgentId) {
    extern "C" {
        static user_pong_start: u8;
        static user_pong_end: u8;
        static user_ping_start: u8;
        static user_ping_end: u8;
    }
    let pong_code = unsafe {
        let s = &user_pong_start as *const _ as usize;
        core::slice::from_raw_parts(s as *const u8, &user_pong_end as *const _ as usize - s)
    };
    let ping_code = unsafe {
        let s = &user_ping_start as *const _ as usize;
        core::slice::from_raw_parts(s as *const u8, &user_ping_end as *const _ as usize - s)
    };

    const CODE_VA: u64 = 0x40_0000;
    const STACK_TOP: u64 = 0x8000_0000;

    let mut asp = AddrSpace::new();
    assert!(asp.alloc_map(CODE_VA, pong_code.len() as u64, Perms::UserCode), "sin marcos en el arranque");
    asp.write(CODE_VA, pong_code);
    assert!(asp.alloc_map(STACK_TOP - PAGE_SIZE, PAGE_SIZE, Perms::UserData), "sin marcos en el arranque");
    let pong = spawn(asp, CODE_VA, STACK_TOP, 0, 0);

    let mut asp = AddrSpace::new();
    assert!(asp.alloc_map(CODE_VA, ping_code.len() as u64, Perms::UserCode), "sin marcos en el arranque");
    asp.write(CODE_VA, ping_code);
    assert!(asp.alloc_map(STACK_TOP - PAGE_SIZE, PAGE_SIZE, Perms::UserData), "sin marcos en el arranque");
    let ping = spawn(asp, CODE_VA, STACK_TOP, pong as u64, 0);

    (ping, pong)
}

/// Demo del capítulo 5: dos agentes en EL0 que hacen SVC en bucle.
#[allow(dead_code)]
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
    assert!(asp.alloc_map(CODE_VA, code.len() as u64, Perms::UserCode), "sin marcos en el arranque");
    asp.write(CODE_VA, code);
    assert!(asp.alloc_map(STACK_TOP - PAGE_SIZE, PAGE_SIZE, Perms::UserData), "sin marcos en el arranque");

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

// ---- pong: recibir, data[0] += 1, responder al remitente ----------------
// Layout de Message: from u32 @0, tag u32 @4, corr u64 @8, data[6] @16.
.global user_pong_start, user_pong_end
user_pong_start:
    sub     sp, sp, #64
    mov     x21, sp                 // buffer del mensaje
1:
    movn    x0, #0                  // filtro: ANY
    mov     x1, x21
    movz    x8, #0x1002             // RECEIVE
    svc     #0
    mov     x19, x0                 // el remitente
    ldr     x2, [x21, #16]
    add     x2, x2, #1
    str     x2, [x21, #16]
    mov     x0, x19
    mov     x1, x21
    movz    x8, #0x1001             // SEND (respuesta)
    svc     #0
    b       1b
user_pong_end:

// ---- ping: enviar n, esperar n+1, punto cada 16384 vueltas --------------
.global user_ping_start, user_ping_end
user_ping_start:
    mov     x19, x0                 // id de pong (lo puso el kernel en x0)
    sub     sp, sp, #64
    mov     x21, sp
    mov     x20, #0                 // contador
1:
    str     x20, [x21, #16]
    mov     x0, x19
    mov     x1, x21
    movz    x8, #0x1001             // SEND
    svc     #0
    movn    x0, #0                  // ANY (solo pong nos escribe)
    mov     x1, x21
    movz    x8, #0x1002             // RECEIVE
    svc     #0
    ldr     x20, [x21, #16]
    and     x2, x20, #0x3fff
    cbnz    x2, 1b
    mov     x0, #'.'                // 16384 ida-y-vueltas más
    movz    x8, #1000               // DEBUG_PUTC
    svc     #0
    b       1b
user_ping_end:
"#
);
