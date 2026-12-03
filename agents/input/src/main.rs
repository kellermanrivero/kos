//! El agente input: driver virtio-input (teclado).
//!
//! Al revés que el disco o el rng, aquí el dispositivo habla PRIMERO:
//! el driver deja buffers vacíos aparcados en la cola de eventos y el
//! host los va llenando cuando el humano teclea. Cada evento son 8
//! bytes estilo evdev: {type:u16, code:u16, value:u32} — el mismo
//! vocabulario que Linux lleva usando desde 1999.
//!
//! virtio-input es "modern-only" en la especificación: no existía en
//! los tiempos del transporte legacy. Este driver habla los dos
//! dialectos del mmio (v1 con QUEUE_PFN, v2 con QUEUE_READY) y usa el
//! que el dispositivo anuncie.
//!
//! Protocolo hacia arriba: INPUT_NEXT → INPUT_EV_R (aparca si no hay
//! eventos; un solo cliente aparcado a la vez).

#![no_std]
#![no_main]

use core::sync::atomic::{fence, Ordering};
use kos_abi::{tag, user, Message, ANY, FROM_KERNEL, TAG_NOTIFY};

const MMIO: u64 = 0x2000_0000;
const DMA_VA: u64 = 0x3000_0000;
const QSIZE: usize = 16;

// Registros virtio-mmio comunes a ambas versiones.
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
// Solo legacy (v1):
const GUEST_PAGE_SIZE: u64 = 0x28;
const QUEUE_ALIGN: u64 = 0x3c;
const QUEUE_PFN: u64 = 0x40;
// Solo modern (v2):
const QUEUE_READY: u64 = 0x44;
const QUEUE_DESC_LO: u64 = 0x80;
const QUEUE_DESC_HI: u64 = 0x84;
const QUEUE_AVAIL_LO: u64 = 0x90;
const QUEUE_AVAIL_HI: u64 = 0x94;
const QUEUE_USED_LO: u64 = 0xa0;
const QUEUE_USED_HI: u64 = 0xa4;
// Config de virtio-input (en 0x100): select/subsel + payload.
const CFG_SELECT: u64 = 0x100;
const CFG_SUBSEL: u64 = 0x101;
const CFG_SIZE: u64 = 0x102;
const CFG_DATA: u64 = 0x108;

const ST_ACK: u32 = 1;
const ST_DRIVER: u32 = 2;
const ST_DRIVER_OK: u32 = 4;
const ST_FEATURES_OK: u32 = 8;

// Layout DMA (2 páginas): desc[16] @ 0 · avail @ 256 · used @ 4096 ·
// eventos de 8 bytes @ 4608 (16 × 8 = 128 bytes).
const OFF_DESC: u64 = 0;
const OFF_AVAIL: u64 = 256;
const OFF_USED: u64 = 4096;
const OFF_EV: u64 = 4608;

static mut REG_BASE: u64 = MMIO;

fn reg_read(off: u64) -> u32 {
    unsafe { core::ptr::read_volatile((REG_BASE + off) as *const u32) }
}
fn reg_write(off: u64, v: u32) {
    unsafe { core::ptr::write_volatile((REG_BASE + off) as *mut u32, v) }
}
fn reg_write8(off: u64, v: u8) {
    unsafe { core::ptr::write_volatile((REG_BASE + off) as *mut u8, v) }
}
fn reg_read8(off: u64) -> u8 {
    unsafe { core::ptr::read_volatile((REG_BASE + off) as *const u8) }
}
fn dma_write<T>(off: u64, v: T) {
    unsafe { core::ptr::write_volatile((DMA_VA + off) as *mut T, v) }
}
fn dma_read<T: Copy>(off: u64) -> T {
    unsafe { core::ptr::read_volatile((DMA_VA + off) as *const T) }
}

