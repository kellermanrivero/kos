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
const SYS_IOCTL: u64 = 29;
const SYS_FACCESSAT: u64 = 48;
const SYS_OPENAT: u64 = 56;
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

/// Despacho del puente. Devuelve el valor para x0 del llamador.
pub fn linux_syscall(frame: &mut TrapFrame) -> i64 {
    let n = frame.x[8];
    let (a0, a1, a2) = (frame.x[0], frame.x[1], frame.x[2]);
    match n {
        SYS_WRITE => sys_write(a0, a1, a2 as usize),
        SYS_WRITEV => sys_writev(a0, a1, a2 as usize),
        SYS_OPENAT => sys_openat(a1),
        SYS_CLOSE => sys_close(a0),
        SYS_READ => sys_read(a0, a1, a2 as usize),
        SYS_GETDENTS64 => sys_getdents64(a0, a1, a2 as usize),
        SYS_FSTAT => sys_fstat(a0, a1),
        SYS_NEWFSTATAT => sys_newfstatat(a1, a2, frame.x[3]),
        SYS_FACCESSAT => sys_faccessat(a1),
        SYS_EXIT | SYS_EXIT_GROUP => {
            println!("[kernel] POSIX exit({}) del agente {}", a0 as i64, task::current_id());
            task::exit_current();
        }
        SYS_SET_TID_ADDRESS => task::current_id() as i64,
        SYS_IOCTL => 0, // "sí, soy una terminal" — suficiente para stdio
        SYS_FCNTL => 0, // F_SETFD y compañía: asentimos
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

/// Lee bytes del espacio del agente actual.
fn copy_from_user(va: u64, buf: &mut [u8]) -> bool {
    let cur = task::current_id();
    let table = task::agents();
    let Some(asp) = table[cur].as_mut().and_then(|a| a.aspace.as_mut()) else {
        return false;
    };
    asp.read(va, buf)
}

/// write(fd, buf, len) → mensajes WRITE al VFS, en trozos de 32 bytes.
fn sys_write(fd: u64, buf: u64, len: usize) -> i64 {
    let mut written = 0usize;
    while written < len {
        let chunk_len = (len - written).min(32);
        let mut chunk = [0u8; 32];
        if !copy_from_user(buf + written as u64, &mut chunk[..chunk_len]) {
            return EFAULT;
        }
        let mut msg = Message::new(tag::WRITE);
        msg.data[0] = fd;
        msg.put_bytes(&chunk[..chunk_len]);
        let r = ipc::ksend(agents::VFS as usize, msg);
        if r < 0 {
            return r;
        }
        // Esperar la respuesta del VFS (y solo del VFS).
        let reply = ipc::krecv(agents::VFS as u64);
        let result = reply.data[0] as i64;
        if reply.tag != tag::WRITE_R || result < 0 {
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

/// RPC con el VFS en nombre del agente actual.
fn vfs_rpc(msg: Message) -> Message {
    let r = ipc::ksend(agents::VFS as usize, msg);
    if r < 0 {
        let mut m = Message::new(0);
        m.data[0] = r as u64;
        return m;
    }
    ipc::krecv(agents::VFS as u64)
}

/// openat(dirfd, path, flags): rutas absolutas o relativas a la raíz.
fn sys_openat(path_va: u64) -> i64 {
    let (buf, len) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let path = &buf[..len];
    let path = if path.first() == Some(&b'/') { &path[1..] } else { path };
    let mut msg = Message::new(tag::OPEN);
    msg.put_bytes(path);
    let r = vfs_rpc(msg);
    r.data[0] as i64
}

fn sys_close(fd: u64) -> i64 {
    let mut msg = Message::new(tag::CLOSE);
    msg.data[0] = fd;
    vfs_rpc(msg).data[0] as i64
}

/// read(fd, buf, count): en trozos de 32 bytes. Para la consola (fd 0)
/// vuelve con el primer trozo — semántica de terminal.
fn sys_read(fd: u64, buf: u64, count: usize) -> i64 {
    let mut total = 0usize;
    while total < count {
        let want = (count - total).min(32) as u64;
        let mut msg = Message::new(tag::READ);
        msg.data[0] = fd;
        msg.data[2] = want;
        let r = vfs_rpc(msg);
        if (r.data[0] as i64) < 0 {
            return r.data[0] as i64;
        }
        let mut bytes = [0u8; 32];
        let n = r.get_bytes(&mut bytes);
        if n == 0 {
            break; // EOF
        }
        copy_to_user(buf + total as u64, &bytes[..n]);
        total += n;
        if fd == 0 || n < want as usize {
            break; // consola: entregar lo que haya; archivo: trozo corto = fin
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
    let fd = sys_openat(path_va);
    if fd < 0 {
        return fd;
    }
    let r = sys_fstat(fd as u64, statbuf);
    sys_close(fd as u64);
    r
}

fn sys_faccessat(path_va: u64) -> i64 {
    let fd = sys_openat(path_va);
    if fd < 0 {
        return fd;
    }
    sys_close(fd as u64);
    0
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
