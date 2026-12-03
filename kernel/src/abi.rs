//! El puente POSIX: syscalls de Linux traducidas a mensajes.
//!
//! Un binario musl ejecuta `svc #0` con los números de syscall de Linux
//! (x8 < 0x1000). El kernel no sabe de archivos ni de procesos: este
//! módulo convierte cada syscall en la conversación de mensajes
//! equivalente con los agentes del sistema, bloqueando al llamador hasta
//! la respuesta. El binario cree que habló con Linux; en realidad
//! despertó a una pequeña sociedad de actores.

use crate::trap::TrapFrame;
use crate::{ipc, println, task};
use kos_abi::{agents, tag, Message};

// Números de syscall de Linux en AArch64 (asm-generic/unistd.h).
const SYS_GETCWD: u64 = 17;
const SYS_DUP: u64 = 23;
const SYS_CHDIR: u64 = 49;
const SYS_DUP3: u64 = 24;
const SYS_IOCTL: u64 = 29;
const SYS_PIPE2: u64 = 59;
const SYS_MKDIRAT: u64 = 34;
const SYS_UNLINKAT: u64 = 35;
const SYS_FACCESSAT: u64 = 48;
const SYS_OPENAT: u64 = 56;
const SYS_LSEEK: u64 = 62;
const SYS_CLOSE: u64 = 57;
const SYS_GETDENTS64: u64 = 61;
const SYS_READ: u64 = 63;
const SYS_WRITE: u64 = 64;
const SYS_WRITEV: u64 = 66;
const SYS_NEWFSTATAT: u64 = 79;
const SYS_FSTAT: u64 = 80;
const SYS_EXIT: u64 = 93;
const SYS_EXIT_GROUP: u64 = 94;
const SYS_SET_TID_ADDRESS: u64 = 96;
const SYS_FCNTL: u64 = 25;
const SYS_BRK: u64 = 214;
const SYS_MUNMAP: u64 = 215;
const SYS_MMAP: u64 = 222;
const SYS_MPROTECT: u64 = 226;

const ENOSYS: i64 = -38;
const EFAULT: i64 = -14;
const ENAMETOOLONG: i64 = -36;
const EINTR: i64 = kos_abi::EINTR;

/// Nombres para el log de "syscall desconocida": la herramienta número uno
/// para traer musl a un kernel nuevo.
fn name(n: u64) -> &'static str {
    match n {
        35 => "unlinkat",
        48 => "faccessat",
        56 => "openat",
        57 => "close",
        62 => "lseek",
        63 => "read",
        78 => "readlinkat",
        79 => "newfstatat",
        80 => "fstat",
        98 => "futex",
        113 => "clock_gettime",
        134 => "rt_sigaction",
        135 => "rt_sigprocmask",
        160 => "uname",
        172 => "getpid",
        173 => "getppid",
        174 => "getuid",
        175 => "geteuid",
        176 => "getgid",
        177 => "getegid",
        178 => "gettid",
        220 => "clone",
        221 => "execve",
        222 => "mmap",
        226 => "mprotect",
        260 => "wait4",
        261 => "prlimit64",
        _ => "?",
    }
}

const SYS_GETPID: u64 = 172;
const SYS_GETPPID: u64 = 173;
const SYS_CLONE: u64 = 220;
const SYS_EXECVE: u64 = 221;
const SYS_WAIT4: u64 = 260;

