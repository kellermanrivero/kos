//! El agente VFS: la centralita de los archivos.
//!
//! Guarda la tabla global de descriptores (quién tiene abierto qué) y
//! encamina cada operación al agente responsable: ramfs para archivos del
//! initramfs, tty para la consola. Sin heap: tablas fijas.
//!
//! Patrón de conversación:
//!  - Con ramfs habla en RPC bloqueante (ramfs siempre contesta al vuelo).
//!  - Con el tty, NUNCA se bloquea: reenvía con `corr = solicitante` y
//!    enruta la respuesta cuando llegue. Una lectura de teclado puede
//!    tardar minutos y el VFS tiene que seguir sirviendo a los demás.

#![no_std]
#![no_main]

use kos_abi::{agents, tag, user, Message, ANY};

const MAX_FDS: usize = 128;
const ENOENT: i64 = -2;
const EBADF: i64 = -9;
const ENOTDIR: i64 = -20;
const ENAMETOOLONG: i64 = -36;

#[derive(Clone, Copy, PartialEq)]
enum Node {
    Free,
    /// Un archivo o directorio del ramfs: id del nodo + metadatos.
    Ram { id: u64, size: u64, is_dir: bool },
}

#[derive(Clone, Copy)]
struct Fd {
    owner: u32,
    node: Node,
    /// offset de lectura, o índice de readdir si es directorio.
    pos: u64,
}

const FREE: Fd = Fd { owner: 0, node: Node::Free, pos: 0 };
static mut FDS: [Fd; MAX_FDS] = [FREE; MAX_FDS];

fn fds() -> &'static mut [Fd; MAX_FDS] {
    // Un solo hilo (el bucle de mensajes): acceso exclusivo de facto.
    unsafe { &mut *core::ptr::addr_of_mut!(FDS) }
}

/// RPC bloqueante con el ramfs.
fn ramfs_call(msg: &Message) -> Message {
    let mut reply = Message::new(0);
    user::call(agents::RAMFS, msg, &mut reply);
    reply
}

fn do_open(from: u32, msg: &Message) -> (i64, u64, bool) {
    let mut path = [0u8; 32];
    let len = msg.get_bytes(&mut path);
    if len == 32 {
        return (ENAMETOOLONG, 0, false);
    }
    let mut lookup = Message::new(tag::LOOKUP);
    lookup.put_bytes(&path[..len]);
    let r = ramfs_call(&lookup);
    let id = r.data[0] as i64;
    if id < 0 {
        return (ENOENT, 0, false);
    }
    let Some(slot) = fds().iter().position(|f| f.node == Node::Free) else {
        return (-24, 0, false); // -EMFILE
    };
    fds()[slot] = Fd {
        owner: from,
        node: Node::Ram { id: r.data[0], size: r.data[1], is_dir: r.data[2] != 0 },
        pos: 0,
    };
    (slot as i64 + 3, r.data[1], r.data[2] != 0) // los fd públicos empiezan en 3
}

/// Devuelve el Fd si pertenece a quien pregunta.
fn get(from: u32, public_fd: u64) -> Option<usize> {
    let idx = (public_fd as usize).checked_sub(3)?;
    let f = fds().get(idx)?;
    (f.node != Node::Free && f.owner == from).then_some(idx)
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
            // ---- respuestas del tty: enrutarlas a quien esperaba --------
            tag::WRITE_R | tag::READ_R if from == agents::TTY => {
                let requester = msg.corr as u32;
                let mut fwd = msg;
                fwd.corr = 0;
                user::send(requester, &fwd);
                continue;
            }

            tag::OPEN => {
                reply.tag = tag::OPEN_R;
                let (fd, _, _) = do_open(from, &msg);
                reply.data[0] = fd as u64;
            }

            tag::CLOSE => {
                reply.tag = tag::CLOSE_R;
                match get(from, msg.data[0]) {
                    Some(i) => {
                        fds()[i] = FREE;
                        reply.data[0] = 0;
                    }
                    None => reply.data[0] = if msg.data[0] < 3 { 0 } else { EBADF as u64 },
                }
            }

            tag::WRITE => {
                let fd = msg.data[0];
                if fd == 1 || fd == 2 {
                    let mut fwd = msg;
                    fwd.corr = from as u64;
                    user::send(agents::TTY, &fwd);
                    continue; // la respuesta llegará del tty y se enrutará
                }
                reply.tag = tag::WRITE_R;
                reply.data[0] = EBADF as u64; // escribir archivos: cap. 10+
            }

            tag::READ => {
                let fd = msg.data[0];
                if fd == 0 {
                    let mut fwd = msg;
                    fwd.corr = from as u64;
                    user::send(agents::TTY, &fwd);
                    continue;
                }
                reply.tag = tag::READ_R;
                match get(from, fd) {
                    Some(i) => {
                        let f = &fds()[i];
                        let Node::Ram { id, .. } = f.node else { unreachable!() };
                        let mut rd = Message::new(tag::FREAD);
                        rd.data[0] = id;
                        rd.data[1] = f.pos;
                        rd.data[2] = msg.data[2].min(32);
                        let r = ramfs_call(&rd);
                        if (r.data[0] as i64) < 0 {
                            reply.data[0] = r.data[0];
                        } else {
                            let n = r.data[1];
                            fds()[i].pos += n;
                            reply.data = r.data;
                        }
                    }
                    None => reply.data[0] = EBADF as u64,
                }
            }

            tag::READDIR => {
                reply.tag = tag::READDIR_R;
                match get(from, msg.data[0]) {
                    Some(i) => {
                        let f = &fds()[i];
                        let Node::Ram { id, is_dir, .. } = f.node else { unreachable!() };
                        if !is_dir {
                            reply.data[0] = ENOTDIR as u64;
                        } else {
                            let mut rd = Message::new(tag::FREADDIR);
                            rd.data[0] = id;
                            rd.data[1] = f.pos;
                            let r = ramfs_call(&rd);
                            if r.data[1] > 0 {
                                fds()[i].pos += 1;
                            }
                            reply.data = r.data;
                        }
                    }
                    None => reply.data[0] = EBADF as u64,
                }
            }

            tag::STAT => {
                reply.tag = tag::STAT_R;
                match get(from, msg.data[0]) {
                    Some(i) => {
                        let Node::Ram { size, is_dir, .. } = fds()[i].node else {
                            unreachable!()
                        };
                        reply.data[0] = size;
                        reply.data[1] = if is_dir { 0o040755 } else { 0o100755 };
                    }
                    None => {
                        if msg.data[0] < 3 {
                            reply.data[0] = 0;
                            reply.data[1] = 0o020620; // chardev: la consola
                        } else {
                            reply.data[0] = EBADF as u64;
                            reply.data[1] = u64::MAX;
                        }
                    }
                }
            }

            _ => continue,
        }
        user::send(from, &reply);
    }
}
