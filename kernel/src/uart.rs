//! Consola de depuración del kernel: UART PL011 de la máquina virt.
//!
//! Este driver es deliberadamente mínimo y pertenece SOLO al kernel (para
//! pánicos y trazas con prefijo `[kernel]`). La consola "de verdad" del
//! sistema será el agente tty en espacio de usuario.
//!
//! A diferencia del Stage0 en C (que escribía en DR a ciegas), aquí
//! esperamos a que haya sitio en la FIFO consultando el Flag Register.

use core::fmt;

/// Base MMIO del PL011 en la máquina virt (su física es 0x0900_0000; el
/// kernel la ve a través del mapa lineal de la mitad alta).
const UART0_BASE: usize = kernel::mm::pa_to_va(0x0900_0000) as usize;

const DR: usize = 0x000; // Data Register
const FR: usize = 0x018; // Flag Register
const IBRD: usize = 0x024; // Integer Baud Rate Divisor
const FBRD: usize = 0x028; // Fractional Baud Rate Divisor
const LCRH: usize = 0x02c; // Line Control (longitud de palabra, FIFOs)
const CR: usize = 0x030; // Control (habilitar UART, TX, RX)
const FR_TXFF: u32 = 1 << 5; // FIFO de transmisión llena

/// Programa la UART: 8N1, FIFOs activadas, TX+RX habilitados.
/// QEMU funciona casi con cualquier cosa, pero el hardware real no, y
/// escribir en una UART deshabilitada es un error del huésped.
pub fn init() {
    mmio_write(CR, 0); // deshabilitar mientras configuramos
    // Divisores para 115200 baudios con el reloj de 24 MHz de la virt.
    mmio_write(IBRD, 13);
    mmio_write(FBRD, 1);
    mmio_write(LCRH, (0b11 << 5) | (1 << 4)); // 8 bits, FIFO on
    mmio_write(CR, (1 << 0) | (1 << 8) | (1 << 9)); // UARTEN | TXE | RXE
}

#[inline]
fn mmio_read(off: usize) -> u32 {
    unsafe { core::ptr::read_volatile((UART0_BASE + off) as *const u32) }
}

#[inline]
fn mmio_write(off: usize, val: u32) {
    unsafe { core::ptr::write_volatile((UART0_BASE + off) as *mut u32, val) }
}

pub fn putc(byte: u8) {
    while mmio_read(FR) & FR_TXFF != 0 {
        core::hint::spin_loop();
    }
    mmio_write(DR, byte as u32);
}

/// Implementa `core::fmt::Write` para poder usar `write!` y compañía.
pub struct Console;

impl fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
        Ok(())
    }
}

pub fn _print(args: fmt::Arguments) {
    use fmt::Write;
    let _ = Console.write_fmt(args);
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::uart::_print(core::format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => {{
        $crate::uart::_print(core::format_args!($($arg)*));
        $crate::print!("\n");
    }};
}
