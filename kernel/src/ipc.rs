//! El corazón del microkernel: paso de mensajes entre agentes.
//!
//! Semántica (estilo Erlang, adaptada a un kernel):
//!   - `send` es ASÍNCRONO: copia el mensaje (64 B) al buzón del destino y
//!     sigue. Solo bloquea si el buzón está lleno (backpressure).
//!   - `receive` BLOQUEA hasta que haya algo. Admite filtro por remitente.
//!   - Las notificaciones del kernel (IRQs) no se encolan: son bits que se
//!     funden con OR y se entregan ANTES que cualquier mensaje, como un
//!     Message sintético con from=FROM_KERNEL.
//!
//! Convención de concurrencia: como task.rs — un core, IRQs enmascaradas
//! (estamos siempre en contexto de syscall/trap).

use crate::task::{self, agents, AgentId, State};
use crate::{gic, println};
use kos_abi::{Message, ANY, EINVAL, ESRCH, FROM_KERNEL, TAG_NOTIFY};

/// Capacidad del buzón: con 32 mensajes pendientes, el remitente espera.
pub const MBOX_CAP: usize = 32;

/// Quién atiende cada línea de interrupción.
static mut IRQ_OWNERS: [Option<AgentId>; 128] = [None; 128];

fn irq_owners() -> &'static mut [Option<AgentId>; 128] {
    // SAFETY: misma convención single-core/IRQs-off del módulo.
    unsafe { &mut *core::ptr::addr_of_mut!(IRQ_OWNERS) }
}

/// Lee un Message del espacio del agente actual.
fn msg_from_user(va: u64) -> Option<Message> {
    let cur = task::current_id();
    let mut bytes = [0u8; 64];
    let ok = agents()[cur].as_mut()?.aspace.as_mut()?.read(va, &mut bytes);
    // SAFETY: Message es repr(C), 64 bytes exactos, sin invariantes.
    ok.then(|| unsafe { core::mem::transmute::<[u8; 64], Message>(bytes) })
}

/// Escribe un Message en el espacio del agente actual.
fn msg_to_user(va: u64, msg: &Message) {
    let cur = task::current_id();
    let bytes: [u8; 64] = unsafe { core::mem::transmute(*msg) };
    if let Some(a) = agents()[cur].as_mut() {
        if let Some(asp) = a.aspace.as_mut() {
            asp.write(va, &bytes);
        }
    }
}

/// ¿El filtro de un receptor acepta a este remitente?
fn filter_accepts(filter: u64, from: u32) -> bool {
    filter == ANY || filter == from as u64
}

/// send(dst, &msg): encolar; bloquear solo con el buzón lleno.
pub fn sys_send(dst: AgentId, msg_va: u64) -> i64 {
    let Some(msg) = msg_from_user(msg_va) else { return EINVAL };
    ksend(dst, msg)
}

/// send normal: INTERRUMPIBLE por señales (cap. 20) — si hay que esperar
/// buzón y llega una señal con algo que hacer, devuelve -EINTR sin enviar.
pub fn ksend(dst: AgentId, msg: Message) -> i64 {
    ksend_inner(dst, msg, true)
}

/// send del kernel para avisos que NO pueden fallar por una señal del
/// remitente (PROC_BORN, FD_EXIT, cancelaciones...): nunca EINTR.
pub fn ksend_raw(dst: AgentId, msg: Message) -> i64 {
    ksend_inner(dst, msg, false)
}

fn ksend_inner(dst: AgentId, mut msg: Message, interruptible: bool) -> i64 {
    let src = task::current_id();
    msg.from = src as u32; // el kernel firma el remitente: no se falsifica

    loop {
        {
            let table = agents();
            let alive = matches!(
                table.get(dst).and_then(|a| a.as_ref()),
                Some(a) if a.state != State::Dead
            );
            if !alive {
                return ESRCH;
            }
            let pushed = {
                let dst_agent = table[dst].as_mut().unwrap();
                if dst_agent.mbox.len() < MBOX_CAP {
                    dst_agent.mbox.push_back(msg);
                    // Si el destino dormía esperando algo así, despiértalo.
                    if let State::RecvBlocked(filter) = dst_agent.state {
                        if filter_accepts(filter, msg.from) {
                            dst_agent.state = State::Ready;
                        }
                    }
                    true
                } else {
                    false
                }
            };
            if pushed {
                return 0;
            }
            // Buzón lleno: ¿esperar, o nos reclama una señal?
            let me = table[src].as_mut().unwrap();
            if interruptible && crate::signal::pending_actionable(me) {
                return kos_abi::EINTR;
            }
            me.state = State::SendBlocked(dst);
        }
        task::schedule();
    }
}