/// Despacho del puente. Devuelve el valor para x0 del llamador.
pub fn linux_syscall(frame: &mut TrapFrame) -> i64 {
    let n = frame.x[8];
    let (a0, a1, a2) = (frame.x[0], frame.x[1], frame.x[2]);
    match n {
        SYS_CLONE => sys_fork(frame, a1),
        SYS_EXECVE => sys_execve(frame, a0, a1),
        SYS_WAIT4 => sys_wait4(a1),
        SYS_GETPID => task::current_id() as i64,
        SYS_GETPPID => {
            let msg = Message::new(tag::PROC_PPID);
            let r = pea_rpc(msg);
            r.data[0] as i64
        }
        SYS_WRITE => sys_write(a0, a1, a2 as usize),
        SYS_WRITEV => sys_writev(a0, a1, a2 as usize),
        SYS_PIPE2 => sys_pipe2(a0),
        SYS_DUP => sys_dup3(a0, u64::MAX),
        SYS_DUP3 => sys_dup3(a0, a1),
        SYS_OPENAT => sys_openat(a1, a2),
        SYS_LSEEK => sys_lseek(a0, a1, a2),
        SYS_CHDIR => sys_chdir(a0),
        SYS_MKDIRAT => sys_path_op(a1, tag::MKDIR),
        SYS_UNLINKAT => sys_path_op(a1, tag::UNLINK),
        SYS_GETCWD => sys_getcwd(a0, a1),
        SYS_CLOSE => sys_close(a0),
        SYS_READ => sys_read(a0, a1, a2 as usize),
        SYS_GETDENTS64 => sys_getdents64(a0, a1, a2 as usize),
        SYS_FSTAT => sys_fstat(a0, a1),
        SYS_NEWFSTATAT => sys_newfstatat(a1, a2, frame.x[3]),
        SYS_FACCESSAT => sys_faccessat(a1),
        SYS_EXIT | SYS_EXIT_GROUP => {
            notify_exit(a0 & 0xff);
            task::exit_current();
        }
        SYS_SET_TID_ADDRESS => task::current_id() as i64,
        168 => {
            // getcpu(cpu*, node*): ¿en qué core corro? (la demo del cap. 19)
            if a0 != 0 {
                copy_to_user(a0, &(crate::cpu::cpu_id() as u32).to_le_bytes());
            }
            if a1 != 0 {
                copy_to_user(a1, &0u32.to_le_bytes());
            }
            0
        }
        113 => {
            // clock_gettime: el contador del timer dividido con cuidado.
            let cnt = crate::cpu::read_sysreg!(cntpct_el0);
            let frq = crate::cpu::read_sysreg!(cntfrq_el0).max(1);
            let mut ts = [0u8; 16];
            ts[..8].copy_from_slice(&(cnt / frq).to_le_bytes());
            ts[8..].copy_from_slice(&((cnt % frq) * 1_000_000_000 / frq).to_le_bytes());
            copy_to_user(a1, &ts);
            0
        }
        278 => sys_getrandom(a0, a1), // entropía del agente rng (cap. 33)
        65 => sys_readv(a0, a1, a2 as usize),
        78 => -2, // readlinkat: aquí no hay symlinks que leer (ENOENT)
        53 => 0, // fchmodat: los permisos son decorativos (ld hace +x)
        166 => 0o22, // umask: el valor de toda la vida
        165 => {
            // getrusage: nadie ha gastado nada (144 bytes de ceros).
            if a1 != 0 {
                copy_to_user(a1, &[0u8; 144]);
            }
            0
        }
        163 | 261 => {
            // getrlimit / prlimit64: aquí no hay límites (literalmente).
            // Se contesta RLIM_INFINITY y a los programas les basta.
            let oldp = if n == 163 { a1 } else { frame.x[3] };
            if oldp != 0 {
                copy_to_user(oldp, &[0xffu8; 16]);
            }
            0
        }
        SYS_IOCTL => 0, // "sí, soy una terminal" — suficiente para stdio
        SYS_FCNTL => 0, // F_SETFD y compañía: asentimos
        129 | 130 => crate::signal::sys_kill(a0, a1), // kill / tkill
        131 => crate::signal::sys_kill(a1, a2),       // tgkill(tgid, tid, sig)
        134 => crate::signal::sys_sigaction(a0, a1, a2), // rt_sigaction
        135 => 0, // rt_sigprocmask: sin máscaras (todas desbloqueadas)
        139 => crate::signal::sys_sigreturn(frame),   // rt_sigreturn
        SYS_MPROTECT => 0, // los permisos ya son razonables
        SYS_MUNMAP => 0, // de momento, fugar es un plan válido
        SYS_BRK => sys_brk(a0),
        SYS_MMAP => sys_mmap(a0, a1, frame.x[3], frame.x[4] as i64),
        _ => {
            println!(
                "[kernel] syscall Linux no implementada: {} ({}) del agente {}",
                n,
                name(n),
                task::current_id()
            );
            ENOSYS
        }
    }
}

