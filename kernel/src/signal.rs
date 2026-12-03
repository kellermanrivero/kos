//! Señales POSIX, con el reparto de siempre: el kernel pone el mecanismo
//! (bits pendientes, el empujón al handler, sigreturn) y la política vive
//! fuera — el PEA decide QUIÉN recibe el Ctrl-C.
//!
//! El ciclo de vida de una señal con handler:
//!
//!   post() enciende un bit → al volver el agente a EL0, deliver_pending()
//!   guarda el contexto completo (TrapFrame + registros FP) en la pila del
//!   usuario, apunta ELR al handler y x30 a la *sigpage* (nuestro vdso de
//!   bolsillo: `mov x8,#139; svc #0`) → el handler retorna → rt_sigreturn
//!   restaura el contexto byte a byte → la instrucción interrumpida sigue
//!   como si nada.
//!
//! Sin handler, la acción por defecto es la de UNIX: casi todo mata. Y
//! mata YA, aunque la víctima esté bloqueada en mitad de un receive: no
//! implementamos EINTR; la muerte es el único "interruptor" de syscalls.
//! (Con handler y bloqueado, la señal espera a que la syscall termine —
//! la limitación está confesada en el capítulo 14.)

use crate::task::{self, agents, FpState, State};
use crate::trap::TrapFrame;
use kos_abi::EINVAL;

const ESRCH: i64 = -3;
const EPERM: i64 = -1;
const EFAULT: i64 = -14;
const EINTR_U64: u64 = (-4i64) as u64;
const SA_RESTART: u64 = 0x1000_0000;

pub const SIGINT: u64 = 2;
pub const SIGKILL: u64 = 9;

/// Señales cuya acción por defecto es NO hacer nada (las demás matan).
fn default_ignores(sig: u64) -> bool {
    matches!(sig, 17 | 18 | 23 | 28) // CHLD, CONT, URG, WINCH
}

/// El marco de señal en la pila del usuario: contexto completo.
const BLOB: usize = core::mem::size_of::<TrapFrame>() + core::mem::size_of::<FpState>();

/// ¿Tiene este agente alguna señal pendiente QUE VAYA A HACER ALGO?
/// (handler registrado, o acción por defecto letal). Las ignoradas no
/// justifican interrumpir un receive (cap. 20).
pub fn pending_actionable(a: &crate::task::Agent) -> bool {
    let mut p = a.sig_pending;
    while p != 0 {
        let sig = p.trailing_zeros() as u64;
        p &= p - 1;
        let h = a.sig_handlers[sig as usize];
        if h > 1 || sig == SIGKILL || (h == 0 && !default_ignores(sig)) {
            return true;
        }
    }
    false
}

/// kill(pid, sig) — también tkill/tgkill: aquí pid == AgentId.
pub fn sys_kill(pid: u64, sig: u64) -> i64 {
    post(pid as usize, sig)
}

/// Señal del propio kernel al agente que corre: SIGPIPE al escribir en
/// una tubería sin lectores (cap. 40). Sin peaje de privilegio — el
/// remitente es la casa.
pub fn post_current(sig: u64) -> i64 {
    post(task::current_id(), sig)
}

/// SIG_POST nativo (lo usa el PEA para repartir el Ctrl-C del tty).
pub fn sys_sig_post(slot: u64, sig: u64) -> i64 {
    let cur = task::current_id();
    if !agents()[cur].as_ref().map(|a| a.privileged).unwrap_or(false) {
        return EPERM;
    }
    post(slot as usize, sig)
}

/// El corazón: encender el bit y, si la acción por defecto es morir,
/// ejecutar la sentencia al instante — esté la víctima donde esté.
pub fn post(slot: usize, sig: u64) -> i64 {
    if sig >= 64 {
        return EINVAL;
    }
    let cur = task::current_id();
    let fatal;
    let running;
    {
        let table = agents();
        let Some(a) = table.get_mut(slot).and_then(|x| x.as_mut()) else {
            return ESRCH;
        };
        if a.state == State::Dead {
            return ESRCH;
        }
        if sig == 0 {
            return 0; // kill(pid, 0): solo preguntaba si existes
        }
        if a.privileged {
            return EPERM; // los agentes del sistema son intocables
        }
        let handler = a.sig_handlers[sig as usize];
        fatal = sig == SIGKILL || (handler == 0 && !default_ignores(sig));
        running = a.state == State::Running;
        a.sig_pending |= 1 << sig;
    }
    // Muerte inmediata, aunque duerma en un receive del kernel. PERO si
    // la víctima está CORRIENDO en otro core (SMP, cap. 19), liberar su
    // dominio bajo sus pies sería fatal para el core equivocado: queda
    // pendiente y su propio trap (≤ un tick) ejecutará la sentencia.
    if fatal && slot != cur && !running {
        task::kill_agent(slot, 128 + sig);
    } else if !fatal && slot != cur {
        // Señal con handler para alguien bloqueado en el kernel: hay que
        // despertarlo para que su receive devuelva EINTR (cap. 20).
        let table = agents();
        if let Some(a) = table[slot].as_mut() {
            if matches!(a.state, State::RecvBlocked(_) | State::SendBlocked(_)) {
                a.state = State::Ready;
            }
        }
    }
    // Si la víctima soy yo, deliver_pending() me ajusticia al salir del trap.
    0
}

