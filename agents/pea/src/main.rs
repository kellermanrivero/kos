//! El PEA (POSIX Emulation Agent): el genealogista del sistema.
//!
//! El kernel sabe duplicar dominios (fork) y sustituir imágenes (exec);
//! lo que NO sabe es qué significa ser padre, hijo, zombie o huérfano.
//! Eso es política POSIX, y vive aquí: una tabla de parentesco, los
//! códigos de salida pendientes de recoger, y las esperas de wait4.
//!
//! Desde el cap. 13, además, el PEA es el sepulturero: cuando un wait
//! recoge a un difunto, pide al kernel liberar su slot y su pila de
//! kernel (syscall nativa `reap`, solo para privilegiados). Sin esto, la
//! tabla de 64 agentes se agotaba en una tarde de comandos.
//!
//! Protocolo (con el puente del kernel hablando en nombre de cada uno):
//!   PROC_BORN {hijo}  — "he tenido un hijo" (lo envía el padre)
//!   PROC_EXIT {code}  — "muero" (lo envía el moribundo)
//!   PROC_WAIT         — "espero a un hijo" → PROC_WAIT_R {pid, wstatus}
//!   PROC_PPID         — → PROC_PPID_R {pid del padre}

#![no_std]
#![no_main]

use kos_abi::{agents, tag, user, Message, ANY, STACK_PAGES, STACK_TOP};
use kos_fmt::elf::{Elf, PF_W, PF_X};

const MAX: usize = 64;
const ECHILD: i64 = -10;

// ------------------------------ el cargador (cap. 32) -------------------
//
// El exec es POLÍTICA de procesos, y por fin vive donde le toca. El PEA
// lee el binario por el VFS (grants del cap. 15), decide el layout (la
// unión de permisos por página del cap. 7, ahora en espacio de usuario)
// y construye la imagen en un dominio APARCADO del kernel (as_*). El
// kernel ya no sabe qué es un ELF: solo mapea, copia y vigila que W+X
// siga siendo imposible de deletrear.

// 16 MB: binutils estático cabe entero (cap. 37). El BSS del PEA paga
// el precio una vez; el día que duela, el remedio es un grant perezoso.
const BIN_MAX: usize = 16 * 1024 * 1024;
static mut BIN: [u8; BIN_MAX] = [0; BIN_MAX];

fn vfs_call(m: &Message) -> Option<Message> {
    let mut r = Message::new(0);
    (user::call(agents::VFS, m, &mut r) >= 0).then_some(r)
}

/// Lee el binario entero al buffer. Devuelve su tamaño o -errno.
fn slurp(path: &[u8]) -> i64 {
    let bin = unsafe { &mut *core::ptr::addr_of_mut!(BIN) };
    let mut open = Message::new(tag::OPEN);
    open.put_bytes(path);
    let fd = match vfs_call(&open) {
        Some(r) => r.data[0] as i64,
        None => return -5,
    };
    if fd < 0 {
        return fd;
    }
    // READ_BIG deposita en el offset 0 del grant: la ventana otorgada
    // AVANZA con cada tramo (un grant por vuelta, nada que recolocar).
    let mut total = 0usize;
    loop {
        let gid = user::grant(
            agents::VFS,
            unsafe { bin.as_mut_ptr().add(total) } as u64,
            (BIN_MAX - total) as u64,
            true,
        );
        if gid < 0 {
            break;
        }
        let mut rd = Message::new(tag::READ_BIG);
        rd.data[0] = fd as u64;
        rd.data[1] = (BIN_MAX - total) as u64;
        rd.data[2] = gid as u64;
        let n = match vfs_call(&rd) {
            Some(r) => r.data[0] as i64,
            None => -5,
        };
        user::grant_revoke(gid as u32);
        if n <= 0 {
            break;
        }
        total += n as usize;
        if total >= BIN_MAX {
            break;
        }
    }
    let mut close = Message::new(tag::CLOSE);
    close.data[0] = fd as u64;
    let _ = vfs_call(&close);
    if total >= BIN_MAX {
        return -7; // E2BIG: mejor un error honesto que una imagen truncada
    }
    total as i64
}

