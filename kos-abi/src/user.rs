//! Runtime mínimo para agentes en espacio de usuario escritos en Rust:
//! el `_start`, los wrappers de syscall y el panic handler. Un agente es
//! un binario no_std que define `#[no_mangle] extern "C" fn umain(x0: u64) -> !`.

use crate::Message;

core::arch::global_asm!(
    r#"
.section .text._start
.global _start
_start:
    mov     x29, xzr        // frame pointer limpio: aquí empieza el mundo
    mov     x30, xzr
    bl      umain
1:  b       1b
"#
);

#[inline]
fn syscall6(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64 {
    let ret: i64;
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") n,
            inlateout("x0") a => ret,
            in("x1") b,
            in("x2") c,
            in("x3") d,
            in("x4") e,
            in("x5") f,
        );
    }
    ret
}

#[inline]
fn syscall3(n: u64, a: u64, b: u64, c: u64) -> i64 {
    let ret: i64;
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") n,
            inlateout("x0") a => ret,
            in("x1") b,
            in("x2") c,
        );
    }
    ret
}

/// Envía un mensaje (asíncrono; bloquea solo con el buzón lleno).
pub fn send(dst: u32, msg: &Message) -> i64 {
    syscall3(crate::sys::SEND, dst as u64, msg as *const Message as u64, 0)
}

/// Espera un mensaje (filtro: ANY o un AgentId). Devuelve el remitente.
pub fn receive(filter: u64, msg: &mut Message) -> i64 {
    syscall3(crate::sys::RECEIVE, filter, msg as *mut Message as u64, 0)
}

/// Patrón RPC: enviar y esperar la respuesta de ese mismo destinatario.
pub fn call(dst: u32, msg: &Message, reply: &mut Message) -> i64 {
    let r = send(dst, msg);
    if r < 0 {
        return r;
    }
    receive(dst as u64, reply)
}

/// Libera el slot de un agente muerto (privilegiado; para el PEA).
pub fn reap(slot: u32) -> i64 {
    syscall3(crate::sys::AGENT_REAP, slot as u64, 0, 0)
}

/// Enciende una señal POSIX en otro agente (privilegiado; para el PEA).
pub fn sig_post(slot: u32, sig: u32) -> i64 {
    syscall3(crate::sys::SIG_POST, slot as u64, sig as u64, 0)
}

/// Otorga a `peer` acceso a [va, va+len) de mi memoria. write=puede escribir.
pub fn grant(peer: u32, va: u64, len: u64, write: bool) -> i64 {
    syscall6(crate::sys::GRANT, peer as u64, va, len, write as u64, 0, 0)
}

pub fn grant_revoke(id: u32) -> i64 {
    syscall3(crate::sys::GRANT_REVOKE, id as u64, 0, 0)
}

/// Reexporta una ventana [off, off+len) del grant (owner, id) a `peer`.
pub fn grant_forward(owner: u32, id: u32, peer: u32, off: u64, len: u64) -> i64 {
    syscall6(crate::sys::GRANT_FORWARD, owner as u64, id as u64, peer as u64, off, len, 0)
}

/// Copia entre mi memoria y la región del grant (owner, id).
/// `write_grant`: true = mi memoria → el grant; false = al revés.
pub fn gcopy(owner: u32, id: u32, goff: u64, local_va: u64, len: u64, write_grant: bool) -> i64 {
    syscall6(crate::sys::G_COPY, owner as u64, id as u64, goff, local_va, len, write_grant as u64)
}

pub fn irq_subscribe(irq: u32) -> i64 {
    syscall3(crate::sys::IRQ_SUBSCRIBE, irq as u64, 0, 0)
}

pub fn irq_ack(irq: u32) -> i64 {
    syscall3(crate::sys::IRQ_ACK, irq as u64, 0, 0)
}

/// Mapea MMIO en el dominio propio (solo agentes del boot image).
pub fn map_phys(pa: u64, va: u64, len: u64) -> i64 {
    syscall3(crate::sys::MAP_PHYS, pa, va, len)
}

/// Memoria DMA: contigua en físico, mapeada en `va`; devuelve la física
/// (o -errno). Para los anillos y buffers que lee el dispositivo.
pub fn alloc_dma(va: u64, len: u64) -> i64 {
    syscall3(crate::sys::ALLOC_DMA, va, len, 0)
}

/// Microsegundos desde el arranque (CNTVCT: el kernel abrió el contador
/// a EL0 en el cap. 27). Para RTTs y curiosidad.
pub fn now_us() -> u64 {
    let (cnt, frq): (u64, u64);
    unsafe {
        core::arch::asm!("mrs {}, cntvct_el0", out(reg) cnt);
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) frq);
    }
    cnt / (frq / 1_000_000).max(1)
}

/// Dominios aparcados (cap. 32; solo privilegiados — los usa el PEA).
pub fn as_new() -> i64 {
    syscall3(crate::sys::AS_NEW, 0, 0, 0)
}
pub fn as_map(handle: u64, va: u64, len: u64, perms: u64) -> i64 {
    syscall6(crate::sys::AS_MAP, handle, va, len, perms, 0, 0)
}
pub fn as_write(handle: u64, va: u64, src: &[u8]) -> i64 {
    syscall6(crate::sys::AS_WRITE, handle, va, src.as_ptr() as u64, src.len() as u64, 0, 0)
}
pub fn as_free(handle: u64) -> i64 {
    syscall3(crate::sys::AS_FREE, handle, 0, 0)
}

/// Pide el despertador del kernel: en `ms` milisegundos, el bit 63 de
/// notificaciones se enciende. 0 cancela.
pub fn timer_set(ms: u64) -> i64 {
    syscall3(crate::sys::TIMER_SET, ms, 0, 0)
}

/// Segundos UNIX ahora mismo (cap. 42): el reloj de pared que los FS
/// usan para estampar mtimes. PL031 del arranque + uptime del timer.
pub fn time_now() -> u64 {
    syscall3(crate::sys::TIME_NOW, 0, 0, 0) as u64
}

/// Marcos físicos libres (cap. 12). El /proc/meminfo del VFS (cap. 43)
/// multiplica esto por 4096 y lo cuenta en kB, como manda la liturgia.
pub fn mem_info() -> u64 {
    syscall3(crate::sys::MEM_INFO, 0, 0, 0) as u64
}

pub fn debug_putc(c: u8) {
    syscall3(crate::sys::DEBUG_PUTC, c as u64, 0, 0);
}

/// Traza por la consola del kernel (para depurar agentes).
pub fn debug_print(s: &str) {
    for b in s.bytes() {
        debug_putc(b);
    }
}

pub fn exit(code: i32) -> ! {
    syscall3(crate::sys::EXIT, code as u64, 0, 0);
    unreachable!()
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    debug_print("\n[agente] PANIC");
    if let Some(loc) = info.location() {
        debug_print(" en ");
        debug_print(loc.file());
    }
    debug_print("\n");
    exit(134)
}
