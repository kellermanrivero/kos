//! El agente tty: driver del PL011 en espacio de usuario.
//!
//! Salida: mensajes WRITE → registros de la UART.
//! Entrada: la interrupción RX llega como notificación del kernel; el
//! driver drena el registro de datos, hace de disciplina de línea
//! ("cooked mode": eco, backspace, la línea no se entrega hasta el \n) y
//! contesta los READ pendientes del VFS.
//!
//! El tty jamás llama a receive dentro de una operación: es un actor puro
//! (mensaje → estado → respuestas), y por eso nunca se atasca.

#![no_std]
#![no_main]

use kos_abi::{tag, user, Message, ANY, FROM_KERNEL, TAG_NOTIFY};

const UART_VA: u64 = 0x2000_0000;
const UART_IRQ: u32 = 33; // SPI 1 en la virt (lo confirmó el cap. 2)

const DR: u64 = 0x000;
const FR: u64 = 0x018;
const IMSC: u64 = 0x038;
const ICR: u64 = 0x044;
const LCRH: u64 = 0x02c;
const FR_TXFF: u32 = 1 << 5;
const FR_RXFE: u32 = 1 << 4;
const INT_RX: u32 = 1 << 4;
const INT_RT: u32 = 1 << 6;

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

fn write_bytes(bytes: &[u8]) {
    for &b in bytes {
        if b == b'\n' {
            putc(b'\r');
        }
        putc(b);
    }
}

// ---- disciplina de línea --------------------------------------------------

/// La línea a medio teclear.
static mut EDIT: ([u8; 256], usize) = ([0; 256], 0);
/// Lo ya completado (con sus \n), listo para servir a los READ.
static mut COOKED: ([u8; 1024], usize, usize) = ([0; 1024], 0, 0); // buf, head, len
/// READs esperando datos: (corr del solicitante, máx pedido).
static mut PENDING: [Option<(u64, u64)>; 8] = [None; 8];

fn cooked_push(b: u8) {
    unsafe {
        let c = &mut *core::ptr::addr_of_mut!(COOKED);
        if c.2 < c.0.len() {
            let tail = (c.1 + c.2) % c.0.len();
            c.0[tail] = b;
            c.2 += 1;
        }
    }
}

fn cooked_pop(out: &mut [u8]) -> usize {
    unsafe {
        let c = &mut *core::ptr::addr_of_mut!(COOKED);
        let n = out.len().min(c.2);
        for slot in out.iter_mut().take(n) {
            *slot = c.0[c.1];
            c.1 = (c.1 + 1) % c.0.len();
            c.2 -= 1;
        }
        n
    }
}

fn cooked_len() -> usize {
    unsafe { (*core::ptr::addr_of!(COOKED)).2 }
}

/// Un byte del teclado pasa por la disciplina de línea.
fn input_byte(raw: u8) {
    let b = if raw == b'\r' { b'\n' } else { raw };
    unsafe {
        let e = &mut *core::ptr::addr_of_mut!(EDIT);
        match b {
            // Ctrl-C: descartar la línea a medias y delegar en el PEA la
            // pregunta difícil — ¿quién es el primer plano? El tty solo
            // sabe de teclas; de genealogías sabe el genealogista.
            0x03 => {
                write_bytes(b"^C\n");
                e.1 = 0;
                let m = Message::new(tag::TTY_INT);
                user::send(kos_abi::agents::PEA, &m);
            }
            0x7f | 0x08 => {
                if e.1 > 0 {
                    e.1 -= 1;
                    write_bytes(b"\x08 \x08"); // borrar en pantalla
                }
            }
            b'\n' => {
                write_bytes(b"\n");
                for i in 0..e.1 {
                    cooked_push(e.0[i]);
                }
                cooked_push(b'\n');
                e.1 = 0;
            }
            _ => {
                if e.1 < e.0.len() {
                    e.0[e.1] = b;
                    e.1 += 1;
                    write_bytes(core::slice::from_ref(&b)); // eco
                }
            }
        }
    }
}

/// Sirve los READ pendientes mientras haya bytes cocinados.
fn serve_pending() {
    unsafe {
        let pend = &mut *core::ptr::addr_of_mut!(PENDING);
        for slot in pend.iter_mut() {
            if cooked_len() == 0 {
                break;
            }
            if let Some((corr, max)) = *slot {
                let mut buf = [0u8; 32];
                let n = cooked_pop(&mut buf[..(max as usize).min(32)]);
                let mut reply = Message::new(tag::READ_R);
                reply.corr = corr;
                reply.put_bytes(&buf[..n]);
                user::send(kos_abi::agents::VFS, &reply);
                *slot = None;
            }
        }
    }
}

#[no_mangle]
pub extern "C" fn umain(uart_pa: u64, _x1: u64) -> ! {
    if user::map_phys(uart_pa, UART_VA, 0x1000) < 0 {
        user::debug_print("[tty] map_phys falló\n");
        user::exit(1);
    }

    // Modo carácter (sin FIFO: cada tecla interrumpe) e interrupciones RX.
    reg_write(LCRH, 0b11 << 5);
    reg_write(IMSC, INT_RX | INT_RT);
    user::irq_subscribe(UART_IRQ);

    let mut msg = Message::new(0);
    loop {
        // Los dos cinturones de la casa, con 30 capítulos de retraso:
        // el FIFO se mira SIEMPRE antes de dormir (cap. 17), y la
        // alarma convierte un despertar perdido en 50 ms de retraso en
        // vez de una consola muda (cap. 32). El tty era de la era
        // pre-doctrina; el primer binario nacido de as+ld (cap. 37)
        // cambió el timing del arranque y encontró la rendija.
        while reg_read(FR) & FR_RXFE == 0 {
            input_byte(reg_read(DR) as u8);
        }
        reg_write(ICR, INT_RX | INT_RT);
        user::irq_ack(UART_IRQ);
        serve_pending();
        user::timer_set(50);

        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }

        if from as u32 == FROM_KERNEL && msg.tag == TAG_NOTIFY {
            continue; // la cosecha vive en lo alto del bucle
        }

        match msg.tag {
            tag::WRITE => {
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                write_bytes(&buf[..len]);
                let mut reply = Message::new(tag::WRITE_R);
                reply.corr = msg.corr;
                reply.data[0] = len as u64;
                user::send(from as u32, &reply);
            }
            // Un lector murió: olvidar sus READ, que su línea no se la
            // coma un fantasma.
            tag::TTY_CANCEL => {
                let dead = msg.data[0];
                unsafe {
                    let pend = &mut *core::ptr::addr_of_mut!(PENDING);
                    for slot in pend.iter_mut() {
                        if matches!(*slot, Some((corr, _)) if corr == dead) {
                            *slot = None;
                        }
                    }
                }
            }
            tag::READ => {
                let max = msg.data[2].max(1);
                if cooked_len() > 0 {
                    let mut buf = [0u8; 32];
                    let n = cooked_pop(&mut buf[..(max as usize).min(32)]);
                    let mut reply = Message::new(tag::READ_R);
                    reply.corr = msg.corr;
                    reply.put_bytes(&buf[..n]);
                    user::send(from as u32, &reply);
                } else {
                    // A la cola: contestaremos cuando el teclado hable.
                    unsafe {
                        let pend = &mut *core::ptr::addr_of_mut!(PENDING);
                        if let Some(slot) = pend.iter_mut().find(|s| s.is_none()) {
                            *slot = Some((msg.corr, max));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
