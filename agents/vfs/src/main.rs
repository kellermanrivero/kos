//! El agente VFS: la centralita de los archivos.
//!
//! Desde el capítulo 13 el modelo es el de UNIX de verdad, en dos pisos:
//!
//!  - Una tabla GLOBAL de archivos abiertos (`OFS`): nodo + offset +
//!    contador de referencias. Aquí vive "el archivo abierto".
//!  - Una tabla de descriptores POR PROCESO (`PROCS`): fd pequeño →
//!    índice en la global (o el centinela "consola"). Aquí vive "el fd".
//!
//! fork hereda la tabla del padre (ambos fd apuntan al MISMO archivo
//! abierto: comparten offset, como manda POSIX); dup2 apunta dos fd al
//! mismo sitio; y las tuberías son nodos con un ring buffer donde el VFS
//! aparca a quien no puede atender aún — el mismo patrón que el tty:
//! este agente NUNCA se bloquea.
//!
//! Con ramfs/ext2 sigue hablando en RPC bloqueante (contestan al vuelo).

#![no_std]
#![no_main]

use kos_abi::{agents, tag, user, Message, ANY};

const ENOENT: i64 = -2;
const EBADF: i64 = -9;
const EAGAIN: i64 = -11;
const ENOTDIR: i64 = -20;
const ENFILE: i64 = -23;
const EMFILE: i64 = -24;
const EPIPE: i64 = -32;
const ENAMETOOLONG: i64 = -36;
const ENOSYS: i64 = -38; // "este fd no habla el protocolo grande"
const EIO: i64 = -5;
const EFAULT: i64 = -14;

/// El id que el ramfs usa para su raíz (ver agents/ramfs).
const RAMFS_ROOT: u64 = 0x7fff_ffff;

// ---------------------------------------------------------------- pipes --

const NPIPES: usize = 8;
const PIPE_BUF: usize = 1024;
const NPARK: usize = 8;

#[derive(Clone, Copy)]
struct PReader {
    who: u32,
    want: u8,
}

#[derive(Clone, Copy)]
struct PWriter {
    who: u32,
    len: u8,
    bytes: [u8; 32],
}

struct Pipe {
    used: bool,
    buf: [u8; PIPE_BUF],
    rd: usize,
    len: usize,
    /// Archivos abiertos (no fds) apuntando a cada extremo.
    readers: u32,
    writers: u32,
    // Colas FIFO de aparcados (anillos pequeños).
    pr: [PReader; NPARK],
    pr_h: usize,
    pr_n: usize,
    pw: [PWriter; NPARK],
    pw_h: usize,
    pw_n: usize,
}

const PIPE_FREE: Pipe = Pipe {
    used: false,
    buf: [0; PIPE_BUF],
    rd: 0,
    len: 0,
    readers: 0,
    writers: 0,
    pr: [PReader { who: 0, want: 0 }; NPARK],
    pr_h: 0,
    pr_n: 0,
    pw: [PWriter { who: 0, len: 0, bytes: [0; 32] }; NPARK],
    pw_h: 0,
    pw_n: 0,
};
static mut PIPES: [Pipe; NPIPES] = [PIPE_FREE; NPIPES];

fn pipes() -> &'static mut [Pipe; NPIPES] {
    unsafe { &mut *core::ptr::addr_of_mut!(PIPES) }
}

fn pipe_pop(p: &mut Pipe, want: usize, out: &mut [u8]) -> usize {
    let n = want.min(out.len()).min(p.len);
    for b in out.iter_mut().take(n) {
        *b = p.buf[p.rd];
        p.rd = (p.rd + 1) % PIPE_BUF;
        p.len -= 1;
    }
    n
}

fn pipe_push(p: &mut Pipe, bytes: &[u8]) {
    for &b in bytes {
        p.buf[(p.rd + p.len) % PIPE_BUF] = b;
        p.len += 1;
    }
}

fn reply_read(who: u32, bytes: &[u8]) {
    let mut r = Message::new(tag::READ_R);
    r.corr = 1; // convención: "soy un flujo, no pidas más trozos"
    r.data[0] = 0;
    r.put_bytes(bytes);
    user::send(who, &r);
}

fn reply_write(who: u32, result: i64) {
    let mut r = Message::new(tag::WRITE_R);
    r.data[0] = result as u64;
    user::send(who, &r);
}

/// El motor de la tubería: tras CUALQUIER cambio de estado, drenar todo
/// el progreso posible — datos a lectores aparcados, hueco a escritores
/// aparcados, EOF y EPIPE a quien ya no tiene contraparte.
fn pump(pi: usize) {
    let p = &mut pipes()[pi];
    loop {
        let mut progress = false;

        if p.len > 0 && p.pr_n > 0 {
            let r = p.pr[p.pr_h];
            p.pr_h = (p.pr_h + 1) % NPARK;
            p.pr_n -= 1;
            let mut out = [0u8; 32];
            let want = r.want as usize;
            let n = pipe_pop(p, want, &mut out);
            reply_read(r.who, &out[..n]);
            progress = true;
        }

        if p.pw_n > 0 && PIPE_BUF - p.len >= p.pw[p.pw_h].len as usize {
            let w = p.pw[p.pw_h];
            p.pw_h = (p.pw_h + 1) % NPARK;
            p.pw_n -= 1;
            if p.readers == 0 {
                reply_write(w.who, EPIPE);
            } else {
                pipe_push(p, &w.bytes[..w.len as usize]);
                reply_write(w.who, w.len as i64);
            }
            progress = true;
        }

        // Sin escritores y sin datos: EOF para todo lector aparcado.
        if p.writers == 0 && p.len == 0 && p.pr_n > 0 {
            let r = p.pr[p.pr_h];
            p.pr_h = (p.pr_h + 1) % NPARK;
            p.pr_n -= 1;
            reply_read(r.who, &[]);
            progress = true;
        }

        // Sin lectores: EPIPE para todo escritor aparcado.
        if p.readers == 0 && p.pw_n > 0 {
            let w = p.pw[p.pw_h];
            p.pw_h = (p.pw_h + 1) % NPARK;
            p.pw_n -= 1;
            reply_write(w.who, EPIPE);
            progress = true;
        }

        if !progress {
            break;
        }
    }
    if p.readers == 0 && p.writers == 0 {
        *p = PIPE_FREE; // la tubería vuelve al almacén
    }
}

/// Elimina de todas las tuberías las peticiones aparcadas de un difunto:
/// responderle sería gritar al vacío, y entregarle datos sería perderlos.
fn purge_parked(who: u32) {
    for pi in 0..NPIPES {
        let p = &mut pipes()[pi];
        if !p.used {
            continue;
        }
        let mut keep_r = [PReader { who: 0, want: 0 }; NPARK];
        let mut n = 0;
        for k in 0..p.pr_n {
            let e = p.pr[(p.pr_h + k) % NPARK];
            if e.who != who {
                keep_r[n] = e;
                n += 1;
            }
        }
        p.pr = keep_r;
        p.pr_h = 0;
        p.pr_n = n;

        let mut keep_w = [PWriter { who: 0, len: 0, bytes: [0; 32] }; NPARK];
        let mut n = 0;
        for k in 0..p.pw_n {
            let e = p.pw[(p.pw_h + k) % NPARK];
            if e.who != who {
                keep_w[n] = e;
                n += 1;
            }
        }
        p.pw = keep_w;
        p.pw_h = 0;
        p.pw_n = n;
    }
}

// --------------------------------------- archivos abiertos (tabla global)

#[derive(Clone, Copy, PartialEq)]
enum Node {
    Free,
    /// Un archivo o directorio de un FS: qué agente lo sirve + id + metadatos.
    Fs { fs: u32, id: u64, size: u64, is_dir: bool },
    /// Extremos de una tubería (índice en PIPES).
    PipeR(usize),
    PipeW(usize),
    /// El /proc mínimo (cap. 43): archivos sintéticos con contenido
    /// generado al leer. 0 = meminfo, 1 = version. El arnés de LTP lee
    /// /proc/meminfo antes de CADA examen; sin esto, 476 TBROK.
    Proc(u8),
}

