//! Espacios de direcciones de agentes: las tablas de páginas de TTBR0.
//!
//! Cada agente ve la mitad baja (0x0000_...) a su manera. Este módulo
//! construye esos árboles de 4 niveles: pide marcos al FrameAllocator, los
//! enlaza y escribe las entradas hoja con los permisos pedidos. Todos los
//! marcos usados (tablas y páginas) quedan anotados para poder liberar el
//! espacio entero cuando el agente muera.

use crate::FRAMES;
use alloc::vec::Vec;
use kernel::mm::{pa_to_va, PAGE_SIZE};

// Bits de una entrada de tabla de páginas (descriptor AArch64).
const PTE_VALID: u64 = 1 << 0;
const PTE_TABLE: u64 = 1 << 1; // en L0-L2: siguiente nivel
const PTE_PAGE: u64 = 1 << 1; // en L3: página (mismo bit, otro sentido)
const PTE_ATTR_NORMAL: u64 = 1 << 2; // MAIR índice 1 (Normal WB)
const PTE_AP_EL0: u64 = 1 << 6; // accesible desde EL0
const PTE_AP_RO: u64 = 1 << 7; // solo lectura
const PTE_SH_INNER: u64 = 3 << 8;
const PTE_AF: u64 = 1 << 10; // accessed: sin esto, fault al primer uso
const PTE_NG: u64 = 1 << 11; // not-global: etiquetada con el ASID
const PTE_PXN: u64 = 1 << 53; // el kernel jamás ejecuta páginas de agente
const PTE_UXN: u64 = 1 << 54; // el agente no puede ejecutarla

/// Permisos de alto nivel para `map`.
#[derive(Clone, Copy, PartialEq)]
pub enum Perms {
    /// Código: EL0 puede leer y ejecutar, nadie escribe.
    UserCode,
    /// Datos: EL0 lee y escribe, nadie ejecuta.
    UserData,
    /// Solo lectura para EL0 (p. ej. el initramfs compartido).
    UserRo,
    /// Registros MMIO para un driver (memoria Device, nunca ejecutable).
    UserDevice,
}

impl Perms {
    fn bits(self) -> u64 {
        let base = PTE_VALID | PTE_PAGE | PTE_AP_EL0 | PTE_AF | PTE_NG | PTE_PXN;
        let normal = base | PTE_ATTR_NORMAL | PTE_SH_INNER;
        match self {
            Perms::UserCode => normal | PTE_AP_RO, // X viene de UXN=0
            Perms::UserData => normal | PTE_UXN,
            Perms::UserRo => normal | PTE_AP_RO | PTE_UXN,
            // AttrIdx 0 = Device-nGnRnE (sin PTE_ATTR_NORMAL ni shareability).
            Perms::UserDevice => base | PTE_UXN,
        }
    }
}

pub struct AddrSpace {
    /// Física de la tabla L0 (lo que se carga en TTBR0).
    pub l0_pa: u64,
    /// Todos los marcos de este espacio (tablas + páginas), para liberarlos.
    frames: Vec<u64>,
}

fn alloc_zeroed_table() -> u64 {
    let pa = FRAMES.lock().alloc().expect("sin marcos para tablas de páginas");
    unsafe { core::ptr::write_bytes(pa_to_va(pa) as *mut u8, 0, PAGE_SIZE as usize) };
    pa
}

impl AddrSpace {
    pub fn new() -> AddrSpace {
        let l0 = alloc_zeroed_table();
        let mut frames = Vec::new();
        frames.push(l0);
        AddrSpace { l0_pa: l0, frames }
    }

    /// Baja (creando si hace falta) hasta la tabla L3 que cubre `va`
    /// y devuelve el puntero (VA del kernel) a su entrada.
    fn walk(&mut self, va: u64) -> *mut u64 {
        let mut table_pa = self.l0_pa;
        for level in 0..3 {
            let shift = 39 - 9 * level;
            let idx = ((va >> shift) & 0x1ff) as usize;
            let entry_ptr = (pa_to_va(table_pa) as *mut u64).wrapping_add(idx);
            let entry = unsafe { entry_ptr.read() };
            table_pa = if entry & PTE_VALID != 0 {
                entry & 0x0000_ffff_ffff_f000
            } else {
                let new = alloc_zeroed_table();
                self.frames.push(new);
                unsafe { entry_ptr.write(new | PTE_VALID | PTE_TABLE) };
                new
            };
        }
        let idx = ((va >> 12) & 0x1ff) as usize;
        (pa_to_va(table_pa) as *mut u64).wrapping_add(idx)
    }

    /// Mapea la página `va` → `pa` con los permisos dados.
    pub fn map(&mut self, va: u64, pa: u64, perms: Perms) {
        debug_assert_eq!(va % PAGE_SIZE, 0);
        debug_assert_eq!(pa % PAGE_SIZE, 0);
        let entry = self.walk(va);
        unsafe { entry.write(pa | perms.bits()) };
    }

