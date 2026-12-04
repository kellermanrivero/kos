//! Dominios aparcados (cap. 32): la mesa donde el PEA construye
//! imágenes de exec SIN que el kernel entienda de ELF.
//!
//! El reparto MINIX por fin completo del lado de la memoria: la
//! política (qué segmento va dónde, con qué permisos) emigró al PEA;
//! aquí quedan los mecanismos — crear un dominio huérfano, mapear,
//! copiar — y el invariante que no se negocia: la codificación de
//! permisos (RO/RW/RX) hace que W+X sea IRREPRESENTABLE. La política
//! puede equivocarse; el mecanismo no puede ni expresar el error.

use crate::aspace::{AddrSpace, Perms};
use crate::task::{self, agents};
use kos_abi::EINVAL;

const EPERM: i64 = -1;
const EFAULT: i64 = -14;
const ENFILE: i64 = -23;

const SLOTS: usize = 8;
static mut PARKED: [Option<AddrSpace>; SLOTS] = [const { None }; SLOTS];

fn parked() -> &'static mut [Option<AddrSpace>; SLOTS] {
    // SAFETY: siempre bajo el BKL (syscalls lentas / puente).
    unsafe { &mut *core::ptr::addr_of_mut!(PARKED) }
}

fn privileged() -> bool {
    agents()[task::current_id()]
        .as_ref()
        .map(|a| a.privileged)
        .unwrap_or(false)
}

pub fn sys_as_new() -> i64 {
    if !privileged() {
        return EPERM;
    }
    let Some(slot) = parked().iter().position(|p| p.is_none()) else {
        return ENFILE;
    };
    parked()[slot] = Some(AddrSpace::new());
    slot as i64
}

pub fn sys_as_map(handle: u64, va: u64, len: u64, perms: u64) -> i64 {
    use kernel::mm::PAGE_SIZE;
    if !privileged() {
        return EPERM;
    }
    let p = match perms {
        0 => Perms::UserRo,
        1 => Perms::UserData,
        2 => Perms::UserCode,
        _ => return EINVAL, // W+X no tiene número: irrepresentable
    };
    if va % PAGE_SIZE != 0 || len == 0 || va + len > kos_abi::STACK_TOP {
        return EINVAL;
    }
    match parked().get_mut(handle as usize).and_then(|s| s.as_mut()) {
        Some(asp) => {
            if asp.alloc_map(va, len, p) {
                0
            } else {
                -12 // ENOMEM: el exec de un binario imposible no es un pánico
            }
        }
        None => EINVAL,
    }
}

pub fn sys_as_write(handle: u64, va: u64, src_va: u64, len: u64) -> i64 {
    if !privileged() {
        return EPERM;
    }
    // Por trozos: leer del dominio del llamador, escribir en el aparcado.
    let me = task::current_id();
    let mut buf = [0u8; 1024];
    let mut done = 0u64;
    while done < len {
        let n = ((len - done) as usize).min(1024);
        let ok = {
            let table = agents();
            match table[me].as_mut().and_then(|a| a.aspace.as_mut()) {
                Some(asp) => asp.read(src_va + done, &mut buf[..n]),
                None => false,
            }
        };
        if !ok {
            return EFAULT;
        }
        match parked().get_mut(handle as usize).and_then(|s| s.as_mut()) {
            Some(asp) => {
                if !asp.try_write(va + done, &buf[..n]) {
                    return EFAULT; // la política olvidó mapear: su problema
                }
            }
            None => return EINVAL,
        }
        done += n as u64;
    }
    len as i64
}

pub fn sys_as_free(handle: u64) -> i64 {
    if !privileged() {
        return EPERM;
    }
    match parked().get_mut(handle as usize) {
        Some(s) if s.is_some() => {
            *s = None; // el Drop devuelve los marcos
            0
        }
        _ => EINVAL,
    }
}

/// El puente retira el dominio terminado para instalarlo en el caller.
pub fn take(handle: u64) -> Option<AddrSpace> {
    parked().get_mut(handle as usize)?.take()
}
