//! El silo: un runtime de agentes LIGEROS dentro de un solo agente de
//! kernel.
//!
//! Los agentes del kernel (dominio + pila + mailbox) cuestan decenas de
//! KB: perfectos para drivers, carísimos para "un actor por usuario".
//! Erlang y Orleans resuelven eso multiplexando miles de actores sobre
//! pocos hilos. El silo es esa idea en miniatura — y desde el cap. 18,
//! con el ciclo de vida completo:
//!
//!  - **Activación virtual (Orleans):** un actor se nombra, no se crea.
//!    La primera invocación a "count-a" lo materializa; las demás lo
//!    encuentran. El nombre decide el comportamiento: echo-*, count-*,
//!    boom-*.
//!  - **Desactivación (Orleans):** solo caben unos pocos actores ACTIVOS
//!    a la vez. Al activar uno más, el más ocioso se desactiva: su
//!    estado pasa al almacén y la próxima invocación lo resucita CON su
//!    memoria intacta. El actor es eterno; su activación, efímera.
//!  - **Supervisión (Erlang):** si un actor falla, el supervisor lo
//!    reinicia con estado limpio... hasta un límite. Al tercer reinicio
//!    el supervisor se rinde y lo marca abandonado (give up, también es
//!    una estrategia).
//!  - **Links (Erlang):** dos actores enlazados comparten destino — si
//!    uno se estrella, el otro cae con él y ambos renacen limpios.
//!    *Let it crash* no es individual: es una política de grupo.

#![no_std]
#![no_main]

use kos_abi::{agents, tag, user, Message, ANY};

const MAX_ACTORS: usize = 32;
const MAX_ACTIVE: usize = 4;
const MAX_RESTARTS: u64 = 3;
const MAX_LINKS: usize = 16;
const MBOX: usize = 8;

#[derive(Clone, Copy)]
struct Actor {
    name: [u8; 16],
    name_len: usize,
    state: u64,
    msgs: u64,
    restarts: u64,
    /// Avisos de monitor recibidos (muertes ajenas presenciadas).
    events: u64,
    /// La fila existe (el "almacén": el estado sobrevive aquí).
    exists: bool,
    /// Materializado ahora mismo (cuenta contra MAX_ACTIVE).
    active: bool,
    /// El supervisor se rindió con él.
    abandoned: bool,
    /// Reloj LRU: cuándo se le invocó por última vez.
    last: u64,
    /// El buzón del actor (cap. 28): (clase, valor). Clase 0 = cast,
    /// clase 1 = DOWN de un monitor. Acotado: sin sitio, se pierde y
    /// se confiesa (el backpressure fino es el ejercicio).
    mbox: [(u8, u64); MBOX],
    mb_h: usize,
    mb_n: usize,
}

const NONE: Actor = Actor {
    name: [0; 16],
    name_len: 0,
    state: 0,
    msgs: 0,
    restarts: 0,
    events: 0,
    exists: false,
    active: false,
    abandoned: false,
    last: 0,
    mbox: [(0, 0); MBOX],
    mb_h: 0,
    mb_n: 0,
};
static mut ACTORS: [Actor; MAX_ACTORS] = [NONE; MAX_ACTORS];
static mut LINKS: [Option<(usize, usize)>; MAX_LINKS] = [None; MAX_LINKS];
/// Monitores (direccionales): (vigía, objetivo).
static mut MONITORS: [Option<(usize, usize)>; MAX_LINKS] = [None; MAX_LINKS];
static mut CLOCK: u64 = 0;

fn actors() -> &'static mut [Actor; MAX_ACTORS] {
    unsafe { &mut *core::ptr::addr_of_mut!(ACTORS) }
}
fn links() -> &'static mut [Option<(usize, usize)>; MAX_LINKS] {
    unsafe { &mut *core::ptr::addr_of_mut!(LINKS) }
}
fn monitors() -> &'static mut [Option<(usize, usize)>; MAX_LINKS] {
    unsafe { &mut *core::ptr::addr_of_mut!(MONITORS) }
}
fn tick() -> u64 {
    unsafe {
        let c = &mut *core::ptr::addr_of_mut!(CLOCK);
        *c += 1;
        *c
    }
}

