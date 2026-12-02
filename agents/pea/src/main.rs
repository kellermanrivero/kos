//! El PEA (POSIX Emulation Agent): el genealogista del sistema.
//!
//! El kernel sabe duplicar dominios (fork) y sustituir imágenes (exec);
//! lo que NO sabe es qué significa ser padre, hijo, zombie o huérfano.
//! Eso es política POSIX, y vive aquí: una tabla de parentesco, los
//! códigos de salida pendientes de recoger, y las esperas de wait4.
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

fn parent() -> &'static mut [u32; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(PARENT) }
}
fn zombie() -> &'static mut [Option<u32>; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(ZOMBIE) }
}
fn waiting() -> &'static mut [bool; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(WAITING) }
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

#[no_mangle]
pub extern "C" fn umain(_x0: u64, _x1: u64) -> ! {
    let mut msg = Message::new(0);
    loop {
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
                } else {
                    zombie()[me] = Some(code); // a la sala de espera
                }
                // Los hijos del muerto quedan huérfanos: los adopta init
                // (el primer proceso POSIX que conozcamos... su padre: 0).
                for c in 0..MAX {
                    if parent()[c] == from {
                        parent()[c] = 0;
                    }
                }
            }

            tag::PROC_WAIT => match reap_for(from) {
                Some((child, code)) => send_wait_reply(from, child as i64, code),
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

            tag::PROC_PPID => {
                let mut r = Message::new(tag::PROC_PPID_R);
                r.data[0] = parent().get(from as usize).copied().unwrap_or(0) as u64;
                user::send(from, &r);
            }

            _ => {}
        }
    }
}
