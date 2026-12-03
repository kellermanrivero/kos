//! Grants: permisos de copia entre dominios, a la MINIX 3.
//!
//! El problema: los mensajes llevan 32 bytes de carga, y un read() de un
//! megabyte no puede viajar en confeti de 32 bytes. La solución NO es
//! agrandar el mensaje — es separar el control de los datos. El mensaje
//! sigue siendo pequeño ("léeme 256 KB en ESTE permiso"); los datos
//! cruzan en una copia directa entre dominios, autorizada por un grant.
//!
//! Un grant dice: "el agente `peer` puede leer (o escribir) este rango
//! de MI memoria". Y como los servicios se delegan en cadena (el proceso
//! se lo pide al VFS, el VFS al ext2, el ext2 al blk), los grants también:
//! un agente puede REEXPORTAR (forward) un grant que recibió, acotándolo,
//! a quien hace el trabajo por él. El kernel verifica la cadena entera,
//! eslabón a eslabón, en cada copia: cada hop debe (1) existir, (2) estar
//! dirigido a quien lo usa y (3) caber dentro del rango del anterior.
//!
//! Así el driver de disco escribe los sectores DIRECTAMENTE en el buffer
//! del proceso que hizo read(), a tres dominios de distancia, sin que
//! nadie más toque los bytes — y sin poder tocar ni uno fuera del rango.

use crate::task::{self, agents, AgentId, State};
use kos_abi::EINVAL;

const EFAULT: i64 = -14;
const EMFILE: i64 = -24;

pub const MAX_GRANTS: usize = 8;

#[derive(Clone, Copy)]
pub enum GrantRef {
    /// Un rango de MI memoria.
    Direct { va: u64, len: u64, write: bool },
    /// Una ventana sobre un grant que me dieron (owner, id, offset, len).
    Indirect { owner: u32, id: u32, off: u64, len: u64 },
}

#[derive(Clone, Copy)]
pub struct Grant {
    /// Quién puede usarlo (el siguiente eslabón de la cadena).
    pub peer: u32,
    pub r: GrantRef,
}

fn glen(g: &Grant) -> u64 {
    match g.r {
        GrantRef::Direct { len, .. } => len,
        GrantRef::Indirect { len, .. } => len,
    }
}

/// grant(peer, va, len, flags bit0=escritura) → id. Versión kernel, para
/// que el puente otorgue en nombre del agente actual.
pub fn kgrant(owner: AgentId, peer: u32, va: u64, len: u64, write: bool) -> i64 {
    if len == 0 {
        return EINVAL;
    }
    let table = agents();
    let Some(a) = table.get_mut(owner).and_then(|x| x.as_mut()) else {
        return EINVAL;
    };
    let Some(slot) = a.grants.iter().position(|g| g.is_none()) else {
        return EMFILE;
    };
    a.grants[slot] = Some(Grant { peer, r: GrantRef::Direct { va, len, write } });
    slot as i64
}

pub fn krevoke(owner: AgentId, id: usize) -> i64 {
    let table = agents();
    match table.get_mut(owner).and_then(|x| x.as_mut()) {
        Some(a) if id < MAX_GRANTS => {
            a.grants[id] = None;
            0
        }
        _ => EINVAL,
    }
}

pub fn sys_grant(peer: u64, va: u64, len: u64, flags: u64) -> i64 {
    kgrant(task::current_id(), peer as u32, va, len, flags & 1 != 0)
}

pub fn sys_revoke(id: u64) -> i64 {
    krevoke(task::current_id(), id as usize)
}

/// forward(owner, id, nuevo_peer, off, len) → mi nuevo id.
/// Solo puede reexportar quien es el peer del grant original, y solo
/// una ventana que quepa dentro.
pub fn sys_forward(owner: u64, id: u64, new_peer: u64, off: u64, len: u64) -> i64 {
    let me = task::current_id();
    let valid = {
        let table = agents();
        match table
            .get(owner as usize)
            .and_then(|x| x.as_ref())
            .and_then(|a| a.grants.get(id as usize))
            .and_then(|g| g.as_ref())
        {
            Some(g) => g.peer == me as u32 && len > 0 && off.checked_add(len).is_some_and(|e| e <= glen(g)),
            None => false,
        }
    };
    if !valid {
        return EINVAL;
    }
    let table = agents();
    let a = table[me].as_mut().unwrap();
    let Some(slot) = a.grants.iter().position(|g| g.is_none()) else {
        return EMFILE;
    };
    a.grants[slot] = Some(Grant {
        peer: new_peer as u32,
        r: GrantRef::Indirect { owner: owner as u32, id: id as u32, off, len },
    });
    slot as i64
}

