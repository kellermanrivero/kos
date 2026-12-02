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
    /// Un archivo o directorio de un FS: qué agente lo sirve + id + metadatos.
    Fs { fs: u32, id: u64, size: u64, is_dir: bool },
}

/// El id que el ramfs usa para su raíz (ver agents/ramfs).
const RAMFS_ROOT: u64 = 0x7fff_ffff;

#[derive(Clone, Copy)]
struct Fd {
    owner: u32,
    node: Node,
    /// offset de lectura, o índice de readdir si es directorio.
    pos: u64,
    /// ¿ya emitimos la entrada sintética "disk" en el readdir de la raíz?
    disk_emitted: bool,
}

const FREE: Fd = Fd { owner: 0, node: Node::Free, pos: 0, disk_emitted: false };
static mut FDS: [Fd; MAX_FDS] = [FREE; MAX_FDS];

fn fds() -> &'static mut [Fd; MAX_FDS] {
    // Un solo hilo (el bucle de mensajes): acceso exclusivo de facto.
    unsafe { &mut *core::ptr::addr_of_mut!(FDS) }
}

/// RPC bloqueante con un sistema de archivos (ramfs o ext2: contestan
/// al vuelo). Si el agente no existe (sin disco), error.
fn fs_call(fs: u32, msg: &Message) -> Option<Message> {
    let mut reply = Message::new(0);
    (user::call(fs, msg, &mut reply) >= 0).then_some(reply)
}

/// ¿A qué FS pertenece esta ruta? Devuelve (agente, ruta interna).
fn route(path: &[u8]) -> (u32, &[u8]) {
    if path == b"disk" {
        return (agents::EXT2, b"");
    }
    if let Some(rest) = path.strip_prefix(b"disk/") {
        return (agents::EXT2, rest);
    }
    (agents::RAMFS, path)
}

fn do_open(from: u32, msg: &Message) -> i64 {
    let mut path = [0u8; 32];
    let len = msg.get_bytes(&mut path);
    if len == 32 {
        return ENAMETOOLONG;
    }
    let (fs, sub) = route(&path[..len]);
    let mut lookup = Message::new(tag::LOOKUP);
    lookup.put_bytes(sub);
    let Some(r) = fs_call(fs, &lookup) else { return ENOENT };
    if (r.data[0] as i64) < 0 {
        return ENOENT;
    }
    let Some(slot) = fds().iter().position(|f| f.node == Node::Free) else {
        return -24; // -EMFILE
    };
    fds()[slot] = Fd {
        owner: from,
        node: Node::Fs { fs, id: r.data[0], size: r.data[1], is_dir: r.data[2] != 0 },
        pos: 0,
        disk_emitted: false,
    };
    slot as i64 + 3 // los fd públicos empiezan en 3
}

/// ¿Hay disco? Se pregunta una vez (LOOKUP de la raíz al ext2) y se
/// recuerda: si el agente no existe, el send falla al instante.
fn disk_present() -> bool {
    static mut PRESENT: Option<bool> = None;
    unsafe {
        let p = &mut *core::ptr::addr_of_mut!(PRESENT);
        *p.get_or_insert_with(|| {
            let mut probe = Message::new(tag::LOOKUP);
            probe.put_bytes(b"");
            fs_call(agents::EXT2, &probe).is_some()
        })
    }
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
                reply.data[0] = do_open(from, &msg) as u64;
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
                        let Node::Fs { fs, id, .. } = f.node else { unreachable!() };
                        let mut rd = Message::new(tag::FREAD);
                        rd.data[0] = id;
                        rd.data[1] = f.pos;
                        rd.data[2] = msg.data[2].min(32);
                        match fs_call(fs, &rd) {
                            Some(r) if (r.data[0] as i64) >= 0 => {
                                fds()[i].pos += r.data[1];
                                reply.data = r.data;
                            }
                            Some(r) => reply.data[0] = r.data[0],
                            None => reply.data[0] = (-5i64) as u64,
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
                        let Node::Fs { fs, id, is_dir, .. } = f.node else { unreachable!() };
                        if !is_dir {
                            reply.data[0] = ENOTDIR as u64;
                        } else {
                            let mut rd = Message::new(tag::FREADDIR);
                            rd.data[0] = id;
                            rd.data[1] = f.pos;
                            let r = fs_call(fs, &rd).unwrap_or(Message::new(0));
                            if r.data[1] > 0 {
                                fds()[i].pos += 1;
                                reply.data = r.data;
                            } else if fs == agents::RAMFS
                                && id == RAMFS_ROOT
                                && !f.disk_emitted
                                && disk_present()
                            {
                                // El montaje sintético: "/disk" aparece al
                                // final del listado de la raíz.
                                fds()[i].disk_emitted = true;
                                reply.put_bytes(b"disk");
                                reply.data[0] = 4; // DT_DIR
                            } else {
                                reply.data = r.data;
                            }
                        }
                    }
                    None => reply.data[0] = EBADF as u64,
                }
            }

            tag::STAT => {
                reply.tag = tag::STAT_R;
                match get(from, msg.data[0]) {
                    Some(i) => {
                        let Node::Fs { size, is_dir, .. } = fds()[i].node else {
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
