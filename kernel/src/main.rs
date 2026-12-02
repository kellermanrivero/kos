//! K OS — punto de entrada del microkernel.

#![no_std]
#![no_main]

#[macro_use]
pub mod uart;

use core::panic::PanicInfo;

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
    println!("[kernel] nada más que hacer por ahora; durmiendo.");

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