/// Construye la imagen en un dominio aparcado.
/// → (handle, entry, fin, phdr_va, phnum).
fn build_exec(path: &[u8]) -> Result<(u64, u64, u64, u64, u64), i64> {
    let size = slurp(path);
    if size <= 0 {
        return Err(if size < 0 { size } else { -2 });
    }
    let bin = unsafe { &*core::ptr::addr_of!(BIN) };
    let Ok(elf) = Elf::parse(&bin[..size as usize]) else {
        return Err(-8); // ENOEXEC
    };

    let handle = user::as_new();
    if handle < 0 {
        return Err(handle);
    }
    let h = handle as u64;

    // La unión de permisos por página (la lección del cap. 7, ahora como
    // política de usuario): dos pasadas sobre una tabla pequeña.
    const PG: u64 = 4096;
    const MAXPAG: usize = 4096; // imágenes de hasta 16 MB de extensión
    static mut PAGES: [(u64, u32); MAXPAG] = [(0, 0); MAXPAG];
    let pages = unsafe { &mut *core::ptr::addr_of_mut!(PAGES) };
    let mut npages = 0usize;
    let mut image_end = 0u64;
    for seg in elf.load_segments() {
        if seg.memsz == 0 {
            continue;
        }
        image_end = image_end.max(seg.vaddr + seg.memsz);
        let mut p = seg.vaddr & !(PG - 1);
        let end = (seg.vaddr + seg.memsz + PG - 1) & !(PG - 1);
        while p < end {
            match pages[..npages].iter_mut().find(|(va, _)| *va == p) {
                Some((_, f)) => *f |= seg.flags,
                None => {
                    if npages == MAXPAG {
                        user::as_free(h);
                        return Err(-8);
                    }
                    pages[npages] = (p, seg.flags);
                    npages += 1;
                }
            }
            p += PG;
        }
    }
    for &(va, flags) in &pages[..npages] {
        if flags & PF_X != 0 && flags & PF_W != 0 {
            user::as_free(h);
            return Err(-8); // W+X: no en esta casa (y el kernel tampoco
                            // sabría deletrearlo)
        }
        let perms = if flags & PF_X != 0 {
            2
        } else if flags & PF_W != 0 {
            1
        } else {
            0
        };
        if user::as_map(h, va, PG, perms) < 0 {
            user::as_free(h);
            return Err(-8);
        }
    }
    for seg in elf.load_segments() {
        if seg.filesz == 0 {
            continue;
        }
        let data = &bin[seg.offset as usize..(seg.offset + seg.filesz) as usize];
        if user::as_write(h, seg.vaddr, data) < 0 {
            user::as_free(h);
            return Err(-8);
        }
    }
    // La pila también es decisión del cargador.
    if user::as_map(h, STACK_TOP - STACK_PAGES * PG, STACK_PAGES * PG, 1) < 0 {
        user::as_free(h);
        return Err(-8);
    }
    // ¿Dónde quedaron los program headers en memoria? En el segmento
    // que contiene e_phoff (el primero, en un estático normal). musl
    // los pide via AT_PHDR para encontrar su PT_TLS (cap. 42).
    let (phoff, phnum) = elf.phdr_info();
    let mut phdr_va = 0u64;
    for seg in elf.load_segments() {
        if seg.offset <= phoff && phoff < seg.offset + seg.filesz {
            phdr_va = seg.vaddr + (phoff - seg.offset);
            break;
        }
    }
    Ok((h, elf.entry, image_end, phdr_va, phnum))
}