/// El "código" de cada clase de actor: estado × argumento → (estado, Ok).
/// Err = el actor se estrella (y el supervisor decide qué hacer).
fn behave(name: &[u8], state: u64, arg: u64) -> Result<(u64, u64), ()> {
    if name.starts_with(b"echo-") {
        Ok((state + 1, arg))
    } else if name.starts_with(b"count-") {
        let s = state + arg;
        Ok((s, s))
    } else if name.starts_with(b"boom-") {
        // Un actor con un bug: explota cada tercera invocación.
        if (state + 1) % 3 == 0 {
            Err(())
        } else {
            Ok((state + 1, state + 1))
        }
    } else if name.starts_with(b"ping-") || name.starts_with(b"pong-") {
        Ok((state + 1, arg)) // el peloteo lo orquesta route_cast
    } else {
        Ok((state, u64::MAX)) // clase desconocida: actor /dev/null
    }
}

/// ¿A quién le pasa la pelota este actor? (el enrutado de los casts)
fn route_cast(name: &[u8]) -> Option<[u8; 16]> {
    let mut out = [0u8; 16];
    let n = name.len().min(16);
    out[..n].copy_from_slice(&name[..n]);
    if name.starts_with(b"ping-") {
        out[..5].copy_from_slice(b"pong-");
    } else if name.starts_with(b"pong-") {
        out[..5].copy_from_slice(b"ping-");
    } else {
        return None;
    }
    Some(out)
}

/// Encola en el buzón del actor `i`. false = buzón lleno (se confiesa).
fn enqueue(i: usize, kind: u8, val: u64) -> bool {
    let a = &mut actors()[i];
    if a.mb_n >= MBOX {
        user::debug_print("[silo] buzon lleno: mensaje perdido (confesado)\n");
        return false;
    }
    let t = (a.mb_h + a.mb_n) % MBOX;
    a.mbox[t] = (kind, val);
    a.mb_n += 1;
    true
}

/// La bomba de buzones (cap. 28): procesa correo pendiente hasta que
/// todo quede en silencio — con presupuesto, que un bucle de casts no
/// debe secuestrar al silo.
fn silo_pump() {
    let mut budget = 256;
    loop {
        let Some(i) = actors()
            .iter()
            .position(|a| a.exists && !a.abandoned && a.mb_n > 0)
        else {
            break;
        };
        if budget == 0 {
            user::debug_print("[silo] presupuesto del pump agotado\n");
            break;
        }
        budget -= 1;
        let (kind, val) = {
            let a = &mut actors()[i];
            let m = a.mbox[a.mb_h];
            a.mb_h = (a.mb_h + 1) % MBOX;
            a.mb_n -= 1;
            m
        };
        if kind == 1 {
            // Un DOWN de verdad: consumido del buzón, no un contador mágico.
            actors()[i].events += 1;
            store_save(i);
            user::debug_print("[silo] DOWN entregado: el monitor proceso la noticia\n");
            continue;
        }
        let (name, nlen, state) = {
            let a = &mut actors()[i];
            a.msgs += 1;
            a.last = tick();
            (a.name, a.name_len, a.state)
        };
        match behave(&name[..nlen], state, val) {
            Ok((st, _)) => {
                actors()[i].state = st;
                store_save(i);
                if val > 0 {
                    if let Some(dest) = route_cast(&name[..nlen]) {
                        let dlen = nlen;
                        if let Some(j) = activate(&dest[..dlen]) {
                            enqueue(j, 0, val - 1);
                        }
                    }
                }
            }
            Err(()) => {
                supervise_crash(i);
                store_save(i);
                propagate_links(i);
                notify_monitors(i);
            }
        }
    }
}

