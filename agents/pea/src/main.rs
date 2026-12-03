//! El PEA (POSIX Emulation Agent): el genealogista del sistema.
//!
//! El kernel sabe duplicar dominios (fork) y sustituir imágenes (exec);
//! lo que NO sabe es qué significa ser padre, hijo, zombie o huérfano.
//! Eso es política POSIX, y vive aquí: una tabla de parentesco, los
//! códigos de salida pendientes de recoger, y las esperas de wait4.
//!
//! Desde el cap. 13, además, el PEA es el sepulturero: cuando un wait
//! recoge a un difunto, pide al kernel liberar su slot y su pila de
//! kernel (syscall nativa `reap`, solo para privilegiados). Sin esto, la
//! tabla de 64 agentes se agotaba en una tarde de comandos.
//!
//! Protocolo (con el puente del kernel hablando en nombre de cada uno):
//!   PROC_BORN {hijo}  — "he tenido un hijo" (lo envía el padre)
//!   PROC_EXIT {code}  — "muero" (lo envía el moribundo)
//!   PROC_WAIT         — "espero a un hijo" → PROC_WAIT_R {pid, wstatus}
//!   PROC_PPID         — → PROC_PPID_R {pid del padre}

#![no_std]
#![no_main]

use kos_abi::{tag, user, Message, ANY};

const MAX: usize = 64;
const ECHILD: i64 = -10;

/// parent[i] = padre del agente i (0 = sin registrar).
static mut PARENT: [u32; MAX] = [0; MAX];
/// zombie[i] = Some(código) si i murió y nadie lo ha recogido.
static mut ZOMBIE: [Option<u32>; MAX] = [None; MAX];
/// waiting[p] = true si el agente p está bloqueado en wait4.
static mut WAITING: [bool; MAX] = [false; MAX];
/// reap falló (el difunto aún agonizaba): reintentar luego.
static mut NEED_REAP: [bool; MAX] = [false; MAX];
/// El primer padre que vimos: ese es init, el adoptante universal.
static mut INIT: u32 = 0;

fn parent() -> &'static mut [u32; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(PARENT) }
}
fn zombie() -> &'static mut [Option<u32>; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(ZOMBIE) }
}
fn waiting() -> &'static mut [bool; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(WAITING) }
}
fn need_reap() -> &'static mut [bool; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(NEED_REAP) }
}
fn init_id() -> u32 {
    unsafe { core::ptr::addr_of!(INIT).read() }
}

/// ¿Tiene `p` algún zombie que recoger? Devuelve (hijo, código).
fn reap_for(p: u32) -> Option<(usize, u32)> {
    for child in 0..MAX {
        if parent()[child] == p {
            if let Some(code) = zombie()[child] {
                zombie()[child] = None;
                parent()[child] = 0; // recogido: fin de la genealogía
                return Some((child, code));
            }
        }
    }
    None
}

fn send_wait_reply(to: u32, pid: i64, code: u32) {
    let mut r = Message::new(tag::PROC_WAIT_R);
    r.data[0] = pid as u64;
    r.data[1] = (code << 8) as u64; // wstatus: W_EXITCODE(code, 0)
    user::send(to, &r);
}

/// Pedir al kernel la tumba del difunto. Si aún agoniza (su PROC_EXIT
/// nos llegó antes de que terminara de morir), se reintenta más tarde.
fn try_reap(child: usize) {
    if user::reap(child as u32) < 0 {
        need_reap()[child] = true;
    }
}

#[no_mangle]
pub extern "C" fn umain(_x0: u64, _x1: u64) -> ! {
    let mut msg = Message::new(0);
    loop {
        // Tumbas pendientes de la vuelta anterior.
        for c in 0..MAX {
            if need_reap()[c] && user::reap(c as u32) >= 0 {
                need_reap()[c] = false;
            }
        }

        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        let from = from as u32;

        match msg.tag {
            tag::PROC_BORN => {
                let child = msg.data[0] as usize;
                if child < MAX {
                    parent()[child] = from;
                    // Un slot reciclado no hereda deudas de su vida anterior.
                    zombie()[child] = None;
                }
                if init_id() == 0 {
                    // El primer proceso que forkea es init: el adoptante.
                    unsafe { core::ptr::addr_of_mut!(INIT).write(from) };
                }
            }

            tag::PROC_EXIT => {
                let code = (msg.data[0] & 0xff) as u32;
                let me = from as usize;
                if me >= MAX {
                    continue;
                }
                let p = parent()[me];
                if p != 0 && waiting()[p as usize] {
                    // El padre ya esperaba: entrega inmediata.
                    waiting()[p as usize] = false;
                    parent()[me] = 0;
                    send_wait_reply(p, me as i64, code);
                    try_reap(me);
                } else if p != 0 {
                    zombie()[me] = Some(code); // a la sala de espera
                } else {
                    // Nadie lo registró (¿agente no-POSIX?): tumba directa.
                    try_reap(me);
                }
                // Los hijos del muerto quedan huérfanos: los adopta init,
                // cuyo bucle de wait los recogerá como propios.
                let adopter = if init_id() != from { init_id() } else { 0 };
                for c in 0..MAX {
                    if parent()[c] == from {
                        parent()[c] = adopter;
                    }
                }
                // Si init ya estaba esperando, dale un huérfano zombie ya.
                let ii = init_id() as usize;
                if adopter != 0 && waiting()[ii] {
                    if let Some((child, ccode)) = reap_for(adopter) {
                        waiting()[ii] = false;
                        send_wait_reply(adopter, child as i64, ccode);
                        try_reap(child);
                    }
                }
            }

            tag::PROC_WAIT => match reap_for(from) {
                Some((child, code)) => {
                    send_wait_reply(from, child as i64, code);
                    try_reap(child);
                }
                None => {
                    // ¿Tiene hijos vivos siquiera?
                    let has_kids = (0..MAX).any(|c| parent()[c] == from);
                    if has_kids {
                        waiting()[from as usize] = true; // a dormir
                    } else {
                        send_wait_reply(from, ECHILD, 0);
                    }
                }
            },

            // El tty vio un Ctrl-C: repartir SIGINT al "primer plano".
            // Grupos de proceso de los pobres: son primer plano los hijos
            // de un waiter cuyo propio padre también espera (sh esperando
            // un comando, con init esperando a sh), siempre que no estén
            // ellos mismos esperando a nadie. Así el Ctrl-C mata al
            // comando (o a toda la tubería), nunca al shell ni a init.
            tag::TTY_INT if from == kos_abi::agents::TTY => {
                for c in 0..MAX {
                    let p = parent()[c] as usize;
                    if p == 0 || zombie()[c].is_some() || waiting()[c] {
                        continue;
                    }
                    let gp = parent()[p] as usize;
                    if waiting()[p] && gp != 0 && waiting()[gp] {
                        user::sig_post(c as u32, 2); // SIGINT
                    }
                }
            }

            // Cancelación por señal (cap. 20): el que esperaba en wait4
            // fue interrumpido — olvidar su espera y acusar recibo.
            tag::RPC_ABORT => {
                waiting()[from as usize % MAX] = false;
                let mut r = Message::new(tag::RPC_ABORT_R);
                r.corr = msg.corr;
                user::send(from, &r);
            }

            tag::PROC_PPID => {
                let mut r = Message::new(tag::PROC_PPID_R);
                r.data[0] = parent().get(from as usize).copied().unwrap_or(0) as u64;
                user::send(from, &r);
            }

            _ => {}
        }
    }
}
