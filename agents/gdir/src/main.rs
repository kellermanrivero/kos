//! El directorio de grains (cap. 31): la pieza global de Orleans.
//!
//! Responde UNA pregunta — ¿en qué silo vive este nombre? — y con ella
//! los clientes dejan de elegir silo a mano. Tres reglas:
//!
//!  1. Un nombre desconocido se COLOCA al preguntarlo: hash del nombre
//!     módulo los silos disponibles (colocación determinista, a la
//!     Orleans), o donde diga la pista del cliente (para colocalizar
//!     parejas de link/monitor).
//!  2. Las mudanzas las notifica el silo ORIGEN al consumarse (DIR_SET):
//!     el directorio refleja, no gobierna.
//!  3. Solo sabe lo que pasa por él: quien hable con un silo a dedo
//!     (@N) es invisible aquí — igual que en Orleans de verdad, donde
//!     el directorio es parte de la biblioteca cliente, no un policía.

#![no_std]
#![no_main]

use kos_abi::{agents, tag, user, Message, ANY};

const MAX: usize = 64;
/// Los silos de esta instalación (la "membresía", fija y confesada).
const SILOS: [u32; 2] = [agents::SILO, agents::SILO2];

#[derive(Clone, Copy)]
struct Entry {
    name: [u8; 16],
    len: usize,
    silo: u32,
    used: bool,
}

const FREE: Entry = Entry { name: [0; 16], len: 0, silo: 0, used: false };
static mut TABLE: [Entry; MAX] = [FREE; MAX];

fn table() -> &'static mut [Entry; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(TABLE) }
}

fn find(name: &[u8]) -> Option<usize> {
    table().iter().position(|e| e.used && &e.name[..e.len] == name)
}

/// La política de colocación: hash del nombre, módulo los silos.
fn place(name: &[u8]) -> u32 {
    let mut h: u32 = 0;
    for &b in name {
        h = h.wrapping_mul(31).wrapping_add(b as u32);
    }
    SILOS[h as usize % SILOS.len()]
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
        let mut reply = Message::new(0);
        reply.corr = msg.corr;

        let mut name = [0u8; 32];
        let nlen = msg.get_bytes(&mut name).min(16);
        let name = &name[..nlen];

        match msg.tag {
            tag::DIR_LOOKUP => {
                reply.tag = tag::DIR_LOOKUP_R;
                reply.data[0] = (match find(name) {
                    Some(i) => table()[i].silo as i64,
                    None => {
                        let hint = msg.data[0] as u32;
                        let silo = if SILOS.contains(&hint) { hint } else { place(name) };
                        match table().iter().position(|e| !e.used) {
                            Some(slot) => {
                                let mut e = FREE;
                                e.name[..nlen].copy_from_slice(name);
                                e.len = nlen;
                                e.silo = silo;
                                e.used = true;
                                table()[slot] = e;
                                silo as i64
                            }
                            None => -28, // ENOSPC: directorio lleno
                        }
                    }
                }) as u64;
            }

            tag::DIR_SET => {
                reply.tag = tag::DIR_SET_R;
                match find(name) {
                    Some(i) => table()[i].silo = msg.data[0] as u32,
                    None => {
                        // Mudanza de alguien que nunca pasó por aquí:
                        // ahora ya lo conocemos.
                        if let Some(slot) = table().iter().position(|e| !e.used) {
                            let mut e = FREE;
                            e.name[..nlen].copy_from_slice(name);
                            e.len = nlen;
                            e.silo = msg.data[0] as u32;
                            e.used = true;
                            table()[slot] = e;
                        }
                    }
                }
                reply.data[0] = 0;
            }

            tag::DIR_LIST => {
                reply.tag = tag::DIR_LIST_R;
                let n = msg.data[0] as usize;
                match table().iter().filter(|e| e.used).nth(n) {
                    Some(e) => {
                        reply.put_bytes(&e.name[..e.len]);
                        reply.data[0] = e.silo as u64;
                    }
                    None => reply.put_bytes(&[]),
                }
            }

            _ => continue,
        }
        user::send(from, &reply);
    }
}