    /// Asigna marcos nuevos (a cero) y los mapea en [va, va+len).
    /// Devuelve nada: los datos se escriben después vía `write`.
    pub fn alloc_map(&mut self, va: u64, len: u64, perms: Perms) {
        let start = va & !(PAGE_SIZE - 1);
        let end = (va + len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let mut v = start;
        while v < end {
            let pa = FRAMES.lock().alloc().expect("sin marcos para el agente");
            unsafe { core::ptr::write_bytes(pa_to_va(pa) as *mut u8, 0, PAGE_SIZE as usize) };
            self.frames.push(pa);
            self.map(v, pa, perms);
            v += PAGE_SIZE;
        }
    }

    /// Copia desde el espacio del agente hacia el kernel.
    pub fn read(&mut self, va: u64, out: &mut [u8]) -> bool {
        let mut off = 0usize;
        while off < out.len() {
            let v = va + off as u64;
            let entry = unsafe { self.walk(v).read() };
            if entry & PTE_VALID == 0 {
                return false; // VA sin mapear: el agente mintió
            }
            let pa = (entry & 0x0000_ffff_ffff_f000) + (v & (PAGE_SIZE - 1));
            let chunk = core::cmp::min(
                out.len() - off,
                (PAGE_SIZE - (v & (PAGE_SIZE - 1))) as usize,
            );
            unsafe {
                core::ptr::copy_nonoverlapping(
                    pa_to_va(pa) as *const u8,
                    out.as_mut_ptr().add(off),
                    chunk,
                );
            }
            off += chunk;
        }
        true
    }

    /// Copia `data` en el espacio del agente, en la VA dada (ya mapeada).
    /// Recorre las tablas para encontrar cada marco físico de destino.
    pub fn write(&mut self, va: u64, data: &[u8]) {
        let mut off = 0usize;
        while off < data.len() {
            let v = va + off as u64;
            let entry = unsafe { self.walk(v).read() };
            debug_assert!(entry & PTE_VALID != 0, "write sobre VA sin mapear");
            let pa = (entry & 0x0000_ffff_ffff_f000) + (v & (PAGE_SIZE - 1));
            let chunk = core::cmp::min(
                data.len() - off,
                (PAGE_SIZE - (v & (PAGE_SIZE - 1))) as usize,
            );
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data.as_ptr().add(off),
                    pa_to_va(pa) as *mut u8,
                    chunk,
                );
            }
            off += chunk;
        }
    }
}

impl AddrSpace {
    /// Clona el espacio completo para fork(): recorre las tablas del
    /// padre y copia cada página mapeada a un marco nuevo del hijo, con
    /// los mismos permisos. Copia ansiosa — sin copy-on-write, y el libro
    /// lo confiesa: COW es una optimización, no un requisito.
    pub fn duplicate(&self) -> AddrSpace {
        let mut child = AddrSpace::new();
        self.walk_leaves(self.l0_pa, 0, 0, &mut |va, entry| {
            let src_pa = entry & 0x0000_ffff_ffff_f000;
            let attr_device = entry & PTE_ATTR_NORMAL == 0;
            if attr_device {
                // Ventanas MMIO (solo agentes privilegiados): no se heredan.
                return;
            }
            let dst_pa = FRAMES.lock().alloc().expect("fork sin memoria");
            unsafe {
                core::ptr::copy_nonoverlapping(
                    pa_to_va(src_pa) as *const u8,
                    pa_to_va(dst_pa) as *mut u8,
                    PAGE_SIZE as usize,
                );
            }
            child.frames.push(dst_pa);
            let flags = entry & !0x0000_ffff_ffff_f000;
            let slot = child.walk(va);
            unsafe { slot.write(dst_pa | flags) };
        });
        child
    }

    /// Visita cada entrada hoja (L3 válida) con su VA.
    fn walk_leaves(&self, table_pa: u64, level: usize, va_base: u64, f: &mut impl FnMut(u64, u64)) {
        let table = pa_to_va(table_pa) as *const u64;
        for idx in 0..512usize {
            let entry = unsafe { table.add(idx).read() };
            if entry & PTE_VALID == 0 {
                continue;
            }
            let shift = 39 - 9 * level;
            let va = va_base | (idx as u64) << shift;
            if level == 3 {
                f(va, entry);
            } else {
                self.walk_leaves(entry & 0x0000_ffff_ffff_f000, level + 1, va, f);
            }
        }
    }
}

impl Drop for AddrSpace {
    fn drop(&mut self) {
        let mut fa = FRAMES.lock();
        for &pa in &self.frames {
            fa.free(pa);
        }
    }
}