/// Avisos de defunción: al PEA (zombies y waits) y al VFS (cerrar los
/// descriptores del muerto — sin esto, una tubería jamás daría EOF).
/// Lo usan el exit() normal y la pena capital por fault.
pub fn notify_exit(code: u64) {
    // _raw: los avisos póstumos no pueden "interrumpirse por señal" —
    // precisamente estamos muriendo, quizá POR una señal.
    let mut msg = Message::new(tag::PROC_EXIT);
    msg.data[0] = code;
    let _ = ipc::ksend_raw(agents::PEA as usize, msg);
    let _ = ipc::ksend_raw(agents::VFS as usize, Message::new(tag::FD_EXIT));
}

/// Versiones públicas de las copias usuario⇄kernel (las usa signal.rs).
pub fn copy_from_user_pub(va: u64, buf: &mut [u8]) -> bool {
    copy_from_user(va, buf)
}
pub fn copy_to_user_pub(va: u64, data: &[u8]) {
    copy_to_user(va, data)
}

/// Lee bytes del espacio del agente actual.
fn copy_from_user(va: u64, buf: &mut [u8]) -> bool {
    let cur = task::current_id();
    let table = task::agents();
    let Some(asp) = table[cur].as_mut().and_then(|a| a.aspace.as_mut()) else {
        return false;
    };
    asp.read(va, buf)
}

/// Umbral del camino "grande": por debajo, el confeti de 32 bytes está
/// bien; por encima, compensa montar un grant (cap. 15).
const BIG: usize = 256;

/// Intenta un write grande vía grant. Devuelve Some(bytes o error fatal)
/// o None si hay que caer al camino pequeño (p. ej. la consola).
fn try_write_big(fd: u64, buf: u64, len: usize) -> Option<i64> {
    let cur = task::current_id();
    let gid = crate::grant::kgrant(cur, agents::VFS, buf, len as u64, false);
    if gid < 0 {
        return None;
    }
    let mut msg = Message::new(tag::WRITE_BIG);
    msg.data[0] = fd;
    msg.data[1] = len as u64;
    msg.data[2] = gid as u64;
    let r = vfs_rpc(msg);
    crate::grant::krevoke(cur, gid as usize);
    match r.data[0] as i64 {
        ENOSYS => None, // este fd no habla "grande" (la consola)
        n => Some(n),
    }
}

/// write(fd, buf, len) → mensajes WRITE al VFS, en trozos de 32 bytes —
/// o, desde el cap. 15, por grant cuando el tramo es grande.
fn sys_write(fd: u64, buf: u64, len: usize) -> i64 {
    let mut written = 0usize;
    let mut small_only = false; // la consola dijo "no": no insistir
    while written < len {
        if !small_only && len - written >= BIG {
            match try_write_big(fd, buf + written as u64, len - written) {
                Some(n) if n > 0 => {
                    written += n as usize;
                    continue;
                }
                // Tubería llena: un trozo pequeño (que aparca hasta que
                // haya sitio) y volvemos a intentar en grande.
                Some(-11) => {}
                Some(e) if e < 0 => return e,
                Some(_) => break,
                None => small_only = true, // al camino pequeño
            }
        }
        let chunk_len = (len - written).min(32);
        let mut chunk = [0u8; 32];
        if !copy_from_user(buf + written as u64, &mut chunk[..chunk_len]) {
            return EFAULT;
        }
        let mut msg = Message::new(tag::WRITE);
        msg.data[0] = fd;
        msg.put_bytes(&chunk[..chunk_len]);
        let reply = vfs_rpc(msg);
        let result = reply.data[0] as i64;
        if reply.tag != tag::WRITE_R || result < 0 {
            // Error — o EINTR de la danza de cancelación. Si ya hubo
            // bytes, escritura PARCIAL (POSIX manda); si no, el error.
            if written > 0 {
                return written as i64;
            }
            return if result < 0 { result } else { EFAULT };
        }
        written += chunk_len;
    }
    written as i64
}

/// writev(fd, iov, iovcnt): la syscall favorita de stdio.
fn sys_writev(fd: u64, iov: u64, iovcnt: usize) -> i64 {
    let mut total: i64 = 0;
    for i in 0..iovcnt.min(64) {
        let mut raw = [0u8; 16];
        if !copy_from_user(iov + (i as u64) * 16, &mut raw) {
            return EFAULT;
        }
        let base = u64::from_le_bytes(raw[..8].try_into().unwrap());
        let len = u64::from_le_bytes(raw[8..].try_into().unwrap()) as usize;
        if len == 0 {
            continue;
        }
        let r = sys_write(fd, base, len);
        if r < 0 {
            return r;
        }
        total += r;
    }
    total
}

