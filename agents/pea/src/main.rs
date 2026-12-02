//! El PEA (POSIX Emulation Agent), de momento un cascarón.
//!
//! En el capítulo 9 implementará fork/exec/wait y la tabla de pids. Hoy
//! solo ocupa su slot bien conocido y contesta con educación.

#![no_std]
#![no_main]

use kos_abi::{user, Message, ANY};

#[no_mangle]
pub extern "C" fn umain(_x0: u64) -> ! {
    let mut msg = Message::new(0);
    loop {
        let _ = user::receive(ANY, &mut msg);
        // Capítulo 9: aquí nacerán los procesos.
    }
}
