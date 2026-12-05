//! Excepciones de EL1: tabla de vectores, TrapFrame y despacho.

use crate::cpu::{read_sysreg, write_sysreg};
use crate::{gic, timer};

core::arch::global_asm!(include_str!("vectors.s"));

extern "C" {
    static __vectors: u8;
}

/// El contexto completo de la CPU en el momento de la excepción.
/// El layout DEBE cuadrar con kernel_entry/kernel_exit en vectors.s.
#[repr(C)]
pub struct TrapFrame {
    pub x: [u64; 30], // x0..x29
    pub x30: u64,
    pub sp_el0: u64,
    pub elr: u64,  // dónde volver (la instrucción interrumpida)
    pub spsr: u64, // el PSTATE del interrumpido
}

/// Clases que nos pasa vectors.s en x1.
const K_EL1_SYNC: u64 = 0;
const K_EL1_IRQ: u64 = 1;
const K_EL0_SYNC: u64 = 2;
const K_EL0_IRQ: u64 = 3;

/// Instala la tabla de vectores. A partir de aquí, ningún abort es silencioso.
pub fn init() {
    let vbar = unsafe { &__vectors as *const _ as u64 };
    write_sysreg!(vbar_el1, vbar);
    crate::cpu::isb();
}

/// Nombre legible de la clase de excepción síncrona (ESR_EL1.EC).
fn ec_name(ec: u64) -> &'static str {
    match ec {
        0x01 => "WF* atrapado",
        0x0e => "estado PC ilegal",
        0x15 => "SVC (syscall)",
        0x18 => "acceso a sysreg atrapado",
        0x20 => "instruction abort (EL0)",
        0x21 => "instruction abort (EL1)",
        0x22 => "PC desalineado",
        0x24 => "data abort (EL0)",
        0x25 => "data abort (EL1)",
        0x26 => "SP desalineado",
        0x2c => "trap de FP (EL0)",
        0x30 => "breakpoint",
        0x3c => "BRK",
        _ => "¿?",
    }
}

fn dump_sync(frame: &TrapFrame, from: &str) -> ! {
    let esr = read_sysreg!(esr_el1);
    let far = read_sysreg!(far_el1);
    let ec = (esr >> 26) & 0x3f;
    println!();
    println!("[kernel] *** EXCEPCIÓN SÍNCRONA desde {} ***", from);
    println!("[kernel] ESR  = {:#018x}  EC={:#x} ({})", esr, ec, ec_name(ec));
    println!("[kernel] FAR  = {:#018x}  (dirección que falló, si aplica)", far);
    println!("[kernel] ELR  = {:#018x}  (instrucción culpable)", frame.elr);
    println!("[kernel] SPSR = {:#018x}", frame.spsr);
    panic!("excepción síncrona no manejada");
}

/// Punto de entrada común desde vectors.s.
///
/// SMP (cap. 19): aquí se adquiere el Big Kernel Lock. La propiedad
/// viaja con la CPU a través de los cambios de contexto: quien sale a
/// EL0 lo suelta (el drop del guard de SU entrada), y la CPU queda en
/// kernel-con-lock desde la excepción hasta el eret.
/// El carril rápido (cap. 24): true = grano fino activado. Ponerlo en
/// false devuelve el kernel al candado gigante puro — así se midió el
/// "antes" del capítulo.
const FINE_GRAINED: bool = true;

#[no_mangle]
extern "C" fn trap_handler(frame: &mut TrapFrame, kind: u64) {
    // Carril rápido (cap. 24): lo que no toca estado compartido no paga
    // el candado gigante. Sin señales ni resched aquí: el siguiente tick
    // (un camino lento) se ocupa — a lo sumo 10 ms de retraso.
    if FINE_GRAINED && kind == K_EL0_SYNC && fast_path(frame) {
        return;
    }
    crate::bkl_acquire();
    dispatch(frame, kind);
    crate::bkl_release();
}

fn fast_path(frame: &mut TrapFrame) -> bool {
    let esr = read_sysreg!(esr_el1);
    match (esr >> 26) & 0x3f {
        0x15 => fast_syscall(frame),
        // Fault COW de escritura: el carril estrella. Sin BKL — solo el
        // lock de memoria del propio agente (contra gcopy ajenos).
        0x24 if esr & (1 << 6) != 0 && (0x0d..=0x0f).contains(&(esr & 0x3f)) => {
            crate::task::try_cow_fast(read_sysreg!(far_el1))
        }
        _ => false,
    }
}