/// readv(65): el gemelo de lectura. El stdio de musl lee TODO por aquí
/// (fread → readv con dos iovecs), así que sin esto binutils entero se
/// queda mudo — el cap. 37 lo descubrió a gritos.
fn sys_readv(fd: u64, iov: u64, iovcnt: usize) -> i64 {
    let mut total: i64 = 0;
    for i in 0..iovcnt.min(64) {
        let mut raw = [0u8; 16];
        if !copy_from_user(iov + (i as u64) * 16, &mut raw) {
            return EFAULT;
        }
        let base = u64::from_le_bytes(raw[..8].try_into().unwrap());
        let len = u64::from_le_bytes(raw[8..].try_into().unwrap()) as usize;
        if len == 0 {
            continue;
        }
        let r = sys_read(fd, base, len);
        if r < 0 {
            return if total > 0 { total } else { r };
        }
        total += r;
        if (r as usize) < len {
            break; // lectura corta: no insistir con el siguiente iovec
        }
    }
    total
}

/// Escribe bytes en el espacio del agente actual.
fn copy_to_user(va: u64, data: &[u8]) {
    let cur = task::current_id();
    let table = task::agents();
    if let Some(asp) = table[cur].as_mut().and_then(|a| a.aspace.as_mut()) {
        asp.write(va, data);
    }
}

/// Lee la cadena NUL-terminada de `va` (máx 31 bytes, byte a byte: una
/// ruta puede acabar justo al borde de una página sin mapear).
fn read_cstr(va: u64) -> Result<([u8; 32], usize), i64> {
    let mut buf = [0u8; 32];
    for i in 0..32 {
        let mut b = [0u8; 1];
        if !copy_from_user(va + i as u64, &mut b) {
            return Err(EFAULT);
        }
        if b[0] == 0 {
            return Ok((buf, i));
        }
        buf[i] = b[0];
    }
    Err(ENAMETOOLONG)
}

/// RPC con el VFS en nombre del agente actual. Interrumpible: si una
/// señal nos reclama a mitad de la espera, se cancela limpiamente.
fn vfs_rpc(msg: Message) -> Message {
    let r = ipc::ksend(agents::VFS as usize, msg);
    if r < 0 {
        let mut m = Message::new(0);
        m.data[0] = r as u64;
        return m;
    }
    let reply = ipc::krecv(agents::VFS as u64);
    if reply.tag == kos_abi::TAG_INTR {
        return rpc_abort(agents::VFS as usize);
    }
    reply
}

/// La danza de cancelación (cap. 20). Una señal nos sacó de la espera,
/// pero la petición sigue VIVA en el servidor (quizá aparcada). Se le
/// manda RPC_ABORT y se drena hasta su acuse: por el FIFO del buzón,
/// todo lo que llegue antes es la réplica rancia de la petición
/// interrumpida. Y el giro elegante: si esa réplica llegó, la operación
/// YA SE HIZO — se devuelve como si nada, y la señal espera su turno al
/// salir del trap. Solo si no hay réplica se reporta -EINTR.
fn rpc_abort(server: usize) -> Message {
    let mut synthetic = Message::new(0);
    synthetic.data[0] = EINTR as u64;
    if ipc::ksend_raw(server, Message::new(tag::RPC_ABORT)) < 0 {
        return synthetic;
    }
    let mut stale: Option<Message> = None;
    loop {
        let r = ipc::krecv_raw(server as u64);
        if r.tag == tag::RPC_ABORT_R {
            return stale.unwrap_or(synthetic);
        }
        stale = Some(r);
    }
}

/// openat(dirfd, path, flags): la ruta viaja tal cual — absoluta o
/// relativa, el cwd lo conoce el VFS (cap. 16), no nosotros. Los flags
/// (O_CREAT, O_TRUNC) viajan en data[0] desde el cap. 21.
fn sys_openat(path_va: u64, flags: u64) -> i64 {
    let (buf, len) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut msg = Message::new(tag::OPEN);
    msg.data[0] = flags;
    msg.put_bytes(&buf[..len]);
    let r = vfs_rpc(msg);
    r.data[0] as i64
}