/// Sigue la cadena de grants hasta el Direct del fondo, verificando cada
/// eslabón. Devuelve (dueño final, VA final ya con offsets acumulados).
fn resolve(
    mut owner: usize,
    mut id: usize,
    mut requester: u32,
    mut off: u64,
    len: u64,
    write: bool,
) -> Option<(AgentId, u64)> {
    for _ in 0..4 {
        let g = {
            let table = agents();
            let a = table.get(owner)?.as_ref()?;
            if a.state == State::Dead {
                return None;
            }
            *a.grants.get(id)?.as_ref()?
        };
        if g.peer != requester {
            return None; // este grant no es para ti
        }
        if off.checked_add(len)? > glen(&g) {
            return None; // fuera del rango otorgado
        }
        match g.r {
            GrantRef::Direct { va, write: w, .. } => {
                if write && !w {
                    return None; // otorgado solo-lectura
                }
                return Some((owner, va + off));
            }
            GrantRef::Indirect { owner: o, id: i, off: shift, .. } => {
                // El siguiente eslabón debe estar dirigido al dueño de este.
                requester = owner as u32;
                off += shift;
                owner = o as usize;
                id = i as usize;
            }
        }
    }
    None // cadena demasiado profunda
}

/// gcopy(owner, id, off_en_grant, va_local, len, flags bit0 = escribir
/// EN el grant). Copia entre mi dominio y la región otorgada, pasando
/// por un buffer del kernel (dos préstamos secuenciales, cero sorpresas).
pub fn sys_gcopy(owner: u64, id: u64, goff: u64, local_va: u64, len: u64, flags: u64) -> i64 {
    let write_grant = flags & 1 != 0;
    let me = task::current_id();
    if len == 0 {
        return 0;
    }
    let Some((towner, tva)) =
        resolve(owner as usize, id as usize, me as u32, goff, len, write_grant)
    else {
        return EINVAL;
    };

    // Locks de memoria de ambos extremos (cap. 24), en orden por id: el
    // dueño del grant puede estar rompiendo COW en su core SIN el candado
    // gigante, y este lock es el único acuerdo entre ambos caminos.
    let (lo, hi) = (me.min(towner), me.max(towner));
    let (mm_lo, mm_hi) = {
        let table = agents();
        (
            &table[lo].as_ref().unwrap().mm as *const crate::sync::SpinLock<()>,
            &table[hi].as_ref().unwrap().mm as *const crate::sync::SpinLock<()>,
        )
    };
    // SAFETY: ambos Agent viven mientras sostenemos el BKL (kill de un
    // Running se difiere; reap exige Dead).
    let _g_lo = unsafe { &*mm_lo }.lock();
    let _g_hi = (hi != lo).then(|| unsafe { &*mm_hi }.lock());

    let mut buf = [0u8; 1024];
    let mut done = 0u64;
    while done < len {
        let n = ((len - done) as usize).min(1024);
        let (src_a, src_va, dst_a, dst_va) = if write_grant {
            (me, local_va + done, towner, tva + done)
        } else {
            (towner, tva + done, me, local_va + done)
        };
        let ok = {
            let table = agents();
            match table[src_a].as_mut().and_then(|a| a.aspace.as_mut()) {
                Some(asp) => asp.read(src_va, &mut buf[..n]),
                None => false,
            }
        };
        if !ok {
            return EFAULT;
        }
        let ok = {
            let table = agents();
            match table[dst_a].as_mut().and_then(|a| a.aspace.as_mut()) {
                Some(asp) => asp.try_write(dst_va, &buf[..n]),
                None => false,
            }
        };
        if !ok {
            return EFAULT;
        }
        done += n as u64;
    }
    len as i64
}
