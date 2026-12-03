//! El silo: un runtime de agentes LIGEROS dentro de un solo agente de
//! kernel.
//!
//! Los agentes del kernel (dominio + pila + mailbox) cuestan decenas de
//! KB: perfectos para drivers, carísimos para "un actor por usuario".
//! Erlang y Orleans resuelven eso multiplexando miles de actores sobre
//! pocos hilos. El silo es esa idea en miniatura — y desde el cap. 18,
//! con el ciclo de vida completo:
//!
//!  - **Activación virtual (Orleans):** un actor se nombra, no se crea.
//!    La primera invocación a "count-a" lo materializa; las demás lo
//!    encuentran. El nombre decide el comportamiento: echo-*, count-*,
//!    boom-*.
//!  - **Desactivación (Orleans):** solo caben unos pocos actores ACTIVOS
//!    a la vez. Al activar uno más, el más ocioso se desactiva: su
//!    estado pasa al almacén y la próxima invocación lo resucita CON su
//!    memoria intacta. El actor es eterno; su activación, efímera.
//!  - **Supervisión (Erlang):** si un actor falla, el supervisor lo
//!    reinicia con estado limpio... hasta un límite. Al tercer reinicio
//!    el supervisor se rinde y lo marca abandonado (give up, también es
//!    una estrategia).
//!  - **Links (Erlang):** dos actores enlazados comparten destino — si
//!    uno se estrella, el otro cae con él y ambos renacen limpios.
//!    *Let it crash* no es individual: es una política de grupo.

#![no_std]
#![no_main]

use kos_abi::{tag, user, Message, ANY};

const MAX_ACTORS: usize = 32;
const MAX_ACTIVE: usize = 4;
const MAX_RESTARTS: u64 = 3;
const MAX_LINKS: usize = 16;

#[derive(Clone, Copy)]
struct Actor {
    name: [u8; 16],
    name_len: usize,
    state: u64,
    msgs: u64,
    restarts: u64,
    /// La fila existe (el "almacén": el estado sobrevive aquí).
    exists: bool,
    /// Materializado ahora mismo (cuenta contra MAX_ACTIVE).
    active: bool,
    /// El supervisor se rindió con él.
    abandoned: bool,
    /// Reloj LRU: cuándo se le invocó por última vez.
    last: u64,
}

const NONE: Actor = Actor {
    name: [0; 16],
    name_len: 0,
    state: 0,
    msgs: 0,
    restarts: 0,
    exists: false,
    active: false,
    abandoned: false,
    last: 0,
};
static mut ACTORS: [Actor; MAX_ACTORS] = [NONE; MAX_ACTORS];
static mut LINKS: [Option<(usize, usize)>; MAX_LINKS] = [None; MAX_LINKS];
static mut CLOCK: u64 = 0;