// ---------------------------------------- el almacén externo (cap. 23) --
//
// El sueño Orleans, cumplido con la escritura del cap. 21: el estado de
// cada actor vive en /disk/silo.store, un registro de 48 bytes por fila.
// Cada mutación persiste SU registro (SEEK + WRITE por el VFS, como un
// proceso cualquiera: el silo también es solo un agente), y al arrancar
// se carga el censo entero con un READ_BIG. Un actor sobrevive así no
// solo a su desactivación — sobrevive al APAGADO DE LA MÁQUINA.

const REC: usize = 48;

static mut STORE_FD: i64 = -2; // -2 = sin intentar, -1 = sin almacén
/// 0 = el silo primero (silo.store); 2 = el segundo (silo2.store).
static mut INSTANCE: u64 = 0;

fn store_path() -> &'static [u8] {
    if unsafe { core::ptr::addr_of!(INSTANCE).read() } == 2 {
        b"/disk/silo2.store"
    } else {
        b"/disk/silo.store"
    }
}

fn vfs_call(m: &Message) -> Option<Message> {
    let mut r = Message::new(0);
    (user::call(agents::VFS, m, &mut r) >= 0).then_some(r)
}

fn store_save(i: usize) {
    let fd = unsafe { core::ptr::addr_of!(STORE_FD).read() };
    if fd < 0 {
        return;
    }
    let a = &actors()[i];
    let mut rec = [0u8; REC];
    rec[..16].copy_from_slice(&a.name);
    rec[16] = a.name_len as u8;
    rec[17] = a.abandoned as u8;
    rec[24..32].copy_from_slice(&a.state.to_le_bytes());
    rec[32..40].copy_from_slice(&a.msgs.to_le_bytes());
    rec[40..48].copy_from_slice(&a.restarts.to_le_bytes());
    // SEEK al registro y dos trozos de 24 bytes (caben inline).
    let mut s = Message::new(tag::SEEK);
    s.data[0] = fd as u64;
    s.data[1] = (i * REC) as u64;
    s.data[2] = 0;
    if vfs_call(&s).is_none() {
        return;
    }
    for half in 0..2 {
        let mut w = Message::new(tag::WRITE);
        w.data[0] = fd as u64;
        w.put_bytes(&rec[half * 24..half * 24 + 24]);
        if vfs_call(&w).map(|r| r.data[0] as i64).unwrap_or(-1) <= 0 {
            return;
        }
    }
}

/// Primer contacto: abrir (o crear) el almacén y resucitar el censo.
fn store_init() {
    let tried = unsafe { core::ptr::addr_of!(STORE_FD).read() };
    if tried != -2 {
        return;
    }
    let mut open = Message::new(tag::OPEN);
    open.data[0] = 0x40; // O_CREAT: la primera vez también cuenta
    open.put_bytes(store_path());
    let fd = match vfs_call(&open) {
        Some(r) => r.data[0] as i64,
        None => -1,
    };
    unsafe { core::ptr::addr_of_mut!(STORE_FD).write(fd) };
    if fd < 0 {
        user::debug_print("[silo] sin almacen (no hay disco): actores efimeros\n");
        return;
    }
    // Cargar todo el censo de una vez, por grant.
    let mut buf = [0u8; MAX_ACTORS * REC];
    let gid = user::grant(agents::VFS, buf.as_mut_ptr() as u64, buf.len() as u64, true);
    if gid >= 0 {
        let mut rd = Message::new(tag::READ_BIG);
        rd.data[0] = fd as u64;
        rd.data[1] = buf.len() as u64;
        rd.data[2] = gid as u64;
        let n = vfs_call(&rd).map(|r| r.data[0] as i64).unwrap_or(0).max(0) as usize;
        user::grant_revoke(gid as u32);
        let mut vivos = 0;
        for i in 0..(n / REC) {
            let rec = &buf[i * REC..(i + 1) * REC];
            if rec[16] == 0 {
                continue;
            }
            let mut a = NONE;
            a.name.copy_from_slice(&rec[..16]);
            a.name_len = (rec[16] as usize).min(16);
            a.abandoned = rec[17] != 0;
            a.state = u64::from_le_bytes(rec[24..32].try_into().unwrap());
            a.msgs = u64::from_le_bytes(rec[32..40].try_into().unwrap());
            a.restarts = u64::from_le_bytes(rec[40..48].try_into().unwrap());
            a.exists = true;
            a.active = false; // todos despiertan dormidos: activación virtual
            actors()[i] = a;
            vivos += 1;
        }
        if vivos > 0 {
            user::debug_print("[silo] censo resucitado del almacen de disco\n");
        }
    }
    // Volver el cursor al principio para futuros SEEK absolutos.
    let mut s = Message::new(tag::SEEK);
    s.data[0] = fd as u64;
    let _ = vfs_call(&s);
}