/// Llamado al final de cada trap de EL0: ¿hay señales que entregar?
/// `restart`: Some(x0 original) si venimos de una syscall Linux — el
/// material para SA_RESTART (cap. 25).
pub fn deliver_pending(frame: &mut TrapFrame, restart: Option<u64>) {
    let cur = task::current_id();
    let (sig, handler, want_restart) = {
        let table = agents();
        let Some(a) = table[cur].as_mut() else { return };
        if a.sig_pending == 0 || a.aspace.is_none() {
            return;
        }
        let sig = a.sig_pending.trailing_zeros() as u64;
        a.sig_pending &= !(1 << sig);
        (sig, a.sig_handlers[sig as usize], a.sig_restart & (1 << sig) != 0)
    };

    if sig == SIGKILL || (handler == 0 && !default_ignores(sig)) {
        crate::println!("[kernel] agente {} terminado por la señal {}", cur, sig);
        crate::abi::notify_exit(128 + sig);
        task::exit_current();
    }
    if handler <= 1 {
        return; // ignorada (SIG_IGN o default inocuo)
    }

    // SA_RESTART (cap. 25), el truco de Linux: si la syscall acaba de
    // devolver EINTR y este handler pidió reanudar, se rebobina el PC al
    // `svc` y se restaura el x0 original ANTES de congelar el contexto.
    // Cuando el sigreturn descongele, la syscall se reejecuta sola — y
    // gracias a la danza de cancelación (cap. 20) no deja residuos.
    if let Some(orig_x0) = restart {
        if want_restart && frame.x[0] == EINTR_U64 {
            frame.elr -= 4;
            frame.x[0] = orig_x0;
        }
    }

    // Handler de usuario: congelar el contexto en su pila y redirigir.
    let mut blob = [0u8; BLOB];
    unsafe {
        core::ptr::copy_nonoverlapping(
            frame as *const TrapFrame as *const u8,
            blob.as_mut_ptr(),
            core::mem::size_of::<TrapFrame>(),
        );
    }
    let mut fp = FpState::zeroed_inline();
    task::fp_snapshot(&mut fp);
    unsafe {
        core::ptr::copy_nonoverlapping(
            &fp as *const FpState as *const u8,
            blob.as_mut_ptr().add(core::mem::size_of::<TrapFrame>()),
            core::mem::size_of::<FpState>(),
        );
    }

    let sp = (frame.sp_el0 - BLOB as u64) & !15;
    {
        let table = agents();
        let asp = table[cur].as_mut().unwrap().aspace.as_mut().unwrap();
        asp.write(sp, &blob);
    }
    frame.sp_el0 = sp;
    frame.elr = handler;
    frame.x[0] = sig;
    frame.x30 = crate::aspace::SIGPAGE_VA; // el retorno: nuestro mini-vdso
}

/// rt_sigreturn: el viaje de vuelta. sp_el0 apunta al marco congelado
/// (el handler, como buena función C, dejó la pila donde la encontró).
pub fn sys_sigreturn(frame: &mut TrapFrame) -> i64 {
    let sp = frame.sp_el0;
    let mut blob = [0u8; BLOB];
    let ok = {
        let cur = task::current_id();
        let table = agents();
        match table[cur].as_mut().and_then(|a| a.aspace.as_mut()) {
            Some(asp) => asp.read(sp, &mut blob),
            None => false,
        }
    };
    if !ok {
        return EFAULT; // pila rota: el handler hizo algo imperdonable
    }
    unsafe {
        core::ptr::copy_nonoverlapping(
            blob.as_ptr(),
            frame as *mut TrapFrame as *mut u8,
            core::mem::size_of::<TrapFrame>(),
        );
        let mut fp = FpState::zeroed_inline();
        core::ptr::copy_nonoverlapping(
            blob.as_ptr().add(core::mem::size_of::<TrapFrame>()),
            &mut fp as *mut FpState as *mut u8,
            core::mem::size_of::<FpState>(),
        );
        task::fp_install(&fp);
    }
    // El despacho escribirá nuestro retorno en x0: devolver el x0 recién
    // restaurado lo convierte en un no-op. El contexto queda intacto.
    frame.x[0] as i64
}

/// rt_sigaction(sig, act, oldact): guardar/consultar el handler.
/// Del struct del usuario solo nos importa el puntero (offset 0):
/// 0 = SIG_DFL, 1 = SIG_IGN, otra cosa = dirección del handler.
pub fn sys_sigaction(sig: u64, act_va: u64, old_va: u64) -> i64 {
    if sig >= 64 || sig == SIGKILL || sig == 19 {
        return EINVAL; // SIGKILL/SIGSTOP no se negocian
    }
    let cur = task::current_id();
    let old = {
        let table = agents();
        let Some(a) = table[cur].as_mut() else { return ESRCH };
        a.sig_handlers[sig as usize]
    };
    if old_va != 0 {
        let mut st = [0u8; 32];
        st[..8].copy_from_slice(&old.to_le_bytes());
        crate::abi::copy_to_user_pub(old_va, &st);
    }
    if act_va != 0 {
        // struct sigaction: handler en +0, sa_flags en +8.
        let mut hf = [0u8; 16];
        if !crate::abi::copy_from_user_pub(act_va, &mut hf) {
            return EFAULT;
        }
        let table = agents();
        let a = table[cur].as_mut().unwrap();
        a.sig_handlers[sig as usize] = u64::from_le_bytes(hf[..8].try_into().unwrap());
        let flags = u64::from_le_bytes(hf[8..].try_into().unwrap());
        if flags & SA_RESTART != 0 {
            a.sig_restart |= 1 << sig;
        } else {
            a.sig_restart &= !(1 << sig);
        }
    }
    0
}
