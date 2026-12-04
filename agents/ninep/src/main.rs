//! El agente ninep: un directorio de tu Mac, montado dentro de K OS.
//!
//! virtio-9p transporta 9P, el protocolo de archivos de Plan 9 (1992):
//! CADA operación es un mensaje Talgo con su respuesta Ralgo —
//! Twalk/Rwalk, Tread/Rread, Tclunk/Rclunk. Un sistema de archivos
//! que ya era paso de mensajes treinta años antes de que este libro
//! empezara a predicarlo. Por eso este agente casi no traduce: recibe
//! el contrato FS del VFS (mensajes) y lo reexpide como 9P (mensajes).
//!
//! Dialecto: 9P2000.L (la variante Linux, con errno y openat de
//! verdad). Diseño deliberadamente SIN estado: cada operación camina
//! desde la raíz (Twalk), abre, opera y suelta (Tclunk). Lento y
//! transparente; el caché de fids es el ejercicio del lector.

#![no_std]
#![no_main]

use core::sync::atomic::{fence, Ordering};
use kos_abi::{tag, user, Message, ANY, FROM_KERNEL, TAG_NOTIFY};

const MMIO: u64 = 0x2000_0000;
const DMA_VA: u64 = 0x3000_0000;
const QSIZE: usize = 8;
// msize 8K→64K (cap. 42): QEMU avisaba de "degraded performance" y el
// tribunal lo midió — cargar un examen de 500K costaba 128 viajes de 4K.
const MSIZE: u32 = 65536;

// Registros virtio-mmio (ambos dialectos, cap. 34).
const MAGIC: u64 = 0x00;
const VERSION: u64 = 0x04;
const DEVICE_ID: u64 = 0x08;
const DEV_FEAT_SEL: u64 = 0x14;
const DRV_FEAT: u64 = 0x20;
const DRV_FEAT_SEL: u64 = 0x24;
const QUEUE_SEL: u64 = 0x30;
const QUEUE_NUM_MAX: u64 = 0x34;
const QUEUE_NUM: u64 = 0x38;
const QUEUE_NOTIFY: u64 = 0x50;
const INT_STATUS: u64 = 0x60;
const INT_ACK: u64 = 0x64;
const STATUS: u64 = 0x70;
const GUEST_PAGE_SIZE: u64 = 0x28;
const QUEUE_ALIGN: u64 = 0x3c;
const QUEUE_PFN: u64 = 0x40;
const QUEUE_READY: u64 = 0x44;
const QUEUE_DESC_LO: u64 = 0x80;
const QUEUE_DESC_HI: u64 = 0x84;
const QUEUE_AVAIL_LO: u64 = 0x90;
const QUEUE_AVAIL_HI: u64 = 0x94;
const QUEUE_USED_LO: u64 = 0xa0;
const QUEUE_USED_HI: u64 = 0xa4;

const ST_ACK: u32 = 1;
const ST_DRIVER: u32 = 2;
const ST_DRIVER_OK: u32 = 4;
const ST_FEATURES_OK: u32 = 8;

// Layout DMA (34 páginas): anillos en las dos primeras, y los buffers
// de mensaje 9P (T hacia el host, R de vuelta) de 64K cada uno.
const OFF_DESC: u64 = 0;
const OFF_AVAIL: u64 = 128;
const OFF_USED: u64 = 4096;
const OFF_TX: u64 = 8192;
const OFF_RX: u64 = 8192 + MSIZE as u64;

// El vocabulario 9P2000.L que usamos (tipo T; la R es tipo+1).
const T_VERSION: u8 = 100;
const T_ATTACH: u8 = 104;
const T_WALK: u8 = 110;
const T_READ: u8 = 116;
const T_WRITE: u8 = 118;
const T_CLUNK: u8 = 120;
const T_LOPEN: u8 = 12;
const T_LCREATE: u8 = 14;
const T_GETATTR: u8 = 24;
const T_SETATTR: u8 = 26;
const T_READDIR: u8 = 40;
const T_MKDIR: u8 = 72;
const T_UNLINKAT: u8 = 76;
// La ventanilla POSIX completa (cap. 38): 9P2000.L lo tenía todo listo.
const T_SYMLINK: u8 = 16;
const T_READLINK: u8 = 22;
const T_LINK: u8 = 70;
const T_RENAMEAT: u8 = 74;
const R_LERROR: u8 = 7; // ecode[4]: un errno de Linux, tal cual

const NOFID: u32 = 0xffff_ffff;
const NSLOTS: usize = 80; // slots de ruta: > MAX_OF del VFS (64)
const ROOT_FID: u32 = 0; // attacheado para siempre
const OP_FID: u32 = 1; // el fid de usar y tirar de cada operación
const OP_FID2: u32 = 2; // el segundo, para las operaciones de dos rutas