/// lseek(fd, off, whence): el cursor vive en el VFS; solo traducimos.
fn sys_lseek(fd: u64, off: u64, whence: u64) -> i64 {
    let mut msg = Message::new(tag::SEEK);
    msg.data[0] = fd;
    msg.data[1] = off;
    msg.data[2] = whence;
    vfs_rpc(msg).data[0] as i64
}

/// mkdirat/unlinkat: una ruta y un verbo; el VFS hace el resto (cap. 26).
fn sys_path_op(path_va: u64, op: u32) -> i64 {
    let (buf, len) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut msg = Message::new(op);
    msg.put_bytes(&buf[..len]);
    vfs_rpc(msg).data[0] as i64
}

/// chdir(path): el VFS verifica y recuerda.
fn sys_chdir(path_va: u64) -> i64 {
    let (buf, len) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut msg = Message::new(tag::CHDIR);
    msg.put_bytes(&buf[..len]);
    vfs_rpc(msg).data[0] as i64
}

/// getcwd(buf, size): Linux devuelve la longitud (NUL incluido).
fn sys_getcwd(buf: u64, size: u64) -> i64 {
    let r = vfs_rpc(Message::new(tag::GETCWD));
    let mut bytes = [0u8; 32];
    let n = r.get_bytes(&mut bytes);
    if (n as u64) + 1 > size {
        return -34; // -ERANGE
    }
    copy_to_user(buf, &bytes[..n]);
    copy_to_user(buf + n as u64, &[0]);
    (n + 1) as i64
}

fn sys_close(fd: u64) -> i64 {
    let mut msg = Message::new(tag::CLOSE);
    msg.data[0] = fd;
    vfs_rpc(msg).data[0] as i64
}

/// Intenta un read grande vía grant. None = camino pequeño.
fn try_read_big(fd: u64, buf: u64, len: usize) -> Option<i64> {
    let cur = task::current_id();
    let gid = crate::grant::kgrant(cur, agents::VFS, buf, len as u64, true);
    if gid < 0 {
        return None;
    }
    let mut msg = Message::new(tag::READ_BIG);
    msg.data[0] = fd;
    msg.data[1] = len as u64;
    msg.data[2] = gid as u64;
    let r = vfs_rpc(msg);
    crate::grant::krevoke(cur, gid as usize);
    match r.data[0] as i64 {
        ENOSYS | -11 => None, // consola, o tubería aún vacía: a aparcar
        n => Some(n),
    }
}

/// read(fd, buf, count): en trozos de 32 bytes. Para la consola (fd 0)
/// vuelve con el primer trozo — semántica de terminal. Los tramos
/// grandes van por grant (cap. 15) cuando el fd sabe servirlos.
fn sys_read(fd: u64, buf: u64, count: usize) -> i64 {
    let mut total = 0usize;
    let mut small_only = false;
    while total < count {
        let remaining = count - total;
        if !small_only && remaining >= BIG {
            match try_read_big(fd, buf + total as u64, remaining) {
                Some(n) if n > 0 => {
                    total += n as usize;
                    if (n as usize) < remaining {
                        // Trozo corto: un archivo diría EOF; una tubería,
                        // "esto es lo que había". En ambos casos, entregar.
                        break;
                    }
                    continue;
                }
                Some(0) => break, // EOF
                Some(e) => {
                    if total > 0 {
                        break; // lectura parcial antes del error/EINTR
                    }
                    return e;
                }
                None => small_only = true,
            }
        }
        let want = (count - total).min(32) as u64;
        let mut msg = Message::new(tag::READ);
        msg.data[0] = fd;
        msg.data[2] = want;
        let r = vfs_rpc(msg);
        if (r.data[0] as i64) < 0 {
            if total > 0 {
                break; // lectura parcial antes del error/EINTR
            }
            return r.data[0] as i64;
        }
        let mut bytes = [0u8; 32];
        let n = r.get_bytes(&mut bytes);
        if n == 0 {
            break; // EOF
        }
        copy_to_user(buf + total as u64, &bytes[..n]);
        total += n;
        if fd == 0 || n < want as usize || r.corr == 1 {
            // consola o flujo (corr=1: pipes): entregar lo que haya;
            // archivo: trozo corto = fin.
            break;
        }
    }
    total as i64
}