/// parent[i] = padre del agente i (0 = sin registrar).
static mut PARENT: [u32; MAX] = [0; MAX];
/// zombie[i] = Some(código) si i murió y nadie lo ha recogido.
static mut ZOMBIE: [Option<u32>; MAX] = [None; MAX];
/// waiting[p] = true si el agente p está bloqueado en wait4.
static mut WAITING: [bool; MAX] = [false; MAX];
/// reap falló (el difunto aún agonizaba): reintentar luego.
static mut NEED_REAP: [bool; MAX] = [false; MAX];
/// thread_of[i] = líder del agente i si i es un HILO (cap. 44); 0 = no.
/// Los hilos no son hijos: no dejan zombie, no reciben SIGCHLD su
/// líder, y su muerte solo recicla el slot.
static mut THREAD_OF: [u32; MAX] = [0; MAX];
/// waiter[p] = el agente CONCRETO que espera por los hijos de p (puede
/// ser un hilo del proceso p; la respuesta va a él, no al líder).
static mut WAITER: [u32; MAX] = [0; MAX];

fn thread_of() -> &'static mut [u32; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(THREAD_OF) }
}
fn waiter() -> &'static mut [u32; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(WAITER) }
}
/// El proceso al que pertenece `i`: su líder, o él mismo.
fn proc_of(i: u32) -> u32 {
    let t = thread_of()[i as usize % MAX];
    if t != 0 { t } else { i }
}

/// pgid[i] = grupo de procesos del agente i (0 = su propio slot).
/// Se hereda en fork; setpgid lo cambia; kill(-pgid) barre el grupo.
/// Es el cimiento del job control (cap. 43) — y lo que a kill10 de
/// LTP le faltaba para poder matar a sus hijos de una tacada.
static mut PGID: [u32; MAX] = [0; MAX];
/// El primer padre que vimos: ese es init, el adoptante universal.
static mut INIT: u32 = 0;

fn pgid() -> &'static mut [u32; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(PGID) }
}

/// El grupo efectivo de `i`: lo apuntado, o él mismo si nadie lo tocó.
fn pgid_of(i: usize) -> u32 {
    let g = pgid()[i];
    if g != 0 { g } else { i as u32 }
}

fn parent() -> &'static mut [u32; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(PARENT) }
}
fn zombie() -> &'static mut [Option<u32>; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(ZOMBIE) }
}
fn waiting() -> &'static mut [bool; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(WAITING) }
}
fn need_reap() -> &'static mut [bool; MAX] {
    unsafe { &mut *core::ptr::addr_of_mut!(NEED_REAP) }
}
fn init_id() -> u32 {
    unsafe { core::ptr::addr_of!(INIT).read() }
}

/// ¿Tiene `p` algún zombie que recoger? Devuelve (hijo, código).
fn reap_for(p: u32) -> Option<(usize, u32)> {
    for child in 0..MAX {
        if parent()[child] == p {
            if let Some(code) = zombie()[child] {
                zombie()[child] = None;
                parent()[child] = 0; // recogido: fin de la genealogía
                return Some((child, code));
            }
        }
    }
    None
}

fn send_wait_reply(to: u32, pid: i64, code: u32) {
    let mut r = Message::new(tag::PROC_WAIT_R);
    r.data[0] = pid as u64;
    // code empaqueta sig<<8|exit (cap. 42): con señal, el wstatus POSIX
    // es la señal en los 7 bits bajos (WIFSIGNALED); sin ella, code<<8.
    let (sig, exitc) = (code >> 8, code & 0xff);
    r.data[1] = if sig != 0 { sig as u64 } else { (exitc << 8) as u64 };
    user::send(to, &r);
}

/// Pedir al kernel la tumba del difunto. Si aún agoniza (su PROC_EXIT
/// nos llegó antes de que terminara de morir), se reintenta más tarde.
fn try_reap(child: usize) {
    if user::reap(child as u32) < 0 {
        need_reap()[child] = true;
    }
}