static mut REG_BASE: u64 = MMIO;

fn reg_read(off: u64) -> u32 {
    unsafe { core::ptr::read_volatile((REG_BASE + off) as *const u32) }
}
fn reg_write(off: u64, v: u32) {
    unsafe { core::ptr::write_volatile((REG_BASE + off) as *mut u32, v) }
}
fn dma_write<T>(off: u64, v: T) {
    unsafe { core::ptr::write_volatile((DMA_VA + off) as *mut T, v) }
}
fn dma_read<T: Copy>(off: u64) -> T {
    unsafe { core::ptr::read_volatile((DMA_VA + off) as *const T) }
}

/// Cursor de escritura del mensaje T en construcción (offset en TX).
static mut W: u64 = 0;

fn t_begin(ty: u8) {
    unsafe { W = 7 };
    dma_write::<u8>(OFF_TX + 4, ty);
    dma_write::<u16>(OFF_TX + 5, 1); // tag fijo: una petición en vuelo
}
fn w8(v: u8) {
    unsafe {
        dma_write::<u8>(OFF_TX + W, v);
        W += 1;
    }
}
fn w16(v: u16) {
    unsafe {
        dma_write::<u16>(OFF_TX + W, v);
        W += 2;
    }
}
fn w32(v: u32) {
    unsafe {
        dma_write::<u32>(OFF_TX + W, v);
        W += 4;
    }
}
fn w64(v: u64) {
    unsafe {
        dma_write::<u64>(OFF_TX + W, v);
        W += 8;
    }
}
fn wstr(s: &[u8]) {
    w16(s.len() as u16);
    for &b in s {
        w8(b);
    }
}
fn wbytes(s: &[u8]) {
    for &b in s {
        w8(b);
    }
}

fn r8(off: u64) -> u8 {
    dma_read(OFF_RX + off)
}
fn r16(off: u64) -> u16 {
    dma_read(OFF_RX + off)
}
fn r32(off: u64) -> u32 {
    dma_read(OFF_RX + off)
}
fn r64(off: u64) -> u64 {
    dma_read(OFF_RX + off)
}

struct Ninep {
    dma_pa: u64,
    irq: u32,
    avail_idx: u16,
    last_used: u16,
    // La tabla de rutas: el "id" del contrato FS es un slot de aquí.
    // El 0 es la raíz (""). Sin estado en el servidor: solo nombres.
    // La tabla de rutas (cap. 36)... ya con la deuda pagada (cap. 39):
    // 80 slots y un refcount por slot. Un slot con refs>0 tiene un fd
    // vivo apuntándole y NO se recicla; el VFS lo libera con FFORGET.
    paths: [[u8; 32]; NSLOTS],
    plens: [usize; NSLOTS],
    refs: [u8; NSLOTS],
    next: usize,
}

impl Ninep {
    fn init(mmio_pa: u64, irq: u32) -> Ninep {
        user::map_phys(mmio_pa & !0xfff, MMIO, 0x1000);
        unsafe { REG_BASE = MMIO + (mmio_pa & 0xfff) };
        assert!(reg_read(MAGIC) == 0x7472_6976, "no es virtio");
        assert!(reg_read(DEVICE_ID) == 9, "no es un virtio-9p");
        let version = reg_read(VERSION);

        let dma_pa = user::alloc_dma(DMA_VA, 34 * 4096);
        assert!(dma_pa > 0, "sin memoria DMA");
        let dma_pa = dma_pa as u64;

        reg_write(STATUS, 0);
        reg_write(STATUS, ST_ACK);
        reg_write(STATUS, ST_ACK | ST_DRIVER);
        if version == 2 {
            reg_write(DEV_FEAT_SEL, 1);
            reg_write(DRV_FEAT_SEL, 1);
            reg_write(DRV_FEAT, 1); // VERSION_1
            reg_write(DRV_FEAT_SEL, 0);
            reg_write(DRV_FEAT, 0);
            reg_write(STATUS, ST_ACK | ST_DRIVER | ST_FEATURES_OK);
            assert!(reg_read(STATUS) & ST_FEATURES_OK != 0, "features rechazadas");
            reg_write(QUEUE_SEL, 0);
            assert!(reg_read(QUEUE_NUM_MAX) as usize >= QSIZE, "cola muy corta");
            reg_write(QUEUE_NUM, QSIZE as u32);
            reg_write(QUEUE_DESC_LO, (dma_pa + OFF_DESC) as u32);
            reg_write(QUEUE_DESC_HI, ((dma_pa + OFF_DESC) >> 32) as u32);
            reg_write(QUEUE_AVAIL_LO, (dma_pa + OFF_AVAIL) as u32);
            reg_write(QUEUE_AVAIL_HI, ((dma_pa + OFF_AVAIL) >> 32) as u32);
            reg_write(QUEUE_USED_LO, (dma_pa + OFF_USED) as u32);
            reg_write(QUEUE_USED_HI, ((dma_pa + OFF_USED) >> 32) as u32);
            reg_write(QUEUE_READY, 1);
        } else {
            reg_write(GUEST_PAGE_SIZE, 4096);
            reg_write(QUEUE_SEL, 0);
            assert!(reg_read(QUEUE_NUM_MAX) as usize >= QSIZE, "cola muy corta");
            reg_write(QUEUE_NUM, QSIZE as u32);
            reg_write(QUEUE_ALIGN, 4096);
            reg_write(QUEUE_PFN, (dma_pa >> 12) as u32);
        }
        reg_write(STATUS, reg_read(STATUS) | ST_DRIVER_OK);
        user::irq_subscribe(irq);

        let mut p9 = Ninep {
            dma_pa,
            irq,
            avail_idx: 0,
            last_used: 0,
            paths: [[0; 32]; NSLOTS],
            plens: [0; NSLOTS],
            refs: [0; NSLOTS],
            next: 1,
        };

        // El apretón de manos: versión y attach de la raíz al fid 0.
        t_begin(T_VERSION);
        w32(MSIZE);
        wstr(b"9P2000.L");
        assert!(p9.rpc() == T_VERSION + 1, "el host no habla 9P2000.L");

        t_begin(T_ATTACH);
        w32(ROOT_FID);
        w32(NOFID);
        wstr(b"kos"); // uname
        wstr(b""); // aname: la raíz del fsdev
        w32(0); // n_uname
        assert!(p9.rpc() == T_ATTACH + 1, "attach rechazado");

        p9
    }

