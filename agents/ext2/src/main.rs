//! El agente ext2: un sistema de archivos REAL, de solo lectura.
//!
//! Habla el mismo protocolo que el ramfs (LOOKUP/FREAD/FREADDIR) — para
//! el VFS son intercambiables — pero sus bytes vienen del disco, pedidos
//! al agente blk por mensajes. El "id de nodo" es el número de inodo.
//!
//! Alcance honesto: bloques de 1 KB, bloques directos + indirecto simple
//! (archivos hasta ~268 KB), sin escritura. Suficiente para montar un
//! disco de verdad y entender el formato con las manos.

#![no_std]
#![no_main]

use kos_abi::{agents, tag, user, Message, ANY};

const BS: u64 = 1024; // tamaño de bloque (forzado con mke2fs -b 1024)
const ROOT_INO: u64 = 2;
const ENOENT: i64 = -2;

/// Lee `buf.len()` bytes del disco en el offset absoluto `off`.
fn disk_read(off: u64, buf: &mut [u8]) -> bool {
    let mut done = 0usize;
    while done < buf.len() {
        let want = (buf.len() - done).min(32);
        let mut m = Message::new(tag::BLK_READ);
        m.data[0] = off + done as u64;
        m.data[1] = want as u64;
        let mut r = Message::new(0);
        if user::call(agents::BLK, &m, &mut r) < 0 || r.tag != tag::BLK_READ_R {
            return false;
        }
        if (r.data[0] as i64) < 0 {
            return false;
        }
        let mut bytes = [0u8; 32];
        let n = r.get_bytes(&mut bytes);
        if n == 0 {
            return false;
        }
        buf[done..done + n].copy_from_slice(&bytes[..n]);
        done += n;
    }
    true
}

fn u32le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
fn u16le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
}

struct Fs {
    inodes_per_group: u32,
    inode_size: u64,
    /// offset absoluto de la tabla de descriptores de grupo
    gd_off: u64,
}

impl Fs {
    fn mount() -> Option<Fs> {
        let mut sb = [0u8; 128];
        if !disk_read(1024, &mut sb) {
            return None;
        }
        if u16le(&sb, 56) != 0xEF53 {
            user::debug_print("[ext2] sin magic EF53\n");
            return None;
        }
        if u32le(&sb, 24) != 0 {
            user::debug_print("[ext2] solo bloques de 1K\n");
            return None;
        }
        let rev = u32le(&sb, 76);
        let inode_size = if rev >= 1 { u16le(&sb, 88) as u64 } else { 128 };
        Some(Fs {
            inodes_per_group: u32le(&sb, 40),
            inode_size,
            gd_off: 2 * BS, // con bloques de 1K, los GD van en el bloque 2
        })
    }

    /// Lee el inodo `ino` (sus primeros 128 bytes: lo que usamos).
    fn inode(&self, ino: u64) -> Option<[u8; 128]> {
        let group = (ino - 1) / self.inodes_per_group as u64;
        let index = (ino - 1) % self.inodes_per_group as u64;
        let mut gd = [0u8; 32];
        if !disk_read(self.gd_off + group * 32, &mut gd) {
            return None;
        }
        let table = u32le(&gd, 8) as u64; // bg_inode_table
        let mut raw = [0u8; 128];
        disk_read(table * BS + index * self.inode_size, &mut raw).then_some(raw)
    }

    /// Bloque físico n.º `n` de un inodo (directos + indirecto simple).
    fn file_block(&self, inode: &[u8; 128], n: u64) -> Option<u64> {
        if n < 12 {
            let b = u32le(inode, 40 + (n as usize) * 4) as u64;
            return (b != 0).then_some(b);
        }
        let ind = u32le(inode, 40 + 12 * 4) as u64;
        if ind == 0 || n - 12 >= BS / 4 {
            return None;
        }
        let mut e = [0u8; 4];
        if !disk_read(ind * BS + (n - 12) * 4, &mut e) {
            return None;
        }
        let b = u32::from_le_bytes(e) as u64;
        (b != 0).then_some(b)
    }

    /// Lee del contenido de un inodo.
    fn read(&self, inode: &[u8; 128], off: u64, out: &mut [u8]) -> usize {
        let size = u32le(inode, 4) as u64;
        if off >= size {
            return 0;
        }
        let want = out.len().min((size - off) as usize);
        let mut done = 0usize;
        while done < want {
            let pos = off + done as u64;
            let (bn, in_blk) = (pos / BS, (pos % BS) as usize);
            let chunk = want.min(done + (BS as usize - in_blk)) - done;
            match self.file_block(inode, bn) {
                Some(b) => {
                    if !disk_read(b * BS + in_blk as u64, &mut out[done..done + chunk]) {
                        break;
                    }
                }
                None => {
                    // Agujero: ceros.
                    out[done..done + chunk].fill(0);
                }
            }
            done += chunk;
        }
        done
    }

