//! El agente rng: driver virtio-rng — el dispositivo más simple de todo
//! el catálogo VirtIO, y por eso el primer driver que debería escribir
//! cualquier lector de este libro.
//!
//! Todo el "protocolo" es: pones un buffer vacío en la cola, el host lo
//! devuelve lleno de entropía de verdad (la del Mac que corre QEMU). No
//! hay cabeceras, no hay comandos, no hay estados. Una cola, un
//! descriptor, un flag.
//!
//! Protocolo hacia arriba: RNG_GET {data[0]=n ≤32} → RNG_R bytes inline.

#![no_std]
#![no_main]

use core::sync::atomic::{fence, Ordering};
use kos_abi::{tag, user, Message, ANY, FROM_KERNEL, TAG_NOTIFY};

const MMIO: u64 = 0x2000_0000;
const DMA_VA: u64 = 0x3000_0000;
const QSIZE: usize = 8;

// Registros virtio-mmio (versión legacy = 1), los mismos del cap. 10.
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

// Layout DMA (2 páginas): desc[8] @ 0 · avail @ 128 · used @ 4096
// (su página propia, por QUEUE_ALIGN) · buffer de entropía @ 4608.
const OFF_DESC: u64 = 0;
const OFF_AVAIL: u64 = 128;
const OFF_USED: u64 = 4096;
const OFF_DATA: u64 = 4096 + 512;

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

struct Rng {
    dma_pa: u64,
    irq: u32,
    avail_idx: u16,
    last_used: u16,
}

impl Rng {
    fn init(mmio_pa: u64, irq: u32) -> Rng {
        user::map_phys(mmio_pa & !0xfff, MMIO, 0x1000);
        unsafe { REG_BASE = MMIO + (mmio_pa & 0xfff) };
        assert!(reg_read(MAGIC) == 0x7472_6976, "no es virtio");
        assert!(reg_read(DEVICE_ID) == 4, "no es un virtio-rng");
        assert!(reg_read(VERSION) == 1, "transporte no-legacy: no soportado");

        let dma_pa = user::alloc_dma(DMA_VA, 2 * 4096);
        assert!(dma_pa > 0, "sin memoria DMA");
        let dma_pa = dma_pa as u64;

        reg_write(STATUS, 0); // reset
        reg_write(STATUS, ST_ACK);
        reg_write(STATUS, ST_ACK | ST_DRIVER);
        reg_write(GUEST_PAGE_SIZE, 4096);
        reg_write(QUEUE_SEL, 0); // la única cola: requestq
        assert!(reg_read(QUEUE_NUM_MAX) as usize >= QSIZE, "cola muy corta");
        reg_write(QUEUE_NUM, QSIZE as u32);
        reg_write(QUEUE_ALIGN, 4096);
        reg_write(QUEUE_PFN, (dma_pa >> 12) as u32);
        reg_write(STATUS, ST_ACK | ST_DRIVER | ST_DRIVER_OK);

        user::irq_subscribe(irq);
        Rng { dma_pa, irq, avail_idx: 0, last_used: 0 }
    }

    /// Pide hasta `n` bytes de entropía. Devuelve cuántos dio el host
    /// (puede ser menos: el pozo de entropía no promete caudal).
    fn fill(&mut self, n: u64) -> u64 {
        // UN descriptor: el buffer, device-writable. Eso es todo el driver.
        dma_write::<u64>(OFF_DESC, self.dma_pa + OFF_DATA);
        dma_write::<u32>(OFF_DESC + 8, n as u32);
        dma_write::<u16>(OFF_DESC + 12, 2); // WRITE: lo llena el dispositivo
        dma_write::<u16>(OFF_DESC + 14, 0);

        dma_write::<u16>(OFF_AVAIL + 4 + (self.avail_idx as u64 % QSIZE as u64) * 2, 0);
        fence(Ordering::SeqCst);
        self.avail_idx = self.avail_idx.wrapping_add(1);
        dma_write::<u16>(OFF_AVAIL + 2, self.avail_idx);
        fence(Ordering::SeqCst);
        reg_write(QUEUE_NOTIFY, 0);

        let mut msg = Message::new(0);
        while dma_read::<u16>(OFF_USED + 2) == self.last_used {
            // La regla del cap. 32: a la frontera del hardware no se va
            // sin despertador. Si la IRQ se pierde, sondeo lento.
            user::timer_set(5);
            user::receive(FROM_KERNEL as u64, &mut msg);
        }
        self.last_used = dma_read::<u16>(OFF_USED + 2);
        reg_write(INT_ACK, reg_read(INT_STATUS));
        user::irq_ack(self.irq);
        fence(Ordering::SeqCst);

        // El elemento used dice cuántos bytes escribió de verdad.
        let slot = (self.last_used.wrapping_sub(1) as u64 % QSIZE as u64) * 8;
        let written: u32 = dma_read(OFF_USED + 4 + slot + 4);
        (written as u64).min(n)
    }
}

#[no_mangle]
pub extern "C" fn umain(mmio_pa: u64, irq: u64) -> ! {
    let mut rng = Rng::init(mmio_pa, irq as u32);
    user::debug_print("[rng] virtio-rng listo\n");

    let mut msg = Message::new(0);
    loop {
        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        if from as u32 == FROM_KERNEL && msg.tag == TAG_NOTIFY {
            continue; // IRQ rezagada ya atendida en fill()
        }
        if msg.tag == tag::RNG_GET {
            let want = msg.data[0].min(32);
            let got = rng.fill(want.max(1));
            let mut bytes = [0u8; 32];
            for (i, b) in bytes[..got as usize].iter_mut().enumerate() {
                *b = dma_read::<u8>(OFF_DATA + i as u64);
            }
            let mut reply = Message::new(tag::RNG_R);
            reply.corr = msg.corr;
            reply.put_bytes(&bytes[..got as usize]);
            user::send(from as u32, &reply);
        }
    }
}
