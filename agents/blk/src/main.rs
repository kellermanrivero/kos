//! El agente blk: driver virtio-blk (transporte virtio-mmio legacy).
//!
//! VirtIO es el contrato entre huésped e hipervisor: en vez de fingir un
//! controlador SATA de los 90, QEMU expone colas de anillos en memoria
//! compartida. El driver escribe descriptores que apuntan a buffers
//! FÍSICOS (de ahí alloc_dma), avisa con un registro, y el dispositivo
//! contesta por el anillo "used" y una interrupción — que aquí, como
//! todo, llega como mensaje.
//!
//! Protocolo hacia arriba (ext2): BLK_READ {offset absoluto, len ≤32} →
//! bytes inline. Un cache de un sector hace barato el acceso secuencial.

#![no_std]
#![no_main]

use core::sync::atomic::{fence, Ordering};
use kos_abi::{tag, user, Message, ANY, FROM_KERNEL, TAG_NOTIFY};

const MMIO: u64 = 0x2000_0000;
const DMA_VA: u64 = 0x3000_0000;
const QSIZE: usize = 8;
const SECTOR: usize = 512;

// Registros virtio-mmio (versión legacy = 1).
const MAGIC: u64 = 0x00;
const VERSION: u64 = 0x04;
const DEVICE_ID: u64 = 0x08;
const GUEST_PAGE_SIZE: u64 = 0x28;
const QUEUE_SEL: u64 = 0x30;
const QUEUE_NUM_MAX: u64 = 0x34;
const QUEUE_NUM: u64 = 0x38;
const QUEUE_ALIGN: u64 = 0x3c;
const QUEUE_PFN: u64 = 0x40;
const QUEUE_NOTIFY: u64 = 0x50;
const INT_STATUS: u64 = 0x60;
const INT_ACK: u64 = 0x64;
const STATUS: u64 = 0x70;

const ST_ACK: u32 = 1;
const ST_DRIVER: u32 = 2;
const ST_DRIVER_OK: u32 = 4;

// Layout de la región DMA (3 páginas):
//   desc[8] @ 0 · avail @ 128 · used @ 4096 · header @ 8192 ·
//   data @ 8208 · status @ 8720
const OFF_DESC: u64 = 0;
const OFF_AVAIL: u64 = 128;
const OFF_USED: u64 = 4096;
const OFF_HDR: u64 = 8192;
const OFF_DATA: u64 = 8208;
const OFF_STATUS: u64 = 8720;

/// Los slots virtio-mmio van cada 0x200 bytes: el nuestro rara vez cae a
/// principio de página. Se mapea la página y se recuerda el offset.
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

struct Blk {
    dma_pa: u64,
    irq: u32,
    avail_idx: u16,
    last_used: u16,
    cached_lba: u64,
}

impl Blk {
    fn init(mmio_pa: u64, irq: u32) -> Blk {
        user::map_phys(mmio_pa & !0xfff, MMIO, 0x1000);
        unsafe { REG_BASE = MMIO + (mmio_pa & 0xfff) };
        assert!(reg_read(MAGIC) == 0x7472_6976, "no es virtio");
        assert!(reg_read(DEVICE_ID) == 2, "no es un disco");
        let version = reg_read(VERSION);
        assert!(version == 1, "transporte no-legacy: no soportado");

        let dma_pa = user::alloc_dma(DMA_VA, 3 * 4096);
        assert!(dma_pa > 0, "sin memoria DMA");
        let dma_pa = dma_pa as u64;

        reg_write(STATUS, 0); // reset
        reg_write(STATUS, ST_ACK);
        reg_write(STATUS, ST_ACK | ST_DRIVER);
        reg_write(GUEST_PAGE_SIZE, 4096);
        reg_write(QUEUE_SEL, 0);
        assert!(reg_read(QUEUE_NUM_MAX) as usize >= QSIZE, "cola muy corta");
        reg_write(QUEUE_NUM, QSIZE as u32);
        reg_write(QUEUE_ALIGN, 4096);
        reg_write(QUEUE_PFN, (dma_pa >> 12) as u32);
        reg_write(STATUS, ST_ACK | ST_DRIVER | ST_DRIVER_OK);

        user::irq_subscribe(irq);
        Blk { dma_pa, irq, avail_idx: 0, last_used: 0, cached_lba: u64::MAX }
    }