    /// Envía el T construido en TX y espera su R en RX.
    /// Devuelve el type de la respuesta (R_LERROR si el host dice errno).
    fn rpc(&mut self) -> u8 {
        let len = unsafe { W } as u32;
        dma_write::<u32>(OFF_TX, len); // size[4] del mensaje 9P

        dma_write::<u64>(OFF_DESC, self.dma_pa + OFF_TX);
        dma_write::<u32>(OFF_DESC + 8, len);
        dma_write::<u16>(OFF_DESC + 12, 1); // NEXT
        dma_write::<u16>(OFF_DESC + 14, 1);
        dma_write::<u64>(OFF_DESC + 16, self.dma_pa + OFF_RX);
        dma_write::<u32>(OFF_DESC + 24, MSIZE);
        dma_write::<u16>(OFF_DESC + 28, 2); // WRITE
        dma_write::<u16>(OFF_DESC + 30, 0);

        dma_write::<u16>(OFF_AVAIL + 4 + (self.avail_idx as u64 % QSIZE as u64) * 2, 0);
        fence(Ordering::SeqCst);
        self.avail_idx = self.avail_idx.wrapping_add(1);
        dma_write::<u16>(OFF_AVAIL + 2, self.avail_idx);
        fence(Ordering::SeqCst);
        reg_write(QUEUE_NOTIFY, 0);

        let mut msg = Message::new(0);
        while dma_read::<u16>(OFF_USED + 2) == self.last_used {
            // El despertador de rigor (cap. 32).
            user::timer_set(5);
            user::receive(FROM_KERNEL as u64, &mut msg);
        }
        self.last_used = dma_read::<u16>(OFF_USED + 2);
        reg_write(INT_ACK, reg_read(INT_STATUS));
        user::irq_ack(self.irq);
        fence(Ordering::SeqCst);
        r8(4)
    }

    /// El errno de un R_LERROR, en negativo (listo para el contrato FS).
    fn lerror(&self) -> i64 {
        -(r32(7) as i64)
    }

    fn clunk(&mut self, fid: u32) {
        t_begin(T_CLUNK);
        w32(fid);
        self.rpc();
    }

    /// Camina `path` desde la raíz hasta `fid`. 0 o -errno.
    fn walk(&mut self, path: &[u8], fid: u32) -> i64 {
        t_begin(T_WALK);
        w32(ROOT_FID);
        w32(fid);
        let n = if path.is_empty() {
            w16(0);
            0
        } else {
            let n = path.split(|&b| b == b'/').filter(|c| !c.is_empty()).count();
            w16(n as u16);
            for comp in path.split(|&b| b == b'/').filter(|c| !c.is_empty()) {
                wstr(comp);
            }
            n
        };
        match self.rpc() {
            R_LERROR => self.lerror(),
            _ if (r16(7) as usize) < n => {
                // Caminó menos de lo pedido: el fid NO quedó asignado.
                -2 // ENOENT
            }
            _ => 0,
        }
    }

