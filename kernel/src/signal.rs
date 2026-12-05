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

/// El marco de señal en la pila del usuario: contexto completo, más la
/// máscara de bloqueo vigente ANTES de la entrega (cap. 42) — 16 bytes
/// al final (8 de máscara + 8 de relleno) que sigreturn restaura. Es el
/// mismo truco que Linux: así sigsuspend puede dejar una máscara temporal
/// sabiendo que el regreso del handler repondrá la original.
const BLOB: usize =
    core::mem::size_of::<TrapFrame>() + core::mem::size_of::<FpState>() + 16 + 128;
const MASK_OFF: usize = core::mem::size_of::<TrapFrame>() + core::mem::size_of::<FpState>();
/// Un siginfo_t austero al final del marco (cap. 44): si_signo y ceros.
/// Sin él, un handler SA_SIGINFO leía x1 basura — kill10 de LTP moría
/// derefereciando un siginfo fantasma y sus huérfanos se comían la
/// tabla de agentes. Ceros honestos > basura con suerte.
const SIGINFO_OFF: usize = MASK_OFF + 16;

/// ¿Tiene este agente alguna señal pendiente QUE VAYA A HACER ALGO?
/// (handler registrado, o acción por defecto letal). Las ignoradas no
/// justifican interrumpir un receive (cap. 20).
pub fn pending_actionable(a: &crate::task::Agent) -> bool {
    // Las señales bloqueadas por la máscara (cap. 42) no cuentan: están
    // pendientes, pero nadie va a entregarlas hasta que las desbloqueen.
    let mut p = a.sig_pending & !a.sig_mask;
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
        // Una señal bloqueada no ejecuta sentencias: queda pendiente a la
        // espera de que la desbloqueen (o de un sigtimedwait que la pesque).
        // SIGKILL no entiende de máscaras.
        let blocked = sig != SIGKILL && a.sig_mask & (1 << sig) != 0;
        fatal = !blocked && (sig == SIGKILL || (handler == 0 && !default_ignores(sig)));
        running = a.state == State::Running;
        a.sig_pending |= 1 << sig;
        if blocked {
            return 0;
        }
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
    let (sig, handler, want_restart, saved_mask, alt_sp, prev_active) = {
        let table = agents();
        let Some(a) = table[cur].as_mut() else { return };
        // Solo se entrega lo que la máscara no retiene (cap. 42).
        let deliverable = a.sig_pending & !a.sig_mask;
        if deliverable == 0 || a.aspace.is_none() {
            return;
        }
        let sig = deliverable.trailing_zeros() as u64;
        a.sig_pending &= !(1 << sig);
        let handler = a.sig_handlers[sig as usize];
        // Para el marco: la máscara a restaurar es la que sigsuspend dejó
        // en prenda, o la vigente. Y durante el handler, la propia señal
        // queda bloqueada (POSIX): sigreturn deshará ambas cosas. La
        // prenda solo se consume si HAY handler — si lo que sale primero
        // es una señal ignorada, la prenda sigue esperando su entrega.
        let saved = if handler > 1 {
            let s = a.sig_saved_mask.take().unwrap_or(a.sig_mask);
            a.sig_mask |= 1 << sig;
            s
        } else {
            0
        };
        // sigaltstack (cap. 42): si el handler pidió SA_ONSTACK y hay
        // pila alterna y no estamos YA sobre ella, el marco va allí.
        let prev_active = a.ss_active;
        let alt = if handler > 1
            && a.sig_onstack & (1 << sig) != 0
            && a.ss_size != 0
            && !a.ss_active
        {
            a.ss_active = true;
            a.ss_sp + a.ss_size
        } else {
            0
        };
        (sig, handler, a.sig_restart & (1 << sig) != 0, saved, alt, prev_active)
    };

    if sig == SIGKILL || (handler == 0 && !default_ignores(sig)) {
        crate::println!("[kernel] agente {} terminado por la señal {}", cur, sig);
        crate::abi::notify_exit_sig(128 + sig, sig);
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
    blob[MASK_OFF..MASK_OFF + 8].copy_from_slice(&saved_mask.to_le_bytes());
    // Los 8 bytes de relleno guardan si YA estábamos en la pila alterna:
    // sigreturn restaura ese estado y el anidamiento no se rompe.
    blob[MASK_OFF + 8..MASK_OFF + 16]
        .copy_from_slice(&(prev_active as u64).to_le_bytes());
    // siginfo austero: si_signo en +0, el resto ceros (ya lo están).
    blob[SIGINFO_OFF..SIGINFO_OFF + 4].copy_from_slice(&(sig as u32).to_le_bytes());

    let base = if alt_sp != 0 { alt_sp } else { frame.sp_el0 };
    let sp = (base - BLOB as u64) & !15;
    {
        let table = agents();
        let asp = table[cur].as_mut().unwrap().aspace.as_mut().unwrap();
        asp.write(sp, &blob);
    }
    frame.sp_el0 = sp;
    frame.elr = handler;
    frame.x[0] = sig;
    // SA_SIGINFO (cap. 44): x1 = siginfo (el austero del marco), x2 = 0
    // (ucontext: quien lo quiera, que abra un issue). Los handlers de
    // un solo argumento ignoran ambos; los de tres ya no leen basura.
    frame.x[1] = sp + SIGINFO_OFF as u64;
    frame.x[2] = 0;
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
    // La máscara congelada en la entrega vuelve a su sitio (cap. 42):
    // deshace el auto-bloqueo del handler y, si venimos de un sigsuspend,
    // repone la máscara anterior a la espera.
    let mask = u64::from_le_bytes(blob[MASK_OFF..MASK_OFF + 8].try_into().unwrap());
    let prev_active =
        u64::from_le_bytes(blob[MASK_OFF + 8..MASK_OFF + 16].try_into().unwrap()) != 0;
    {
        let cur = task::current_id();
        let table = agents();
        if let Some(a) = table[cur].as_mut() {
            a.sig_mask = sanitize_mask(mask);
            a.ss_active = prev_active;
        }
    }
    // El despacho escribirá nuestro retorno en x0: devolver el x0 recién
    // restaurado lo convierte en un no-op. El contexto queda intacto.
    frame.x[0] as i64
}

/// SIGKILL y SIGSTOP no se bloquean: el estándar lo manda y la casa
/// necesita que la pena capital siga siendo capital.
fn sanitize_mask(m: u64) -> u64 {
    m & !((1 << SIGKILL) | (1 << 19))
}

/// La trampa del sigset_t (cap. 42): en el ABI de Linux la señal N ocupa
/// el bit N−1 — los conjuntos son 1-indexados. Por dentro usamos el bit
/// N (así trailing_zeros ES el número de señal). La conversión vive solo
/// aquí, en la frontera. El primer tribunal entero suspendió por esto:
/// musl encendía el bit 16 para SIGCHLD y el kernel miraba el 17.
fn user_to_kmask(u: u64) -> u64 {
    u << 1
}
fn kmask_to_user(k: u64) -> u64 {
    k >> 1
}

/// rt_sigprocmask(how, set, oldset) — cap. 42: el fin de la mentira.
/// Durante veinte capítulos esta syscall devolvió 0 sin máscaras; el
/// runtest de libc-test (bloquear SIGCHLD + sigtimedwait) la convirtió
/// en deuda exigible.
pub fn sys_sigprocmask(how: u64, set_va: u64, old_va: u64) -> i64 {
    let cur = task::current_id();
    let old = {
        let table = agents();
        match table[cur].as_ref() {
            Some(a) => a.sig_mask,
            None => return ESRCH,
        }
    };
    if old_va != 0 {
        crate::abi::copy_to_user_pub(old_va, &kmask_to_user(old).to_le_bytes());
    }
    if set_va != 0 {
        let mut b = [0u8; 8];
        if !crate::abi::copy_from_user_pub(set_va, &mut b) {
            return EFAULT;
        }
        let set = sanitize_mask(user_to_kmask(u64::from_le_bytes(b)));
        let new = match how {
            0 => old | set,   // SIG_BLOCK
            1 => old & !set,  // SIG_UNBLOCK
            2 => set,         // SIG_SETMASK
            _ => return EINVAL,
        };
        let table = agents();
        if let Some(a) = table[cur].as_mut() {
            a.sig_mask = new;
        }
    }
    0
}

/// rt_sigpending: qué espera detrás de la máscara.
pub fn sys_sigpending(set_va: u64) -> i64 {
    let cur = task::current_id();
    let p = {
        let table = agents();
        match table[cur].as_ref() {
            Some(a) => a.sig_pending,
            None => return ESRCH,
        }
    };
    if set_va != 0 {
        crate::abi::copy_to_user_pub(set_va, &kmask_to_user(p).to_le_bytes());
    }
    0
}

/// rt_sigtimedwait(set, info, timeout): pescar una señal pendiente del
/// conjunto, con plazo. El motor del runtest de libc-test: bloquea
/// SIGCHLD y espera aquí a que el examinado termine — o a que venza el
/// plazo y haya que matarlo.
///
/// La espera es un reloj de arena de bolsillo: timer de 20 ms + krecv,
/// releyendo lo pendiente en cada vuelta. No es elegante; es correcto y
/// nadie llama a sigtimedwait en un camino caliente.
pub fn sys_sigtimedwait(set_va: u64, info_va: u64, ts_va: u64) -> i64 {
    const EAGAIN: i64 = -11;
    let mut b = [0u8; 8];
    if !crate::abi::copy_from_user_pub(set_va, &mut b) {
        return EFAULT;
    }
    let want = user_to_kmask(u64::from_le_bytes(b));
    let mut remaining_ms: Option<u64> = None;
    if ts_va != 0 {
        let mut ts = [0u8; 16];
        if !crate::abi::copy_from_user_pub(ts_va, &mut ts) {
            return EFAULT;
        }
        let sec = u64::from_le_bytes(ts[0..8].try_into().unwrap());
        let nsec = u64::from_le_bytes(ts[8..16].try_into().unwrap());
        remaining_ms = Some(sec.saturating_mul(1000).saturating_add(nsec / 1_000_000));
    }
    let cur = task::current_id();
    loop {
        enum Paso {
            Pescada(u64),
            Interrumpida,
            Esperar,
        }
        let paso = {
            let table = agents();
            let Some(a) = table[cur].as_mut() else { return ESRCH };
            let hit = a.sig_pending & want;
            if hit != 0 {
                let sig = hit.trailing_zeros() as u64;
                a.sig_pending &= !(1 << sig);
                Paso::Pescada(sig)
            } else if pending_actionable(a) {
                Paso::Interrumpida // otra señal va a actuar: EINTR
            } else {
                Paso::Esperar
            }
        };
        match paso {
            Paso::Pescada(sig) => {
                task::sys_timer_set(0);
                if info_va != 0 {
                    // siginfo_t mínimo: si_signo y silencio administrativo.
                    let mut si = [0u8; 16];
                    si[..4].copy_from_slice(&(sig as u32).to_le_bytes());
                    crate::abi::copy_to_user_pub(info_va, &si);
                }
                return sig as i64;
            }
            Paso::Interrumpida => {
                task::sys_timer_set(0);
                return EINTR_U64 as i64;
            }
            Paso::Esperar => {}
        }
        match remaining_ms {
            Some(0) => {
                task::sys_timer_set(0);
                return EAGAIN;
            }
            Some(ref mut ms) => {
                let paso_ms = (*ms).min(20).max(1);
                *ms -= paso_ms;
                task::sys_timer_set(paso_ms);
            }
            None => {
                task::sys_timer_set(20);
            }
        }
        let _ = crate::ipc::krecv(kos_abi::ANY);
    }
}

/// rt_sigsuspend(mask): cambiar la máscara y dormir hasta que una señal
/// actúe. El contrato fino es el orden: el handler corre BAJO la máscara
/// temporal, y es sigreturn quien repone la original — por eso la prenda
/// (sig_saved_mask) viaja en el marco de pila y no se repone aquí.
pub fn sys_sigsuspend(set_va: u64) -> i64 {
    let mut b = [0u8; 8];
    if !crate::abi::copy_from_user_pub(set_va, &mut b) {
        return EFAULT;
    }
    let new = sanitize_mask(user_to_kmask(u64::from_le_bytes(b)));
    let cur = task::current_id();
    {
        let table = agents();
        let Some(a) = table[cur].as_mut() else { return ESRCH };
        a.sig_saved_mask = Some(a.sig_mask);
        a.sig_mask = new;
    }
    loop {
        {
            let table = agents();
            let Some(a) = table[cur].as_ref() else { return ESRCH };
            if pending_actionable(a) {
                break;
            }
        }
        task::sys_timer_set(20);
        let _ = crate::ipc::krecv(kos_abi::ANY);
    }
    task::sys_timer_set(0);
    // Siempre EINTR: la entrega ocurre al salir del trap, y sigreturn
    // restaurará la máscara que dejamos en prenda.
    EINTR_U64 as i64
}

/// sigaltstack(ss, old_ss) — cap. 42. stack_t: ss_sp(+0), ss_flags(+8,
/// i32), ss_size(+16). MINSIGSTKSZ = 6144 (el de la musl aarch64 que
/// embarcamos — más estricto que los 5120 de Linux, y mejor así).
pub fn sys_sigaltstack(ss_va: u64, old_va: u64) -> i64 {
    const SS_ONSTACK: u32 = 1;
    const SS_DISABLE: u32 = 2;
    const MINSIGSTKSZ: u64 = 6144;
    let cur = task::current_id();
    let (sp, size, active) = {
        let table = agents();
        match table[cur].as_ref() {
            Some(a) => (a.ss_sp, a.ss_size, a.ss_active),
            None => return ESRCH,
        }
    };
    if old_va != 0 {
        let mut st = [0u8; 24];
        st[0..8].copy_from_slice(&sp.to_le_bytes());
        let flags: u32 = if active {
            SS_ONSTACK
        } else if size == 0 {
            SS_DISABLE
        } else {
            0
        };
        st[8..12].copy_from_slice(&flags.to_le_bytes());
        st[16..24].copy_from_slice(&size.to_le_bytes());
        crate::abi::copy_to_user_pub(old_va, &st);
    }
    if ss_va != 0 {
        let mut st = [0u8; 24];
        if !crate::abi::copy_from_user_pub(ss_va, &mut st) {
            return EFAULT;
        }
        let nsp = u64::from_le_bytes(st[0..8].try_into().unwrap());
        let nflags = u32::from_le_bytes(st[8..12].try_into().unwrap());
        let nsize = u64::from_le_bytes(st[16..24].try_into().unwrap());
        if nflags & !(SS_DISABLE) != 0 {
            return EINVAL; // flags inventados: el estándar no perdona
        }
        let table = agents();
        let Some(a) = table[cur].as_mut() else { return ESRCH };
        if nflags & SS_DISABLE != 0 {
            a.ss_sp = 0;
            a.ss_size = 0;
        } else {
            if nsize < MINSIGSTKSZ {
                return -12; // ENOMEM: una pila de juguete no salva a nadie
            }
            a.ss_sp = nsp;
            a.ss_size = nsize;
        }
    }
    0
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
        // SA_ONSTACK (cap. 42): este handler quiere la pila alterna.
        if flags & 0x0800_0000 != 0 {
            a.sig_onstack |= 1 << sig;
        } else {
            a.sig_onstack &= !(1 << sig);
        }
    }
    0
}
