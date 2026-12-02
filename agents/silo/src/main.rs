//! El silo: un runtime de agentes LIGEROS dentro de un solo agente de
//! kernel.
//!
//! Los agentes del kernel (dominio + pila + mailbox) cuestan decenas de
//! KB: perfectos para drivers, carísimos para "un actor por usuario".
//! Erlang y Orleans resuelven eso multiplexando miles de actores sobre
//! pocos hilos. El silo es esa idea en miniatura:
//!
//!  - **Activación virtual (Orleans):** un actor se nombra, no se crea.
//!    La primera invocación a "count-a" lo materializa; las demás lo
//!    encuentran. El nombre decide el comportamiento: echo-*, count-*,
//!    boom-*.
//!  - **Supervisión (Erlang):** si un actor falla procesando un mensaje,
//!    el supervisor lo reinicia con estado limpio y lo anota. *Let it
//!    crash*: el error no se propaga, se contiene y se reencarna.
//!
//! Cada actor aquí es solo (nombre, estado u64, contadores): la esencia,
//! sin el ruido.

#![no_std]
#![no_main]

use kos_abi::{tag, user, Message, ANY};

const MAX_ACTORS: usize = 32;

#[derive(Clone, Copy)]
struct Actor {
    name: [u8; 16],
    name_len: usize,
    state: u64,
    msgs: u64,
    restarts: u64,
    live: bool,
}

const DEAD: Actor =
    Actor { name: [0; 16], name_len: 0, state: 0, msgs: 0, restarts: 0, live: false };
static mut ACTORS: [Actor; MAX_ACTORS] = [DEAD; MAX_ACTORS];

fn actors() -> &'static mut [Actor; MAX_ACTORS] {
    unsafe { &mut *core::ptr::addr_of_mut!(ACTORS) }
}

/// El "código" de cada clase de actor: estado × argumento → (estado, Ok).
/// Err = el actor se estrella (y el supervisor decide qué hacer).
fn behave(name: &[u8], state: u64, arg: u64) -> Result<(u64, u64), ()> {
    if name.starts_with(b"echo-") {
        Ok((state + 1, arg))
    } else if name.starts_with(b"count-") {
        let s = state + arg;
        Ok((s, s))
    } else if name.starts_with(b"boom-") {
        // Un actor con un bug: explota cada tercera invocación.
        if (state + 1) % 3 == 0 {
            Err(())
        } else {
            Ok((state + 1, state + 1))
        }
    } else {
        Ok((state, u64::MAX)) // clase desconocida: actor /dev/null
    }
}

/// Encuentra o ACTIVA al actor llamado `name`.
fn activate(name: &[u8]) -> Option<usize> {
    let table = actors();
    if let Some(i) =
        table.iter().position(|a| a.live && &a.name[..a.name_len] == name)
    {
        return Some(i);
    }
    let slot = table.iter().position(|a| !a.live)?;
    let mut a = DEAD;
    let n = name.len().min(16);
    a.name[..n].copy_from_slice(&name[..n]);
    a.name_len = n;
    a.live = true;
    table[slot] = a;
    user::debug_print("[silo] actor activado\n");
    Some(slot)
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

        match msg.tag {
            tag::SILO_CALL => {
                let mut name = [0u8; 32];
                let nlen = msg.get_bytes(&mut name);
                reply.tag = tag::SILO_CALL_R;
                match activate(&name[..nlen.min(16)]) {
                    Some(i) => {
                        let a = &mut actors()[i];
                        a.msgs += 1;
                        match behave(&name[..nlen], a.state, msg.data[0]) {
                            Ok((state, result)) => {
                                a.state = state;
                                reply.data[0] = result;
                            }
                            Err(()) => {
                                // Supervisión one-for-one: estado limpio,
                                // reinicio anotado, y la vida sigue.
                                a.state = 0;
                                a.restarts += 1;
                                reply.data[0] = 0;
                                reply.data[1] = 1; // "acaba de renacer"
                                user::debug_print("[silo] actor estrellado; reiniciado\n");
                            }
                        }
                    }
                    None => reply.data[0] = u64::MAX, // silo lleno
                }
            }

            tag::SILO_LIST => {
                let n = msg.data[0] as usize;
                reply.tag = tag::SILO_LIST_R;
                let found = actors()
                    .iter()
                    .filter(|a| a.live)
                    .nth(n)
                    .map(|a| (a.name, a.name_len, a.msgs, a.restarts));
                if let Some((name, len, msgs, restarts)) = found {
                    reply.put_bytes(&name[..len]);
                    // Ojo: data[2..6] es la carga de bytes; los contadores
                    // van empaquetados en data[0], que queda libre.
                    reply.data[0] = (restarts << 32) | (msgs & 0xffff_ffff);
                } else {
                    reply.put_bytes(&[]);
                }
            }

            _ => continue,
        }
        user::send(from, &reply);
    }
}