/// getdents64(fd, dirp, count): fabrica los linux_dirent64 que musl espera.
fn sys_getdents64(fd: u64, dirp: u64, count: usize) -> i64 {
    let mut off = 0usize;
    loop {
        let mut msg = Message::new(tag::READDIR);
        msg.data[0] = fd;
        let r = vfs_rpc(msg);
        if (r.data[0] as i64) < 0 {
            if off == 0 {
                return r.data[0] as i64;
            }
            break;
        }
        let mut name = [0u8; 32];
        let n = r.get_bytes(&mut name);
        if n == 0 {
            break; // no hay más entradas
        }
        // struct linux_dirent64 { u64 ino; i64 off; u16 reclen; u8 type; char name[] }
        let reclen = ((19 + n + 1) + 7) & !7;
        if off + reclen > count {
            break; // no cabe más en el buffer del usuario
        }
        let mut rec = [0u8; 64];
        rec[0..8].copy_from_slice(&1u64.to_le_bytes()); // ino ficticio
        rec[8..16].copy_from_slice(&((off + reclen) as u64).to_le_bytes());
        rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
        rec[18] = r.data[0] as u8; // DT_DIR=4 / DT_REG=8
        rec[19..19 + n].copy_from_slice(&name[..n]);
        copy_to_user(dirp + off as u64, &rec[..reclen]);
        off += reclen;
    }
    off as i64
}

/// Construye un struct stat (layout aarch64) con lo poco que sabemos.
fn write_stat(statbuf: u64, size: u64, mode: u64) {
    let mut st = [0u8; 128];
    st[16..20].copy_from_slice(&(mode as u32).to_le_bytes());
    st[20..24].copy_from_slice(&1u32.to_le_bytes()); // nlink
    st[48..56].copy_from_slice(&size.to_le_bytes());
    st[56..60].copy_from_slice(&4096u32.to_le_bytes()); // blksize
    copy_to_user(statbuf, &st);
}

fn sys_fstat(fd: u64, statbuf: u64) -> i64 {
    let mut msg = Message::new(tag::STAT);
    msg.data[0] = fd;
    let r = vfs_rpc(msg);
    if r.data[1] == u64::MAX {
        return r.data[0] as i64;
    }
    write_stat(statbuf, r.data[0], r.data[1]);
    0
}

fn sys_newfstatat(path_va: u64, statbuf: u64, _flags: u64) -> i64 {
    let fd = sys_openat(path_va, 0);
    if fd < 0 {
        return fd;
    }
    let r = sys_fstat(fd as u64, statbuf);
    sys_close(fd as u64);
    r
}

fn sys_faccessat(path_va: u64) -> i64 {
    let fd = sys_openat(path_va, 0);
    if fd < 0 {
        return fd;
    }
    sys_close(fd as u64);
    0
}

/// getrandom(278): entropía de verdad, a sorbos de 32 bytes por mensaje.
/// Sin danza de cancelación: el rng nunca aparca una petición (contesta
/// en microsegundos), así que la espera cruda y acotada basta.
fn sys_getrandom(buf: u64, len: u64) -> i64 {
    let mut done = 0u64;
    while done < len {
        let mut m = Message::new(tag::RNG_GET);
        m.data[0] = (len - done).min(32);
        if ipc::ksend_raw(agents::RNG as usize, m) < 0 {
            // Sin agente rng (arranque sin el dispositivo): que musl se
            // entere por el camino estándar.
            return if done > 0 { done as i64 } else { ENOSYS };
        }
        let r = ipc::krecv_raw(agents::RNG as u64);
        let mut bytes = [0u8; 32];
        let n = r.get_bytes(&mut bytes);
        if r.tag != tag::RNG_R || n == 0 {
            break;
        }
        copy_to_user(buf + done, &bytes[..n]);
        done += n as u64;
    }
    done as i64
}