/// Genera el contenido de un nodo /proc. Devuelve la longitud.
fn gen_proc(kind: u8, out: &mut [u8; 256]) -> usize {
    struct W<'a>(&'a mut [u8; 256], usize);
    impl W<'_> {
        fn put(&mut self, s: &str) {
            for b in s.bytes() {
                if self.1 < 256 {
                    self.0[self.1] = b;
                    self.1 += 1;
                }
            }
        }
        fn num(&mut self, mut n: u64) {
            let mut d = [0u8; 20];
            let mut i = 0;
            loop {
                d[i] = b'0' + (n % 10) as u8;
                n /= 10;
                i += 1;
                if n == 0 {
                    break;
                }
            }
            while i > 0 {
                i -= 1;
                if self.1 < 256 {
                    self.0[self.1] = d[i];
                    self.1 += 1;
                }
            }
        }
    }
    let mut w = W(out, 0);
    match kind {
        0 => {
            // Los números de verdad: marcos libres del kernel, en kB.
            let libres_kb = user::mem_info() * 4;
            w.put("MemTotal:       524288 kB\n");
            w.put("MemFree:        ");
            w.num(libres_kb);
            w.put(" kB\n");
            w.put("MemAvailable:   ");
            w.num(libres_kb);
            w.put(" kB\n");
            w.put("Buffers:        0 kB\n");
            w.put("Cached:         0 kB\n");
            w.put("SwapTotal:      0 kB\n");
            w.put("SwapFree:       0 kB\n");
        }
        _ => {
            w.put("Linux version 6.0.0-kos (kos@kos) #42 SMP\n");
        }
    }
    w.1
}

#[derive(Clone, Copy)]
struct Of {
    node: Node,
    /// offset de lectura, o índice de readdir si es directorio.
    pos: u64,
    /// Cuántos fd (de cualquier proceso) apuntan aquí.
    refs: u32,
    /// Bitmask de montajes ya emitidos en el readdir de la raíz.
    emitted: u8,
    /// Los flags del open (cap. 38): la respuesta verdadera a F_GETFL.
    /// BFD pregunta antes de escribir un archive; mentirle cuesta un `ar`.
    flags: u32,
    /// La ruta absoluta con que se abrió (cap. 40): openat(dirfd, "aa")
    /// resuelve "aa" contra ESTA ruta del dirfd, no contra el cwd.
    path: [u8; 32],
    plen: u8,
    /// Lock consultivo de fcntl (cap. 42), de ARCHIVO ENTERO: 0 libre,
    /// 1 lectura, 2 escritura — y quién lo tiene. POSIX pide rangos de
    /// bytes; esta casa concede el archivo completo y lo confiesa. Para
    /// un sistema de un solo usuario, la diferencia es académica.
    lock: u8,
    lock_owner: u32,
}

const MAX_OF: usize = 64;
const OF_FREE: Of = Of { node: Node::Free, pos: 0, refs: 0, emitted: 0, flags: 0, path: [0; 32], plen: 0, lock: 0, lock_owner: 0 };
static mut OFS: [Of; MAX_OF] = [OF_FREE; MAX_OF];

fn ofs() -> &'static mut [Of; MAX_OF] {
    // Un solo hilo (el bucle de mensajes): acceso exclusivo de facto.
    unsafe { &mut *core::ptr::addr_of_mut!(OFS) }
}

fn of_alloc(node: Node) -> Option<usize> {
    let slot = ofs().iter().position(|o| o.node == Node::Free)?;
    ofs()[slot] = Of { node, pos: 0, refs: 1, emitted: 0, flags: 0, path: [0; 32], plen: 0, lock: 0, lock_owner: 0 };
    Some(slot)
}

/// Un fd menos apuntando a este archivo abierto. El último apaga la luz
/// (y, si era un extremo de tubería, se lo cuenta a la tubería).
fn of_unref(idx: usize) {
    let of = &mut ofs()[idx];
    of.refs -= 1;
    if of.refs > 0 {
        return;
    }
    let node = of.node;
    *of = OF_FREE;
    match node {
        Node::PipeR(pi) => {
            pipes()[pi].readers -= 1;
            pump(pi);
        }
        Node::PipeW(pi) => {
            pipes()[pi].writers -= 1;
            pump(pi);
        }
        Node::Fs { fs, id, .. } => {
            // El último fd se fue: el FS puede olvidar este id (cap. 39).
            // A ext2 le da igual (sus ids son inodos, eternos); al ninep
            // le va la vida: sus ids son slots de una tabla finita.
            let mut f = Message::new(tag::FFORGET);
            f.data[0] = id;
            let _ = fs_call(fs, &f);
        }
        Node::Free | Node::Proc(_) => {}
    }
}

// ------------------------------------ descriptores (tabla por proceso) --

const NPROC: usize = 64;
const NFD: usize = 16;
const FD_FREE: u8 = 0xff;
const FD_CONSOLE: u8 = 0xfe;
// El /dev mínimo (cap. 42): null y zero son MARCADORES en la tabla de
// fds, como la consola — no hay archivo abierto detrás, solo semántica.
// /dev/tty ni siquiera necesita marcador propio: ES la consola.
const FD_DEVNULL: u8 = 0xfd;
const FD_DEVZERO: u8 = 0xfc;

/// ¿Marcador especial (consola, /dev/*) o índice real de OFS?
fn fd_is_marker(slot: u8) -> bool {
    slot >= FD_DEVZERO
}

#[derive(Clone, Copy)]
struct ProcFds {
    fd: [u8; NFD],
    init: bool,
}

const PROC_NONE: ProcFds = ProcFds { fd: [FD_FREE; NFD], init: false };
static mut PROCS: [ProcFds; NPROC] = [PROC_NONE; NPROC];

/// Contabilidad de los reenvíos al tty (cap. 20): quién tiene una
/// petición de consola en vuelo, y cuáles fueron canceladas por señal
/// (su réplica, si llega, se tira — era para un pasado que ya no existe).
static mut TTY_WAIT: [bool; NPROC] = [false; NPROC];
static mut TTY_ABORTED: [bool; NPROC] = [false; NPROC];

fn tty_wait() -> &'static mut [bool; NPROC] {
    unsafe { &mut *core::ptr::addr_of_mut!(TTY_WAIT) }
}
fn tty_aborted() -> &'static mut [bool; NPROC] {
    unsafe { &mut *core::ptr::addr_of_mut!(TTY_ABORTED) }
}

/// Hilos (cap. 44): THREAD_OF[i] = líder cuyo mundo de fds y cwd usa
/// el agente i (0 = soy mi propio dueño). Un hilo no TIENE descriptores:
/// los del grupo son uno solo, y viven a nombre del líder.
static mut THREAD_OF: [u32; NPROC] = [0; NPROC];

fn fd_owner(owner: u32) -> u32 {
    let t = unsafe { (*core::ptr::addr_of!(THREAD_OF))[owner as usize % NPROC] };
    if t != 0 { t } else { owner }
}

/// La tabla de fds de `owner`, creándola con la herencia implícita de
/// siempre: 0, 1 y 2 son la consola.
fn proc_fds(owner: u32) -> &'static mut [u8; NFD] {
    let owner = fd_owner(owner); // los hilos comparten la del líder
    let procs = unsafe { &mut *core::ptr::addr_of_mut!(PROCS) };
    let p = &mut procs[owner as usize % NPROC];
    if !p.init {
        *p = PROC_NONE;
        p.fd[0] = FD_CONSOLE;
        p.fd[1] = FD_CONSOLE;
        p.fd[2] = FD_CONSOLE;
        p.init = true;
    }
    &mut p.fd
}

enum Res {
    Console,
    DevNull,
    DevZero,
    Open(usize),
    Bad,
}

/// La familia *at() (cap. 40): corr = dirfd+1 (0 = AT_FDCWD). Devuelve
/// la ruta absoluta del directorio abierto, que sirve de base para
/// resolver rutas relativas como "aa".
fn fd_base(owner: u32, corr: u64) -> Option<([u8; 32], usize)> {
    if corr == 0 {
        return None;
    }
    match resolve(owner, corr - 1) {
        Res::Open(i) => {
            let of = &ofs()[i];
            (of.plen > 0).then(|| (of.path, of.plen as usize))
        }
        _ => None,
    }
}

fn resolve(owner: u32, fd: u64) -> Res {
    if fd >= NFD as u64 {
        return Res::Bad;
    }
    match proc_fds(owner)[fd as usize] {
        FD_FREE => Res::Bad,
        FD_CONSOLE => Res::Console,
        FD_DEVNULL => Res::DevNull,
        FD_DEVZERO => Res::DevZero,
        idx => Res::Open(idx as usize),
    }
}

fn fd_alloc(owner: u32) -> Option<usize> {
    proc_fds(owner).iter().position(|&s| s == FD_FREE)
}

fn close_fd(owner: u32, fd: u64) -> i64 {
    if fd >= NFD as u64 {
        return EBADF;
    }
    let slot = proc_fds(owner)[fd as usize];
    match slot {
        FD_FREE => EBADF,
        m if fd_is_marker(m) => {
            proc_fds(owner)[fd as usize] = FD_FREE;
            0
        }
        idx => {
            proc_fds(owner)[fd as usize] = FD_FREE;
            of_unref(idx as usize);
            0
        }
    }
}

// ------------------------------------------- directorio actual (cwd) ----

