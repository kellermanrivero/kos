//! K OS — punto de entrada del microkernel.

#![no_std]
#![no_main]

extern crate alloc;

#[macro_use]
pub mod uart;

pub mod abi;
pub mod aspace;
pub mod bootimg;
pub mod cpu;
pub mod gic;
pub mod grant;
pub mod heap;
pub mod ipc;
pub mod signal;
pub mod sync;
pub mod task;
pub mod timer;
pub mod trap;

use core::panic::PanicInfo;
use kernel::mm::{self, frames::FrameAllocator};
use kernel::{fdt::Fdt, hw::Hardware};

/// El allocator de marcos físicos de todo el sistema.
pub static FRAMES: sync::SpinLock<FrameAllocator> =
    sync::SpinLock::new(FrameAllocator::empty());

// El código de arranque en ensamblador (ver Cap. 1 del libro).
core::arch::global_asm!(include_str!("boot.s"));

/// Primer código Rust que se ejecuta. Llega desde boot.s con el MMU apagado,
/// la pila montada, .bss en cero y `dtb` apuntando al Device Tree que nos
/// dejó QEMU al principio de la RAM.
#[no_mangle]
pub extern "C" fn kmain(dtb_pa: *const u8) -> ! {
    uart::init();
    println!();
    println!("K OS — microkernel de agentes (AArch64, QEMU virt)");
    println!("por Kellerman Rivero");
    println!();
    println!("[kernel] MMU activo; kernel en la mitad alta ({:p})", kmain as *const ());
    println!("[kernel] DTB físico en {:p}", dtb_pa);

    // SAFETY: x0 trae el DTB que QEMU dejó en RAM; vive para siempre.
    // Lo vemos a través del mapa lineal del kernel.
    let dtb = mm::pa_to_va(dtb_pa as u64) as *const u8;
    let fdt = unsafe { Fdt::from_raw(dtb) }.expect("DTB inválido en x0");
    let hw = Hardware::discover(&fdt);

    println!("[kernel] inventario de hardware (según el Device Tree):");
    println!("[kernel]   RAM    {:#x} + {} MB", hw.ram_base, hw.ram_size >> 20);
    println!("[kernel]   UART   {:#x} (irq {})", hw.uart_base, hw.uart_irq);
    println!("[kernel]   GICD   {:#x}  GICC {:#x}", hw.gicd_base, hw.gicc_base);
    println!("[kernel]   timer  irq {}", hw.timer_irq);
    println!("[kernel]   virtio {} slots mmio, el primero en {:#x}",
        hw.virtio_count,
        hw.virtio_slots().first().map(|s| s.base).unwrap_or(0));
    if let Some((s, e)) = hw.initrd {
        println!("[kernel]   initrd {:#x}..{:#x}", s, e);
    }
    if let Some(args) = hw.bootargs {
        println!("[kernel]   bootargs \"{}\"", args);
    }
    for (addr, size) in fdt.reserved_regions() {
        println!("[kernel]   reservado {:#x} + {:#x}", addr, size);
    }

    // Excepciones e interrupciones: vectores, GIC y el metrónomo.
    trap::init();
    gic::init(mm::pa_to_va(hw.gicd_base), mm::pa_to_va(hw.gicc_base));
    gic::enable(hw.timer_irq);
    timer::init(hw.timer_irq);
    cpu::enable_irqs();
    println!("[kernel] interrupciones activas; timer a {} Hz", timer::HZ);

    // Memoria física: todo libre menos kernel, DTB (y el initrd si lo hay).
    extern "C" {
        static __kernel_start: u8;
        static __kernel_end: u8;
    }
    let kstart = mm::va_to_pa(unsafe { &__kernel_start as *const _ as u64 });
    let kend = mm::va_to_pa(unsafe { &__kernel_end as *const _ as u64 });
    {
        let mut fa = FRAMES.lock();
        fa.init(hw.ram_base, hw.ram_size);
        fa.reserve(kstart, kend);
        let dtb_base = dtb_pa as u64;
        fa.reserve(dtb_base, dtb_base + fdt.total_size() as u64);
        if let Some((s, e)) = hw.initrd {
            fa.reserve(s, e);
        }
        println!(
            "[kernel] marcos físicos: {} libres de {} ({} MB gestionados)",
            fa.free_count(),
            hw.ram_size / mm::PAGE_SIZE,
            hw.ram_size >> 20
        );
    }

    // El heap del kernel: un rango contiguo del allocator de marcos.
    let heap_pa = FRAMES
        .lock()
        .alloc_contiguous(heap::HEAP_SIZE / mm::PAGE_SIZE as usize)
        .expect("sin memoria para el heap del kernel");
    unsafe { heap::init(mm::pa_to_va(heap_pa) as usize, heap::HEAP_SIZE) };

    // Prueba de humo: el kernel ya habla Vec, Box y String.
    {
        use alloc::{boxed::Box, string::String, vec::Vec};
        let mut v: Vec<u64> = Vec::new();
        for i in 0..1024 {
            v.push(i * i);
        }
        let b = Box::new(0xC0FFEEu64);
        let mut s = String::from("heap del kernel");
        s.push_str(" operativo");
        println!(
            "[kernel] {} (vec[1023]={}, box={:#x}, libres {} KB)",
            s,
            v[1023],
            *b,
            heap::free_bytes() / 1024
        );
    }

    // La sociedad de agentes: los del boot image, y el primer programa
    // POSIX que les hablará sin saberlo.
    task::init_idle();
    match bootimg::initrd_slice(hw.initrd) {
        Some(initrd) => {
            let blk = bootimg::probe_virtio(&hw, 2);
            match blk {
                Some((base, irq)) => {
                    println!("[kernel] disco virtio-blk en {:#x} (irq {})", base, irq)
                }
                None => println!("[kernel] sin disco virtio-blk"),
            }
            let net = bootimg::probe_virtio(&hw, 1);
            match net {
                Some((base, irq)) => {
                    println!("[kernel] red virtio-net en {:#x} (irq {})", base, irq)
                }
                None => println!("[kernel] sin red virtio-net"),
            }
            bootimg::load_boot_agents(initrd, hw.uart_base, hw.initrd.unwrap().0, blk, net);
            match bootimg::spawn_posix(initrd, "bin/init", &["/bin/init"]) {
                Some(id) => println!("[kernel] /bin/init cargado como agente {}", id),
                None => println!("[kernel] (sin bin/init en el initramfs)"),
            }
        }
        None => {
            println!("[kernel] sin initramfs: arrancando la demo ping-pong");
            let (ping, pong) = task::spawn_pingpong();
            println!("[kernel] ping={} pong={}; un punto = 16384 ida-y-vueltas", ping, pong);
        }
    }
    println!();

    task::idle_loop()
}

fn wfe_forever() -> ! {
    loop {
        unsafe { core::arch::asm!("wfe") };
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!();
    println!("[kernel] *** PANIC ***");
    if let Some(loc) = info.location() {
        println!("[kernel] en {}:{}", loc.file(), loc.line());
    }
    println!("[kernel] {}", info.message());
    wfe_forever()
}