struct Input {
    irq: u32,
    avail_idx: u16,
    last_used: u16,
    // Cola interna de eventos ya cosechados (type<<48|code<<32|value).
    ring: [u64; 64],
    head: usize,
    len: usize,
    // El cliente aparcado esperando INPUT_NEXT (from, corr).
    pending: Option<(u32, u64)>,
}

impl Input {
    fn init(mmio_pa: u64, irq: u32) -> Input {
        user::map_phys(mmio_pa & !0xfff, MMIO, 0x1000);
        unsafe { REG_BASE = MMIO + (mmio_pa & 0xfff) };
        assert!(reg_read(MAGIC) == 0x7472_6976, "no es virtio");
        assert!(reg_read(DEVICE_ID) == 18, "no es un virtio-input");
        let version = reg_read(VERSION);

        let dma_pa = user::alloc_dma(DMA_VA, 2 * 4096);
        assert!(dma_pa > 0, "sin memoria DMA");
        let dma_pa = dma_pa as u64;

        reg_write(STATUS, 0); // reset
        reg_write(STATUS, ST_ACK);
        reg_write(STATUS, ST_ACK | ST_DRIVER);

        if version == 2 {
            // Transporte modern: negociar features (VERSION_1, bit 32).
            reg_write(DEV_FEAT_SEL, 1);
            reg_write(DRV_FEAT_SEL, 1);
            reg_write(DRV_FEAT, 1); // VERSION_1
            reg_write(DRV_FEAT_SEL, 0);
            reg_write(DRV_FEAT, 0);
            reg_write(STATUS, ST_ACK | ST_DRIVER | ST_FEATURES_OK);
            assert!(
                reg_read(STATUS) & ST_FEATURES_OK != 0,
                "el dispositivo rechazó las features"
            );
            reg_write(QUEUE_SEL, 0); // eventq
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
            // Transporte legacy (v1): la liturgia del cap. 10.
            reg_write(GUEST_PAGE_SIZE, 4096);
            reg_write(QUEUE_SEL, 0);
            assert!(reg_read(QUEUE_NUM_MAX) as usize >= QSIZE, "cola muy corta");
            reg_write(QUEUE_NUM, QSIZE as u32);
            reg_write(QUEUE_ALIGN, 4096);
            reg_write(QUEUE_PFN, (dma_pa >> 12) as u32);
        }
        reg_write(STATUS, reg_read(STATUS) | ST_DRIVER_OK);

        // ¿Quién eres? La config de virtio-input se pregunta por
        // select/subsel: select=1 (ID_NAME) deja el nombre en data.
        reg_write8(CFG_SELECT, 1);
        reg_write8(CFG_SUBSEL, 0);
        let n = (reg_read8(CFG_SIZE) as usize).min(32);
        let mut name = [0u8; 32];
        for (i, b) in name[..n].iter_mut().enumerate() {
            *b = reg_read8(CFG_DATA + i as u64);
        }
        user::debug_print("[input] ");
        user::debug_print(core::str::from_utf8(&name[..n]).unwrap_or("?"));
        user::debug_print(if version == 2 { " (modern)\n" } else { " (legacy)\n" });

        let mut inp = Input {
            irq,
            avail_idx: 0,
            last_used: 0,
            ring: [0; 64],
            head: 0,
            len: 0,
            pending: None,
        };
        // Sembrar la cola: TODOS los buffers aparcados desde el minuto
        // uno. El teclado no espera a que se lo pidan.
        for i in 0..QSIZE {
            inp.post(i as u16, dma_pa);
        }
        fence(Ordering::SeqCst);
        dma_write::<u16>(OFF_AVAIL + 2, inp.avail_idx);
        fence(Ordering::SeqCst);
        reg_write(QUEUE_NOTIFY, 0);

        user::irq_subscribe(irq);
        inp
    }

