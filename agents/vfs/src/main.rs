//! El agente VFS: la centralita de los archivos.
//!
//! Versión embrionaria (cap. 7): solo sabe que fd 1 y 2 (stdout/stderr)
//! son la consola, y encamina los WRITE hacia el agente tty. En el cap. 8
//! aprenderá montajes, rutas y descriptores de verdad.

#![no_std]
#![no_main]

use kos_abi::{agents, tag, user, Message, ANY, FROM_KERNEL};

#[no_mangle]
pub extern "C" fn umain(_x0: u64) -> ! {
    let mut msg = Message::new(0);
    loop {
        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        let from = from as u32;
        match msg.tag {
            tag::WRITE if from != agents::TTY && from != FROM_KERNEL => {
                let fd = msg.data[0];
                if fd == 1 || fd == 2 {
                    // Reenviar al tty, anotando en corr quién pidió esto
                    // para poder devolverle la respuesta.
                    let mut fwd = msg;
                    fwd.corr = from as u64;
                    user::send(agents::TTY, &fwd);
                } else {
                    let mut reply = Message::new(tag::WRITE_R);
                    reply.corr = msg.corr;
                    reply.data[0] = (-9i64) as u64; // -EBADF
                    user::send(from, &reply);
                }
            }
            tag::WRITE_R if from == agents::TTY => {
                // La respuesta del driver: de vuelta al solicitante original.
                let requester = msg.corr as u32;
                let mut reply = msg;
                reply.corr = 0;
                user::send(requester, &reply);
            }
            _ => { /* nada que hacer con esto */ }
        }
    }
}