/// El cwd de cada proceso: una ruta SIN '/' inicial ("" = la raíz).
/// Es el "pequeño estado por dueño" que prometía el epílogo: vive aquí,
/// en el VFS, porque el kernel no sabe qué es un directorio.
static mut CWDS: [([u8; 32], usize); NPROC] = [([0; 32], 0); NPROC];

fn cwd(owner: u32) -> &'static mut ([u8; 32], usize) {
    let owner = fd_owner(owner); // el cwd también es del grupo (cap. 44)
    unsafe { &mut (*core::ptr::addr_of_mut!(CWDS))[owner as usize % NPROC] }
}

/// Resuelve `input` contra el cwd de `owner`, normalizando "." y "..".
/// Devuelve la ruta canónica (sin '/' inicial) o None si no cabe.
fn resolve_path(owner: u32, input: &[u8]) -> Option<([u8; 32], usize)> {
    resolve_path_at(owner, None, input)
}

fn resolve_path_at(
    owner: u32,
    base: Option<([u8; 32], usize)>,
    input: &[u8],
) -> Option<([u8; 32], usize)> {
    let mut out = [0u8; 32];
    let mut len = 0usize;

    // Punto de partida: la raíz si es absoluta; si no, la ruta del
    // dirfd (cap. 40) o el cwd de toda la vida.
    if input.first() != Some(&b'/') {
        match base {
            Some((b, bl)) => {
                out[..bl].copy_from_slice(&b[..bl]);
                len = bl;
            }
            None => {
                let c = cwd(owner);
                out[..c.1].copy_from_slice(&c.0[..c.1]);
                len = c.1;
            }
        }
    }
    for comp in input.split(|&b| b == b'/') {
        match comp {
            b"" | b"." => {}
            b".." => {
                // Recortar el último componente (en la raíz, no-op).
                while len > 0 && out[len - 1] != b'/' {
                    len -= 1;
                }
                len = len.saturating_sub(1);
            }
            c => {
                if len + c.len() + 1 > 32 {
                    return None;
                }
                if len > 0 {
                    out[len] = b'/';
                    len += 1;
                }
                out[len..len + c.len()].copy_from_slice(c);
                len += c.len();
            }
        }
    }
    Some((out, len))
}

// ----------------------------------------------------- FS por mensajes --

/// RPC bloqueante con un sistema de archivos (ramfs o ext2: contestan
/// al vuelo). Si el agente no existe (sin disco), error.
fn fs_call(fs: u32, msg: &Message) -> Option<Message> {
    let mut reply = Message::new(0);
    (user::call(fs, msg, &mut reply) >= 0).then_some(reply)
}

// ------------------------------------ la tabla de montajes (cap. 29) ----
//
// El enrutado deja de estar cableado: una tabla de (prefijo → agente FS),
// listable, ampliable (MOUNT_ADD) y desmontable (UMOUNT) en caliente.
// La raíz sigue siendo el ramfs; todo lo demás es política de datos.

const NMOUNTS: usize = 6;

#[derive(Clone, Copy)]
struct Mnt {
    prefix: [u8; 12],
    plen: usize,
    fs: u32,
    used: bool,
    /// ¿El agente contesta? (se sondea una vez, perezosamente)
    alive: Option<bool>,
}

const MNT_NONE: Mnt = Mnt { prefix: [0; 12], plen: 0, fs: 0, used: false, alive: None };

static mut MOUNTS: [Mnt; NMOUNTS] = {
    let mut m = [MNT_NONE; NMOUNTS];
    m[0] = Mnt { prefix: [b'd', b'i', b's', b'k', 0, 0, 0, 0, 0, 0, 0, 0], plen: 4, fs: agents::EXT2, used: true, alive: None };
    m[1] = Mnt { prefix: [b'd', b'i', b's', b'k', b'2', 0, 0, 0, 0, 0, 0, 0], plen: 5, fs: agents::EXT2B, used: true, alive: None };
    m[2] = Mnt { prefix: [b'h', b'o', b's', b't', 0, 0, 0, 0, 0, 0, 0, 0], plen: 4, fs: agents::NINEP, used: true, alive: None };
    // /tmp es el ext2 del disco con otro nombre (cap. 42): musl clava
    // tmpfile() en "/tmp" sin mirar TMPDIR, y libc-test lo usa. Montar
    // es dar nombre (cap. 29) — aquí, dar un segundo nombre.
    m[3] = Mnt { prefix: [b't', b'm', b'p', 0, 0, 0, 0, 0, 0, 0, 0, 0], plen: 3, fs: agents::EXT2, used: true, alive: None };
    m
};

fn mounts() -> &'static mut [Mnt; NMOUNTS] {
    unsafe { &mut *core::ptr::addr_of_mut!(MOUNTS) }
}

/// ¿A qué FS pertenece esta ruta? Devuelve (agente, ruta interna).
fn route(path: &[u8]) -> (u32, &[u8]) {
    for m in mounts().iter() {
        if !m.used {
            continue;
        }
        let p = &m.prefix[..m.plen];
        if path == p {
            return (m.fs, b"");
        }
        if path.len() > m.plen && &path[..m.plen] == p && path[m.plen] == b'/' {
            return (m.fs, &path[m.plen + 1..]);
        }
    }
    (agents::RAMFS, path)
}

/// ¿Está vivo el FS del montaje `i`? (LOOKUP de su raíz, una sola vez)
fn mount_alive(i: usize) -> bool {
    let (fs, cached) = {
        let m = &mounts()[i];
        (m.fs, m.alive)
    };
    match cached {
        Some(v) => v,
        None => {
            let mut probe = Message::new(tag::LOOKUP);
            probe.put_bytes(b"");
            let v = fs_call(fs, &probe).is_some();
            mounts()[i].alive = Some(v);
            v
        }
    }
}

/// LOOKUP con seguimiento de symlinks (cap. 38). El bucle vive AQUÍ y no
/// en los FS: un destino absoluto ("/disk/x") puede cruzar de montaje, y
/// los montajes son oficio del VFS. El FS solo confiesa "es un enlace".
fn lookup_follow(
    owner: u32,
    input: &[u8],
    nofollow: bool,
    retain: bool,
    base: Option<([u8; 32], usize)>,
) -> Result<(u32, Message, [u8; 32], usize), i64> {
    let Some((mut abs, mut alen)) = resolve_path_at(owner, base, input) else {
        return Err(ENAMETOOLONG);
    };
    for _ in 0..9 {
        let (fs, sub) = route(&abs[..alen]);
        let mut lk = Message::new(tag::LOOKUP);
        lk.data[0] = 1; // que el FS no siga nada: el bucle es nuestro
        lk.put_bytes(sub);
        let Some(r) = fs_call(fs, &lk) else { return Err(ENOENT) };
        if (r.data[0] as i64) < 0 {
            return Err(r.data[0] as i64);
        }
        if r.data[2] != 2 || nofollow {
            // Nodo final. Si acabará en un fd, segunda pasada con el bit
            // de retención (cap. 39): solo el destino se retiene, nunca
            // los symlinks intermedios del camino.
            if retain {
                let mut rt = Message::new(tag::LOOKUP);
                rt.data[0] = 1 | 2;
                rt.put_bytes(sub);
                let _ = fs_call(fs, &rt);
            }
            return Ok((fs, r, abs, alen));
        }
        // Es un symlink y hay que seguirlo: leer el destino...
        let mut rl = Message::new(tag::FREADLINK);
        rl.put_bytes(sub);
        let Some(t) = fs_call(fs, &rl) else { return Err(EIO) };
        if (t.data[0] as i64) < 0 {
            return Err(t.data[0] as i64);
        }
        let mut tgt = [0u8; 32];
        let tn = t.get_bytes(&mut tgt);
        // ...y re-resolver: absoluto → desde la raíz del VFS; relativo →
        // contra el directorio del enlace. resolve_path digiere ambos.
        let mut joined = [0u8; 68];
        let input2: &[u8] = if tn > 0 && tgt[0] == b'/' {
            &tgt[..tn]
        } else {
            let dirlen = abs[..alen].iter().rposition(|&b| b == b'/').unwrap_or(0);
            joined[0] = b'/';
            joined[1..1 + dirlen].copy_from_slice(&abs[..dirlen]);
            joined[1 + dirlen] = b'/';
            joined[2 + dirlen..2 + dirlen + tn].copy_from_slice(&tgt[..tn]);
            &joined[..2 + dirlen + tn]
        };
        match resolve_path(owner, input2) {
            Some((a, l)) => {
                abs = a;
                alen = l;
            }
            None => return Err(ENAMETOOLONG),
        }
    }
    Err(-40) // ELOOP: ocho saltos bastan para cualquier honesto
}