/// 16 bytes para AT_RANDOM: del agente rng si está; si no, el timer de
/// siempre (un arranque sin -device virtio-rng-device sigue andando).
fn random_seed() -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut m = Message::new(tag::RNG_GET);
    m.data[0] = 16;
    if ipc::ksend_raw(agents::RNG as usize, m) >= 0 {
        let r = ipc::krecv_raw(agents::RNG as u64);
        let mut bytes = [0u8; 32];
        if r.tag == tag::RNG_R && r.get_bytes(&mut bytes) >= 16 {
            out.copy_from_slice(&bytes[..16]);
            return out;
        }
    }
    let seed = crate::cpu::read_sysreg!(cntpct_el0);
    out[..8].copy_from_slice(&seed.to_le_bytes());
    out[8..].copy_from_slice(&(!seed).to_le_bytes());
    out
}

/// RPC con el PEA en nombre del agente actual (misma danza que el VFS).
fn pea_rpc(msg: Message) -> Message {
    let r = ipc::ksend(agents::PEA as usize, msg);
    if r < 0 {
        let mut m = Message::new(0);
        m.data[0] = r as u64;
        return m;
    }
    let reply = ipc::krecv(agents::PEA as u64);
    if reply.tag == kos_abi::TAG_INTR {
        return rpc_abort(agents::PEA as usize);
    }
    reply
}

/// fork, disfrazado de clone(SIGCHLD, 0, ...) como hace musl.
fn sys_fork(frame: &TrapFrame, child_stack: u64) -> i64 {
    if child_stack != 0 {
        println!("[kernel] clone con pila propia (¿hilos?): no soportado");
        return ENOSYS;
    }
    let child = task::fork_current(frame);
    // Contarle al PEA la paternidad (asíncrono; el PEA siempre escucha).
    // _raw: el hijo YA existe — un EINTR a medias dejaría medio fork.
    let mut msg = Message::new(tag::PROC_BORN);
    msg.data[0] = child as u64;
    let _ = ipc::ksend_raw(agents::PEA as usize, msg);
    // Y al VFS: el hijo hereda los descriptores del padre. El orden está
    // garantizado por el buzón FIFO: cualquier syscall posterior del hijo
    // llegará al VFS DESPUÉS de este aviso.
    let mut msg = Message::new(tag::FD_FORK);
    msg.data[0] = child as u64;
    let _ = ipc::ksend_raw(agents::VFS as usize, msg);
    child as i64
}

/// pipe2(fds, flags): la tubería la fabrica el VFS; aquí solo se escriben
/// los dos descriptores en el array del llamador.
fn sys_pipe2(fds_va: u64) -> i64 {
    let r = vfs_rpc(Message::new(tag::PIPE));
    if (r.data[0] as i64) < 0 {
        return r.data[0] as i64;
    }
    let mut raw = [0u8; 8];
    raw[..4].copy_from_slice(&(r.data[0] as u32).to_le_bytes());
    raw[4..].copy_from_slice(&(r.data[1] as u32).to_le_bytes());
    copy_to_user(fds_va, &raw);
    0
}

/// dup(old) / dup3(old, new): política del VFS (newfd = MAX ⇒ el más bajo).
fn sys_dup3(old: u64, new: u64) -> i64 {
    let mut msg = Message::new(tag::DUP3);
    msg.data[0] = old;
    msg.data[1] = new;
    vfs_rpc(msg).data[0] as i64
}

/// Lee una cadena ≤63 bytes de la VA dada (para argv).
fn read_cstr64(va: u64) -> Option<([u8; 64], usize)> {
    let mut buf = [0u8; 64];
    for i in 0..63 {
        let mut b = [0u8; 1];
        if !copy_from_user(va + i as u64, &mut b) {
            return None;
        }
        if b[0] == 0 {
            return Some((buf, i));
        }
        buf[i] = b[0];
    }
    Some((buf, 63))
}

