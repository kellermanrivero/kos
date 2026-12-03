//! El agente gpu: driver virtio-gpu (2D) — K OS estrena pantalla.
//!
//! virtio-gpu no es un framebuffer mapeado: es un protocolo de
//! COMANDOS sobre una virtqueue. El driver dibuja en su propia memoria
//! y luego conversa: "crea un recurso 2D", "este es su respaldo",
//! "preséntalo en el scanout 0", "te he cambiado estos píxeles,
//! súbelos", "refresca". Cada comando es una petición con su
//! respuesta — el dispositivo más parecido a un agente de todo el
//! catálogo: la pantalla también se gobierna por mensajes.
//!
//! Protocolo hacia arriba: GPU_INFO (medidas), GPU_RECT (rellenar un
//! rectángulo en el framebuffer), GPU_FLUSH (presentarlo).

#![no_std]
#![no_main]

use core::sync::atomic::{fence, Ordering};
use kos_abi::{tag, user, Message, ANY, FROM_KERNEL, TAG_NOTIFY};

const MMIO: u64 = 0x2000_0000;
const DMA_VA: u64 = 0x3000_0000; // anillos + buffers de comando (3 páginas)
const FB_VA: u64 = 0x3100_0000; // el framebuffer (hasta 1024×768×4)
const QSIZE: usize = 8;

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

// Layout DMA de control: desc[8] @ 0 · avail @ 128 · used @ 4096 ·
// petición @ 8192 · respuesta @ 8704.
const OFF_DESC: u64 = 0;
const OFF_AVAIL: u64 = 128;
const OFF_USED: u64 = 4096;
const OFF_REQ: u64 = 8192;
const OFF_RESP: u64 = 8704;

// Los comandos 2D de virtio-gpu (y sus respuestas 0x11xx).
const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_ATTACH_BACKING: u32 = 0x0106;
const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;

/// B8G8R8X8: los bytes en memoria son B,G,R,X — un u32 little-endian
/// 0x00RRGGBB cae exactamente ahí. El color "natural" sale gratis.
const FORMAT_B8G8R8X8: u32 = 2;
const RESOURCE_ID: u32 = 1;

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

struct Gpu {
    dma_pa: u64,
    fb_pa: u64,
    irq: u32,
    avail_idx: u16,
    last_used: u16,
    width: u32,
    height: u32,
}

