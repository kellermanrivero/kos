//! El agente ext2: un sistema de archivos REAL — y desde el cap. 21,
//! de lectura Y ESCRITURA, con caché de bloques.
//!
//! Habla el mismo protocolo que el ramfs (LOOKUP/FREAD/FREADDIR...) y lo
//! amplía con FWRITE/FTRUNC/FCREATE. Sus bytes viven en el disco, pedidos
//! al agente blk por mensajes; entre medias, una **caché de bloques**
//! write-through de 32 × 1 KB con mapeo directo: las relecturas no tocan
//! el disco, las escrituras pasan por la caché y bajan al momento.
//! El detalle sabroso: la caché se alimenta con los grants del cap. 15 —
//! ext2 le otorga al blk una ventana sobre SU PROPIA línea de caché y el
//! driver deposita los sectores ahí directamente.
//!
//! Alcance honesto: bloques de 1 KB, un solo grupo, crecimiento solo por
//! bloques directos (archivos nuevos ≤ 12 KB), creación de archivos en
//! directorios con hueco, truncado real (libera bloques y contadores —
//! e2fsck da el visto bueno). Sin borrado, sin directorios nuevos.

#![no_std]
#![no_main]

use kos_abi::{agents, tag, user, Message, ANY};

const BS: u64 = 1024; // tamaño de bloque (forzado con mke2fs -b 1024)
const ROOT_INO: u64 = 2;
const ENOENT: i64 = -2;
const EIO: i64 = -5;
const ENOSPC: i64 = -28;

// ------------------------------------------------- caché de bloques -----

const NCACHE: usize = 32;

struct CLine {
    blk: u64,
    valid: bool,
    buf: [u8; BS as usize],
}

const CLEAN: CLine = CLine { blk: 0, valid: false, buf: [0; BS as usize] };
static mut CACHE: [CLine; NCACHE] = [CLEAN; NCACHE];

fn lines() -> &'static mut [CLine; NCACHE] {
    unsafe { &mut *core::ptr::addr_of_mut!(CACHE) }
}

/// Mueve 1 KB entre el disco y un buffer local, por grant (cap. 15).
/// El slot de NUESTRO driver de disco (x0 del arranque; cap. 29).
static mut BLK_ID: u32 = agents::BLK;

fn blk_id() -> u32 {
    unsafe { core::ptr::addr_of!(BLK_ID).read() }
}

fn blk_io(buf: &[u8; BS as usize], blk: u64, write: bool) -> bool {
    let gid = user::grant(blk_id(), buf.as_ptr() as u64, BS, !write);
    if gid < 0 {
        return false;
    }
    let mut m = Message::new(if write { tag::BLK_WRITE_BIG } else { tag::BLK_READ_BIG });
    m.data[0] = blk * BS;
    m.data[1] = BS;
    m.data[2] = gid as u64;
    m.data[3] = 0;
    let mut r = Message::new(0);
    let ok = user::call(blk_id(), &m, &mut r) >= 0 && (r.data[0] as i64) > 0;
    user::grant_revoke(gid as u32);
    ok
}

/// La línea de caché del bloque `blk`, cargándola si hace falta.
/// Mapeo directo: el bloque N vive en la línea N % 32, y desaloja sin
/// pena a quien estuviera (write-through: nada que salvar).
fn cache(blk: u64) -> Option<&'static mut [u8; BS as usize]> {
    let l = &mut lines()[blk as usize % NCACHE];
    if !(l.valid && l.blk == blk) {
        l.valid = false;
        if !blk_io(&l.buf, blk, false) {
            return None;
        }
        l.blk = blk;
        l.valid = true;
    }
    Some(&mut l.buf)
}

/// Baja al disco la línea (ya modificada) del bloque `blk`.
fn cache_flush(blk: u64) -> bool {
    let l = &lines()[blk as usize % NCACHE];
    l.valid && l.blk == blk && blk_io(&l.buf, blk, true)
}

