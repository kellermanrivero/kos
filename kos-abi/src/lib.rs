//! kos-abi: el contrato entre el microkernel y sus agentes.
//!
//! Este crate lo compilan ambos mundos: el kernel (para implementar) y los
//! agentes en espacio de usuario (para invocar). Contiene el formato del
//! mensaje, los números de syscall nativos y las identidades conocidas.

#![no_std]

/// El mensaje: 64 bytes exactos, el átomo de comunicación de K OS.
///
/// `from` lo escribe SIEMPRE el kernel (nadie puede falsificar remitente).
/// `tag` y `corr` (correlación petición↔respuesta) son convención entre
/// agentes; `data` es la carga útil.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Message {
    pub from: u32,
    pub tag: u32,
    pub corr: u64,
    pub data: [u64; 6],
}

impl Message {
    pub const fn new(tag: u32) -> Message {
        Message { from: 0, tag, corr: 0, data: [0; 6] }
    }
}

// Verificación en compile-time del tamaño pactado.
const _: () = assert!(core::mem::size_of::<Message>() == 64);

/// Remitente "kernel": las notificaciones (IRQs, eventos) vienen de aquí.
pub const FROM_KERNEL: u32 = u32::MAX;

/// Filtro de receive: aceptar de cualquiera.
pub const ANY: u64 = u64::MAX;

/// Tags reservados por el kernel.
pub const TAG_NOTIFY: u32 = 0xFFFF_0001;

/// Números de syscall NATIVOS de K OS (rango 0x1000+, lejos de los de
/// Linux que usa el puente POSIX).
pub mod sys {
    /// send(dst: AgentId, msg: *const Message) -> 0 | -errno. Asíncrono:
    /// encola; bloquea solo si el buzón del destino está lleno.
    pub const SEND: u64 = 0x1001;
    /// receive(filtro: ANY|AgentId, buf: *mut Message) -> remitente.
    /// Bloquea hasta que haya mensaje. Las notificaciones van primero.
    pub const RECEIVE: u64 = 0x1002;
    /// irq_subscribe(irq) — la IRQ llegará como notificación (bit irq%64).
    pub const IRQ_SUBSCRIBE: u64 = 0x1010;
    /// irq_ack(irq) — re-habilita la línea tras atender el dispositivo.
    pub const IRQ_ACK: u64 = 0x1011;
    /// putc de depuración (se irá cuando exista el agente tty).
    pub const DEBUG_PUTC: u64 = 1000;
    /// exit(code) — número de Linux, compartido con el puente POSIX.
    pub const EXIT: u64 = 93;
}

/// Errores (negativos, estilo errno).
pub const ESRCH: i64 = -3; // ese agente no existe
pub const EINVAL: i64 = -22;