    /// Una petición virtio completa (leer o escribir el sector `lba`
    /// desde/hacia el buffer de datos DMA) y la espera de su used.
    fn transfer(&mut self, lba: u64, write: bool) -> bool {
        // Cabecera: type = VIRTIO_BLK_T_IN (0, leer) / T_OUT (1, escribir).
        dma_write::<u32>(OFF_HDR, write as u32);
        dma_write::<u32>(OFF_HDR + 4, 0);
        dma_write::<u64>(OFF_HDR + 8, lba);
        dma_write::<u8>(OFF_STATUS, 0xff);

        // Tres descriptores encadenados: header → datos → status.
        // En una lectura el DISPOSITIVO escribe los datos (flag WRITE);
        // en una escritura los lee — el flag desaparece. Simetría pura.
        let d = |i: u64, addr: u64, len: u32, flags: u16, next: u16| {
            let base = OFF_DESC + i * 16;
            dma_write::<u64>(base, addr);
            dma_write::<u32>(base + 8, len);
            dma_write::<u16>(base + 12, flags);
            dma_write::<u16>(base + 14, next);
        };
        d(0, self.dma_pa + OFF_HDR, 16, 1, 1); // NEXT
        let data_flags = if write { 1 } else { 1 | 2 }; // NEXT (| WRITE al leer)
        d(1, self.dma_pa + OFF_DATA, SECTOR as u32, data_flags, 2);
        d(2, self.dma_pa + OFF_STATUS, 1, 2, 0); // WRITE

        // Publicar en el anillo avail y avisar.
        dma_write::<u16>(OFF_AVAIL + 4 + (self.avail_idx as u64 % QSIZE as u64) * 2, 0);
        fence(Ordering::SeqCst);
        self.avail_idx = self.avail_idx.wrapping_add(1);
        dma_write::<u16>(OFF_AVAIL + 2, self.avail_idx);
        fence(Ordering::SeqCst);
        reg_write(QUEUE_NOTIFY, 0);

        // Esperar la respuesta: el anillo used avanza y la IRQ (como
        // mensaje del kernel) nos despierta si hizo falta dormir.
        let mut msg = Message::new(0);
        while dma_read::<u16>(OFF_USED + 2) == self.last_used {
            user::receive(FROM_KERNEL as u64, &mut msg);
        }
        self.last_used = dma_read::<u16>(OFF_USED + 2);
        reg_write(INT_ACK, reg_read(INT_STATUS));
        user::irq_ack(self.irq);
        fence(Ordering::SeqCst);

        let ok = dma_read::<u8>(OFF_STATUS) == 0;
        self.cached_lba = if ok { lba } else { u64::MAX };
        ok
    }

    /// Lee el sector `lba` al buffer DMA (y lo deja cacheado).
    fn read_sector(&mut self, lba: u64) -> bool {
        if self.cached_lba == lba {
            return true;
        }
        self.transfer(lba, false)
    }

    /// Escribe el buffer DMA al sector `lba` (queda cacheado tal cual).
    fn write_sector(&mut self, lba: u64) -> bool {
        self.transfer(lba, true)
    }
}

#[no_mangle]
pub extern "C" fn umain(mmio_pa: u64, irq: u64) -> ! {
    let mut blk = Blk::init(mmio_pa, irq as u32);
    user::debug_print("[blk] virtio-blk listo\n");

    let mut msg = Message::new(0);
    loop {
        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        if from as u32 == FROM_KERNEL && msg.tag == TAG_NOTIFY {
            continue; // IRQ rezagada ya atendida en read_sector
        }
        // El camino grande (cap. 15): sector a sector del buffer DMA
        // directo al grant — que, tras la cadena proceso→VFS→ext2→blk,
        // es el buffer del read() original, a tres dominios de aquí.
        if msg.tag == tag::BLK_READ_BIG {
            let (off, len, gid, goff) =
                (msg.data[0], msg.data[1], msg.data[2] as u32, msg.data[3]);
            let mut reply = Message::new(tag::BLK_READ_BIG_R);
            reply.corr = msg.corr;
            let mut done = 0u64;
            while done < len {
                let pos = off + done;
                let (lba, in_sec) = (pos / SECTOR as u64, pos % SECTOR as u64);
                let n = (SECTOR as u64 - in_sec).min(len - done);
                if !blk.read_sector(lba) {
                    break;
                }
                if user::gcopy(from as u32, gid, goff + done, DMA_VA + OFF_DATA + in_sec, n, true)
                    < 0
                {
                    break;
                }
                done += n;
            }
            reply.data[0] = if done == 0 { (-5i64) as u64 } else { done };
            user::send(from as u32, &reply);
            continue;
        }
        // Escritura (cap. 21): sectores enteros desde el grant del ext2.
        if msg.tag == tag::BLK_WRITE_BIG {
            let (off, len, gid, goff) =
                (msg.data[0], msg.data[1], msg.data[2] as u32, msg.data[3]);
            let mut reply = Message::new(tag::BLK_WRITE_BIG_R);
            reply.corr = msg.corr;
            let mut done = 0u64;
            let aligned = off % SECTOR as u64 == 0 && len % SECTOR as u64 == 0;
            while aligned && done < len {
                let lba = (off + done) / SECTOR as u64;
                // Traer los 512 bytes del grant al buffer DMA y al disco.
                if user::gcopy(from as u32, gid, goff + done, DMA_VA + OFF_DATA, SECTOR as u64, false) < 0 {
                    break;
                }
                if !blk.write_sector(lba) {
                    break;
                }
                done += SECTOR as u64;
            }
            reply.data[0] = if done == len && aligned { done } else { (-5i64) as u64 };
            user::send(from as u32, &reply);
            continue;
        }
        if msg.tag != tag::BLK_READ {
            continue;
        }
        let off = msg.data[0];
        let len = (msg.data[1] as usize).min(32);
        let lba = off / SECTOR as u64;
        let in_sec = (off % SECTOR as u64) as usize;
        let n = len.min(SECTOR - in_sec);

        let mut reply = Message::new(tag::BLK_READ_R);
        reply.corr = msg.corr;
        if blk.read_sector(lba) {
            let mut buf = [0u8; 32];
            for (i, b) in buf[..n].iter_mut().enumerate() {
                *b = dma_read::<u8>(OFF_DATA + (in_sec + i) as u64);
            }
            reply.put_bytes(&buf[..n]);
        } else {
            reply.data[0] = (-5i64) as u64; // -EIO
        }
        user::send(from as u32, &reply);
    }
}