    /// getattr del fid: (tamaño, clase). La clase vive en el qid.type:
    /// QTDIR=0x80 → 1, QTSYMLINK=0x02 → 2, lo demás → 0 (archivo).
    fn getattr(&mut self, fid: u32) -> Result<(u64, u64, u64, u64), i64> {
        t_begin(T_GETATTR);
        w32(fid);
        w64(0x3fff); // request_mask: lo básico entero
        if self.rpc() == R_LERROR {
            return Err(self.lerror());
        }
        // Rgetattr: valid[8] qid[13] mode[4] uid[4] gid[4] nlink[8]
        //           rdev[8] size[8] blksize[8] blocks[8] atime[8+8]
        //           mtime_sec[8] ... — el host lleva el reloj (cap. 42).
        let qid_type = r8(7 + 8);
        let base = 7 + 8 + 13 + 4 + 4 + 4 + 8 + 8;
        let size = r64(base);
        let atime = r64(base + 24);
        let mtime = r64(base + 40);
        let kind = if qid_type & 0x80 != 0 {
            1
        } else if qid_type & 0x02 != 0 {
            2
        } else {
            0
        };
        Ok((size, kind, mtime, atime))
    }

    /// Lee el destino del symlink al que apunta `fid` (Treadlink).
    fn readlink_of(&mut self, fid: u32) -> Result<([u8; 32], usize), i64> {
        t_begin(T_READLINK);
        w32(fid);
        if self.rpc() == R_LERROR {
            return Err(self.lerror());
        }
        let n = (r16(7) as usize).min(32);
        let mut t = [0u8; 32];
        for i in 0..n {
            t[i] = r8(9 + i as u64);
        }
        Ok((t, n))
    }

    /// Abre `path` con `flags` estilo Linux en OP_FID. 0 o -errno.
    fn open(&mut self, path: &[u8], flags: u32) -> i64 {
        let r = self.walk(path, OP_FID);
        if r < 0 {
            return r;
        }
        t_begin(T_LOPEN);
        w32(OP_FID);
        w32(flags);
        if self.rpc() == R_LERROR {
            let e = self.lerror();
            self.clunk(OP_FID);
            return e;
        }
        0
    }

    /// El slot de la tabla de rutas para `path` (lo crea si es nuevo).
    fn slot(&mut self, path: &[u8]) -> u64 {
        let path = {
            // Normalizar: sin barras de borde.
            let mut p = path;
            while p.first() == Some(&b'/') {
                p = &p[1..];
            }
            while p.last() == Some(&b'/') {
                p = &p[..p.len() - 1];
            }
            p
        };
        if path.is_empty() {
            return 0;
        }
        for i in 1..NSLOTS {
            if self.plens[i] == path.len() && &self.paths[i][..path.len()] == path {
                return i as u64;
            }
        }
        // Reciclar solo slots sin fds vivos: la CICATRIZ del cap. 39 fue
        // exactamente esta vuelta — tcc tenia tcc.h abierto, dieciseis
        // includes despues su slot apuntaba a dlfcn.h, y la "EOF" en el
        // byte 8192 era el final de OTRO archivo.
        for _ in 0..NSLOTS {
            let i = self.next;
            self.next = if self.next + 1 >= NSLOTS { 1 } else { self.next + 1 };
            if self.refs[i] == 0 {
                self.paths[i][..path.len()].copy_from_slice(path);
                self.plens[i] = path.len();
                return i as u64;
            }
        }
        0 // tabla llena de retenidos: imposible con MAX_OF=64 < NSLOTS
    }

    fn path_of(&self, id: u64) -> Option<&[u8]> {
        let id = id as usize;
        if id == 0 {
            return Some(b"");
        }
        (id < NSLOTS && self.plens[id] > 0).then(|| &self.paths[id][..self.plens[id]])
    }

    /// Copia la ruta del slot `id` a un buffer propio: las operaciones
    /// necesitan &mut self mientras la usan.
    fn path_buf(&self, id: u64) -> Option<([u8; 32], usize)> {
        let p = self.path_of(id)?;
        let mut t = [0u8; 32];
        t[..p.len()].copy_from_slice(p);
        Some((t, p.len()))
    }

    /// Separa "docs/nota.txt" en ("docs", "nota.txt") para las
    /// operaciones que hablan con el directorio padre.
    fn split_parent(path: &[u8]) -> (&[u8], &[u8]) {
        match path.iter().rposition(|&b| b == b'/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => (b"", path),
        }
    }