#[no_mangle]
pub extern "C" fn umain(_x0: u64, _x1: u64) -> ! {
    let mut msg = Message::new(0);
    loop {
        // Tumbas pendientes de la vuelta anterior.
        for c in 0..MAX {
            if need_reap()[c] && user::reap(c as u32) >= 0 {
                need_reap()[c] = false;
            }
        }

        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        let from = from as u32;

        match msg.tag {
            tag::THREAD_BORN => {
                let (tid, lead) = (msg.data[0] as usize, msg.data[1] as u32);
                if tid < MAX {
                    thread_of()[tid] = lead;
                    zombie()[tid] = None;
                    // El hilo comparte el pgid del grupo, claro.
                    pgid()[tid] = pgid_of(lead as usize);
                }
                continue; // sin respuesta
            }

            tag::PROC_BORN => {
                let child = msg.data[0] as usize;
                if child < MAX {
                    parent()[child] = proc_of(from);
                    // Un slot reciclado no hereda deudas de su vida anterior.
                    zombie()[child] = None;
                    // El hijo nace en el grupo del padre (POSIX, cap. 43).
                    pgid()[child] = pgid_of(from as usize);
                }
                if init_id() == 0 {
                    // El primer proceso que forkea es init: el adoptante.
                    unsafe { core::ptr::addr_of_mut!(INIT).write(from) };
                }
            }

            tag::PROC_EXIT => {
                // code | señal<<8: el empaquetado interno de la tumba.
                let code = (msg.data[0] & 0xff) as u32 | ((msg.data[1] & 0xff) as u32) << 8;
                let me = from as usize;
                if me >= MAX {
                    continue;
                }
                // ¿Un HILO? Funeral íntimo (cap. 44): ni zombie, ni
                // SIGCHLD, ni herencias — reciclar el slot y a otra cosa.
                if thread_of()[me] != 0 {
                    thread_of()[me] = 0;
                    try_reap(me);
                    continue;
                }
                // Un PROCESO que muere arrastra a sus hilos (exit_group,
                // o una señal fatal al líder): sentencia inmediata.
                for i in 0..MAX {
                    if thread_of()[i] == from {
                        let _ = user::sig_post(i as u32, 9);
                    }
                }
                let p = parent()[me];
                // SIGCHLD al padre (cap. 42): dormía desde el cap. 14 —
                // nadie lo enviaba porque nadie lo escuchaba. El runtest
                // de libc-test lo escucha (sigtimedwait). Para quien no,
                // es inofensivo: su acción por defecto es ignorar.
                if p != 0 {
                    user::sig_post(p, 17);
                }
                if p != 0 && waiting()[p as usize] {
                    // El padre ya esperaba: entrega inmediata — al hilo
                    // concreto que llamó a wait4 (cap. 44).
                    waiting()[p as usize] = false;
                    let w = waiter()[p as usize];
                    let destino = if w != 0 { w } else { p };
                    waiter()[p as usize] = 0;
                    parent()[me] = 0;
                    send_wait_reply(destino, me as i64, code);
                    try_reap(me);
                } else if p != 0 {
                    zombie()[me] = Some(code); // a la sala de espera
                } else {
                    // Nadie lo registró (¿agente no-POSIX?): tumba directa.
                    try_reap(me);
                }
                // Los hijos del muerto quedan huérfanos: los adopta init,
                // cuyo bucle de wait los recogerá como propios.
                let adopter = if init_id() != from { init_id() } else { 0 };
                for c in 0..MAX {
                    if parent()[c] == from {
                        parent()[c] = adopter;
                    }
                }
                // Si init ya estaba esperando, dale un huérfano zombie ya.
                let ii = init_id() as usize;
                if adopter != 0 && waiting()[ii] {
                    if let Some((child, ccode)) = reap_for(adopter) {
                        waiting()[ii] = false;
                        send_wait_reply(adopter, child as i64, ccode);
                        try_reap(child);
                    }
                }
            }

            tag::PROC_WAIT => {
                // Un hilo espera por los hijos DEL PROCESO (cap. 44).
                let p = proc_of(from);
                match reap_for(p) {
                    Some((child, code)) => {
                        send_wait_reply(from, child as i64, code);
                        try_reap(child);
                    }
                    None => {
                        let has_kids = (0..MAX).any(|c| parent()[c] == p);
                        if has_kids {
                            waiting()[p as usize] = true; // a dormir
                            waiter()[p as usize] = from; // y responderle a ÉL
                        } else {
                            send_wait_reply(from, ECHILD, 0);
                        }
                    }
                }
            }

            // El tty vio un Ctrl-C: repartir SIGINT al "primer plano".
            // Grupos de proceso de los pobres: son primer plano los hijos
            // de un waiter cuyo propio padre también espera (sh esperando
            // un comando, con init esperando a sh), siempre que no estén
            // ellos mismos esperando a nadie. Así el Ctrl-C mata al
            // comando (o a toda la tubería), nunca al shell ni a init.
            tag::TTY_INT if from == kos_abi::agents::TTY => {
                for c in 0..MAX {
                    let p = parent()[c] as usize;
                    if p == 0 || zombie()[c].is_some() || waiting()[c] {
                        continue;
                    }
                    let gp = parent()[p] as usize;
                    if waiting()[p] && gp != 0 && waiting()[gp] {
                        user::sig_post(c as u32, 2); // SIGINT
                    }
                }
            }

            // Cancelación por señal (cap. 20): el que esperaba en wait4
            // fue interrumpido — olvidar su espera y acusar recibo.
            tag::RPC_ABORT => {
                waiting()[from as usize % MAX] = false;
                let mut r = Message::new(tag::RPC_ABORT_R);
                r.corr = msg.corr;
                user::send(from, &r);
            }

            // El servicio de exec (cap. 32): el puente pide, el PEA carga.
            tag::EXEC_REQ => {
                let mut path = [0u8; 32];
                let len = msg.get_bytes(&mut path);
                let mut r = Message::new(tag::EXEC_R);
                r.corr = msg.corr;
                match build_exec(&path[..len]) {
                    Ok((h, entry, end, phdr_va, phnum)) => {
                        r.data[0] = h;
                        r.data[1] = entry;
                        r.data[2] = end;
                        r.data[3] = phdr_va;
                        r.data[4] = phnum;
                    }
                    Err(e) => r.data[0] = e as u64,
                }
                user::send(from, &r);
            }

            tag::PGID => {
                let mut r = Message::new(tag::PGID_R);
                r.corr = msg.corr;
                let who = |pid: u64| -> usize {
                    if pid == 0 { from as usize } else { pid as usize }
                };
                r.data[0] = match msg.data[0] {
                    0 => {
                        // setpgid(pid, pgid): pgid 0 = el propio pid.
                        let p = who(msg.data[1]) % MAX;
                        let g = if msg.data[2] == 0 { p as u32 } else { msg.data[2] as u32 };
                        pgid()[p] = g;
                        0
                    }
                    _ => pgid_of(who(msg.data[1]) % MAX) as u64, // getpgid
                };
                user::send(from, &r);
                continue;
            }

            tag::KILL_GROUP => {
                // kill(-pgid) / kill(0): barrer el grupo entero (cap. 43).
                // Sin esto, los hijos de kill10 quedaban huérfanos VIVOS
                // para siempre — 64 slots comidos por inmortales.
                let mut r = Message::new(tag::KILL_GROUP_R);
                r.corr = msg.corr;
                let g = if msg.data[0] == 0 { pgid_of(from as usize) } else { msg.data[0] as u32 };
                let sig = msg.data[1] as u32;
                let mut tocados: i64 = 0;
                for i in 0..MAX {
                    // Solo procesos vivos registrados en la genealogía
                    // (o el propio cabeza de grupo).
                    let es_del_grupo = pgid_of(i) == g
                        && (parent()[i] != 0 || i == g as usize);
                    if es_del_grupo && user::sig_post(i as u32, sig) == 0 {
                        tocados += 1;
                    }
                }
                r.data[0] = if tocados > 0 { tocados as u64 } else { (-3i64) as u64 };
                user::send(from, &r);
                continue;
            }

            tag::PROC_PPID => {
                let mut r = Message::new(tag::PROC_PPID_R);
                r.data[0] = parent().get(from as usize).copied().unwrap_or(0) as u64;
                user::send(from, &r);
            }

            _ => {}
        }
    }
}