/// Encola un mensaje FIRMADO COMO `src` — solo para el kernel, y solo
/// para los avisos póstumos de un agente recién ajusticiado (cap. 14):
/// el muerto ya no puede enviar sus propios FD_EXIT/PROC_EXIT. No
/// bloquea jamás: con el buzón lleno, el aviso se pierde con un log
/// (los destinatarios son PEA y VFS, que drenan rápido).
pub fn ksend_from(src: AgentId, dst: AgentId, mut msg: Message) -> i64 {
    msg.from = src as u32;
    if try_enqueue(dst, msg) {
        return 0;
    }
    // La oficina de cartas muertas (cap. 44): un aviso póstumo NO se
    // pierde — se guarda y el tick lo reintenta. fork_procs de LTP mata
    // 1000 procesos en tormenta; un solo FD_EXIT extraviado deja al VFS
    // creyendo vivo a un muerto, y el siguiente inquilino de ese slot
    // hereda sus fantasmas. La muerte no puede perderse en el correo.
    let dl = dead_letters();
    for carta in dl.iter_mut() {
        if carta.is_none() {
            *carta = Some((dst, msg));
            return 0;
        }
    }
    println!("[kernel] aviso póstumo de {} perdido (buzón de {} lleno Y correo desbordado)", src, dst);
    -11 // -EAGAIN
}

/// Encola si cabe y el destino vive. msg.from ya viene firmado.
fn try_enqueue(dst: AgentId, msg: Message) -> bool {
    let table = agents();
    let alive = matches!(
        table.get(dst).and_then(|a| a.as_ref()),
        Some(a) if a.state != State::Dead
    );
    if !alive {
        return true; // destino muerto: la carta se quema, no se reintenta
    }
    let dst_agent = table[dst].as_mut().unwrap();
    if dst_agent.mbox.len() >= MBOX_CAP {
        return false;
    }
    dst_agent.mbox.push_back(msg);
    if let State::RecvBlocked(filter) = dst_agent.state {
        if filter_accepts(filter, msg.from) {
            dst_agent.state = State::Ready;
        }
    }
    true
}

static mut DEAD_LETTERS: [Option<(AgentId, Message)>; 64] = [None; 64];

fn dead_letters() -> &'static mut [Option<(AgentId, Message)>; 64] {
    unsafe { &mut *core::ptr::addr_of_mut!(DEAD_LETTERS) }
}

/// El cartero del tick (cap. 44): reintenta las cartas muertas.
pub fn postal_retry() {
    let dl = dead_letters();
    for carta in dl.iter_mut() {
        if let Some((dst, msg)) = *carta {
            if try_enqueue(dst, msg) {
                *carta = None;
            }
        }
    }
}

/// receive(filtro, &mut buf): notificaciones primero, luego mensajes.
/// Con una señal accionable pendiente: -EINTR (los agentes del sistema
/// son inmunes a señales, así que esto solo lo ven los procesos POSIX
/// que usan la API nativa cruda, y ya comprueban < 0).
pub fn sys_receive(filter: u64, buf_va: u64) -> i64 {
    let m = krecv(filter);
    if m.tag == kos_abi::TAG_INTR {
        return kos_abi::EINTR;
    }
    let from = m.from;
    msg_to_user(buf_va, &m);
    from as i64
}

/// receive normal: INTERRUMPIBLE (cap. 20). Si hay que bloquearse y una
/// señal con algo que hacer está pendiente, devuelve el mensaje
/// sintético TAG_INTR en lugar de dormir.
pub fn krecv(filter: u64) -> Message {
    krecv_inner(filter, true)
}

/// receive del kernel para drenajes que DEBEN completarse (la danza de
/// cancelación del puente): nunca se interrumpe.
pub fn krecv_raw(filter: u64) -> Message {
    krecv_inner(filter, false)
}