/// Syscalls "puras": registros y estado por-CPU, nada compartido.
fn fast_syscall(frame: &mut TrapFrame) -> bool {
    let r: i64 = match frame.x[8] {
        // getpid: el pid de un hilo es el de su líder (cap. 44). Leer el
        // propio slot es seguro sin candado: tgid_leader se fija antes
        // del primer despegue y no cambia jamás.
        172 => crate::task::vm_leader(crate::task::current_id()) as i64,
        178 => crate::task::current_id() as i64, // gettid: yo mismo
        // set_tid_address (96) MUTA estado (guarda el CLEARTID): se fue
        // al carril lento el día que los hilos lo volvieron de verdad.
        // CICATRIZ (cap. 38): aquí vivieron fcntl (25) e ioctl (29) desde el
        // cap. 24, cuando eran stubs que asentían. Al volverse syscalls de
        // verdad en el puente, este carril siguió contestando 0 por ellas:
        // BFD preguntó F_GETFL, el carril dijo "O_RDONLY", y `ar` murió con
        // "invalid operation" sin que el puente viera UNA SOLA llamada.
        // Dos despachadores, una verdad: un stub solo puede ser rápido
        // mientras TODOS los caminos digan la misma mentira.
        //
        // Segunda ejecución (cap. 42): sigprocmask (135) vivió aquí hasta
        // que las máscaras se volvieron de verdad en el puente. Desalojado
        // el mismo día — esta vez la doctrina ya estaba escrita.
        215 | 226 => 0, // stubs que asienten (munmap/mprotect)
        n if n == kos_abi::sys::MEM_INFO => crate::FRAMES.lock().free_count() as i64,
        n if n == kos_abi::sys::TIME_NOW => {
            // Reloj de pared (cap. 42): lecturas puras, apto para el carril.
            let cnt = read_sysreg!(cntpct_el0);
            let frq = read_sysreg!(cntfrq_el0).max(1);
            let epoch = crate::abi::RTC_EPOCH.load(core::sync::atomic::Ordering::Relaxed);
            (epoch + cnt / frq) as i64
        }
        _ => return false,
    };
    frame.x[0] = r as u64;
    true
}

fn dispatch(frame: &mut TrapFrame, kind: u64) {
    match kind {
        K_EL1_IRQ => handle_irq(),
        K_EL0_IRQ => {
            handle_irq();
            // Si el tick lo pidió, este es el momento de cambiar de agente:
            // su TrapFrame ya está completo en su pila de kernel.
            crate::task::maybe_resched();
            // Y antes de volver a EL0: ¿señales pendientes? (cap. 14)
            crate::signal::deliver_pending(frame, None);
        }
        K_EL0_SYNC => {
            let restart = el0_sync(frame);
            crate::signal::deliver_pending(frame, restart);
        }
        K_EL1_SYNC => dump_sync(frame, "EL1"),
        _ => {
            println!("[kernel] *** excepción inesperada, clase {} ***", kind);
            dump_sync(frame, "vector imprevisto")
        }
    }
}

/// Excepción síncrona desde un agente: o es una syscall o es un fault.
/// Devuelve Some(x0 original) si fue una syscall Linux: el material que
/// SA_RESTART necesita para rebobinarla (cap. 25).
fn el0_sync(frame: &mut TrapFrame) -> Option<u64> {
    let esr = read_sysreg!(esr_el1);
    let ec = (esr >> 26) & 0x3f;
    match ec {
        0x15 => {
            let orig_x0 = frame.x[0];
            syscall(frame);
            return (frame.x[8] < 0x1000).then_some(orig_x0);
        }
        // Data abort por ESCRITURA con fault de permiso: puede ser una
        // página copy-on-write. Si lo era, break_cow la arregló y el eret
        // reintenta la instrucción como si nada hubiera pasado.
        0x24 if esr & (1 << 6) != 0
            && (0x0d..=0x0f).contains(&(esr & 0x3f))
            && crate::task::try_cow(read_sysreg!(far_el1)) =>
        {
            None
        }
        _ => {
            // Un fault de agente: diagnóstico y pena capital (al agente).
            let far = read_sysreg!(far_el1);
            println!();
            println!(
                "[kernel] agente {} abatido: {} (ESR={:#x}, FAR={:#x}, ELR={:#x})",
                crate::task::current_id(),
                ec_name(ec),
                esr,
                far,
                frame.elr
            );
            crate::task::dump_current_walk(far);
            // Que la muerte violenta también se registre: el padre que
            // espera en wait4 debe despertar, y los pipes deben dar EOF.
            crate::abi::notify_exit_sig(128 + 11, 11); // "murió por señal 11"
            crate::task::exit_current();
        }
    }
}