/// execve(path, argv, envp): la metamorfosis.
fn sys_execve(frame: &mut TrapFrame, path_va: u64, argv_va: u64) -> i64 {
    let (pbuf, plen) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let path = &pbuf[..plen];

    // argv: hasta 15 cadenas de ≤63 bytes, leídas ANTES de tocar nada.
    let mut args_buf: [([u8; 64], usize); 16] = [([0; 64], 0); 16];
    let mut argc = 0usize;
    while argc < 15 {
        let mut p = [0u8; 8];
        if !copy_from_user(argv_va + (argc as u64) * 8, &mut p) {
            break;
        }
        let ptr = u64::from_le_bytes(p);
        if ptr == 0 {
            break;
        }
        match read_cstr64(ptr) {
            Some(s) => args_buf[argc] = s,
            None => break,
        }
        argc += 1;
    }

    // Desde el cap. 32, el cargador es POLÍTICA y vive en el PEA: el
    // puente solo pide la imagen y recoge el dominio aparcado.
    let mut req = Message::new(tag::EXEC_REQ);
    req.put_bytes(path);
    let r = pea_rpc(req);
    let handle = r.data[0] as i64;
    if r.tag != tag::EXEC_R || handle < 0 {
        return if handle < 0 { handle } else { -8 }; // -ENOEXEC
    }
    let (entry, image_end) = (r.data[1], r.data[2]);
    let Some(mut asp) = crate::parking::take(handle as u64) else {
        return -8;
    };
    // El mecanismo remata lo que la política no debe tocar: la sigpage.
    asp.map(
        crate::aspace::SIGPAGE_VA,
        crate::bootimg::sigpage_pa(),
        crate::aspace::Perms::UserCode,
    );

    // La pila nueva, musl-correcta.
    let mut args: [&str; 16] = [""; 16];
    for i in 0..argc {
        args[i] = core::str::from_utf8(&args_buf[i].0[..args_buf[i].1]).unwrap_or("");
    }
    // AT_RANDOM dejó de ser el timer disfrazado (cap. 33).
    let random = random_seed();
    let (stack_img, sp) =
        kernel::ustack::build(&args[..argc], &["TERM=vt100"], &random, crate::bootimg::STACK_TOP);
    asp.write(sp, &stack_img);

    use kernel::mm::PAGE_SIZE;
    task::exec_current(frame, asp, entry, sp, (image_end + PAGE_SIZE - 1) & !(PAGE_SIZE - 1));
    0
}

/// wait4: la espera se la queda el PEA; nosotros solo traducimos.
fn sys_wait4(wstatus_va: u64) -> i64 {
    let msg = Message::new(tag::PROC_WAIT);
    let r = pea_rpc(msg);
    let pid = r.data[0] as i64;
    if pid >= 0 && wstatus_va != 0 {
        copy_to_user(wstatus_va, &(r.data[1] as u32).to_le_bytes());
    }
    pid
}

/// mmap anónimo: el malloc de musl vive de esto.
fn sys_mmap(addr: u64, len: u64, flags: u64, fd: i64) -> i64 {
    use crate::aspace::Perms;
    use kernel::mm::PAGE_SIZE;

    const MAP_ANONYMOUS: u64 = 0x20;
    if flags & MAP_ANONYMOUS == 0 || fd >= 0 || len == 0 {
        println!("[kernel] mmap no-anónimo: no soportado");
        return ENOSYS;
    }
    let size = (len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    let cur = task::current_id();
    let table = task::agents();
    let a = table[cur].as_mut().unwrap();
    // Ignoramos el hint salvo que no tengamos región propia.
    let base = if a.mmap_next != 0 { a.mmap_next } else { addr };
    a.mmap_next = base + size;
    if let Some(asp) = a.aspace.as_mut() {
        asp.alloc_map(base, size, Perms::UserData);
    }
    base as i64
}

/// brk(addr): el heap POSIX, versión honesta y pequeña.
fn sys_brk(addr: u64) -> i64 {
    use crate::aspace::Perms;
    use kernel::mm::PAGE_SIZE;

    let cur = task::current_id();
    let table = task::agents();
    let a = table[cur].as_mut().unwrap();
    let old = a.brk;
    if addr == 0 || a.brk == 0 {
        return old as i64;
    }
    if addr > old {
        // Mapear las páginas nuevas [old, addr), redondeando a página.
        let start = (old + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let end = (addr + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        if end > start {
            if let Some(asp) = a.aspace.as_mut() {
                asp.alloc_map(start, end - start, Perms::UserData);
            }
        }
        a.brk = addr;
    }
    // Encoger: lo anotamos sin desmapear (honesto y suficiente).
    if addr < old {
        a.brk = addr;
    }
    a.brk as i64
}