    /// Resuelve el destino de un symlink contra la ruta del enlace:
    /// absoluto → desde la raíz del share; relativo → junto al enlace.
    /// Sin `..` en destinos — confesado como ejercicio.
    fn join(linkpath: &[u8], target: &[u8]) -> Option<([u8; 32], usize)> {
        let mut out = [0u8; 32];
        if target.first() == Some(&b'/') {
            let t = &target[1..];
            if t.len() > 32 {
                return None;
            }
            out[..t.len()].copy_from_slice(t);
            return Some((out, t.len()));
        }
        let (dir, _) = Ninep::split_parent(linkpath);
        let need = if dir.is_empty() { target.len() } else { dir.len() + 1 + target.len() };
        if need > 32 {
            return None;
        }
        let mut n = 0;
        if !dir.is_empty() {
            out[..dir.len()].copy_from_slice(dir);
            out[dir.len()] = b'/';
            n = dir.len() + 1;
        }
        out[n..n + target.len()].copy_from_slice(target);
        Some((out, need))
    }

    /// Olvida el slot de una ruta (tras rename o unlink, su id miente).
    fn forget(&mut self, path: &[u8]) {
        for i in 1..NSLOTS {
            if self.plens[i] == path.len() && &self.paths[i][..path.len()] == path {
                self.plens[i] = 0;
            }
        }
    }
}