fn krecv_inner(filter: u64, interruptible: bool) -> Message {
    let me = task::current_id();
    loop {
        let got: Option<Message> = {
            let table = agents();
            let (msg, took_from_queue) = {
                let a = table[me].as_mut().unwrap();
                if a.notif != 0 && filter_accepts(filter, FROM_KERNEL) {
                    let bits = core::mem::take(&mut a.notif);
                    let mut m = Message::new(TAG_NOTIFY);
                    m.from = FROM_KERNEL;
                    m.data[0] = bits;
                    (Some(m), false)
                } else if let Some(idx) =
                    a.mbox.iter().position(|m| filter_accepts(filter, m.from))
                {
                    (a.mbox.remove(idx), true)
                } else if interruptible && crate::signal::pending_actionable(a) {
                    let mut m = Message::new(kos_abi::TAG_INTR);
                    m.from = FROM_KERNEL;
                    (Some(m), false)
                } else {
                    a.state = State::RecvBlocked(filter);
                    (None, false)
                }
            };
            if took_from_queue {
                // Hay sitio nuevo en mi buzón: despertar a quien esperaba.
                for other in table.iter_mut().flatten() {
                    if other.state == State::SendBlocked(me) {
                        other.state = State::Ready;
                    }
                }
            }
            msg
        };

        match got {
            Some(m) => return m,
            None => task::schedule(),
        }
    }
}

/// map_phys(pa, va, len): ventana MMIO para un driver privilegiado.
pub fn sys_map_phys(pa: u64, va: u64, len: u64) -> i64 {
    use crate::aspace::Perms;
    use kernel::mm::PAGE_SIZE;

    let cur = task::current_id();
    let table = agents();
    let a = table[cur].as_mut().unwrap();
    if !a.privileged {
        return kos_abi::EPERM;
    }
    if pa % PAGE_SIZE != 0 || va % PAGE_SIZE != 0 || len == 0 {
        return EINVAL;
    }
    let Some(asp) = a.aspace.as_mut() else { return EINVAL };
    let pages = (len + PAGE_SIZE - 1) / PAGE_SIZE;
    for i in 0..pages {
        asp.map(va + i * PAGE_SIZE, pa + i * PAGE_SIZE, Perms::UserDevice);
    }
    0
}

/// irq_subscribe(irq): esta línea será una notificación para el llamador.
pub fn sys_irq_subscribe(irq: u64) -> i64 {
    if irq >= 128 {
        return EINVAL;
    }
    irq_owners()[irq as usize] = Some(task::current_id());
    gic::enable(irq as u32);
    0
}

/// irq_ack(irq): el driver terminó con el dispositivo; reabrir la línea.
pub fn sys_irq_ack(irq: u64) -> i64 {
    if irq >= 128 || irq_owners()[irq as usize] != Some(task::current_id()) {
        return EINVAL;
    }
    gic::enable(irq as u32);
    0
}

/// alloc_dma(va, len) → pa: memoria físicamente contigua para drivers.
pub fn sys_alloc_dma(va: u64, len: u64) -> i64 {
    use crate::aspace::Perms;
    use kernel::mm::{pa_to_va, PAGE_SIZE};

    let cur = task::current_id();
    let table = agents();
    let a = table[cur].as_mut().unwrap();
    if !a.privileged {
        return kos_abi::EPERM;
    }
    if va % PAGE_SIZE != 0 || len == 0 {
        return EINVAL;
    }
    let pages = ((len + PAGE_SIZE - 1) / PAGE_SIZE) as usize;
    let Some(pa) = crate::FRAMES.lock().alloc_contiguous(pages) else {
        return -12; // -ENOMEM
    };
    unsafe {
        core::ptr::write_bytes(pa_to_va(pa) as *mut u8, 0, pages * PAGE_SIZE as usize)
    };
    let Some(asp) = a.aspace.as_mut() else { return EINVAL };
    for i in 0..pages as u64 {
        asp.map(va + i * PAGE_SIZE, pa + i * PAGE_SIZE, Perms::UserData);
    }
    pa as i64
}

/// Llamado por el handler de IRQ del kernel: convertir hardware en mensaje.
pub fn deliver_irq(irq: u32) -> bool {
    let Some(owner) = irq_owners()[irq as usize] else { return false };
    // Enmascarar hasta que el driver haga ack: si es level-triggered,
    // volvería a disparar en bucle antes de que el agente llegue a correr.
    gic::disable(irq);
    let table = agents();
    if let Some(a) = table[owner].as_mut() {
        if a.state == State::Dead {
            println!("[kernel] IRQ {} para un agente muerto", irq);
            return true;
        }
        a.notif |= 1 << (irq % 64);
        if let State::RecvBlocked(filter) = a.state {
            if filter_accepts(filter, FROM_KERNEL) {
                a.state = State::Ready;
            }
        }
    }
    true
}
