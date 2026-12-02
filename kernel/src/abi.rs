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
const SYS_WRITE: u64 = 64;
const SYS_WRITEV: u64 = 66;
const SYS_EXIT: u64 = 93;
const SYS_EXIT_GROUP: u64 = 94;
const SYS_SET_TID_ADDRESS: u64 = 96;
const SYS_BRK: u64 = 214;

const ENOSYS: i64 = -38;
const EFAULT: i64 = -14;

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
        SYS_EXIT | SYS_EXIT_GROUP => {
            println!("[kernel] POSIX exit({}) del agente {}", a0 as i64, task::current_id());
            task::exit_current();
        }
        SYS_SET_TID_ADDRESS => task::current_id() as i64,
        SYS_IOCTL => 0, // "sí, soy una terminal" — suficiente para stdio
        SYS_BRK => sys_brk(a0),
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