/// Lee un rango arbitrario de bytes del disco, a través de la caché.
fn disk_read(off: u64, out: &mut [u8]) -> bool {
    let mut done = 0usize;
    while done < out.len() {
        let pos = off + done as u64;
        let (blk, in_blk) = (pos / BS, (pos % BS) as usize);
        let chunk = (BS as usize - in_blk).min(out.len() - done);
        let Some(line) = cache(blk) else { return false };
        out[done..done + chunk].copy_from_slice(&line[in_blk..in_blk + chunk]);
        done += chunk;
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
    /// primer bloque de datos (1 con bloques de 1K)
    first_block: u64,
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
            first_block: u32le(&sb, 20) as u64,
        })
    }

    /// Byte absoluto donde vive el inodo `ino`.
    fn inode_off(&self, ino: u64) -> Option<u64> {
        let group = (ino - 1) / self.inodes_per_group as u64;
        let index = (ino - 1) % self.inodes_per_group as u64;
        let mut gd = [0u8; 32];
        if !disk_read(self.gd_off + group * 32, &mut gd) {
            return None;
        }
        let table = u32le(&gd, 8) as u64; // bg_inode_table
        Some(table * BS + index * self.inode_size)
    }

    /// Lee el inodo `ino` (sus primeros 128 bytes: lo que usamos).
    fn inode(&self, ino: u64) -> Option<[u8; 128]> {
        let off = self.inode_off(ino)?;
        let mut raw = [0u8; 128];
        disk_read(off, &mut raw).then_some(raw)
    }

    /// Escribe el inodo de vuelta (vía caché, write-through).
    fn inode_write(&self, ino: u64, inode: &[u8; 128]) -> bool {
        let Some(off) = self.inode_off(ino) else { return false };
        let (blk, in_blk) = (off / BS, (off % BS) as usize);
        let Some(line) = cache(blk) else { return false };
        line[in_blk..in_blk + 128].copy_from_slice(inode);
        cache_flush(blk)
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

    /// Lee del contenido de un inodo (vía caché).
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
                    out[done..done + chunk].fill(0); // agujero: ceros
                }
            }
            done += chunk;
        }
        done
    }

    // ---------------------------------------------- asignación (cap. 21) --

    /// Ajusta (+delta) un contador: los libres del grupo y del superbloque.
    fn adjust_free(&self, blocks: bool, delta: i32) -> Option<()> {
        // Descriptor del grupo 0 (bloque 2): u16 en +12 (bloques) / +14 (inodos).
        let gd_blk = self.gd_off / BS;
        let o = (self.gd_off % BS) as usize + if blocks { 12 } else { 14 };
        {
            let line = cache(gd_blk)?;
            let v = (u16le(line, o) as i32 + delta) as u16;
            line[o..o + 2].copy_from_slice(&v.to_le_bytes());
        }
        cache_flush(gd_blk).then_some(())?;
        // Superbloque (bloque 1): u32 en +12 (bloques) / +16 (inodos).
        let so = if blocks { 12 } else { 16 };
        {
            let line = cache(1)?;
            let v = (u32le(line, so) as i32 + delta) as u32;
            line[so..so + 4].copy_from_slice(&v.to_le_bytes());
        }
        cache_flush(1).then_some(())
    }

    /// Reserva un bloque libre en el bitmap y lo devuelve LIMPIO.
    fn alloc_block(&self) -> Option<u64> {
        let mut gd = [0u8; 32];
        disk_read(self.gd_off, &mut gd).then_some(())?;
        let bitmap_blk = u32le(&gd, 0) as u64;
        let bit = {
            let line = cache(bitmap_blk)?;
            let i = line.iter().position(|&b| b != 0xff)?;
            let bit = line[i].trailing_ones() as usize;
            line[i] |= 1 << bit;
            i * 8 + bit
        };
        cache_flush(bitmap_blk).then_some(())?;
        self.adjust_free(true, -1)?;
        let blk = bit as u64 + self.first_block;
        // El bloque trae la basura de su vida anterior: a cero.
        {
            let line = cache(blk)?;
            line.fill(0);
        }
        cache_flush(blk).then_some(())?;
        Some(blk)
    }

    /// Devuelve un bloque al bitmap.
    fn free_block(&self, blk: u64) -> Option<()> {
        let mut gd = [0u8; 32];
        disk_read(self.gd_off, &mut gd).then_some(())?;
        let bitmap_blk = u32le(&gd, 0) as u64;
        let bit = (blk - self.first_block) as usize;
        {
            let line = cache(bitmap_blk)?;
            line[bit / 8] &= !(1 << (bit % 8));
        }
        cache_flush(bitmap_blk).then_some(())?;
        self.adjust_free(true, 1)
    }

    /// Reserva un inodo libre.
    fn alloc_inode(&self) -> Option<u64> {
        let mut gd = [0u8; 32];
        disk_read(self.gd_off, &mut gd).then_some(())?;
        let bitmap_blk = u32le(&gd, 4) as u64;
        let bit = {
            let line = cache(bitmap_blk)?;
            let i = line.iter().position(|&b| b != 0xff)?;
            let bit = line[i].trailing_ones() as usize;
            line[i] |= 1 << bit;
            i * 8 + bit
        };
        cache_flush(bitmap_blk).then_some(())?;
        self.adjust_free(false, -1)?;
        Some(bit as u64 + 1) // los inodos se numeran desde 1
    }

    // ------------------------------------------------ escritura (cap. 21) --

    /// Escribe `data` en el inodo `ino` desde `off`, asignando bloques
    /// (solo directos al crecer). Devuelve bytes escritos o -errno.
    fn write(&self, ino: u64, off: u64, data: &[u8]) -> i64 {
        let Some(mut inode) = self.inode(ino) else { return EIO };
        if u16le(&inode, 0) & 0xF000 == 0x4000 {
            // Los dirents no son datos de nadie: escribir "en" un
            // directorio arrasaría la mesa entera (cap. 43).
            return -21; // EISDIR
        }
        let mut done = 0usize;
        while done < data.len() {
            let pos = off + done as u64;
            let (bn, in_blk) = (pos / BS, (pos % BS) as usize);
            let chunk = (BS as usize - in_blk).min(data.len() - done);
            let b = match self.file_block(&inode, bn) {
                Some(b) => b,
                None => {
                    if bn >= 12 {
                        break; // crecer más allá de los directos: ejercicio
                    }
                    let Some(nb) = self.alloc_block() else { break };
                    let o = 40 + bn as usize * 4;
                    inode[o..o + 4].copy_from_slice(&(nb as u32).to_le_bytes());
                    // i_blocks cuenta sectores de 512: un bloque son 2.
                    let ib = u32le(&inode, 28) + 2;
                    inode[28..32].copy_from_slice(&ib.to_le_bytes());
                    nb
                }
            };
            {
                let Some(line) = cache(b) else { break };
                line[in_blk..in_blk + chunk].copy_from_slice(&data[done..done + chunk]);
            }
            if !cache_flush(b) {
                break;
            }
            done += chunk;
        }
        if done == 0 && !data.is_empty() {
            return ENOSPC;
        }
        let end = off + done as u64;
        if end > u32le(&inode, 4) as u64 {
            inode[4..8].copy_from_slice(&(end as u32).to_le_bytes());
        }
        if !self.inode_write(ino, &inode) {
            return EIO;
        }
        done as i64
    }

    /// Truncado REAL: libera todos los bloques (directos, los que lista
    /// el indirecto, y el indirecto mismo), tamaño y i_blocks a cero.
    /// Así e2fsck no tiene nada que reprochar.
    /// Estampa mtime/ctime = ahora (cap. 42). Mejor esfuerzo: si el
    /// inodo no aparece, la escritura ya habrá contado el error.
    fn touch_mtime(&self, ino: u64) {
        if let Some(mut node) = self.inode(ino) {
            let now = kos_abi::user::time_now() as u32;
            node[16..20].copy_from_slice(&now.to_le_bytes()); // i_mtime
            node[12..16].copy_from_slice(&now.to_le_bytes()); // i_ctime
            let _ = self.inode_write(ino, &node);
        }
    }

    fn truncate(&self, ino: u64) -> bool {
        let Some(mut inode) = self.inode(ino) else { return false };
        // CICATRIZ (cap. 38): en un symlink rápido i_block no guarda
        // punteros sino EL DESTINO en ASCII. Liberar "/host/px2.txt" como
        // si fueran números de bloque corrompe el bitmap — y el primer
        // unlink de un symlink tumbó al agente entero.
        if u16le(&inode, 0) & 0xF000 == 0xA000 {
            inode[4..8].fill(0);
            inode[40..100].fill(0);
            return self.inode_write(ino, &inode);
        }
        for i in 0..12 {
            let o = 40 + i * 4;
            let b = u32le(&inode, o) as u64;
            if b != 0 {
                let _ = self.free_block(b);
                inode[o..o + 4].fill(0);
            }
        }
        let ind = u32le(&inode, 88) as u64; // 40 + 12*4
        if ind != 0 {
            let mut entries = [0u8; BS as usize];
            if disk_read(ind * BS, &mut entries) {
                for i in 0..(BS as usize / 4) {
                    let b = u32le(&entries, i * 4) as u64;
                    if b != 0 {
                        let _ = self.free_block(b);
                    }
                }
            }
            let _ = self.free_block(ind);
            inode[88..92].fill(0);
        }
        inode[4..8].fill(0); // i_size
        inode[28..32].fill(0); // i_blocks
        self.inode_write(ino, &inode)
    }

    /// Crea un archivo regular vacío. Devuelve su inodo, o None si el
    /// directorio no tiene hueco en sus bloques actuales (confesado).
    fn create(&self, path: &str) -> Option<u64> {
        let (dir, name) = match path.rfind('/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => ("", path),
        };
        if name.is_empty() || name.len() > 30 {
            return None;
        }
        let (dino, _, is_dir) = self.lookup(dir)?;
        if !is_dir {
            return None;
        }
        let dinode = self.inode(dino)?;
        let ino = self.alloc_inode()?;

        // El inodo nuevo: regular 0644, un link, todo lo demás a cero.
        let mut node = [0u8; 128];
        node[0..2].copy_from_slice(&0o100644u16.to_le_bytes());
        node[26..28].copy_from_slice(&1u16.to_le_bytes()); // i_links_count
        if !self.inode_write(ino, &node) {
            return None;
        }

        self.insert_dirent(&dinode, name, ino, 1).then_some(ino)
    }

    /// Inserta una entrada en un directorio: busca una con holgura
    /// (rec_len > lo que de verdad usa) y la parte en dos.
    fn insert_dirent(&self, dinode: &[u8; 128], name: &str, ino: u64, ftype: u8) -> bool {
        let need = 8 + ((name.len() + 3) & !3);
        let dsize = u32le(dinode, 4) as u64;
        let mut bn = 0u64;
        while bn * BS < dsize {
            let Some(b) = self.file_block(dinode, bn) else { return false };
            let mut placed = false;
            {
                let Some(line) = cache(b) else { return false };
                let mut off = 0usize;
                while off + 8 <= BS as usize {
                    let e_ino = u32le(line, off);
                    let rec = u16le(line, off + 4) as usize;
                    if rec < 8 {
                        break; // entrada corrupta: huir
                    }
                    let nl = line[off + 6] as usize;
                    let used = if e_ino == 0 { 0 } else { 8 + ((nl + 3) & !3) };
                    if off + rec > BS as usize || used > rec {
                        break; // entrada podrida: huir sin pánico
                    }
                    if rec - used >= need {
                        let (new_off, new_rec) = if e_ino == 0 {
                            (off, rec)
                        } else {
                            line[off + 4..off + 6]
                                .copy_from_slice(&(used as u16).to_le_bytes());
                            (off + used, rec - used)
                        };
                        line[new_off..new_off + 4]
                            .copy_from_slice(&(ino as u32).to_le_bytes());
                        line[new_off + 4..new_off + 6]
                            .copy_from_slice(&(new_rec as u16).to_le_bytes());
                        line[new_off + 6] = name.len() as u8;
                        line[new_off + 7] = ftype;
                        line[new_off + 8..new_off + 8 + name.len()]
                            .copy_from_slice(name.as_bytes());
                        placed = true;
                        break;
                    }
                    off += rec;
                }
            }
            if placed {
                return cache_flush(b);
            }
            bn += 1;
        }
        false // directorio sin hueco
    }

    /// Devuelve un inodo al bitmap.
    fn free_inode(&self, ino: u64) -> Option<()> {
        let mut gd = [0u8; 32];
        disk_read(self.gd_off, &mut gd).then_some(())?;
        let bitmap_blk = u32le(&gd, 4) as u64;
        let bit = (ino - 1) as usize;
        {
            let line = cache(bitmap_blk)?;
            line[bit / 8] &= !(1 << (bit % 8));
        }
        cache_flush(bitmap_blk).then_some(())?;
        self.adjust_free(false, 1)
    }

    /// Ajusta el contador de directorios del grupo (bg_used_dirs_count).
    fn adjust_dirs(&self, delta: i32) -> Option<()> {
        let gd_blk = self.gd_off / BS;
        let o = (self.gd_off % BS) as usize + 16;
        {
            let line = cache(gd_blk)?;
            let v = (u16le(line, o) as i32 + delta) as u16;
            line[o..o + 2].copy_from_slice(&v.to_le_bytes());
        }
        cache_flush(gd_blk).then_some(())
    }

    /// unlink: quitar el dirent, descontar el link y, si era el último,
    /// devolver bloques e inodo — con el dtime puesto, que e2fsck
    /// denuncia los cadáveres sin partida de defunción.
    fn unlink(&self, path: &str) -> i64 {
        let (dir, name) = match path.rfind('/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => ("", path),
        };
        let Some((dino, _, true)) = self.lookup(dir) else { return ENOENT };
        let Some(dinode) = self.inode(dino) else { return EIO };

        // Localizar la entrada y su predecesora EN EL MISMO BLOQUE: el
        // borrado clásico de ext2 es fundir rec_len con la anterior.
        let dsize = u32le(&dinode, 4) as u64;
        let mut bn = 0u64;
        while bn * BS < dsize {
            let Some(b) = self.file_block(&dinode, bn) else { return ENOENT };
            let mut victim: Option<u64> = None;
            {
                let Some(line) = cache(b) else { return EIO };
                let mut off = 0usize;
                let mut prev: Option<usize> = None;
                while off + 8 <= BS as usize {
                    let e_ino = u32le(line, off);
                    let rec = u16le(line, off + 4) as usize;
                    if rec < 8 {
                        break;
                    }
                    let nl = line[off + 6] as usize;
                    if off + rec > BS as usize || (e_ino != 0 && 8 + nl > rec) {
                        break; // entrada podrida: huir sin pánico
                    }
                    if e_ino != 0 && &line[off + 8..off + 8 + nl] == name.as_bytes() {
                        if line[off + 7] == 2 {
                            return -21; // EISDIR: rmdir es otro oficio
                        }
                        victim = Some(e_ino as u64);
                        match prev {
                            Some(p) => {
                                // La anterior se traga el hueco entero.
                                // (p+4: el rec_len; p a secas es el INODO —
                                // la cicatriz de este capítulo.)
                                let prec = u16le(line, p + 4) as usize + rec;
                                line[p + 4..p + 6]
                                    .copy_from_slice(&(prec as u16).to_le_bytes());
                            }
                            None => {
                                // Primera del bloque: queda vacía (ino=0).
                                line[off..off + 4].fill(0);
                            }
                        }
                        break;
                    }
                    if e_ino != 0 {
                        prev = Some(off);
                    }
                    off += rec;
                }
            }
            if let Some(vino) = victim {
                if !cache_flush(b) {
                    return EIO;
                }
                let Some(mut node) = self.inode(vino) else { return EIO };
                let links = u16le(&node, 26).saturating_sub(1);
                node[26..28].copy_from_slice(&links.to_le_bytes());
                if links > 0 {
                    return if self.inode_write(vino, &node) { 0 } else { EIO };
                }
                // Último link: bloques fuera, inodo a la fosa con dtime.
                if !self.truncate(vino) {
                    return EIO;
                }
                let mut tomb = [0u8; 128];
                // dtime debe parecer una FECHA: e2fsck interpreta los
                // valores pequeños como punteros de la lista de huérfanos.
                tomb[20..24].copy_from_slice(&1_764_720_000u32.to_le_bytes()); // i_dtime
                if !self.inode_write(vino, &tomb) {
                    return EIO;
                }
                if self.free_inode(vino).is_none() {
                    return EIO;
                }
                return 0;
            }
            bn += 1;
        }
        ENOENT
    }

    /// mkdir: un inodo de directorio con su bloque de "." y "..", el
    /// dirent en el padre, el link extra del padre (por el "..") y el
    /// contador de directorios del grupo. Cinco escrituras, cero perdón.
    fn mkdir(&self, path: &str) -> i64 {
        let (dir, name) = match path.rfind('/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => ("", path),
        };
        if name.is_empty() || name.len() > 30 {
            return -22; // EINVAL
        }
        let Some((dino, _, true)) = self.lookup(dir) else { return ENOENT };
        if self.lookup(path).is_some() {
            return -17; // EEXIST
        }
        let Some(dinode) = self.inode(dino) else { return EIO };
        let Some(ino) = self.alloc_inode() else { return ENOSPC };
        let Some(blk) = self.alloc_block() else {
            let _ = self.free_inode(ino);
            return ENOSPC;
        };

        // El inodo del directorio nuevo: 0755, 2 links (él y su ".").
        let mut node = [0u8; 128];
        node[0..2].copy_from_slice(&0o040755u16.to_le_bytes());
        node[4..8].copy_from_slice(&(BS as u32).to_le_bytes()); // i_size
        node[26..28].copy_from_slice(&2u16.to_le_bytes());
        node[28..32].copy_from_slice(&2u32.to_le_bytes()); // i_blocks (sectores)
        node[40..44].copy_from_slice(&(blk as u32).to_le_bytes());
        if !self.inode_write(ino, &node) {
            return EIO;
        }

        // Su bloque: "." (12 bytes) y ".." (el resto de los 1024).
        {
            let Some(line) = cache(blk) else { return EIO };
            line[0..4].copy_from_slice(&(ino as u32).to_le_bytes());
            line[4..6].copy_from_slice(&12u16.to_le_bytes());
            line[6] = 1;
            line[7] = 2;
            line[8] = b'.';
            line[12..16].copy_from_slice(&(dino as u32).to_le_bytes());
            line[16..18].copy_from_slice(&((BS - 12) as u16).to_le_bytes());
            line[18] = 2;
            line[19] = 2;
            line[20] = b'.';
            line[21] = b'.';
        }
        if !cache_flush(blk) {
            return EIO;
        }

        if !self.insert_dirent(&dinode, name, ino, 2) {
            let _ = self.free_block(blk);
            let _ = self.free_inode(ino);
            return ENOSPC;
        }
        // El ".." del hijo es un link más hacia el padre.
        let Some(mut pnode) = self.inode(dino) else { return EIO };
        let plinks = u16le(&pnode, 26) + 1;
        pnode[26..28].copy_from_slice(&plinks.to_le_bytes());
        if !self.inode_write(dino, &pnode) {
            return EIO;
        }
        if self.adjust_dirs(1).is_none() {
            return EIO;
        }
        0
    }

    /// El read grande: reexporta el grant (del VFS) al blk... desde el
    /// cap. 21, A TRAVÉS de la caché: cada bloque se trae una vez y las
    /// relecturas salen de RAM. gcopy de la línea al grant del lector.
    fn read_big(&self, inode: &[u8; 128], off: u64, max: u64, gowner: u32, gid: u32) -> i64 {
        let size = u32le(inode, 4) as u64;
        if off >= size {
            return 0; // EOF
        }
        let want = max.min(size - off);
        let mut done = 0u64;
        while done < want {
            let pos = off + done;
            let (bn, in_blk) = (pos / BS, pos % BS);
            let chunk = (BS - in_blk).min(want - done);
            let ok = match self.file_block(inode, bn) {
                Some(b) => match cache(b) {
                    Some(line) => {
                        let src = line[in_blk as usize..].as_ptr() as u64;
                        user::gcopy(gowner, gid, done, src, chunk, true) >= 0
                    }
                    None => false,
                },
                None => {
                    let zeros = [0u8; 1024];
                    user::gcopy(gowner, gid, done, zeros.as_ptr() as u64, chunk, true) >= 0
                }
            };
            if !ok {
                break;
            }
            done += chunk;
        }
        if done == 0 {
            EIO
        } else {
            done as i64
        }
    }

    /// La escritura grande: trae del grant (del VFS) a un buffer propio
    /// y escribe por bloques.
    fn write_big(&self, ino: u64, off: u64, len: u64, gowner: u32, gid: u32) -> i64 {
        let mut staging = [0u8; 1024];
        let mut done = 0u64;
        while done < len {
            let n = (len - done).min(1024);
            if user::gcopy(gowner, gid, done, staging.as_mut_ptr() as u64, n, false) < 0 {
                break;
            }
            let w = self.write(ino, off + done, &staging[..n as usize]);
            if w <= 0 {
                if done == 0 {
                    return w;
                }
                break;
            }
            done += w as u64;
            if (w as u64) < n {
                break; // sin sitio: escritura parcial
            }
        }
        done as i64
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

    // ---- la ventanilla POSIX completa (cap. 38) --------------------------

    /// lookup con clase (0 archivo, 1 dir, 2 symlink) y seguimiento de
    /// symlinks RÁPIDOS (destino guardado dentro del inodo, i_size<60 —
    /// aquí ≤32, el límite de ruta de toda la casa). Ocho saltos y ELOOP.
    fn lookup_k(&self, path: &[u8], nofollow: bool) -> Result<(u64, u64, u64), i64> {
        let mut pbuf = [0u8; 32];
        let mut plen = path.len().min(32);
        pbuf[..plen].copy_from_slice(&path[..plen]);
        for _ in 0..9 {
            let s = core::str::from_utf8(&pbuf[..plen]).map_err(|_| -22i64)?;
            let Some((ino, size, _)) = self.lookup(s) else { return Err(ENOENT) };
            let Some(inode) = self.inode(ino) else { return Err(EIO) };
            let kind = match u16le(&inode, 0) & 0xF000 {
                0x4000 => 1u64,
                0xA000 => 2,
                _ => 0,
            };
            if kind != 2 || nofollow {
                return Ok((ino, size, kind));
            }
            let tlen = (size as usize).min(32);
            let mut tgt = [0u8; 32];
            tgt[..tlen].copy_from_slice(&inode[40..40 + tlen]);
            let (np, nl) = join_path(&pbuf[..plen], &tgt[..tlen]).ok_or(-36i64)?;
            pbuf = np;
            plen = nl;
        }
        Err(-40) // ELOOP
    }

    /// Crea un symlink rápido: el destino vive DENTRO del inodo, en el
    /// espacio de los punteros de bloque. Cero bloques de datos: el
    /// symlink pequeño es la estructura de datos más barata de ext2.
    fn symlink(&self, path: &str, target: &[u8]) -> i64 {
        let (dir, name) = match path.rfind('/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => ("", path),
        };
        if name.is_empty() || name.len() > 30 || target.is_empty() {
            return -22;
        }
        if self.lookup(path).is_some() {
            return -17; // EEXIST
        }
        let Some((dino, _, true)) = self.lookup(dir) else { return ENOENT };
        let Some(dinode) = self.inode(dino) else { return EIO };
        let Some(ino) = self.alloc_inode() else { return ENOSPC };
        let mut node = [0u8; 128];
        node[0..2].copy_from_slice(&0o120777u16.to_le_bytes());
        node[4..8].copy_from_slice(&(target.len() as u32).to_le_bytes());
        node[26..28].copy_from_slice(&1u16.to_le_bytes());
        node[40..40 + target.len()].copy_from_slice(target);
        if !self.inode_write(ino, &node) {
            return EIO;
        }
        if !self.insert_dirent(&dinode, name, ino, 7) {
            let _ = self.free_inode(ino);
            return ENOSPC;
        }
        0
    }

    /// Lee el destino de un symlink rápido.
    fn readlink(&self, path: &[u8], out: &mut [u8; 32]) -> i64 {
        let (ino, size, kind) = match self.lookup_k(path, true) {
            Ok(v) => v,
            Err(e) => return e,
        };
        if kind != 2 {
            return -22; // EINVAL: eso no es un symlink
        }
        let Some(inode) = self.inode(ino) else { return EIO };
        let n = (size as usize).min(32);
        out[..n].copy_from_slice(&inode[40..40 + n]);
        n as i64
    }

    /// Enlace duro: una entrada más apuntando al MISMO inodo. La esencia
    /// de ext2 en una operación: el nombre y el archivo son cosas sueltas.
    fn hardlink(&self, oldp: &[u8], newp: &str) -> i64 {
        let (ino, _, kind) = match self.lookup_k(oldp, false) {
            Ok(v) => v,
            Err(e) => return e,
        };
        if kind == 1 {
            return -1; // EPERM: a los directorios no se les duplica el nombre
        }
        let (ndir, nname) = match newp.rfind('/') {
            Some(i) => (&newp[..i], &newp[i + 1..]),
            None => ("", newp),
        };
        if nname.is_empty() || nname.len() > 30 {
            return -22;
        }
        if self.lookup(newp).is_some() {
            return -17;
        }
        let Some((ndino, _, true)) = self.lookup(ndir) else { return ENOENT };
        let Some(ndinode) = self.inode(ndino) else { return EIO };
        if !self.insert_dirent(&ndinode, nname, ino, 1) {
            return ENOSPC;
        }
        let Some(mut node) = self.inode(ino) else { return EIO };
        let links = u16le(&node, 26) + 1;
        node[26..28].copy_from_slice(&links.to_le_bytes());
        if !self.inode_write(ino, &node) {
            return EIO;
        }
        0
    }

    /// Quita la entrada `name` del directorio SIN tocar el inodo: la
    /// mitad quirúrgica del unlink, reutilizada por rename.
    fn detach_dirent(&self, dinode: &[u8; 128], name: &str) -> Option<(u64, u8)> {
        let dsize = u32le(dinode, 4) as u64;
        let mut bn = 0u64;
        while bn * BS < dsize {
            let b = self.file_block(dinode, bn)?;
            let mut got: Option<(u64, u8)> = None;
            {
                let line = cache(b)?;
                let mut off = 0usize;
                let mut prev: Option<usize> = None;
                while off + 8 <= BS as usize {
                    let e_ino = u32le(line, off);
                    let rec = u16le(line, off + 4) as usize;
                    if rec < 8 {
                        break;
                    }
                    let nl = line[off + 6] as usize;
                    if off + rec > BS as usize || (e_ino != 0 && 8 + nl > rec) {
                        break; // entrada podrida: huir sin pánico
                    }
                    if e_ino != 0 && &line[off + 8..off + 8 + nl] == name.as_bytes() {
                        got = Some((e_ino as u64, line[off + 7]));
                        match prev {
                            Some(p) => {
                                let prec = u16le(line, p + 4) as usize + rec;
                                line[p + 4..p + 6]
                                    .copy_from_slice(&(prec as u16).to_le_bytes());
                            }
                            None => line[off..off + 4].fill(0),
                        }
                        break;
                    }
                    if e_ino != 0 {
                        prev = Some(off);
                    }
                    off += rec;
                }
            }
            if got.is_some() {
                if !cache_flush(b) {
                    return None;
                }
                return got;
            }
            bn += 1;
        }
        None
    }

    /// rename: soltar el nombre viejo, colgar el nuevo. El inodo ni se
    /// entera — salvo si es un directorio que cambia de padre: entonces
    /// su ".." y los contadores de links de ambos padres se mudan con él.
    fn rename(&self, oldp: &str, newp: &str) -> i64 {
        let (odir, oname) = match oldp.rfind('/') {
            Some(i) => (&oldp[..i], &oldp[i + 1..]),
            None => ("", oldp),
        };
        let (ndir, nname) = match newp.rfind('/') {
            Some(i) => (&newp[..i], &newp[i + 1..]),
            None => ("", newp),
        };
        if nname.is_empty() || nname.len() > 30 {
            return -22;
        }
        let Some((odino, _, true)) = self.lookup(odir) else { return ENOENT };
        let Some((ndino, _, true)) = self.lookup(ndir) else { return ENOENT };
        // Si el destino ya existe: POSIX manda reemplazarlo (archivos).
        if let Some((_, _, exists_dir)) = self.lookup(newp) {
            if exists_dir {
                return -17; // EEXIST: pisar directorios es otro oficio
            }
            let r = self.unlink(newp);
            if r < 0 {
                return r;
            }
        }
        let Some(odinode) = self.inode(odino) else { return EIO };
        let Some((ino, ftype)) = self.detach_dirent(&odinode, oname) else {
            return ENOENT;
        };
        let Some(ndinode) = self.inode(ndino) else { return EIO };
        if !self.insert_dirent(&ndinode, nname, ino, ftype) {
            // Sin hueco en el destino: devolver el nombre viejo a su sitio.
            let _ = self.insert_dirent(&odinode, oname, ino, ftype);
            return ENOSPC;
        }
        if ftype == 2 && odino != ndino {
            // El ".." del hijo apunta al padre nuevo; los links se mudan.
            if let (Some(cnode), true) = (self.inode(ino), true) {
                if let Some(b) = self.file_block(&cnode, 0) {
                    if let Some(line) = cache(b) {
                        // la 2ª entrada del primer bloque es "..": ino en +12
                        line[12..16].copy_from_slice(&(ndino as u32).to_le_bytes());
                    }
                    let _ = cache_flush(b);
                }
            }
            for (dino, delta) in [(odino, -1i32), (ndino, 1)] {
                if let Some(mut pn) = self.inode(dino) {
                    let l = (u16le(&pn, 26) as i32 + delta) as u16;
                    pn[26..28].copy_from_slice(&l.to_le_bytes());
                    let _ = self.inode_write(dino, &pn);
                }
            }
        }
        0
    }

    /// rmdir: solo si está vacío. Devolver el bloque y el inodo, restar
    /// el link que el ".." del difunto le prestaba al padre, y un
    /// directorio menos en el contador del grupo. El espejo exacto de
    /// las cinco escrituras de mkdir (cap. 26).
    fn rmdir(&self, path: &str) -> i64 {
        let Some((ino, _, is_dir)) = self.lookup(path) else { return ENOENT };
        if !is_dir {
            return -20; // ENOTDIR
        }
        let Some(inode) = self.inode(ino) else { return EIO };
        if self.dirent(&inode, 0).is_some() {
            return -39; // ENOTEMPTY
        }
        let (dir, name) = match path.rfind('/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => ("", path),
        };
        let Some((dino, _, true)) = self.lookup(dir) else { return ENOENT };
        let Some(dinode) = self.inode(dino) else { return EIO };
        if self.detach_dirent(&dinode, name).is_none() {
            return ENOENT;
        }
        if !self.truncate(ino) {
            return EIO;
        }
        let mut tomb = [0u8; 128];
        tomb[20..24].copy_from_slice(&1_764_720_000u32.to_le_bytes()); // dtime
        if !self.inode_write(ino, &tomb) || self.free_inode(ino).is_none() {
            return EIO;
        }
        if let Some(mut pn) = self.inode(dino) {
            let l = u16le(&pn, 26).saturating_sub(1);
            pn[26..28].copy_from_slice(&l.to_le_bytes());
            let _ = self.inode_write(dino, &pn);
        }
        if self.adjust_dirs(-1).is_none() {
            return EIO;
        }
        0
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

/// Resuelve el destino de un symlink contra la ruta del enlace (cap. 38):
/// absoluto → desde la raíz del FS; relativo → junto al enlace. Sin `..`.
fn join_path(linkpath: &[u8], target: &[u8]) -> Option<([u8; 32], usize)> {
    let mut out = [0u8; 32];
    if target.first() == Some(&b'/') {
        let t = &target[1..];
        if t.len() > 32 {
            return None;
        }
        out[..t.len()].copy_from_slice(t);
        return Some((out, t.len()));
    }
    let dir_end = linkpath.iter().rposition(|&b| b == b'/').map(|i| i + 1).unwrap_or(0);
    if dir_end + target.len() > 32 {
        return None;
    }
    out[..dir_end].copy_from_slice(&linkpath[..dir_end]);
    out[dir_end..dir_end + target.len()].copy_from_slice(target);
    Some((out, dir_end + target.len()))
}

#[no_mangle]
pub extern "C" fn umain(blk_slot: u64, _x1: u64) -> ! {
    if blk_slot != 0 {
        unsafe { core::ptr::addr_of_mut!(BLK_ID).write(blk_slot as u32) };
    }
    let fs = loop {
        match Fs::mount() {
            Some(fs) => break fs,
            None => {
                user::debug_print("[ext2] montaje falló; reintento\n");
            }
        }
    };
    user::debug_print("[ext2] montado (rw, cache de 32 bloques)\n");

    let mut msg = Message::new(0);
    // El stash de PATH_ARG (cap. 38): la primera ruta de rename/link/
    // symlink. El VFS es síncrono: con un hueco basta.
    let mut stash_buf = [0u8; 32];
    let mut stash_len = 0usize;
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
                // data[0]=1 pide NO seguir el symlink final (cap. 38).
                match fs.lookup_k(&buf[..len], msg.data[0] & 1 != 0) {
                    Ok((ino, size, kind)) => {
                        reply.data[0] = ino;
                        reply.data[1] = size;
                        reply.data[2] = kind;
                        // mtime y atime del inodo (cap. 42): stat los cuenta.
                        if let Some(node) = fs.inode(ino) {
                            reply.data[3] =
                                u32::from_le_bytes(node[16..20].try_into().unwrap()) as u64;
                            reply.data[4] =
                                u32::from_le_bytes(node[8..12].try_into().unwrap()) as u64;
                        }
                    }
                    Err(e) => reply.data[0] = e as u64,
                }
            }

            tag::FUTIME => {
                // Tiempos de archivo (cap. 42): MAX,MAX = consulta;
                // MAX en uno = no tocar ese campo. ctime acompaña al
                // mtime: e2fsck desconfía de inodos sin ctime sensato.
                reply.tag = tag::FUTIME_R;
                let (at, mt) = (msg.data[1], msg.data[2]);
                match fs.inode(msg.data[0]) {
                    Some(mut node) => {
                        if at == u64::MAX && mt == u64::MAX {
                            reply.data[1] =
                                u32::from_le_bytes(node[8..12].try_into().unwrap()) as u64;
                            reply.data[2] =
                                u32::from_le_bytes(node[16..20].try_into().unwrap()) as u64;
                            reply.data[0] = 0;
                        } else {
                            if at != u64::MAX {
                                node[8..12].copy_from_slice(&(at as u32).to_le_bytes());
                            }
                            if mt != u64::MAX {
                                node[16..20].copy_from_slice(&(mt as u32).to_le_bytes());
                                node[12..16].copy_from_slice(&(mt as u32).to_le_bytes());
                            }
                            reply.data[0] =
                                if fs.inode_write(msg.data[0], &node) { 0 } else { EIO as u64 };
                        }
                    }
                    None => reply.data[0] = EIO as u64,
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
                    None => reply.data[0] = EIO as u64,
                }
            }
            tag::FWRITE => {
                // data[0]=id, corr=offset (data[1] la ocupa el payload).
                let ino = msg.data[0];
                let off = msg.corr;
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = tag::FWRITE_R;
                reply.data[0] = fs.write(ino, off, &buf[..len]) as u64;
                fs.touch_mtime(ino); // el reloj de pared firma (cap. 42)
            }
            tag::FWRITE_BIG => {
                let (ino, off, len) = (msg.data[0], msg.data[1], msg.data[2]);
                let gid = msg.data[3] as u32;
                reply.tag = tag::FWRITE_BIG_R;
                reply.data[0] = fs.write_big(ino, off, len, from, gid) as u64;
                fs.touch_mtime(ino);
            }
            tag::FTRUNC => {
                reply.tag = tag::FTRUNC_R;
                let len = msg.data[1];
                reply.data[0] = (if len == 0 {
                    if fs.truncate(msg.data[0]) { 0 } else { EIO }
                } else {
                    // ftruncate a len>0 (cap. 38): se ajusta i_size y punto.
                    // Agrandar deja un agujero (se lee como ceros); achicar
                    // no libera los bloques sobrantes — confesado, es la
                    // mitad del oficio que ar/tcc de verdad usan.
                    match fs.inode(msg.data[0]) {
                        Some(mut node) => {
                            node[4..8].copy_from_slice(&(len as u32).to_le_bytes());
                            if fs.inode_write(msg.data[0], &node) { 0 } else { EIO }
                        }
                        None => EIO,
                    }
                }) as u64;
                fs.touch_mtime(msg.data[0]);
            }
            tag::FCREATE => {
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = tag::FCREATE_R;
                match core::str::from_utf8(&buf[..len]).ok().and_then(|p| fs.create(p)) {
                    Some(ino) => {
                        reply.data[0] = ino;
                        reply.data[1] = 0; // tamaño
                        reply.data[2] = 0; // no es directorio
                        fs.touch_mtime(ino); // nace con la hora puesta
                    }
                    None => reply.data[0] = ENOSPC as u64,
                }
            }
            tag::FREAD_BIG => {
                let (ino, off, max) = (msg.data[0], msg.data[1], msg.data[2]);
                let gid = msg.data[3] as u32;
                reply.tag = tag::FREAD_BIG_R;
                reply.data[0] = (match fs.inode(ino) {
                    Some(inode) => fs.read_big(&inode, off, max, from, gid),
                    None => EIO,
                }) as u64;
            }
            tag::FUNLINK => {
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = tag::FUNLINK_R;
                reply.data[0] = (match core::str::from_utf8(&buf[..len]) {
                    Ok(p) if msg.data[0] & 1 != 0 => fs.rmdir(p),
                    Ok(p) => fs.unlink(p),
                    Err(_) => -22,
                }) as u64;
            }
            tag::FMKDIR => {
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = tag::FMKDIR_R;
                reply.data[0] = (match core::str::from_utf8(&buf[..len]) {
                    Ok(p) => fs.mkdir(p),
                    Err(_) => -22,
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
            tag::FFORGET => {
                // Nuestros ids son numeros de inodo: eternos. Asentimos.
                reply.tag = tag::FFORGET_R;
            }

            // ---- la ventanilla POSIX completa (cap. 38) ------------------
            tag::PATH_ARG => {
                reply.tag = tag::PATH_ARG_R;
                stash_len = msg.get_bytes(&mut stash_buf);
                reply.data[0] = 0;
            }
            tag::FRENAME | tag::FLINK => {
                let is_rename = msg.tag == tag::FRENAME;
                reply.tag = msg.tag + 1;
                let mut newp = [0u8; 32];
                let nlen = msg.get_bytes(&mut newp);
                let old = stash_buf;
                let olen = stash_len;
                reply.data[0] = (match (
                    core::str::from_utf8(&old[..olen]),
                    core::str::from_utf8(&newp[..nlen]),
                ) {
                    (Ok(o), Ok(n)) => {
                        if is_rename {
                            fs.rename(o, n)
                        } else {
                            fs.hardlink(&old[..olen], n)
                        }
                    }
                    _ => -22,
                }) as u64;
            }
            tag::FSYMLINK => {
                reply.tag = tag::FSYMLINK_R;
                let mut target = [0u8; 32];
                let tlen = msg.get_bytes(&mut target);
                let link = stash_buf;
                let llen = stash_len;
                reply.data[0] = (match core::str::from_utf8(&link[..llen]) {
                    Ok(p) => fs.symlink(p, &target[..tlen]),
                    Err(_) => -22,
                }) as u64;
            }
            tag::FREADLINK => {
                reply.tag = tag::FREADLINK_R;
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                let mut out = [0u8; 32];
                let n = fs.readlink(&buf[..len], &mut out);
                if n >= 0 {
                    reply.put_bytes(&out[..n as usize]);
                }
                reply.data[0] = n as u64;
            }
            _ => continue,
        }
        user::send(from, &reply);
    }
}