/// El despacho de syscalls, versión embrionaria. Crecerá hasta ser el
/// puente POSIX del capítulo 7.
fn syscall(frame: &mut TrapFrame) {
    use kos_abi::sys;

    crate::task::count_syscall();

    // x8 < 0x1000: convención de Linux → el puente POSIX.
    // (El putc de depuración 1000 es la excepción histórica de las demos.)
    if frame.x[8] < 0x1000 && frame.x[8] != sys::DEBUG_PUTC && frame.x[8] != sys::EXIT {
        frame.x[0] = crate::abi::linux_syscall(frame) as u64;
        return;
    }

    match frame.x[8] {
        // El corazón: los mailboxes.
        sys::SEND => {
            frame.x[0] = crate::ipc::sys_send(frame.x[0] as usize, frame.x[1]) as u64;
        }
        sys::RECEIVE => {
            frame.x[0] = crate::ipc::sys_receive(frame.x[0], frame.x[1]) as u64;
        }
        sys::AGENT_REAP => {
            frame.x[0] = crate::task::sys_reap(frame.x[0]) as u64;
        }
        sys::AGENT_DUMP => {
            crate::task::agent_dump();
            frame.x[0] = 0;
        }
        // Dominios aparcados (cap. 32): el cargador del PEA.
        sys::AS_NEW => frame.x[0] = crate::parking::sys_as_new() as u64,
        sys::AS_MAP => {
            frame.x[0] =
                crate::parking::sys_as_map(frame.x[0], frame.x[1], frame.x[2], frame.x[3]) as u64;
        }
        sys::AS_WRITE => {
            frame.x[0] = crate::parking::sys_as_write(
                frame.x[0],
                frame.x[1],
                frame.x[2],
                frame.x[3],
            ) as u64;
        }
        sys::AS_FREE => frame.x[0] = crate::parking::sys_as_free(frame.x[0]) as u64,
        sys::TIMER_SET => {
            frame.x[0] = crate::task::sys_timer_set(frame.x[0]) as u64;
        }
        sys::SIG_POST => {
            frame.x[0] = crate::signal::sys_sig_post(frame.x[0], frame.x[1]) as u64;
        }
        // Grants (cap. 15): control por mensaje, datos por copia directa.
        sys::GRANT => {
            frame.x[0] =
                crate::grant::sys_grant(frame.x[0], frame.x[1], frame.x[2], frame.x[3]) as u64;
        }
        sys::GRANT_REVOKE => {
            frame.x[0] = crate::grant::sys_revoke(frame.x[0]) as u64;
        }
        sys::GRANT_FORWARD => {
            frame.x[0] = crate::grant::sys_forward(
                frame.x[0],
                frame.x[1],
                frame.x[2],
                frame.x[3],
                frame.x[4],
            ) as u64;
        }
        sys::G_COPY => {
            frame.x[0] = crate::grant::sys_gcopy(
                frame.x[0],
                frame.x[1],
                frame.x[2],
                frame.x[3],
                frame.x[4],
                frame.x[5],
            ) as u64;
        }
        sys::IRQ_SUBSCRIBE => {
            frame.x[0] = crate::ipc::sys_irq_subscribe(frame.x[0]) as u64;
        }
        sys::IRQ_ACK => {
            frame.x[0] = crate::ipc::sys_irq_ack(frame.x[0]) as u64;
        }
        sys::MAP_PHYS => {
            frame.x[0] = crate::ipc::sys_map_phys(frame.x[0], frame.x[1], frame.x[2]) as u64;
        }
        sys::ALLOC_DMA => {
            frame.x[0] = crate::ipc::sys_alloc_dma(frame.x[0], frame.x[1]) as u64;
        }
        // Instrumentación: marcos libres (la demo de COW mide forks con esto).
        sys::MEM_INFO => {
            frame.x[0] = crate::FRAMES.lock().free_count() as u64;
        }
        // putc de depuración (no toca x0: las demos reutilizan la letra).
        sys::DEBUG_PUTC => crate::uart::putc(frame.x[0] as u8),
        // 93: exit(code) — el número de Linux, desde ya. OJO (cap. 37):
        // este arm nativo es ANTERIOR al puente, y durante 37 capítulos
        // nadie salió por aquí (musl usa exit_group, 94). El primer
        // binario crudo nacido de as+ld murió sin avisar al PEA y dejó
        // a su padre esperando un zombie eterno. Mismo funeral que el
        // puente: avisar primero, morir después.
        sys::EXIT => {
            // Un solo funeral para ambos despachadores (cap. 44): si el
            // que muere es un hilo, exit_agent escribe su CLEARTID — el
            // candado de la lista de hilos de musl depende de ese 0.
            crate::abi::exit_agent(frame.x[0] & 0xff);
        }
        n => {
            println!("[kernel] syscall desconocida {} del agente {}", n, crate::task::current_id());
            frame.x[0] = (-38i64) as u64; // -ENOSYS
        }
    }
}

fn handle_irq() {
    // El GIC nos dice quién interrumpe; ack y eoi son parte del contrato.
    while let Some(irq) = gic::ack() {
        if irq == timer::IRQ.load(core::sync::atomic::Ordering::Relaxed) {
            timer::handle();
        } else if !crate::ipc::deliver_irq(irq) {
            println!("[kernel] IRQ {} sin dueño", irq);
        }
        gic::eoi(irq);
    }
}