fn actors() -> &'static mut [Actor; MAX_ACTORS] {
    unsafe { &mut *core::ptr::addr_of_mut!(ACTORS) }
}
fn links() -> &'static mut [Option<(usize, usize)>; MAX_LINKS] {
    unsafe { &mut *core::ptr::addr_of_mut!(LINKS) }
}
fn tick() -> u64 {
    unsafe {
        let c = &mut *core::ptr::addr_of_mut!(CLOCK);
        *c += 1;
        *c
    }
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

/// Si ya hay MAX_ACTIVE actores materializados, desactiva al más ocioso
/// (menor LRU), conservando su estado en la fila: el almacén de Orleans.
fn make_room(keep: Option<usize>) {
    let table = actors();
    loop {
        let active = table.iter().filter(|a| a.active).count();
        if active < MAX_ACTIVE {
            return;
        }
        let victim = table
            .iter()
            .enumerate()
            .filter(|(i, a)| a.active && Some(*i) != keep)
            .min_by_key(|(_, a)| a.last)
            .map(|(i, _)| i);
        match victim {
            Some(v) => {
                table[v].active = false;
                user::debug_print("[silo] actor ocioso desactivado (su estado queda en el almacen)\n");
            }
            None => return,
        }
    }
}

/// Encuentra o ACTIVA al actor llamado `name` (resucitándolo del almacén
/// si hizo falta desactivarlo algún día).
fn activate(name: &[u8]) -> Option<usize> {
    let n = name.len().min(16);
    let existing = actors()
        .iter()
        .position(|a| a.exists && &a.name[..a.name_len] == &name[..n]);
    if let Some(i) = existing {
        if !actors()[i].active && !actors()[i].abandoned {
            make_room(Some(i));
            actors()[i].active = true;
            user::debug_print("[silo] actor reactivado: recuerda su estado\n");
        }
        return Some(i);
    }
    let slot = actors().iter().position(|a| !a.exists)?;
    make_room(None);
    let mut a = NONE;
    a.name[..n].copy_from_slice(&name[..n]);
    a.name_len = n;
    a.exists = true;
    a.active = true;
    actors()[slot] = a;
    user::debug_print("[silo] actor activado\n");
    Some(slot)
}

/// El supervisor ante un crash: reinicio con estado limpio... o rendirse.
/// Devuelve true si el actor quedó abandonado.
fn supervise_crash(i: usize) -> bool {
    let a = &mut actors()[i];
    a.state = 0;
    a.restarts += 1;
    if a.restarts >= MAX_RESTARTS {
        a.abandoned = true;
        a.active = false;
        user::debug_print("[silo] demasiados reinicios: actor ABANDONADO por el supervisor\n");
        true
    } else {
        user::debug_print("[silo] actor estrellado; reiniciado\n");
        false
    }
}

/// Propaga la caída por los links (Erlang): los enlazados caen también.
fn propagate_links(crashed: usize) {
    for l in links().iter() {
        if let Some((x, y)) = *l {
            let other = if x == crashed {
                y
            } else if y == crashed {
                x
            } else {
                continue;
            };
            if actors()[other].exists && !actors()[other].abandoned {
                user::debug_print("[silo] link: la caida arrastra al actor enlazado\n");
                supervise_crash(other);
            }
        }
    }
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
                    Some(i) if actors()[i].abandoned => {
                        reply.data[0] = 0;
                        reply.data[1] = 2; // abandonado: el supervisor se rindió
                    }
                    Some(i) => {
                        let now = tick();
                        let a = &mut actors()[i];
                        a.msgs += 1;
                        a.last = now;
                        match behave(&name[..nlen], a.state, msg.data[0]) {
                            Ok((state, result)) => {
                                a.state = state;
                                reply.data[0] = result;
                            }
                            Err(()) => {
                                let abandoned = supervise_crash(i);
                                propagate_links(i);
                                reply.data[0] = 0;
                                reply.data[1] = if abandoned { 2 } else { 1 };
                            }
                        }
                    }
                    None => reply.data[0] = u64::MAX, // silo lleno
                }
            }

            tag::SILO_LINK => {
                // bytes = "a b": enlazar dos actores (activándolos si toca).
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = tag::SILO_LINK_R;
                let mut parts = buf[..len].split(|&b| b == b' ');
                let (a, b) = (parts.next().unwrap_or(&[]), parts.next().unwrap_or(&[]));
                reply.data[0] = (|| -> i64 {
                    if a.is_empty() || b.is_empty() {
                        return -22; // EINVAL
                    }
                    let (Some(i), Some(j)) = (activate(a), activate(b)) else {
                        return -28; // ENOSPC: silo lleno
                    };
                    let Some(slot) = links().iter().position(|l| l.is_none()) else {
                        return -28;
                    };
                    links()[slot] = Some((i, j));
                    0
                })() as u64;
            }

            tag::SILO_LIST => {
                let n = msg.data[0] as usize;
                reply.tag = tag::SILO_LIST_R;
                let found = actors()
                    .iter()
                    .filter(|a| a.exists)
                    .nth(n)
                    .map(|a| (a.name, a.name_len, a.msgs, a.restarts, a.active, a.abandoned));
                if let Some((name, len, msgs, restarts, active, abandoned)) = found {
                    reply.put_bytes(&name[..len]);
                    // data[2..6] es la carga: todo lo demás, empaquetado en
                    // data[0]: [63:60]=estado, [59:32]=reinicios, [31:0]=msgs.
                    let status: u64 = if abandoned { 2 } else if active { 0 } else { 1 };
                    reply.data[0] = (status << 60)
                        | ((restarts & 0x0fff_ffff) << 32)
                        | (msgs & 0xffff_ffff);
                } else {
                    reply.put_bytes(&[]);
                }
            }

            _ => continue,
        }
        user::send(from, &reply);
    }
}
