//! K OS — punto de entrada del microkernel.

#![no_std]
#![no_main]

#[macro_use]
pub mod uart;

pub mod cpu;
pub mod gic;
pub mod timer;
pub mod trap;

use core::panic::PanicInfo;
use kernel::{fdt::Fdt, hw::Hardware};

// El código de arranque en ensamblador (ver Cap. 1 del libro).
core::arch::global_asm!(include_str!("boot.s"));

/// Primer código Rust que se ejecuta. Llega desde boot.s con el MMU apagado,
/// la pila montada, .bss en cero y `dtb` apuntando al Device Tree que nos
/// dejó QEMU al principio de la RAM.
#[no_mangle]
pub extern "C" fn kmain(dtb: *const u8) -> ! {
    uart::init();
    println!();
    println!("K OS — microkernel de agentes (AArch64, QEMU virt)");
    println!("por Kellerman Rivero");
    println!();
    println!("[kernel] DTB en {:p}", dtb);

    // SAFETY: x0 trae el DTB que QEMU dejó en RAM; vive para siempre.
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
    gic::init(hw.gicd_base, hw.gicc_base);
    gic::enable(hw.timer_irq);
    timer::init(hw.timer_irq);
    cpu::enable_irqs();
    println!("[kernel] interrupciones activas; timer a {} Hz", timer::HZ);

    wfe_forever()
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
