//! El agente tty: driver del PL011 en espacio de usuario.
//!
//! Primer driver de K OS que vive en EL0: el kernel le mapea los registros
//! de la UART con map_phys y le entrega las interrupciones como mensajes.
//! Nadie más del sistema toca la UART (el kernel conserva su propia salida
//! de depuración, pero la consola *del sistema* es esta).

#![no_std]
#![no_main]

use kos_abi::{tag, user, Message, ANY};

/// Dónde decidimos ver la UART dentro de nuestro dominio.
const UART_VA: u64 = 0x2000_0000;

const DR: u64 = 0x000;
const FR: u64 = 0x018;
const FR_TXFF: u32 = 1 << 5;

fn reg_read(off: u64) -> u32 {
    unsafe { core::ptr::read_volatile((UART_VA + off) as *const u32) }
}

fn reg_write(off: u64, v: u32) {
    unsafe { core::ptr::write_volatile((UART_VA + off) as *mut u32, v) }
}

fn putc(b: u8) {
    while reg_read(FR) & FR_TXFF != 0 {}
    reg_write(DR, b as u32);
}

/// x0 = dirección física de la UART (nos la pasa el kernel desde el DTB).
#[no_mangle]
pub extern "C" fn umain(uart_pa: u64) -> ! {
    if user::map_phys(uart_pa, UART_VA, 0x1000) < 0 {
        user::debug_print("[tty] map_phys falló\n");
        user::exit(1);
    }

    let mut msg = Message::new(0);
    loop {
        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        match msg.tag {
            tag::WRITE => {
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                for &b in &buf[..len] {
                    if b == b'\n' {
                        putc(b'\r');
                    }
                    putc(b);
                }
                let mut reply = Message::new(tag::WRITE_R);
                reply.corr = msg.corr;
                reply.data[0] = len as u64;
                user::send(from as u32, &reply);
            }
            _ => { /* vocabulario desconocido: ignorar */ }
        }
    }
}