impl Gpu {
    fn init(mmio_pa: u64, irq: u32) -> Gpu {
        user::map_phys(mmio_pa & !0xfff, MMIO, 0x1000);
        unsafe { REG_BASE = MMIO + (mmio_pa & 0xfff) };
        assert!(reg_read(MAGIC) == 0x7472_6976, "no es virtio");
        assert!(reg_read(DEVICE_ID) == 16, "no es un virtio-gpu");
        let version = reg_read(VERSION);

        let dma_pa = user::alloc_dma(DMA_VA, 3 * 4096);
        assert!(dma_pa > 0, "sin memoria DMA");
        let dma_pa = dma_pa as u64;

        reg_write(STATUS, 0);
        reg_write(STATUS, ST_ACK);
        reg_write(STATUS, ST_ACK | ST_DRIVER);
        if version == 2 {
            // El dialecto modern (cap. 34): features + anillos sueltos.
            reg_write(DEV_FEAT_SEL, 1);
            reg_write(DRV_FEAT_SEL, 1);
            reg_write(DRV_FEAT, 1); // VERSION_1
            reg_write(DRV_FEAT_SEL, 0);
            reg_write(DRV_FEAT, 0);
            reg_write(STATUS, ST_ACK | ST_DRIVER | ST_FEATURES_OK);
            assert!(reg_read(STATUS) & ST_FEATURES_OK != 0, "features rechazadas");
            reg_write(QUEUE_SEL, 0); // controlq (la cursorq no nos hace falta)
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

        let mut gpu = Gpu {
            dma_pa,
            fb_pa: 0,
            irq,
            avail_idx: 0,
            last_used: 0,
            width: 640,
            height: 480,
        };

        // ¿Qué pantallas hay? El primer scanout habilitado manda.
        gpu.hdr(CMD_GET_DISPLAY_INFO);
        let resp = gpu.submit(24);
        if resp == RESP_OK_DISPLAY_INFO {
            let w: u32 = dma_read(OFF_RESP + 24 + 8);
            let h: u32 = dma_read(OFF_RESP + 24 + 12);
            let enabled: u32 = dma_read(OFF_RESP + 24 + 16);
            if enabled != 0 && w >= 64 && w <= 1024 && h >= 64 && h <= 768 {
                gpu.width = w;
                gpu.height = h;
            }
        }

        // El framebuffer: memoria nuestra, contigua, que el dispositivo
        // leerá por DMA en cada transfer.
        let fb_bytes = gpu.width as u64 * gpu.height as u64 * 4;
        let fb_pa = user::alloc_dma(FB_VA, fb_bytes);
        assert!(fb_pa > 0, "sin memoria para el framebuffer");
        gpu.fb_pa = fb_pa as u64;

        // La liturgia 2D: recurso → respaldo → scanout.
        gpu.hdr(CMD_RESOURCE_CREATE_2D);
        dma_write::<u32>(OFF_REQ + 24, RESOURCE_ID);
        dma_write::<u32>(OFF_REQ + 28, FORMAT_B8G8R8X8);
        dma_write::<u32>(OFF_REQ + 32, gpu.width);
        dma_write::<u32>(OFF_REQ + 36, gpu.height);
        assert!(gpu.submit(40) == RESP_OK_NODATA, "create_2d falló");

        gpu.hdr(CMD_ATTACH_BACKING);
        dma_write::<u32>(OFF_REQ + 24, RESOURCE_ID);
        dma_write::<u32>(OFF_REQ + 28, 1); // una sola entrada: contigua
        dma_write::<u64>(OFF_REQ + 32, gpu.fb_pa);
        dma_write::<u32>(OFF_REQ + 40, fb_bytes as u32);
        dma_write::<u32>(OFF_REQ + 44, 0);
        assert!(gpu.submit(48) == RESP_OK_NODATA, "attach_backing falló");

        gpu.hdr(CMD_SET_SCANOUT);
        gpu.rect(OFF_REQ + 24, 0, 0, gpu.width, gpu.height);
        dma_write::<u32>(OFF_REQ + 40, 0); // scanout 0
        dma_write::<u32>(OFF_REQ + 44, RESOURCE_ID);
        assert!(gpu.submit(48) == RESP_OK_NODATA, "set_scanout falló");

        gpu
    }

    /// Escribe la cabecera de comando (24 bytes) en la petición.
    fn hdr(&self, cmd: u32) {
        dma_write::<u32>(OFF_REQ, cmd);
        dma_write::<u32>(OFF_REQ + 4, 0); // flags: sin fence
        dma_write::<u64>(OFF_REQ + 8, 0);
        dma_write::<u32>(OFF_REQ + 16, 0);
        dma_write::<u32>(OFF_REQ + 20, 0);
    }

    fn rect(&self, off: u64, x: u32, y: u32, w: u32, h: u32) {
        dma_write::<u32>(off, x);
        dma_write::<u32>(off + 4, y);
        dma_write::<u32>(off + 8, w);
        dma_write::<u32>(off + 12, h);
    }

    /// Envía la petición de `len` bytes y espera la respuesta.
    /// Devuelve el type de la respuesta (0x11xx si todo fue bien).
    fn submit(&mut self, len: u32) -> u32 {
        // Dos descriptores: petición (lee el dispositivo) → respuesta
        // (la escribe). El mismo rendezvous del blk, sin sectores.
        dma_write::<u64>(OFF_DESC, self.dma_pa + OFF_REQ);
        dma_write::<u32>(OFF_DESC + 8, len);
        dma_write::<u16>(OFF_DESC + 12, 1); // NEXT
        dma_write::<u16>(OFF_DESC + 14, 1);
        dma_write::<u64>(OFF_DESC + 16, self.dma_pa + OFF_RESP);
        dma_write::<u32>(OFF_DESC + 24, 512);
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
            // El despertador de rigor (cap. 32) antes de cada espera.
            user::timer_set(5);
            user::receive(FROM_KERNEL as u64, &mut msg);
        }
        self.last_used = dma_read::<u16>(OFF_USED + 2);
        reg_write(INT_ACK, reg_read(INT_STATUS));
        user::irq_ack(self.irq);
        fence(Ordering::SeqCst);
        dma_read::<u32>(OFF_RESP)
    }