fn do_open(from: u32, msg: &Message) -> i64 {
    const O_CREAT: u64 = 0x40;
    const O_TRUNC: u64 = 0x200;
    let flags = msg.data[0];
    if flags & 0x40_0000 != 0 {
        // O_TMPFILE: archivos sin nombre, oficio que esta casa no tiene.
        // Ignorarlo abría el DIRECTORIO como archivo escribible — y un
        // write encima de los dirents arrasa la mesa (cap. 43).
        return -95; // EOPNOTSUPP
    }

    let mut path = [0u8; 32];
    let len = msg.get_bytes(&mut path);
    if len == 32 {
        return ENAMETOOLONG;
    }
    let base = fd_base(from, msg.corr);
    // El /dev mínimo (cap. 42): tres nombres que no viven en ningún FS.
    if let Some((abs, alen)) = resolve_path_at(from, base, &path[..len]) {
        let marker = match &abs[..alen] {
            b"dev/null" => Some(FD_DEVNULL),
            b"dev/zero" => Some(FD_DEVZERO),
            b"dev/tty" => Some(FD_CONSOLE),
            _ => None,
        };
        if let Some(m) = marker {
            let Some(fd) = fd_alloc(from) else { return EMFILE };
            proc_fds(from)[fd] = m;
            return fd as i64;
        }
        // El /proc mínimo (cap. 43): nodos sintéticos con posición.
        let pk = match &abs[..alen] {
            b"proc/meminfo" => Some(0u8),
            b"proc/version" => Some(1u8),
            _ => None,
        };
        if let Some(k) = pk {
            let Some(fd) = fd_alloc(from) else { return EMFILE };
            let Some(of) = of_alloc(Node::Proc(k)) else { return ENFILE };
            proc_fds(from)[fd] = of as u8;
            return fd as i64;
        }
    }
    let mut opath = ([0u8; 32], 0usize);
    let (fs, mut r) = match lookup_follow(from, &path[..len], false, true, base) {
        Ok((fs, r, abs, alen)) => {
            opath = (abs, alen);
            (fs, r)
        }
        Err(e) => {
            // No existe. ¿O_CREAT? Que el FS lo haga nacer (cap. 21).
            if flags & O_CREAT == 0 {
                return if e == -40 { e } else { ENOENT };
            }
            let Some((abs, alen)) = resolve_path_at(from, base, &path[..len]) else {
                return ENAMETOOLONG;
            };
            opath = (abs, alen);
            let (fs, sub) = route(&abs[..alen]);
            let mut cr = Message::new(tag::FCREATE);
            cr.put_bytes(sub);
            match fs_call(fs, &cr) {
                Some(c) if (c.data[0] as i64) > 0 => (fs, c),
                Some(c) => return c.data[0] as i64,
                None => return ENOENT,
            }
        }
    };
    if r.data[2] != 0 && flags & 3 != 0 {
        return -21; // EISDIR: un directorio no se abre para escribir
    }
    if flags & O_TRUNC != 0 && r.data[2] == 0 {
        // Existe y piden vaciarlo: truncado real en el FS.
        let mut tr = Message::new(tag::FTRUNC);
        tr.data[0] = r.data[0];
        let _ = fs_call(fs, &tr);
        r.data[1] = 0; // el tamaño conocido ahora es cero
    }
    let Some(fd) = fd_alloc(from) else { return EMFILE };
    let node = Node::Fs { fs, id: r.data[0], size: r.data[1], is_dir: r.data[2] != 0 };
    let Some(of) = of_alloc(node) else { return ENFILE };
    ofs()[of].flags = flags as u32; // la verdad para F_GETFL (cap. 38)
    ofs()[of].path = opath.0; // la base de la familia *at() (cap. 40)
    ofs()[of].plen = opath.1 as u8;
    proc_fds(from)[fd] = of as u8;
    fd as i64
}

/// El stash de PATH_ARG (cap. 38): la primera ruta de una operación de
/// dos (rename, link, symlink), guardada por dueño hasta que llegue el
/// verbo con la segunda. Una sola, sin colas: el puente serializa.
static mut STASH: [([u8; 32], usize, u64); NPROC] = [([0; 32], 0, 0); NPROC];

fn stash(owner: u32) -> &'static mut ([u8; 32], usize, u64) {
    unsafe { &mut (*core::ptr::addr_of_mut!(STASH))[owner as usize % NPROC] }
}

/// pipe(): una tubería nueva con sus dos extremos ya instalados en la
/// tabla del solicitante. Desarma TODO si algo falla a mitad: reservar
/// primero, tocar el estado de la tubería al final.
fn do_pipe(from: u32, reply: &mut Message) -> i64 {
    let Some(pi) = pipes().iter().position(|p| !p.used) else { return ENFILE };
    let Some(ro) = of_alloc(Node::PipeR(pi)) else { return ENFILE };
    let Some(wo) = of_alloc(Node::PipeW(pi)) else {
        ofs()[ro] = OF_FREE;
        return ENFILE;
    };
    let Some(rfd) = fd_alloc(from) else {
        ofs()[ro] = OF_FREE;
        ofs()[wo] = OF_FREE;
        return EMFILE;
    };
    proc_fds(from)[rfd] = ro as u8;
    let Some(wfd) = fd_alloc(from) else {
        proc_fds(from)[rfd] = FD_FREE;
        ofs()[ro] = OF_FREE;
        ofs()[wo] = OF_FREE;
        return EMFILE;
    };
    proc_fds(from)[wfd] = wo as u8;
    let p = &mut pipes()[pi];
    *p = PIPE_FREE;
    p.used = true;
    p.readers = 1;
    p.writers = 1;
    reply.data[1] = wfd as u64;
    rfd as i64
}

// ------------------------------------------------------- el bucle -------

