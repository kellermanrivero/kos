//! El agente ramfs: sirve el árbol del initramfs.
//!
//! El kernel le mapea el cpio (solo lectura) en su dominio y a partir de
//! ahí el kernel se desentiende: parsear el formato y resolver rutas es
//! trabajo de espacio de usuario. El "id de nodo" que reparte es,
//! simplemente, el índice de la entrada dentro del archivo cpio.

#![no_std]
#![no_main]

use kos_abi::{tag, user, Message, ANY};
use kos_fmt::cpio;

fn archive() -> &'static [u8] {
    // El kernel nos pasó (va, len) en x0/x1; umain los guardó aquí.
    unsafe { core::slice::from_raw_parts(BASE as *const u8, LEN) }
}

/// Id del directorio raíz: grande pero positivo (no confundir con -errno).
const ROOT_ID: usize = 0x7fff_ffff;

static mut BASE: u64 = 0;
static mut LEN: usize = 0;

fn nth(idx: usize) -> Option<cpio::Entry<'static>> {
    cpio::entries(archive()).nth(idx)
}

fn norm(name: &str) -> &str {
    name.strip_prefix("./").unwrap_or(name)
}

/// Resuelve una ruta a (id, tamaño, es_dir).
fn lookup(path: &str) -> Option<(usize, usize, bool)> {
    let path = path.trim_matches('/');
    if path.is_empty() {
        return Some((ROOT_ID, 0, true)); // la raíz
    }
    cpio::entries(archive())
        .enumerate()
        .find(|(_, e)| norm(e.name) == path)
        .map(|(i, e)| (i, e.data.len(), e.is_dir()))
}

/// Entrada n.º `n` del directorio `dir_id` (hijos directos).
fn readdir(dir_id: usize, n: usize) -> Option<(&'static str, bool)> {
    let prefix = if dir_id == ROOT_ID {
        ""
    } else {
        norm(nth(dir_id)?.name)
    };
    cpio::entries(archive())
        .filter_map(|e| {
            let name = norm(e.name);
            let rest = if prefix.is_empty() {
                name
            } else {
                name.strip_prefix(prefix)?.strip_prefix('/')?
            };
            // Hijos directos: sin más '/' en el resto.
            (!rest.is_empty() && !rest.contains('/')).then_some((rest, e.is_dir()))
        })
        .nth(n)
}

#[no_mangle]
pub extern "C" fn umain(initrd_va: u64, initrd_len: u64) -> ! {
    unsafe {
        BASE = initrd_va;
        LEN = initrd_len as usize;
    }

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
            tag::LOOKUP => {
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = tag::LOOKUP_R;
                match core::str::from_utf8(&buf[..len]).ok().and_then(lookup) {
                    Some((id, size, is_dir)) => {
                        reply.data[0] = id as u64;
                        reply.data[1] = size as u64;
                        reply.data[2] = is_dir as u64;
                    }
                    None => reply.data[0] = (-2i64) as u64, // -ENOENT
                }
            }
            tag::FREAD => {
                let (id, off, max) =
                    (msg.data[0] as usize, msg.data[1] as usize, msg.data[2] as usize);
                reply.tag = tag::FREAD_R;
                match nth(id) {
                    Some(e) if off < e.data.len() => {
                        let n = (e.data.len() - off).min(max).min(32);
                        reply.put_bytes(&e.data[off..off + n]);
                    }
                    Some(_) => reply.put_bytes(&[]), // EOF
                    None => reply.data[0] = (-9i64) as u64,
                }
            }
            // El camino grande (cap. 15): del initramfs mapeado DIRECTO al
            // buffer del proceso, vía el grant que el VFS nos reexportó.
            // Cero copias intermedias: gcopy desde nuestra propia ventana.
            tag::FREAD_BIG => {
                let (id, off, max) =
                    (msg.data[0] as usize, msg.data[1] as usize, msg.data[2] as usize);
                let gid = msg.data[3] as u32;
                reply.tag = tag::FREAD_BIG_R;
                reply.data[0] = (match nth(id) {
                    Some(e) if off < e.data.len() => {
                        let n = (e.data.len() - off).min(max);
                        let src = e.data[off..off + n].as_ptr() as u64;
                        let r = user::gcopy(from, gid, 0, src, n as u64, true);
                        if r < 0 { r } else { n as i64 }
                    }
                    Some(_) => 0, // EOF
                    None => -9,
                }) as u64;
            }
            tag::FREADDIR => {
                let (id, n) = (msg.data[0] as usize, msg.data[1] as usize);
                reply.tag = tag::FREADDIR_R;
                match readdir(id, n) {
                    Some((name, is_dir)) => {
                        let bytes = name.as_bytes();
                        reply.put_bytes(&bytes[..bytes.len().min(32)]);
                        reply.data[0] = if is_dir { 4 } else { 8 }; // DT_DIR / DT_REG
                    }
                    None => reply.put_bytes(&[]), // no hay más
                }
            }
            // El initramfs es de solo lectura: la escritura vive en /disk.
            tag::FREADLINK => {
                reply.tag = tag::FREADLINK_R;
                reply.data[0] = (-22i64) as u64; // EINVAL: aquí no hay symlinks
            }
            tag::PATH_ARG => {
                reply.tag = tag::PATH_ARG_R; // se acepta... para rechazar el verbo
            }
            tag::FFORGET => {
                reply.tag = tag::FFORGET_R; // ids del cpio: eternos tambien
            }
            tag::FUTIME => {
                // El cpio vive fuera del tiempo (cap. 42): consulta = 0,
                // fijar = EROFS. Pero SIEMPRE se contesta — el FS mudo
                // bloquea al VFS, y esa lección ya está pagada.
                reply.tag = tag::FUTIME_R;
                if msg.data[1] == u64::MAX && msg.data[2] == u64::MAX {
                    reply.data[0] = 0;
                    reply.data[1] = 0;
                    reply.data[2] = 0;
                } else {
                    reply.data[0] = (-30i64) as u64; // -EROFS
                }
            }
            tag::FWRITE | tag::FWRITE_BIG | tag::FTRUNC | tag::FCREATE
            | tag::FUNLINK | tag::FMKDIR
            | tag::FRENAME | tag::FSYMLINK | tag::FLINK => {
                reply.tag = msg.tag + 1; // cada *_R es su petición + 1
                reply.data[0] = (-30i64) as u64; // -EROFS
            }
            _ => continue, // sin respuesta: vocabulario ajeno
        }
        user::send(from, &reply);
    }
}