#[no_mangle]
pub extern "C" fn umain(mmio_pa: u64, irq: u64) -> ! {
    let mut p9 = Ninep::init(mmio_pa, irq as u32);
    user::debug_print("[9p] montado el directorio del host\n");

    let mut msg = Message::new(0);
    // El stash de PATH_ARG (cap. 38): la primera ruta de una operación de
    // dos. Solo nos habla el VFS y es síncrono: con uno basta.
    let mut stash_buf = [0u8; 32];
    let mut stash_len = 0usize;
    loop {
        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        if from as u32 == FROM_KERNEL && msg.tag == TAG_NOTIFY {
            continue;
        }
        let from = from as u32;
        let mut reply = Message::new(0);
        reply.corr = msg.corr;

        match msg.tag {
            tag::LOOKUP => {
                let mut path = [0u8; 32];
                let mut plen = msg.get_bytes(&mut path);
                let nofollow = msg.data[0] & 1 != 0;
                reply.tag = tag::LOOKUP_R;
                // Twalk NO sigue symlinks (ni falta que hace): si el nodo
                // final resulta ser uno y nos pidieron seguirlo, se lee el
                // destino y se vuelve a caminar. Ocho saltos y ENOLOOP.
                let mut hops = 0;
                loop {
                    let r = p9.walk(&path[..plen], OP_FID);
                    if r < 0 {
                        reply.data[0] = r as u64;
                        break;
                    }
                    match p9.getattr(OP_FID) {
                        Ok((_, 2, _, _)) if !nofollow => {
                            if hops >= 8 {
                                reply.data[0] = (-40i64) as u64; // ELOOP
                                p9.clunk(OP_FID);
                                break;
                            }
                            let t = p9.readlink_of(OP_FID);
                            p9.clunk(OP_FID);
                            match t {
                                Ok((tgt, tlen)) => {
                                    match Ninep::join(&path[..plen], &tgt[..tlen]) {
                                        Some((np, nl)) => {
                                            path = np;
                                            plen = nl;
                                            hops += 1;
                                            continue;
                                        }
                                        None => reply.data[0] = (-36i64) as u64,
                                    }
                                }
                                Err(e) => reply.data[0] = e as u64,
                            }
                            break;
                        }
                        Ok((size, kind, mtime, atime)) => {
                            let id = p9.slot(&path[..plen]);
                            if msg.data[0] & 2 != 0 && id != 0 {
                                // bit de retencion (cap. 39): habra un fd
                                p9.refs[id as usize] =
                                    p9.refs[id as usize].saturating_add(1);
                            }
                            reply.data[0] = id;
                            reply.data[1] = size;
                            reply.data[2] = kind;
                            reply.data[3] = mtime; // stat los cuenta (cap. 42)
                            reply.data[4] = atime;
                        }
                        Err(e) => reply.data[0] = e as u64,
                    }
                    p9.clunk(OP_FID);
                    break;
                }
            }
            tag::FREAD => {
                let (id, off, max) = (msg.data[0], msg.data[1], msg.data[2] as usize);
                reply.tag = tag::FREAD_R;
                match p9.path_buf(id) {
                    Some((path, plen)) => {
                        let r = p9.open(&path[..plen], 0); // O_RDONLY
                        if r < 0 {
                            reply.data[0] = r as u64;
                        } else {
                            t_begin(T_READ);
                            w32(OP_FID);
                            w64(off);
                            w32(max.min(32) as u32);
                            if p9.rpc() == R_LERROR {
                                reply.data[0] = p9.lerror() as u64;
                            } else {
                                let n = r32(7) as usize;
                                let mut data = [0u8; 32];
                                for (i, b) in data[..n.min(32)].iter_mut().enumerate() {
                                    *b = r8(11 + i as u64);
                                }
                                reply.put_bytes(&data[..n.min(32)]);
                            }
                            p9.clunk(OP_FID);
                        }
                    }
                    None => reply.data[0] = (-9i64) as u64,
                }
            }
            tag::FREAD_BIG => {
                let (id, off, max) = (msg.data[0], msg.data[1], msg.data[2]);
                let gid = msg.data[3] as u32;
                reply.tag = tag::FREAD_BIG_R;
                reply.data[0] = (match p9.path_buf(id) {
                    Some((t, plen)) => {
                        let r = p9.open(&t[..plen], 0);
                        if r < 0 {
                            r
                        } else {
                            // Sorbos de hasta 4K del Tread directo al
                            // grant: del Mac al buffer del proceso con
                            // una sola copia intermedia (la nuestra).
                            let mut done = 0u64;
                            loop {
                                let want = (max - done).min(61440); // msize - cabeceras
                                if want == 0 {
                                    break;
                                }
                                t_begin(T_READ);
                                w32(OP_FID);
                                w64(off + done);
                                w32(want as u32);
                                if p9.rpc() == R_LERROR {
                                    break;
                                }
                                let n = r32(7) as u64;
                                if n == 0 {
                                    break;
                                }
                                if user::gcopy(from, gid, done, DMA_VA + OFF_RX + 11, n, true) < 0
                                {
                                    break;
                                }
                                done += n;
                                if n < want {
                                    break; // lectura corta: EOF
                                }
                            }
                            p9.clunk(OP_FID);
                            done as i64
                        }
                    }
                    None => -9,
                }) as u64;
            }
            tag::FREADDIR => {
                let (id, n) = (msg.data[0], msg.data[1] as usize);
                reply.tag = tag::FREADDIR_R;
                reply.put_bytes(&[]); // por defecto: no hay más
                if let Some((t, plen)) = p9.path_buf(id) {
                    if p9.open(&t[..plen], 0) == 0 {
                        // Rreaddir trae TANDAS de entradas; seguimos por
                        // el offset de la última hasta dar con la n-ésima.
                        let mut seen = 0usize;
                        let mut doff = 0u64;
                        'out: loop {
                            t_begin(T_READDIR);
                            w32(OP_FID);
                            w64(doff);
                            w32(4096);
                            if p9.rpc() == R_LERROR {
                                break;
                            }
                            let count = r32(7) as u64;
                            if count == 0 {
                                break; // directorio agotado
                            }
                            let mut p = 11u64;
                            while p < 11 + count {
                                // entrada: qid[13] offset[8] type[1] name[s]
                                let ty = r8(p + 21);
                                let nlen = r16(p + 22) as usize;
                                doff = r64(p + 13);
                                let mut name = [0u8; 32];
                                for i in 0..nlen.min(32) {
                                    name[i] = r8(p + 24 + i as u64);
                                }
                                p += 24 + nlen as u64;
                                let nm = &name[..nlen.min(32)];
                                if nm == b"." || nm == b".." {
                                    continue;
                                }
                                if seen == n {
                                    reply.put_bytes(nm);
                                    reply.data[0] = ty as u64; // ya es un DT_*
                                    break 'out;
                                }
                                seen += 1;
                            }
                        }
                        p9.clunk(OP_FID);
                    }
                }
            }
            tag::FWRITE => {
                // data[0]=id, corr=offset (data[1] la ocupa el payload).
                let id = msg.data[0];
                let off = msg.corr;
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = tag::FWRITE_R;
                reply.data[0] = (match p9.path_buf(id) {
                    Some((t, plen)) => {
                        let r = p9.open(&t[..plen], 1); // O_WRONLY
                        if r < 0 {
                            r
                        } else {
                            t_begin(T_WRITE);
                            w32(OP_FID);
                            w64(off);
                            w32(len as u32);
                            wbytes(&buf[..len]);
                            let r = if p9.rpc() == R_LERROR {
                                p9.lerror()
                            } else {
                                r32(7) as i64
                            };
                            p9.clunk(OP_FID);
                            r
                        }
                    }
                    None => -9,
                }) as u64;
            }
            tag::FWRITE_BIG => {
                let (id, off, len) = (msg.data[0], msg.data[1], msg.data[2]);
                let gid = msg.data[3] as u32;
                reply.tag = tag::FWRITE_BIG_R;
                reply.data[0] = (match p9.path_buf(id) {
                    Some((t, plen)) => {
                        let r = p9.open(&t[..plen], 1);
                        if r < 0 {
                            r
                        } else {
                            // Del grant a nuestro TX, en sorbos que quepan
                            // tras la cabecera del Twrite (23 bytes).
                            let mut done = 0u64;
                            while done < len {
                                let chunk = (len - done).min(61440); // msize - cabeceras
                                t_begin(T_WRITE);
                                w32(OP_FID);
                                w64(off + done);
                                w32(chunk as u32);
                                if user::gcopy(
                                    from,
                                    gid,
                                    done,
                                    DMA_VA + OFF_TX + unsafe { W },
                                    chunk,
                                    false,
                                ) < 0
                                {
                                    break;
                                }
                                unsafe { W += chunk };
                                if p9.rpc() == R_LERROR {
                                    break;
                                }
                                done += r32(7) as u64;
                            }
                            p9.clunk(OP_FID);
                            if done == len {
                                done as i64
                            } else {
                                -5
                            }
                        }
                    }
                    None => -9,
                }) as u64;
            }
            tag::FUTIME => {
                // Tiempos (cap. 42): MAX,MAX = consulta; si no, Tsetattr
                // con ATIME_SET|MTIME_SET — y el host los hace de verdad.
                reply.tag = tag::FUTIME_R;
                let (at, mt) = (msg.data[1], msg.data[2]);
                reply.data[0] = (match p9.path_buf(msg.data[0]) {
                    Some((t, plen)) => {
                        let r = p9.walk(&t[..plen], OP_FID);
                        if r < 0 {
                            r
                        } else if at == u64::MAX && mt == u64::MAX {
                            let r = match p9.getattr(OP_FID) {
                                Ok((_, _, mtime, atime)) => {
                                    reply.data[1] = atime;
                                    reply.data[2] = mtime;
                                    0
                                }
                                Err(e) => e,
                            };
                            p9.clunk(OP_FID);
                            r
                        } else {
                            t_begin(T_SETATTR);
                            w32(OP_FID);
                            // valid: ATIME(16)|MTIME(32)|ATIME_SET(128)|
                            // MTIME_SET(256) — solo los que no sean MAX.
                            let mut valid = 0u32;
                            if at != u64::MAX {
                                valid |= 16 | 128;
                            }
                            if mt != u64::MAX {
                                valid |= 32 | 256;
                            }
                            w32(valid);
                            w32(0); // mode
                            w32(0); // uid
                            w32(0); // gid
                            w64(0); // size
                            w64(if at == u64::MAX { 0 } else { at }); // atime_sec
                            w64(0); // atime_nsec
                            w64(if mt == u64::MAX { 0 } else { mt }); // mtime_sec
                            w64(0); // mtime_nsec
                            let r = if p9.rpc() == R_LERROR { p9.lerror() } else { 0 };
                            p9.clunk(OP_FID);
                            r
                        }
                    }
                    None => -9,
                }) as u64;
            }
            tag::FTRUNC => {
                reply.tag = tag::FTRUNC_R;
                reply.data[0] = (match p9.path_buf(msg.data[0]) {
                    Some((t, plen)) => {
                        let r = p9.walk(&t[..plen], OP_FID);
                        if r < 0 {
                            r
                        } else {
                            t_begin(T_SETATTR);
                            w32(OP_FID);
                            w32(0x8); // valid: SIZE
                            w32(0); // mode
                            w32(0); // uid
                            w32(0); // gid
                            w64(msg.data[1]); // size: 0 al abrir, o ftruncate
                            w64(0);
                            w64(0); // atime
                            w64(0);
                            w64(0); // mtime
                            let r = if p9.rpc() == R_LERROR { p9.lerror() } else { 0 };
                            p9.clunk(OP_FID);
                            r
                        }
                    }
                    None => -9,
                }) as u64;
            }
            tag::FCREATE => {
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = tag::FCREATE_R;
                let (dir, name) = Ninep::split_parent(&buf[..len]);
                let r = p9.walk(dir, OP_FID);
                if r < 0 {
                    reply.data[0] = r as u64;
                } else {
                    t_begin(T_LCREATE);
                    w32(OP_FID);
                    wstr(name);
                    w32(0x241); // O_WRONLY | O_CREAT | O_TRUNC
                    w32(0o644);
                    w32(0); // gid
                    if p9.rpc() == R_LERROR {
                        reply.data[0] = p9.lerror() as u64;
                    } else {
                        let id = p9.slot(&buf[..len]);
                        if id != 0 {
                            // un create siempre acaba en un fd: retener
                            p9.refs[id as usize] =
                                p9.refs[id as usize].saturating_add(1);
                        }
                        reply.data[0] = id;
                        reply.data[1] = 0; // tamaño
                        reply.data[2] = 0; // no es directorio
                    }
                    p9.clunk(OP_FID);
                }
            }
            tag::FUNLINK | tag::FMKDIR => {
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = msg.tag + 1;
                let (dir, name) = Ninep::split_parent(&buf[..len]);
                let r = p9.walk(dir, OP_FID);
                reply.data[0] = (if r < 0 {
                    r
                } else {
                    if msg.tag == tag::FUNLINK {
                        t_begin(T_UNLINKAT);
                        w32(OP_FID);
                        wstr(name);
                        // AT_REMOVEDIR: rmdir y unlink comparten verbo 9P.
                        w32(if msg.data[0] & 1 != 0 { 0x200 } else { 0 });
                    } else {
                        t_begin(T_MKDIR);
                        w32(OP_FID);
                        wstr(name);
                        w32(0o755);
                        w32(0); // gid
                    }
                    let r = if p9.rpc() == R_LERROR { p9.lerror() } else { 0 };
                    p9.clunk(OP_FID);
                    r
                }) as u64;
            }
            tag::FFORGET => {
                reply.tag = tag::FFORGET_R;
                let id = msg.data[0] as usize;
                if id > 0 && id < NSLOTS {
                    p9.refs[id] = p9.refs[id].saturating_sub(1);
                }
                reply.data[0] = 0;
            }

            // ---- la ventanilla POSIX completa (cap. 38) ------------------
            tag::PATH_ARG => {
                reply.tag = tag::PATH_ARG_R;
                stash_len = msg.get_bytes(&mut stash_buf);
                reply.data[0] = 0;
            }

            tag::FRENAME => {
                reply.tag = tag::FRENAME_R;
                let mut newp = [0u8; 32];
                let nlen = msg.get_bytes(&mut newp);
                let old = stash_buf;
                let olen = stash_len;
                let (odir, oname) = Ninep::split_parent(&old[..olen]);
                let (ndir, nname) = Ninep::split_parent(&newp[..nlen]);
                reply.data[0] = (|| -> i64 {
                    let r = p9.walk(odir, OP_FID);
                    if r < 0 {
                        return r;
                    }
                    let r = p9.walk(ndir, OP_FID2);
                    if r < 0 {
                        p9.clunk(OP_FID);
                        return r;
                    }
                    t_begin(T_RENAMEAT);
                    w32(OP_FID);
                    wstr(oname);
                    w32(OP_FID2);
                    wstr(nname);
                    let r = if p9.rpc() == R_LERROR { p9.lerror() } else { 0 };
                    p9.clunk(OP_FID);
                    p9.clunk(OP_FID2);
                    if r == 0 {
                        // los ids viejos ya mienten: a olvidarlos
                        let (ob, ol) = (old, olen);
                        p9.forget(&ob[..ol]);
                        p9.forget(&newp[..nlen]);
                    }
                    r
                })() as u64;
            }

            tag::FSYMLINK => {
                reply.tag = tag::FSYMLINK_R;
                // stash = ruta del enlace; bytes = destino, tal cual.
                let mut target = [0u8; 32];
                let tlen = msg.get_bytes(&mut target);
                let link = stash_buf;
                let llen = stash_len;
                let (dir, name) = Ninep::split_parent(&link[..llen]);
                reply.data[0] = (|| -> i64 {
                    let r = p9.walk(dir, OP_FID);
                    if r < 0 {
                        return r;
                    }
                    t_begin(T_SYMLINK);
                    w32(OP_FID);
                    wstr(name);
                    wstr(&target[..tlen]);
                    w32(0); // gid
                    let r = if p9.rpc() == R_LERROR { p9.lerror() } else { 0 };
                    p9.clunk(OP_FID);
                    r
                })() as u64;
            }

            tag::FREADLINK => {
                reply.tag = tag::FREADLINK_R;
                let mut path = [0u8; 32];
                let len = msg.get_bytes(&mut path);
                // Twalk no sigue symlinks: el fid queda EN el enlace. Justo
                // lo que readlink necesita.
                let r = p9.walk(&path[..len], OP_FID);
                if r < 0 {
                    reply.data[0] = r as u64;
                } else {
                    match p9.readlink_of(OP_FID) {
                        Ok((t, n)) => {
                            reply.put_bytes(&t[..n]);
                            reply.data[0] = n as u64;
                        }
                        Err(e) => reply.data[0] = e as u64,
                    }
                    p9.clunk(OP_FID);
                }
            }

            tag::FLINK => {
                reply.tag = tag::FLINK_R;
                let mut newp = [0u8; 32];
                let nlen = msg.get_bytes(&mut newp);
                let old = stash_buf;
                let olen = stash_len;
                let (ndir, nname) = Ninep::split_parent(&newp[..nlen]);
                reply.data[0] = (|| -> i64 {
                    let r = p9.walk(&old[..olen], OP_FID2); // el archivo
                    if r < 0 {
                        return r;
                    }
                    let r = p9.walk(ndir, OP_FID); // el directorio destino
                    if r < 0 {
                        p9.clunk(OP_FID2);
                        return r;
                    }
                    t_begin(T_LINK);
                    w32(OP_FID);
                    w32(OP_FID2);
                    wstr(nname);
                    let r = if p9.rpc() == R_LERROR { p9.lerror() } else { 0 };
                    p9.clunk(OP_FID);
                    p9.clunk(OP_FID2);
                    r
                })() as u64;
            }

            _ => continue,
        }
        user::send(from, &reply);
    }
}