    /// El read grande: reexporta el grant (del VFS) al blk y le pide los
    /// tramos de disco de cada bloque del archivo. Los agujeros se
    /// rellenan con ceros desde un buffer local. Devuelve bytes o -errno.
    fn read_big(&self, inode: &[u8; 128], off: u64, max: u64, gowner: u32, gid: u32) -> i64 {
        let size = u32le(inode, 4) as u64;
        if off >= size {
            return 0; // EOF
        }
        let want = max.min(size - off);
        let bid = user::grant_forward(gowner, gid, agents::BLK, 0, want);
        if bid < 0 {
            return bid;
        }
        let mut done = 0u64;
        while done < want {
            let pos = off + done;
            let (bn, in_blk) = (pos / BS, pos % BS);
            let chunk = (BS - in_blk).min(want - done);
            let ok = match self.file_block(inode, bn) {
                Some(b) => {
                    let mut m = Message::new(tag::BLK_READ_BIG);
                    m.data[0] = b * BS + in_blk;
                    m.data[1] = chunk;
                    m.data[2] = bid as u64;
                    m.data[3] = done; // offset dentro del grant
                    let mut r = Message::new(0);
                    user::call(agents::BLK, &m, &mut r) >= 0
                        && r.tag == tag::BLK_READ_BIG_R
                        && (r.data[0] as i64) > 0
                }
                None => {
                    // Agujero: ceros al grant desde un buffer local.
                    let zeros = [0u8; 1024];
                    user::gcopy(gowner, gid, done, zeros.as_ptr() as u64, chunk, true) >= 0
                }
            };
            if !ok {
                break;
            }
            done += chunk;
        }
        user::grant_revoke(bid as u32);
        if done == 0 {
            -5 // -EIO: ni un byte
        } else {
            done as i64
        }
    }

    /// Entrada n.º `n` del directorio `inode` (saltando . y ..).
    fn dirent(&self, inode: &[u8; 128], n: u64) -> Option<([u8; 32], usize, bool, u64)> {
        let size = u32le(inode, 4) as u64;
        let mut off = 0u64;
        let mut seen = 0u64;
        while off < size {
            let mut head = [0u8; 8];
            if !disk_read_at(self, inode, off, &mut head) {
                return None;
            }
            let ino = u32le(&head, 0) as u64;
            let rec_len = u16le(&head, 4) as u64;
            let name_len = head[6] as usize;
            let ftype = head[7];
            if rec_len == 0 {
                return None;
            }
            if ino != 0 && name_len > 0 {
                let mut name = [0u8; 32];
                let nl = name_len.min(32);
                if !disk_read_at(self, inode, off + 8, &mut name[..nl]) {
                    return None;
                }
                let skip = &name[..nl] == b"." || &name[..nl] == b"..";
                if !skip {
                    if seen == n {
                        return Some((name, nl, ftype == 2, ino));
                    }
                    seen += 1;
                }
            }
            off += rec_len;
        }
        None
    }

    /// Resuelve una ruta relativa a la raíz.
    fn lookup(&self, path: &str) -> Option<(u64, u64, bool)> {
        let mut ino = ROOT_INO;
        let mut inode = self.inode(ino)?;
        let mut is_dir = true;
        for comp in path.split('/').filter(|c| !c.is_empty()) {
            if !is_dir {
                return None;
            }
            let mut found = None;
            let mut n = 0;
            while let Some((name, nl, dir, child)) = self.dirent(&inode, n) {
                if &name[..nl] == comp.as_bytes() {
                    found = Some((child, dir));
                    break;
                }
                n += 1;
            }
            let (child, dir) = found?;
            ino = child;
            inode = self.inode(ino)?;
            is_dir = dir;
        }
        let size = u32le(&inode, 4) as u64;
        Some((ino, size, is_dir))
    }
}

/// Leer dentro del CONTENIDO de un inodo (para recorrer directorios).
fn disk_read_at(fs: &Fs, inode: &[u8; 128], off: u64, out: &mut [u8]) -> bool {
    fs.read(inode, off, out) == out.len()
}

#[no_mangle]
pub extern "C" fn umain(_x0: u64, _x1: u64) -> ! {
    let fs = loop {
        match Fs::mount() {
            Some(fs) => break fs,
            None => {
                user::debug_print("[ext2] montaje falló; reintento\n");
            }
        }
    };
    user::debug_print("[ext2] montado (ro)\n");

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
                match core::str::from_utf8(&buf[..len]).ok().and_then(|p| fs.lookup(p)) {
                    Some((ino, size, is_dir)) => {
                        reply.data[0] = ino;
                        reply.data[1] = size;
                        reply.data[2] = is_dir as u64;
                    }
                    None => reply.data[0] = ENOENT as u64,
                }
            }
            tag::FREAD => {
                let (ino, off, max) = (msg.data[0], msg.data[1], msg.data[2] as usize);
                reply.tag = tag::FREAD_R;
                match fs.inode(ino) {
                    Some(inode) => {
                        let mut buf = [0u8; 32];
                        let n = fs.read(&inode, off, &mut buf[..max.min(32)]);
                        reply.put_bytes(&buf[..n]);
                    }
                    None => reply.data[0] = (-5i64) as u64,
                }
            }
            // El camino grande (cap. 15): reexportamos el grant del VFS al
            // driver de disco, bloque a bloque — los sectores aterrizan en
            // el buffer del proceso original SIN pasar por aquí.
            tag::FREAD_BIG => {
                let (ino, off, max) = (msg.data[0], msg.data[1], msg.data[2]);
                let gid = msg.data[3] as u32;
                reply.tag = tag::FREAD_BIG_R;
                reply.data[0] = (match fs.inode(ino) {
                    Some(inode) => fs.read_big(&inode, off, max, from, gid),
                    None => -5i64,
                }) as u64;
            }
            tag::FREADDIR => {
                let (ino, n) = (msg.data[0], msg.data[1]);
                reply.tag = tag::FREADDIR_R;
                match fs.inode(ino).and_then(|i| fs.dirent(&i, n)) {
                    Some((name, nl, is_dir, _)) => {
                        reply.put_bytes(&name[..nl]);
                        reply.data[0] = if is_dir { 4 } else { 8 };
                    }
                    None => reply.put_bytes(&[]),
                }
            }
            _ => continue,
        }
        user::send(from, &reply);
    }
}