/// Los monitores del caído se enteran — sin morir (a diferencia del link).
fn notify_monitors(crashed: usize) {
    for m in monitors().iter() {
        if let Some((watcher, target)) = *m {
            if target == crashed && actors()[watcher].exists {
                // Desde el cap. 28, la noticia es un MENSAJE: espera en
                // el buzón del vigía hasta que la bomba la entregue.
                enqueue(watcher, 1, crashed as u64);
            }
        }
    }
}

/// Si ya hay MAX_ACTIVE actores materializados, desactiva al más ocioso
/// (menor LRU), conservando su estado en la fila: el almacén de Orleans.
fn make_room(keep: Option<usize>) {
    let table = actors();
    loop {
        let active = table.iter().filter(|a| a.active).count();
        if active < MAX_ACTIVE {
            return;
        }
        let victim = table
            .iter()
            .enumerate()
            .filter(|(i, a)| a.active && Some(*i) != keep)
            .min_by_key(|(_, a)| a.last)
            .map(|(i, _)| i);
        match victim {
            Some(v) => {
                table[v].active = false;
                user::debug_print("[silo] actor ocioso desactivado (su estado queda en el almacen)\n");
            }
            None => return,
        }
    }
}

/// Encuentra o ACTIVA al actor llamado `name` (resucitándolo del almacén
/// si hizo falta desactivarlo algún día).
fn activate(name: &[u8]) -> Option<usize> {
    let n = name.len().min(16);
    let existing = actors()
        .iter()
        .position(|a| a.exists && &a.name[..a.name_len] == &name[..n]);
    if let Some(i) = existing {
        if !actors()[i].active && !actors()[i].abandoned {
            make_room(Some(i));
            actors()[i].active = true;
            user::debug_print("[silo] actor reactivado: recuerda su estado\n");
        }
        return Some(i);
    }
    let slot = actors().iter().position(|a| !a.exists)?;
    make_room(None);
    let mut a = NONE;
    a.name[..n].copy_from_slice(&name[..n]);
    a.name_len = n;
    a.exists = true;
    a.active = true;
    actors()[slot] = a;
    store_save(slot);
    user::debug_print("[silo] actor activado\n");
    Some(slot)
}

/// El supervisor ante un crash: reinicio con estado limpio... o rendirse.
/// Devuelve true si el actor quedó abandonado.
fn supervise_crash(i: usize) -> bool {
    let a = &mut actors()[i];
    a.state = 0;
    a.restarts += 1;
    if a.restarts >= MAX_RESTARTS {
        a.abandoned = true;
        a.active = false;
        user::debug_print("[silo] demasiados reinicios: actor ABANDONADO por el supervisor\n");
        true
    } else {
        user::debug_print("[silo] actor estrellado; reiniciado\n");
        false
    }
}

/// Propaga la caída por los links (Erlang): los enlazados caen también.
fn propagate_links(crashed: usize) {
    for l in links().iter() {
        if let Some((x, y)) = *l {
            let other = if x == crashed {
                y
            } else if y == crashed {
                x
            } else {
                continue;
            };
            if actors()[other].exists && !actors()[other].abandoned {
                user::debug_print("[silo] link: la caida arrastra al actor enlazado\n");
                supervise_crash(other);
                notify_monitors(other);
                store_save(other);
            }
        }
    }
}