    /// Deja el buffer `i` (8 bytes, device-writable) a disposición del
    /// dispositivo. No publica avail_idx: eso lo hace el llamador.
    fn post(&mut self, i: u16, dma_pa: u64) {
        let base = OFF_DESC + i as u64 * 16;
        dma_write::<u64>(base, dma_pa + OFF_EV + i as u64 * 8);
        dma_write::<u32>(base + 8, 8);
        dma_write::<u16>(base + 12, 2); // WRITE
        dma_write::<u16>(base + 14, 0);
        dma_write::<u16>(OFF_AVAIL + 4 + (self.avail_idx as u64 % QSIZE as u64) * 2, i);
        self.avail_idx = self.avail_idx.wrapping_add(1);
    }

    /// Cosecha el anillo used: cada elemento es un evento de 8 bytes.
    /// Devuelve cuántos eventos nuevos guardó.
    fn drain(&mut self, dma_pa: u64) -> usize {
        let mut got = 0;
        let used_idx: u16 = dma_read(OFF_USED + 2);
        while self.last_used != used_idx {
            let slot = (self.last_used as u64 % QSIZE as u64) * 8;
            let id: u32 = dma_read(OFF_USED + 4 + slot);
            let ev_off = OFF_EV + id as u64 * 8;
            let ty: u16 = dma_read(ev_off);
            let code: u16 = dma_read(ev_off + 2);
            let value: u32 = dma_read(ev_off + 4);
            if self.len < 64 {
                let packed = (ty as u64) << 48 | (code as u64) << 32 | value as u64;
                self.ring[(self.head + self.len) % 64] = packed;
                self.len += 1;
            }
            self.post(id as u16, dma_pa); // el buffer vuelve a la cola
            self.last_used = self.last_used.wrapping_add(1);
            got += 1;
        }
        if got > 0 {
            fence(Ordering::SeqCst);
            dma_write::<u16>(OFF_AVAIL + 2, self.avail_idx);
            fence(Ordering::SeqCst);
            reg_write(QUEUE_NOTIFY, 0);
        }
        reg_write(INT_ACK, reg_read(INT_STATUS));
        user::irq_ack(self.irq);
        got
    }

    fn pop(&mut self) -> Option<u64> {
        if self.len == 0 {
            return None;
        }
        let ev = self.ring[self.head];
        self.head = (self.head + 1) % 64;
        self.len -= 1;
        Some(ev)
    }
}

fn reply_event(to: u32, corr: u64, ev: u64) {
    let mut reply = Message::new(tag::INPUT_EV_R);
    reply.corr = corr;
    reply.data[0] = ev;
    user::send(to, &reply);
}

#[no_mangle]
pub extern "C" fn umain(mmio_pa: u64, irq: u64) -> ! {
    let mut inp = Input::init(mmio_pa, irq as u32);
    let dma_pa = {
        // alloc_dma ya corrió en init; recuperar la física del primer
        // descriptor publicado (addr - OFF_EV) evita guardarla dos veces.
        let first: u64 = dma_read(OFF_DESC);
        first - OFF_EV
    };

    let mut msg = Message::new(0);
    loop {
        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        if from as u32 == FROM_KERNEL && msg.tag == TAG_NOTIFY {
            // Tecleo: cosechar, y si había un cliente aparcado, servirle.
            inp.drain(dma_pa);
            if let Some((to, corr)) = inp.pending {
                if let Some(ev) = inp.pop() {
                    inp.pending = None;
                    reply_event(to, corr, ev);
                }
            }
            continue;
        }
        if msg.tag == tag::INPUT_NEXT {
            inp.drain(dma_pa); // por si la notificación se fundió (cap. 17)
            match inp.pop() {
                Some(ev) => reply_event(from as u32, msg.corr, ev),
                None => {
                    // Aparcar al cliente. Si ya había uno, el nuevo gana
                    // (el viejo probablemente murió con ^C).
                    inp.pending = Some((from as u32, msg.corr));
                }
            }
        }
    }
}