    /// Rellena un rectángulo (recortado a pantalla) en el framebuffer.
    fn fill(&self, x: u32, y: u32, w: u32, h: u32, rgb: u32) {
        let x1 = x.min(self.width);
        let y1 = y.min(self.height);
        let x2 = x.saturating_add(w).min(self.width);
        let y2 = y.saturating_add(h).min(self.height);
        for row in y1..y2 {
            let base = FB_VA + (row as u64 * self.width as u64 + x1 as u64) * 4;
            for col in 0..(x2 - x1) as u64 {
                unsafe { core::ptr::write_volatile((base + col * 4) as *mut u32, rgb) };
            }
        }
    }

    /// Sube el framebuffer al host y refresca el scanout.
    fn present(&mut self) -> bool {
        self.hdr(CMD_TRANSFER_TO_HOST_2D);
        self.rect(OFF_REQ + 24, 0, 0, self.width, self.height);
        dma_write::<u64>(OFF_REQ + 40, 0); // offset en el recurso
        dma_write::<u32>(OFF_REQ + 48, RESOURCE_ID);
        dma_write::<u32>(OFF_REQ + 52, 0);
        if self.submit(56) != RESP_OK_NODATA {
            return false;
        }
        self.hdr(CMD_RESOURCE_FLUSH);
        self.rect(OFF_REQ + 24, 0, 0, self.width, self.height);
        dma_write::<u32>(OFF_REQ + 40, RESOURCE_ID);
        dma_write::<u32>(OFF_REQ + 44, 0);
        self.submit(48) == RESP_OK_NODATA
    }
}

#[no_mangle]
pub extern "C" fn umain(mmio_pa: u64, irq: u64) -> ! {
    let mut gpu = Gpu::init(mmio_pa, irq as u32);
    gpu.fill(0, 0, gpu.width, gpu.height, 0x10_1218); // casi-negro de fondo
    gpu.present();
    user::debug_print("[gpu] virtio-gpu listo\n");

    let mut msg = Message::new(0);
    loop {
        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        if from as u32 == FROM_KERNEL && msg.tag == TAG_NOTIFY {
            continue; // IRQ rezagada de un submit ya cobrado
        }
        let mut reply = Message::new(0);
        reply.corr = msg.corr;
        match msg.tag {
            tag::GPU_INFO => {
                reply.tag = tag::GPU_INFO_R;
                reply.data[0] = gpu.width as u64;
                reply.data[2] = gpu.height as u64;
                user::send(from as u32, &reply);
            }
            tag::GPU_RECT => {
                // data[1] es sagrado (la longitud inline): x,y van en
                // data[0] y data[2] — la trampa del cap. 11, esquivada.
                gpu.fill(
                    msg.data[0] as u32,
                    msg.data[2] as u32,
                    msg.data[3] as u32,
                    msg.data[4] as u32,
                    msg.data[5] as u32,
                );
                reply.tag = tag::GPU_RECT_R;
                user::send(from as u32, &reply);
            }
            tag::GPU_FLUSH => {
                reply.tag = tag::GPU_FLUSH_R;
                reply.data[0] = if gpu.present() { 0 } else { (-5i64) as u64 };
                user::send(from as u32, &reply);
            }
            _ => {}
        }
    }
}