#[no_mangle]
pub extern "C" fn umain(instance: u64, _x1: u64) -> ! {
    unsafe { core::ptr::addr_of_mut!(INSTANCE).write(instance) };
    let mut msg = Message::new(0);
    loop {
        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        let from = from as u32;
        let mut reply = Message::new(0);
        reply.corr = msg.corr;

        match msg.tag {
            tag::SILO_CALL => {
                store_init();
                let mut name = [0u8; 32];
                let nlen = msg.get_bytes(&mut name);
                reply.tag = tag::SILO_CALL_R;
                match activate(&name[..nlen.min(16)]) {
                    Some(i) if actors()[i].abandoned => {
                        reply.data[0] = 0;
                        reply.data[1] = 2; // abandonado: el supervisor se rindió
                    }
                    Some(i) => {
                        let now = tick();
                        let a = &mut actors()[i];
                        a.msgs += 1;
                        a.last = now;
                        match behave(&name[..nlen], a.state, msg.data[0]) {
                            Ok((state, result)) => {
                                a.state = state;
                                reply.data[0] = result;
                                store_save(i); // verdad = el almacén
                            }
                            Err(()) => {
                                let abandoned = supervise_crash(i);
                                store_save(i);
                                propagate_links(i);
                                notify_monitors(i);
                                reply.data[0] = 0;
                                reply.data[1] = if abandoned { 2 } else { 1 };
                            }
                        }
                    }
                    None => reply.data[0] = u64::MAX, // silo lleno
                }
            }

            tag::SILO_CAST => {
                store_init();
                let mut name = [0u8; 32];
                let nlen = msg.get_bytes(&mut name);
                reply.tag = tag::SILO_CAST_R;
                reply.data[0] = (match activate(&name[..nlen.min(16)]) {
                    Some(i) => {
                        if enqueue(i, 0, msg.data[0]) {
                            0
                        } else {
                            -11i64 // EAGAIN: buzón lleno
                        }
                    }
                    None => -28,
                }) as u64;
            }

            // ---- migración entre silos (cap. 30) -------------------------
            tag::SILO_MIGRATE => {
                store_init();
                let mut name = [0u8; 32];
                let nlen = msg.get_bytes(&mut name);
                let dest = msg.data[0] as u32;
                reply.tag = tag::SILO_MIGRATE_R;
                reply.data[0] = (|| -> i64 {
                    let Some(i) = actors()
                        .iter()
                        .position(|a| a.exists && &a.name[..a.name_len] == &name[..nlen.min(16)])
                    else {
                        return -2; // ENOENT: aquí no vive nadie con ese nombre
                    };
                    let my_slot = if unsafe { core::ptr::addr_of!(INSTANCE).read() } == 2 {
                        agents::SILO2
                    } else {
                        agents::SILO
                    };
                    if dest == my_slot {
                        return 0; // ya vive aquí: mudanza de cero metros
                    }
                    let a = actors()[i];
                    // La oferta: el registro entero en un mensaje.
                    let mut offer = Message::new(tag::SILO_TAKE);
                    offer.data[0] = a.state;
                    offer.corr = ((a.abandoned as u64) << 63)
                        | ((a.restarts & 0xffff) << 32)
                        | (a.msgs & 0xffff_ffff);
                    offer.put_bytes(&a.name[..a.name_len]);
                    let mut ack = Message::new(0);
                    if user::call(dest, &offer, &mut ack) < 0
                        || ack.tag != tag::SILO_TAKE_R
                        || (ack.data[0] as i64) < 0
                    {
                        return -111; // ECONNREFUSED: el destino no lo acogió
                    }
                    // Acuse recibido: aquí ya no vive. Borrar fila, links,
                    // monitores, y su registro del almacén.
                    actors()[i] = NONE;
                    for l in links().iter_mut() {
                        if matches!(*l, Some((x, y)) if x == i || y == i) {
                            *l = None;
                        }
                    }
                    for m in monitors().iter_mut() {
                        if matches!(*m, Some((x, y)) if x == i || y == i) {
                            *m = None;
                        }
                    }
                    store_save(i); // fila vacía: name_len 0 = tumba
                    // Contárselo al directorio (fire-and-forget): el
                    // directorio refleja las mudanzas, no las gobierna.
                    let mut set = Message::new(tag::DIR_SET);
                    set.data[0] = dest as u64;
                    set.put_bytes(&a.name[..a.name_len]);
                    let _ = user::send(agents::GDIR, &set);
                    user::debug_print("[silo] actor emigrado: aqui ya no vive\n");
                    0
                })() as u64;
            }

            tag::SILO_TAKE => {
                store_init();
                let mut name = [0u8; 32];
                let nlen = msg.get_bytes(&mut name);
                reply.tag = tag::SILO_TAKE_R;
                reply.data[0] = (|| -> i64 {
                    let n = nlen.min(16);
                    if actors()
                        .iter()
                        .any(|a| a.exists && &a.name[..a.name_len] == &name[..n])
                    {
                        return -17; // EEXIST: ya hay un vecino con ese nombre
                    }
                    let Some(slot) = actors().iter().position(|a| !a.exists) else {
                        return -28;
                    };
                    let mut a = NONE;
                    a.name[..n].copy_from_slice(&name[..n]);
                    a.name_len = n;
                    a.state = msg.data[0];
                    a.msgs = msg.corr & 0xffff_ffff;
                    a.restarts = (msg.corr >> 32) & 0xffff;
                    a.abandoned = msg.corr >> 63 != 0;
                    a.exists = true;
                    a.active = false; // llega DORMIDO: puro Orleans
                    actors()[slot] = a;
                    store_save(slot);
                    user::debug_print("[silo] actor inmigrante acogido (dormido)\n");
                    0
                })() as u64;
            }

            tag::SILO_LINK | tag::SILO_MONITOR => {
                store_init();
                // bytes = "a b": enlazar/monitorizar (activando si toca).
                let mut buf = [0u8; 32];
                let len = msg.get_bytes(&mut buf);
                reply.tag = if msg.tag == tag::SILO_LINK {
                    tag::SILO_LINK_R
                } else {
                    tag::SILO_MONITOR_R
                };
                let mut parts = buf[..len].split(|&b| b == b' ');
                let (a, b) = (parts.next().unwrap_or(&[]), parts.next().unwrap_or(&[]));
                reply.data[0] = (|| -> i64 {
                    if a.is_empty() || b.is_empty() {
                        return -22; // EINVAL
                    }
                    let (Some(i), Some(j)) = (activate(a), activate(b)) else {
                        return -28; // ENOSPC: silo lleno
                    };
                    let table = if msg.tag == tag::SILO_LINK { links() } else { monitors() };
                    let Some(slot) = table.iter().position(|l| l.is_none()) else {
                        return -28;
                    };
                    table[slot] = Some((i, j));
                    0
                })() as u64;
            }

            tag::SILO_LIST => {
                store_init();
                let n = msg.data[0] as usize;
                reply.tag = tag::SILO_LIST_R;
                let found = actors().iter().filter(|a| a.exists).nth(n).map(|a| {
                    (a.name, a.name_len, a.msgs, a.restarts, a.events, a.active, a.abandoned)
                });
                if let Some((name, len, msgs, restarts, events, active, abandoned)) = found {
                    reply.put_bytes(&name[..len]);
                    // data[2..6] es la carga: lo demás, empaquetado en data[0]:
                    // [63:60]=estado, [59:48]=eventos, [47:32]=reinicios,
                    // [31:0]=msgs.
                    let status: u64 = if abandoned { 2 } else if active { 0 } else { 1 };
                    reply.data[0] = (status << 60)
                        | ((events & 0xfff) << 48)
                        | ((restarts & 0xffff) << 32)
                        | (msgs & 0xffff_ffff);
                } else {
                    reply.put_bytes(&[]);
                }
            }

            _ => continue,
        }
        user::send(from, &reply);
        // Tras cada mensaje externo: drenar los buzones internos.
        silo_pump();
    }
}