#[no_mangle]
pub extern "C" fn umain(_x0: u64, _x1: u64) -> ! {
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
            // ---- respuestas del tty: enrutarlas a quien esperaba --------
            tag::WRITE_R | tag::READ_R if from == agents::TTY => {
                let requester = msg.corr as u32;
                let idx = requester as usize % NPROC;
                tty_wait()[idx] = false;
                if tty_aborted()[idx] {
                    // Réplica de una petición cancelada por señal: al vacío.
                    tty_aborted()[idx] = false;
                    continue;
                }
                let mut fwd = msg;
                fwd.corr = 0;
                user::send(requester, &fwd);
                continue;
            }

            // ---- cancelación por señal (cap. 20) -------------------------
            tag::RPC_ABORT => {
                purge_parked(from);
                let idx = from as usize % NPROC;
                if tty_wait()[idx] {
                    // La petición vive aparcada en el tty: marcarla muerta
                    // y pedirle al tty que la olvide.
                    tty_aborted()[idx] = true;
                    let mut c = Message::new(tag::TTY_CANCEL);
                    c.data[0] = from as u64;
                    user::send(agents::TTY, &c);
                }
                reply.tag = tag::RPC_ABORT_R;
                reply.data[0] = 0;
            }

            // ---- avisos del puente: herencia y defunción ----------------
            tag::FD_THREAD => {
                // Un hilo nuevo (cap. 44): sus fds SON los del líder.
                // Nada de copiar ni refs++ — es la misma tabla.
                let t = unsafe { &mut *core::ptr::addr_of_mut!(THREAD_OF) };
                t[(msg.data[0] as usize) % NPROC] = fd_owner(from);
                continue; // sin respuesta
            }

            tag::FD_FORK => {
                let child = (msg.data[0] as usize) % NPROC;
                let parent_tab = *proc_fds(from);
                for &slot in parent_tab.iter() {
                    if slot != FD_FREE && !fd_is_marker(slot) {
                        ofs()[slot as usize].refs += 1;
                    }
                }
                let procs = unsafe { &mut *core::ptr::addr_of_mut!(PROCS) };
                procs[child] = ProcFds { fd: parent_tab, init: true };
                *cwd(child as u32) = *cwd(from); // el hijo hereda el cwd
                continue; // sin respuesta
            }

            tag::FD_EXIT => {
                {
                    // ¿Era un hilo? Entonces NO se cierra nada: la tabla
                    // es del grupo y el grupo sigue vivo (cap. 44). Solo
                    // se suelta el alias y sus peticiones aparcadas.
                    let t = unsafe { &mut *core::ptr::addr_of_mut!(THREAD_OF) };
                    let idx = from as usize % NPROC;
                    if t[idx] != 0 {
                        t[idx] = 0;
                        tty_wait()[idx] = false;
                        tty_aborted()[idx] = false;
                        purge_parked(from);
                        continue;
                    }
                }
                // Los locks de fcntl mueren con su dueño (POSIX manda).
                for of in ofs().iter_mut() {
                    if of.lock_owner == from {
                        of.lock = 0;
                        of.lock_owner = 0;
                    }
                }
                for fd in 0..NFD as u64 {
                    let _ = close_fd(from, fd);
                }
                let procs = unsafe { &mut *core::ptr::addr_of_mut!(PROCS) };
                procs[from as usize % NPROC] = PROC_NONE;
                *cwd(from) = ([0; 32], 0);
                tty_wait()[from as usize % NPROC] = false;
                tty_aborted()[from as usize % NPROC] = false;
                // Purgar los fantasmas: peticiones aparcadas del difunto.
                purge_parked(from);
                let mut c = Message::new(tag::TTY_CANCEL);
                c.data[0] = from as u64;
                user::send(agents::TTY, &c);
                continue; // sin respuesta
            }

            // ---- tuberías y duplicación ---------------------------------
            tag::PIPE => {
                reply.tag = tag::PIPE_R;
                let r = do_pipe(from, &mut reply);
                reply.data[0] = r as u64;
            }

            tag::DUP3 => {
                reply.tag = tag::DUP3_R;
                let old = msg.data[0];
                reply.data[0] = (|| -> i64 {
                    let slot = match resolve(from, old) {
                        Res::Bad => return EBADF,
                        Res::Console => FD_CONSOLE,
                        Res::DevNull => FD_DEVNULL,
                        Res::DevZero => FD_DEVZERO,
                        Res::Open(i) => i as u8,
                    };
                    let new = if msg.data[1] == u64::MAX {
                        match fd_alloc(from) {
                            Some(f) => f as u64,
                            None => return EMFILE,
                        }
                    } else {
                        msg.data[1]
                    };
                    if new >= NFD as u64 {
                        return EBADF;
                    }
                    if new == old {
                        return new as i64;
                    }
                    let _ = close_fd(from, new); // dup2 cierra el destino
                    proc_fds(from)[new as usize] = slot;
                    if !fd_is_marker(slot) {
                        ofs()[slot as usize].refs += 1;
                    }
                    new as i64
                })() as u64;
            }

            // ---- transferencia masiva por grants (cap. 15) ---------------
            tag::READ_BIG => {
                reply.tag = tag::READ_BIG_R;
                let want = msg.data[1];
                let gid = msg.data[2] as u32;
                reply.data[0] = (match resolve(from, msg.data[0]) {
                    Res::Console => ENOSYS, // la consola es línea a línea
                    Res::DevNull => 0, // EOF perpetuo
                    Res::DevZero => {
                        // ceros a granel, en sorbos del tamaño de un pipe.
                        let tmp = [0u8; PIPE_BUF];
                        let n = want.min(PIPE_BUF as u64);
                        if user::gcopy(from, gid, 0, tmp.as_ptr() as u64, n, true) < 0 {
                            EFAULT
                        } else {
                            n as i64
                        }
                    }
                    Res::Bad => EBADF,
                    Res::Open(i) => match ofs()[i].node {
                        Node::Free | Node::PipeW(_) => EBADF,
                        Node::Proc(k) => {
                            let mut txt = [0u8; 256];
                            let len = gen_proc(k, &mut txt) as u64;
                            let pos = ofs()[i].pos.min(len);
                            let n = (len - pos).min(want);
                            if n == 0 {
                                0
                            } else if user::gcopy(
                                from,
                                gid,
                                0,
                                txt[pos as usize..].as_ptr() as u64,
                                n,
                                true,
                            ) < 0
                            {
                                EFAULT
                            } else {
                                ofs()[i].pos += n;
                                n as i64
                            }
                        }
                        Node::PipeR(pi) => {
                            let p = &mut pipes()[pi];
                            if p.len == 0 {
                                if p.writers == 0 { 0 } else { EAGAIN }
                            } else {
                                let mut tmp = [0u8; PIPE_BUF];
                                let n = pipe_pop(p, want.min(PIPE_BUF as u64) as usize, &mut tmp);
                                if user::gcopy(from, gid, 0, tmp.as_ptr() as u64, n as u64, true) < 0 {
                                    EFAULT
                                } else {
                                    pump(pi);
                                    n as i64
                                }
                            }
                        }
                        Node::Fs { fs, id, is_dir, .. } if !is_dir
                            && ofs()[i].flags & 0x20_0000 == 0 =>
                        {
                            // Reexportar el grant del proceso al FS: el
                            // siguiente eslabón de la cadena.
                            let fid = user::grant_forward(from, gid, fs, 0, want);
                            if fid < 0 {
                                EAGAIN
                            } else {
                                let mut rd = Message::new(tag::FREAD_BIG);
                                rd.data[0] = id;
                                rd.data[1] = ofs()[i].pos;
                                rd.data[2] = want;
                                rd.data[3] = fid as u64;
                                let res = match fs_call(fs, &rd) {
                                    Some(r) if (r.data[0] as i64) >= 0 => {
                                        ofs()[i].pos += r.data[0];
                                        r.data[0] as i64
                                    }
                                    Some(r) => r.data[0] as i64,
                                    None => EIO,
                                };
                                user::grant_revoke(fid as u32);
                                res
                            }
                        }
                        Node::Fs { is_dir, .. } => {
                            // EISDIR a un directorio; EBADF a un O_PATH.
                            if is_dir { -21 } else { EBADF }
                        }
                    },
                }) as u64;
            }

            tag::WRITE_BIG => {
                reply.tag = tag::WRITE_BIG_R;
                let len = msg.data[1];
                let gid = msg.data[2] as u32;
                reply.data[0] = (match resolve(from, msg.data[0]) {
                    Res::Console => ENOSYS,
                    Res::DevNull | Res::DevZero => len as i64, // tragado
                    Res::Bad => EBADF,
                    Res::Open(i) => match ofs()[i].node {
                        Node::PipeW(pi) => {
                            let p = &mut pipes()[pi];
                            if p.readers == 0 {
                                EPIPE
                            } else if PIPE_BUF - p.len == 0 {
                                EAGAIN // lleno: que el puente aparque en pequeño
                            } else {
                                let n = (len as usize).min(PIPE_BUF - p.len);
                                let mut tmp = [0u8; PIPE_BUF];
                                if user::gcopy(from, gid, 0, tmp.as_mut_ptr() as u64, n as u64, false) < 0 {
                                    EFAULT
                                } else {
                                    pipe_push(p, &tmp[..n]);
                                    pump(pi);
                                    n as i64
                                }
                            }
                        }
                        Node::Fs { is_dir: true, .. } => -21, // EISDIR
                        Node::Fs { .. } if ofs()[i].flags & 0x20_0000 != 0 => {
                            EBADF // O_PATH: mirar, no tocar
                        }
                        Node::Fs { fs, id, size, .. } => {
                            // Escritura grande a un archivo (cap. 21): el
                            // grant del proceso se reexporta al FS.
                            if ofs()[i].flags & 0x400 != 0 {
                                ofs()[i].pos = size; // O_APPEND (cap. 38)
                            }
                            let fid = user::grant_forward(from, gid, fs, 0, len);
                            if fid < 0 {
                                EAGAIN
                            } else {
                                let mut w = Message::new(tag::FWRITE_BIG);
                                w.data[0] = id;
                                w.data[1] = ofs()[i].pos;
                                w.data[2] = len;
                                w.data[3] = fid as u64;
                                let res = match fs_call(fs, &w) {
                                    Some(r) if (r.data[0] as i64) > 0 => {
                                        let n = r.data[0];
                                        ofs()[i].pos += n;
                                        let p = ofs()[i].pos;
                                        if let Node::Fs { size, .. } = &mut ofs()[i].node {
                                            if p > *size {
                                                *size = p;
                                            }
                                        }
                                        n as i64
                                    }
                                    Some(r) => r.data[0] as i64,
                                    None => EIO,
                                };
                                user::grant_revoke(fid as u32);
                                res
                            }
                        }
                        _ => EBADF,
                    },
                }) as u64;
            }

            tag::OPEN => {
                reply.tag = tag::OPEN_R;
                reply.data[0] = do_open(from, &msg) as u64;
            }

            // ---- unlink / mkdir (cap. 26): resolver y delegar ------------
            tag::UNLINK | tag::MKDIR => {
                let is_unlink = msg.tag == tag::UNLINK;
                reply.tag = if is_unlink { tag::UNLINK_R } else { tag::MKDIR_R };
                let mut path = [0u8; 32];
                let len = msg.get_bytes(&mut path);
                let base = fd_base(from, msg.corr);
                reply.data[0] = (match resolve_path_at(from, base, &path[..len]) {
                    None => ENAMETOOLONG,
                    Some((abs, alen)) => {
                        let (fs, sub) = route(&abs[..alen]);
                        let mut fwd =
                            Message::new(if is_unlink { tag::FUNLINK } else { tag::FMKDIR });
                        fwd.data[0] = msg.data[0]; // 1 = rmdir (cap. 40)
                        fwd.put_bytes(sub);
                        match fs_call(fs, &fwd) {
                            Some(r) => r.data[0] as i64,
                            None => EIO,
                        }
                    }
                }) as u64;
            }

            // ---- directorio actual (cap. 16) -----------------------------
            tag::CHDIR => {
                reply.tag = tag::CHDIR_R;
                let mut path = [0u8; 32];
                let len = msg.get_bytes(&mut path);
                reply.data[0] = (match lookup_follow(from, &path[..len], false, false, None) {
                    Ok((_, r, abs, alen)) if r.data[2] == 1 => {
                        // El cwd se guarda ya RESUELTO: un cd a través de
                        // un symlink aterriza en el destino real.
                        let c = cwd(from);
                        c.0[..alen].copy_from_slice(&abs[..alen]);
                        c.1 = alen;
                        0
                    }
                    Ok(_) => ENOTDIR,
                    Err(e) => e,
                }) as u64;
            }

            tag::GETCWD => {
                reply.tag = tag::GETCWD_R;
                let c = cwd(from);
                let mut buf = [0u8; 32];
                buf[0] = b'/';
                let n = c.1.min(31);
                buf[1..1 + n].copy_from_slice(&c.0[..n]);
                reply.put_bytes(&buf[..1 + n]);
            }

            tag::CLOSE => {
                reply.tag = tag::CLOSE_R;
                reply.data[0] = close_fd(from, msg.data[0]) as u64;
            }

            tag::WRITE => {
                match resolve(from, msg.data[0]) {
                    Res::Console => {
                        let idx = from as usize % NPROC;
                        tty_wait()[idx] = true;
                        tty_aborted()[idx] = false; // un abort viejo ya no aplica
                        let mut fwd = msg;
                        fwd.corr = from as u64;
                        user::send(agents::TTY, &fwd);
                        continue; // la respuesta llegará del tty y se enrutará
                    }
                    Res::Open(i) => {
                        if let Node::PipeW(pi) = ofs()[i].node {
                            let mut bytes = [0u8; 32];
                            let len = msg.get_bytes(&mut bytes);
                            let p = &mut pipes()[pi];
                            if p.readers == 0 {
                                reply.tag = tag::WRITE_R;
                                reply.data[0] = EPIPE as u64;
                            } else if PIPE_BUF - p.len >= len {
                                pipe_push(p, &bytes[..len]);
                                pump(pi);
                                reply.tag = tag::WRITE_R;
                                reply.data[0] = len as u64;
                            } else if p.pw_n < NPARK {
                                // Tubería llena: el escritor espera su turno.
                                let t = (p.pw_h + p.pw_n) % NPARK;
                                p.pw[t] = PWriter { who: from, len: len as u8, bytes };
                                p.pw_n += 1;
                                continue; // la respuesta la dará pump()
                            } else {
                                reply.tag = tag::WRITE_R;
                                reply.data[0] = EAGAIN as u64;
                            }
                        } else if let Node::Fs { fs, id, size, is_dir } = ofs()[i].node {
                            if is_dir || ofs()[i].flags & 0x20_0000 != 0 {
                                // EISDIR a un directorio; EBADF a un O_PATH.
                                reply.tag = tag::WRITE_R;
                                reply.data[0] =
                                    (if is_dir { -21i64 } else { EBADF }) as u64;
                                user::send(from, &reply);
                                continue;
                            }
                            // Escribir un archivo (cap. 21): al FS, con el
                            // offset en corr (data[1] la ocupa el payload).
                            // O_APPEND (cap. 38): cada escritura va al final,
                            // esté el cursor donde esté.
                            if ofs()[i].flags & 0x400 != 0 {
                                ofs()[i].pos = size;
                            }
                            reply.tag = tag::WRITE_R;
                            let mut w = msg;
                            w.tag = tag::FWRITE;
                            w.data[0] = id;
                            w.corr = ofs()[i].pos;
                            match fs_call(fs, &w) {
                                Some(r) if (r.data[0] as i64) > 0 => {
                                    let n = r.data[0];
                                    ofs()[i].pos += n;
                                    let p = ofs()[i].pos;
                                    if let Node::Fs { size, .. } = &mut ofs()[i].node {
                                        if p > *size {
                                            *size = p;
                                        }
                                    }
                                    reply.data[0] = n;
                                }
                                Some(r) => reply.data[0] = r.data[0],
                                None => reply.data[0] = EIO as u64,
                            }
                        } else {
                            reply.tag = tag::WRITE_R;
                            reply.data[0] = EBADF as u64;
                        }
                    }
                    Res::DevNull | Res::DevZero => {
                        let mut b = [0u8; 32];
                        let len = msg.get_bytes(&mut b);
                        reply.tag = tag::WRITE_R;
                        reply.data[0] = len as u64; // tragado sin masticar
                    }
                    Res::Bad => {
                        reply.tag = tag::WRITE_R;
                        reply.data[0] = EBADF as u64;
                    }
                }
            }

            tag::READ => {
                match resolve(from, msg.data[0]) {
                    Res::Console => {
                        let idx = from as usize % NPROC;
                        tty_wait()[idx] = true;
                        tty_aborted()[idx] = false;
                        let mut fwd = msg;
                        fwd.corr = from as u64;
                        user::send(agents::TTY, &fwd);
                        continue;
                    }
                    Res::Open(i) => match ofs()[i].node {
                        Node::Proc(k) => {
                            let want = (msg.data[2] as usize).clamp(1, 32);
                            let mut txt = [0u8; 256];
                            let len = gen_proc(k, &mut txt);
                            let pos = (ofs()[i].pos as usize).min(len);
                            let n = (len - pos).min(want);
                            ofs()[i].pos += n as u64;
                            reply_read(from, &txt[pos..pos + n]);
                            continue;
                        }
                        Node::PipeR(pi) => {
                            let want = (msg.data[2] as usize).clamp(1, 32);
                            let p = &mut pipes()[pi];
                            if p.len > 0 {
                                let mut out = [0u8; 32];
                                let n = pipe_pop(p, want, &mut out);
                                pump(pi); // puede haber escritores esperando
                                reply_read(from, &out[..n]);
                            } else if p.writers == 0 {
                                reply_read(from, &[]); // EOF
                            } else if p.pr_n < NPARK {
                                let t = (p.pr_h + p.pr_n) % NPARK;
                                p.pr[t] = PReader { who: from, want: want as u8 };
                                p.pr_n += 1;
                            } else {
                                reply.tag = tag::READ_R;
                                reply.data[0] = EAGAIN as u64;
                                user::send(from, &reply);
                            }
                            continue; // ya respondimos (o aparcamos)
                        }
                        Node::PipeW(_) | Node::Free => {
                            reply.tag = tag::READ_R;
                            reply.data[0] = EBADF as u64;
                        }
                        Node::Fs { fs, id, is_dir, .. } => {
                            reply.tag = tag::READ_R;
                            if is_dir || ofs()[i].flags & 0x20_0000 != 0 {
                                // EISDIR al leer un directorio como archivo;
                                // EBADF a un O_PATH: mirar, no tocar (cap. 43).
                                reply.data[0] =
                                    (if is_dir { -21i64 } else { EBADF }) as u64;
                                user::send(from, &reply);
                                continue;
                            }
                            let mut rd = Message::new(tag::FREAD);
                            rd.data[0] = id;
                            rd.data[1] = ofs()[i].pos;
                            rd.data[2] = msg.data[2].min(32);
                            match fs_call(fs, &rd) {
                                Some(r) if (r.data[0] as i64) >= 0 => {
                                    ofs()[i].pos += r.data[1];
                                    reply.data = r.data;
                                }
                                Some(r) => reply.data[0] = r.data[0],
                                None => reply.data[0] = (-5i64) as u64,
                            }
                        }
                    },
                    Res::DevNull => {
                        reply_read(from, &[]); // EOF perpetuo
                        continue;
                    }
                    Res::DevZero => {
                        let want = (msg.data[2] as usize).clamp(1, 32);
                        let zeros = [0u8; 32];
                        reply_read(from, &zeros[..want]);
                        continue;
                    }
                    Res::Bad => {
                        reply.tag = tag::READ_R;
                        reply.data[0] = EBADF as u64;
                    }
                }
            }

            tag::READDIR => {
                reply.tag = tag::READDIR_R;
                match resolve(from, msg.data[0]) {
                    Res::Open(i) => {
                        let Node::Fs { fs, id, is_dir, .. } = ofs()[i].node else {
                            reply.data[0] = ENOTDIR as u64;
                            user::send(from, &reply);
                            continue;
                        };
                        if !is_dir {
                            reply.data[0] = ENOTDIR as u64;
                        } else {
                            let mut rd = Message::new(tag::FREADDIR);
                            rd.data[0] = id;
                            rd.data[1] = ofs()[i].pos;
                            let r = fs_call(fs, &rd).unwrap_or(Message::new(0));
                            if r.data[1] > 0 {
                                ofs()[i].pos += 1;
                                reply.data = r.data;
                            } else if fs == agents::RAMFS && id == RAMFS_ROOT {
                                // Los montajes: cada prefijo vivo aparece
                                // al final del listado de la raíz.
                                let mut served = false;
                                for mi in 0..NMOUNTS {
                                    let bit = 1u8 << mi;
                                    let usable = mounts()[mi].used
                                        && ofs()[i].emitted & bit == 0;
                                    if usable && mount_alive(mi) {
                                        ofs()[i].emitted |= bit;
                                        let m = mounts()[mi];
                                        reply.put_bytes(&m.prefix[..m.plen]);
                                        reply.data[0] = 4; // DT_DIR
                                        served = true;
                                        break;
                                    } else if usable {
                                        ofs()[i].emitted |= bit; // muerto: saltar
                                    }
                                }
                                if !served {
                                    reply.data = r.data;
                                }
                            } else {
                                reply.data = r.data;
                            }
                        }
                    }
                    _ => reply.data[0] = EBADF as u64,
                }
            }

            // lseek (cap. 21): mover el cursor del archivo abierto.
            tag::SEEK => {
                reply.tag = tag::SEEK_R;
                reply.data[0] = (match resolve(from, msg.data[0]) {
                    Res::Open(i) => {
                        if let Node::Fs { size, .. } = ofs()[i].node {
                            let off = msg.data[1] as i64;
                            let base = match msg.data[2] {
                                0 => Some(0),                   // SEEK_SET
                                1 => Some(ofs()[i].pos as i64), // SEEK_CUR
                                2 => Some(size as i64),         // SEEK_END
                                _ => None,
                            };
                            match base {
                                None => -22, // EINVAL
                                Some(b) if b + off < 0 => -22,
                                Some(b) => {
                                    ofs()[i].pos = (b + off) as u64;
                                    b + off
                                }
                            }
                        } else {
                            -29 // ESPIPE: las tuberías no rebobinan
                        }
                    }
                    Res::Console => -29,
                    Res::DevNull | Res::DevZero => 0, // el cursor es decorado
                    Res::Bad => EBADF,
                }) as u64;
            }

            // ---- la tabla de montajes (cap. 29) --------------------------
            tag::MOUNTS => {
                reply.tag = tag::MOUNTS_R;
                let n = msg.data[0] as usize;
                let found = mounts()
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| m.used)
                    .nth(n)
                    .map(|(i, m)| (i, *m));
                match found {
                    Some((mi, m)) => {
                        reply.put_bytes(&m.prefix[..m.plen]);
                        // ¡data[1] es la longitud del payload! El flag va
                        // empaquetado en data[0] (la trampa de siempre).
                        reply.data[0] =
                            m.fs as u64 | ((mount_alive(mi) as u64) << 32);
                    }
                    None => reply.put_bytes(&[]),
                }
            }

            tag::MOUNT_ADD => {
                reply.tag = tag::MOUNT_ADD_R;
                let mut p = [0u8; 32];
                let len = msg.get_bytes(&mut p);
                let fs = msg.data[0] as u32;
                reply.data[0] = (if len == 0 || len > 12 || p[..len].contains(&b'/') {
                    -22i64 // EINVAL
                } else if mounts().iter().any(|m| m.used && &m.prefix[..m.plen] == &p[..len]) {
                    -17 // EEXIST
                } else {
                    match mounts().iter().position(|m| !m.used) {
                        Some(slot) => {
                            let mut m = MNT_NONE;
                            m.prefix[..len].copy_from_slice(&p[..len]);
                            m.plen = len;
                            m.fs = fs;
                            m.used = true;
                            mounts()[slot] = m;
                            0
                        }
                        None => -28, // ENOSPC: tabla llena
                    }
                }) as u64;
            }

            tag::UMOUNT => {
                reply.tag = tag::UMOUNT_R;
                let mut p = [0u8; 32];
                let len = msg.get_bytes(&mut p);
                reply.data[0] = (match mounts()
                    .iter()
                    .position(|m| m.used && &m.prefix[..m.plen] == &p[..len])
                {
                    Some(i) => {
                        mounts()[i] = MNT_NONE;
                        0i64 // los fd ya abiertos siguen vivos: honesto
                    }
                    None => -22,
                }) as u64;
            }

            tag::STAT => {
                reply.tag = tag::STAT_R;
                // Con bytes inline es un stat POR RUTA (cap. 38): lstat
                // llega por aquí con data[0]=1 para no seguir el symlink.
                if msg.data[1] != 0 {
                    let mut path = [0u8; 32];
                    let len = msg.get_bytes(&mut path);
                    // El /dev mínimo también se deja hacer stat (cap. 42).
                    if let Some((abs, alen)) = resolve_path_at(from, fd_base(from, msg.corr), &path[..len]) {
                        if matches!(&abs[..alen], b"dev/null" | b"dev/zero" | b"dev/tty") {
                            reply.data[0] = 0;
                            reply.data[1] = 0o020666;
                            reply.data[2] = 0;
                            reply.data[3] = 0;
                            user::send(from, &reply);
                            continue;
                        }
                        if matches!(&abs[..alen], b"proc" | b"dev") {
                            reply.data[0] = 0;
                            reply.data[1] = 0o040555; // directorios de atrezzo
                            user::send(from, &reply);
                            continue;
                        }
                        if matches!(&abs[..alen], b"proc/meminfo" | b"proc/version") {
                            reply.data[0] = 256;
                            reply.data[1] = 0o100444;
                            user::send(from, &reply);
                            continue;
                        }
                    }
                    match lookup_follow(from, &path[..len], msg.data[0] & 1 != 0, false, fd_base(from, msg.corr)) {
                        Ok((fs, r, _, _)) => {
                            reply.data[0] = r.data[1]; // tamaño
                            reply.data[1] = match r.data[2] {
                                1 => 0o040755, // directorio
                                2 => 0o120777, // symlink (S_IFLNK)
                                _ => 0o100755,
                            };
                            // st_ino y st_dev de verdad (cap. 40): du
                            // deduplica por este par — con ceros creía
                            // que todo el arbol era UN archivo.
                            reply.data[2] = r.data[0];
                            reply.data[3] = fs as u64;
                            reply.data[4] = r.data[3]; // mtime (cap. 42)
                            reply.data[5] = r.data[4]; // atime
                        }
                        Err(e) => {
                            reply.data[0] = e as u64;
                            reply.data[1] = u64::MAX;
                        }
                    }
                    user::send(from, &reply);
                    continue;
                }
                match resolve(from, msg.data[0]) {
                    Res::Console => {
                        reply.data[0] = 0;
                        reply.data[1] = 0o020620; // chardev: la consola
                    }
                    Res::DevNull | Res::DevZero => {
                        reply.data[0] = 0;
                        reply.data[1] = 0o020666; // chardev del /dev mínimo
                    }
                    Res::Open(i) => match ofs()[i].node {
                        Node::Proc(k) => {
                            let mut txt = [0u8; 256];
                            reply.data[0] = gen_proc(k, &mut txt) as u64;
                            reply.data[1] = 0o100444;
                        }
                        Node::Fs { size, is_dir, fs, id } => {
                            reply.data[0] = size;
                            reply.data[1] = if is_dir { 0o040755 } else { 0o100755 };
                            reply.data[2] = id;
                            reply.data[3] = fs as u64;
                            // El mtime se pregunta al FS (cap. 42): un
                            // viaje más por stat, y stat no es camino
                            // caliente. FUTIME(MAX, MAX) = consulta.
                            let mut tq = Message::new(tag::FUTIME);
                            tq.data[0] = id;
                            tq.data[1] = u64::MAX;
                            tq.data[2] = u64::MAX;
                            if let Some(t) = fs_call(fs, &tq) {
                                if (t.data[0] as i64) >= 0 {
                                    reply.data[4] = t.data[2]; // mtime
                                    reply.data[5] = t.data[1]; // atime
                                }
                            }
                        }
                        Node::PipeR(_) | Node::PipeW(_) => {
                            reply.data[0] = 0;
                            reply.data[1] = 0o010600; // FIFO
                        }
                        Node::Free => {
                            reply.data[0] = EBADF as u64;
                            reply.data[1] = u64::MAX;
                        }
                    },
                    Res::Bad => {
                        reply.data[0] = EBADF as u64;
                        reply.data[1] = u64::MAX;
                    }
                }
            }

            // ---- la ventanilla POSIX completa (cap. 38) ------------------
            tag::PATH_ARG => {
                reply.tag = tag::PATH_ARG_R;
                let s = stash(from);
                s.1 = msg.get_bytes(&mut s.0);
                s.2 = msg.corr; // el dirfd de la primera ruta (cap. 40)
                reply.data[0] = 0;
            }

            tag::UTIME => {
                reply.tag = tag::UTIME_R;
                let (first, flen, fcorr) = *stash(from);
                reply.data[0] = (|| -> i64 {
                    let base = fd_base(from, fcorr);
                    // El /dev mínimo: tocar un chardev es cortesía (0);
                    // colgar una ruta DEBAJO de uno es ENOTDIR (-20).
                    if let Some((abs, alen)) = resolve_path_at(from, base, &first[..flen]) {
                        match &abs[..alen] {
                            b"dev/null" | b"dev/zero" | b"dev/tty" => return 0,
                            a if a.len() > 9 && (a.starts_with(b"dev/null/")
                                || a.starts_with(b"dev/zero/")
                                || a.starts_with(b"dev/tty/")) => return -20,
                            _ => {}
                        }
                    }
                    match lookup_follow(from, &first[..flen], false, false, base) {
                        Ok((fs, r, _, _)) => {
                            let mut tm = Message::new(tag::FUTIME);
                            tm.data[0] = r.data[0];
                            tm.data[1] = msg.data[0]; // atime
                            tm.data[2] = msg.data[1]; // mtime
                            match fs_call(fs, &tm) {
                                Some(t) => t.data[0] as i64,
                                None => EIO,
                            }
                        }
                        Err(e) => e,
                    }
                })() as u64;
            }

            tag::RENAME | tag::LINK => {
                let is_rename = msg.tag == tag::RENAME;
                reply.tag = if is_rename { tag::RENAME_R } else { tag::LINK_R };
                let (first, flen, fcorr) = *stash(from);
                let mut second = [0u8; 32];
                let slen = msg.get_bytes(&mut second);
                reply.data[0] = (|| -> i64 {
                    let fbase = fd_base(from, fcorr);
                    let sbase = fd_base(from, msg.corr);
                    let Some((oabs, olen)) = resolve_path_at(from, fbase, &first[..flen])
                    else {
                        return ENAMETOOLONG;
                    };
                    let Some((nabs, nlen)) = resolve_path_at(from, sbase, &second[..slen])
                    else {
                        return ENAMETOOLONG;
                    };
                    let (ofs_, osub) = route(&oabs[..olen]);
                    let (nfs, nsub) = route(&nabs[..nlen]);
                    if ofs_ != nfs {
                        return -18; // EXDEV: renombrar no es mudarse de FS
                    }
                    let mut p = Message::new(tag::PATH_ARG);
                    p.put_bytes(osub);
                    if fs_call(ofs_, &p).is_none() {
                        return EIO;
                    }
                    let mut v =
                        Message::new(if is_rename { tag::FRENAME } else { tag::FLINK });
                    v.put_bytes(nsub);
                    match fs_call(ofs_, &v) {
                        Some(r) => r.data[0] as i64,
                        None => EIO,
                    }
                })() as u64;
            }

            tag::SYMLINK => {
                reply.tag = tag::SYMLINK_R;
                // El stash trae la RUTA del enlace; los bytes, el DESTINO
                // (que viaja tal cual: un symlink es solo una cadena).
                let (link, llen, lcorr) = *stash(from);
                let mut target = [0u8; 32];
                let tlen = msg.get_bytes(&mut target);
                reply.data[0] = (|| -> i64 {
                    let lbase = fd_base(from, lcorr);
                    let Some((abs, alen)) = resolve_path_at(from, lbase, &link[..llen])
                    else {
                        return ENAMETOOLONG;
                    };
                    let (fs, sub) = route(&abs[..alen]);
                    let mut p = Message::new(tag::PATH_ARG);
                    p.put_bytes(sub);
                    if fs_call(fs, &p).is_none() {
                        return EIO;
                    }
                    let mut v = Message::new(tag::FSYMLINK);
                    v.put_bytes(&target[..tlen]);
                    match fs_call(fs, &v) {
                        Some(r) => r.data[0] as i64,
                        None => EIO,
                    }
                })() as u64;
            }

            tag::READLINK => {
                reply.tag = tag::READLINK_R;
                let mut path = [0u8; 32];
                let len = msg.get_bytes(&mut path);
                match resolve_path_at(from, fd_base(from, msg.corr), &path[..len]) {
                    None => reply.data[0] = ENAMETOOLONG as u64,
                    Some((abs, alen)) => {
                        let (fs, sub) = route(&abs[..alen]);
                        let mut rl = Message::new(tag::FREADLINK);
                        rl.put_bytes(sub);
                        match fs_call(fs, &rl) {
                            Some(r) => {
                                reply.data = r.data;
                            }
                            None => reply.data[0] = EIO as u64,
                        }
                    }
                }
            }

            tag::FD_CTL => {
                reply.tag = tag::FD_CTL_R;
                let op = msg.data[1];
                reply.data[0] = (match resolve(from, msg.data[0]) {
                    Res::DevNull | Res::DevZero => match op {
                        0 => 2, // F_GETFL: O_RDWR
                        3 => 1, // clase: archivo — isatty dirá que NO
                        _ => 0,
                    },
                    Res::Console => match op {
                        0 => 2,         // F_GETFL: la consola es O_RDWR
                        3 => 0,         // clase: consola (la única terminal)
                        _ => 0,
                    },
                    Res::Open(i) => match op {
                        0 => ofs()[i].flags as i64, // F_GETFL: la verdad
                        1 => {
                            ofs()[i].flags = msg.data[2] as u32;
                            0
                        }
                        2 => {
                            // ftruncate(fd, len): al FS, con longitud.
                            if let Node::Fs { fs, id, .. } = ofs()[i].node {
                                let mut tr = Message::new(tag::FTRUNC);
                                tr.data[0] = id;
                                tr.data[1] = msg.data[2];
                                match fs_call(fs, &tr) {
                                    Some(r) => {
                                        if r.data[0] as i64 >= 0 {
                                            if let Node::Fs { size, .. } =
                                                &mut ofs()[i].node
                                            {
                                                *size = msg.data[2];
                                            }
                                        }
                                        r.data[0] as i64
                                    }
                                    None => EIO,
                                }
                            } else {
                                EBADF // -EINVAL sería más fino; otro día
                            }
                        }
                        3 => match ofs()[i].node {
                            Node::Fs { is_dir: true, .. } => 2,
                            Node::Fs { .. } | Node::Proc(_) => 1,
                            Node::PipeR(_) | Node::PipeW(_) => 3,
                            Node::Free => EBADF,
                        },
                        7 => {
                            // futimens(fd) (cap. 42): data[2]=atime,
                            // data[3]=mtime, sentinelas de FUTIME.
                            if let Node::Fs { fs, id, .. } = ofs()[i].node {
                                let mut tm = Message::new(tag::FUTIME);
                                tm.data[0] = id;
                                tm.data[1] = msg.data[2];
                                tm.data[2] = msg.data[3];
                                match fs_call(fs, &tm) {
                                    Some(r) => r.data[0] as i64,
                                    None => EIO,
                                }
                            } else {
                                0 // consola, tuberías: el tiempo no les pasa
                            }
                        }
                        // Locks consultivos (cap. 42): 5 = poner/quitar
                        // (data[2]: 0 RD, 1 WR, 2 UNLCK), 6 = consultar.
                        5 => {
                            let of = &mut ofs()[i];
                            match msg.data[2] {
                                2 => {
                                    if of.lock_owner == from {
                                        of.lock = 0;
                                        of.lock_owner = 0;
                                    }
                                    0
                                }
                                t => {
                                    let quiere_wr = t == 1;
                                    if of.lock != 0 && of.lock_owner != from
                                        && (quiere_wr || of.lock == 2)
                                    {
                                        -11 // EAGAIN: lo tiene otro
                                    } else {
                                        of.lock = if quiere_wr { 2 } else { 1 };
                                        of.lock_owner = from;
                                        0
                                    }
                                }
                            }
                        }
                        6 => {
                            // F_GETLK: ¿chocaría? Respuesta: tipo<<32|pid,
                            // o 0 si pasaría limpio.
                            let of = &ofs()[i];
                            let quiere_wr = msg.data[2] == 1;
                            if of.lock != 0 && of.lock_owner != from
                                && (quiere_wr || of.lock == 2)
                            {
                                ((of.lock as i64) << 32) | of.lock_owner as i64
                            } else {
                                0
                            }
                        }
                        4 => {
                            // fchdir (cap. 40): el cwd salta a la ruta
                            // que este fd guardó al abrirse.
                            match ofs()[i].node {
                                Node::Fs { is_dir: true, .. } => {
                                    let (p, pl) =
                                        (ofs()[i].path, ofs()[i].plen as usize);
                                    let c = cwd(from);
                                    c.0[..pl].copy_from_slice(&p[..pl]);
                                    c.1 = pl;
                                    0
                                }
                                Node::Fs { .. } => -20, // ENOTDIR
                                _ => EBADF,
                            }
                        }
                        _ => -22,
                    },
                    Res::Bad => EBADF,
                }) as u64;
            }

            _ => continue,
        }
        user::send(from, &reply);
    }
}
