//! Espacios de direcciones de agentes: las tablas de páginas de TTBR0.
//!
//! Cada agente ve la mitad baja (0x0000_...) a su manera. Este módulo
//! construye esos árboles de 4 niveles: pide marcos al FrameAllocator, los
//! enlaza y escribe las entradas hoja con los permisos pedidos. Todos los
//! marcos usados (tablas y páginas) quedan anotados para poder liberar el
//! espacio entero cuando el agente muera.

use crate::sync::SpinLock;
use crate::FRAMES;
use alloc::vec::Vec;
use kernel::mm::shared::SharedFrames;
use kernel::mm::{pa_to_va, PAGE_SIZE};

/// Dueños de los marcos compartidos por fork (copy-on-write).
/// Orden de locks pactado: SHARED primero, FRAMES después.
static SHARED: SpinLock<SharedFrames> = SpinLock::new(SharedFrames::new());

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
// Los bits 55-58 son "software": el hardware los ignora y son nuestros.
const PTE_COW: u64 = 1 << 55; // página escribible disfrazada de RO por fork
const PTE_SHARED: u64 = 1 << 56; // MAP_SHARED (cap. 43): fork NO la copia

/// Máscara de la dirección física dentro de un descriptor.
const PA_MASK: u64 = 0x0000_ffff_ffff_f000;

/// La "sigpage": una página global, compartida por TODOS los procesos
/// POSIX, con el trampolín de retorno de señal (cap. 14). No pertenece a
/// ningún dominio: duplicate() la mapea sin contabilizarla.
pub const SIGPAGE_VA: u64 = 0x7000_0000;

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
    /// Vista PRESTADA (cap. 44): un hilo comparte las tablas de su líder
    /// sin poseerlas — su Drop no libera nada. El dueño es el líder.
    borrowed: bool,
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
        AddrSpace { l0_pa: l0, frames, borrowed: false }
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
    /// Devuelve `false` si la memoria física se acabó — y ESO no es un
    /// pánico: el test malloc-brk-fail de libc-test agota la RAM a
    /// propósito y espera un ENOMEM civilizado (cap. 42). Un proceso
    /// de usuario jamás debe poder tumbar el kernel pidiendo de más.
    /// Lo ya asignado queda anotado en self.frames: se libera con el
    /// dominio, como todo lo demás.
    #[must_use]
    pub fn alloc_map(&mut self, va: u64, len: u64, perms: Perms) -> bool {
        let start = va & !(PAGE_SIZE - 1);
        let end = (va + len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let mut v = start;
        while v < end {
            let Some(pa) = FRAMES.lock().alloc() else { return false };
            unsafe { core::ptr::write_bytes(pa_to_va(pa) as *mut u8, 0, PAGE_SIZE as usize) };
            self.frames.push(pa);
            self.map(v, pa, perms);
            v += PAGE_SIZE;
        }
        true
    }

    /// Marca [va, va+len) como MAP_SHARED: fork no las copiará (cap. 43).
    pub fn mark_shared(&mut self, va: u64, len: u64) {
        let start = va & !(PAGE_SIZE - 1);
        let end = (va + len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let mut v = start;
        while v < end {
            let entry_ptr = self.walk(v);
            let entry = unsafe { entry_ptr.read() };
            if entry & PTE_VALID != 0 {
                unsafe { entry_ptr.write(entry | PTE_SHARED) };
            }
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

    /// Como `write`, pero VERIFICADA: devuelve false si algún trozo del
    /// rango no está mapeado, sin tocar nada raro. Para los grants del
    /// cap. 15, donde el rango lo eligió otro agente y no es de fiar.
    pub fn try_write(&mut self, va: u64, data: &[u8]) -> bool {
        // Primera pasada: ¿está todo el rango mapeado?
        let mut v = va & !(PAGE_SIZE - 1);
        let end = va + data.len() as u64;
        while v < end {
            let entry = unsafe { self.walk(v).read() };
            if entry & PTE_VALID == 0 {
                return false;
            }
            v += PAGE_SIZE;
        }
        self.write(va, data);
        true
    }

    /// Copia `data` en el espacio del agente, en la VA dada (ya mapeada).
    /// Recorre las tablas para encontrar cada marco físico de destino.
    ///
    /// Ojo COW: el kernel escribe por el mapa lineal, saltándose los
    /// permisos de la página. Si la página está compartida por fork hay
    /// que romper el COW ANTES — si no, la escritura se colaría también
    /// en la copia del otro agente.
    pub fn write(&mut self, va: u64, data: &[u8]) {
        let mut off = 0usize;
        while off < data.len() {
            let v = va + off as u64;
            let mut entry = unsafe { self.walk(v).read() };
            if entry & PTE_COW != 0 {
                self.break_cow(v);
                entry = unsafe { self.walk(v).read() };
            }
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
    /// Clona el espacio para fork(), al estilo copy-on-write: NO copia ni
    /// una sola página. Padre e hijo comparten los mismos marcos; las
    /// páginas escribibles se degradan a solo-lectura con el bit COW en
    /// AMBOS lados, y la primera escritura de cualquiera de los dos
    /// provocará el fault que de verdad copia (`break_cow`).
    pub fn duplicate(&mut self) -> AddrSpace {
        let mut child = AddrSpace::new();
        Self::walk_leaves(self.l0_pa, 0, 0, &mut |va, entry_ptr| {
            let entry = unsafe { entry_ptr.read() };
            if entry & PTE_ATTR_NORMAL == 0 {
                // Ventanas MMIO (solo agentes privilegiados): no se heredan.
                return;
            }
            if va == SIGPAGE_VA {
                // Página del kernel (trampolín de señales): se hereda el
                // mapeo tal cual, sin dueños ni contabilidad.
                let slot = child.walk(va);
                unsafe { slot.write(entry) };
                return;
            }
            let pa = entry & PA_MASK;
            let mut flags = entry & !PA_MASK;
            if flags & PTE_SHARED != 0 {
                // MAP_SHARED (cap. 43): el contrato es el contrario al
                // del fork — padre e hijo ven EL MISMO marco, escribible.
                // El arnés de LTP vive de esto: su página de resultados
                // la escribe el hijo y la lee el padre.
                SHARED.lock().share(pa);
                child.frames.push(pa);
                let slot = child.walk(va);
                unsafe { slot.write(entry) };
                return;
            }
            if flags & PTE_AP_RO == 0 {
                // Escribible → RO + COW, también en el padre.
                flags |= PTE_AP_RO | PTE_COW;
                unsafe { entry_ptr.write(pa | flags) };
            }
            SHARED.lock().share(pa);
            child.frames.push(pa);
            let slot = child.walk(va);
            unsafe { slot.write(pa | flags) };
        });
        // El TLB del padre aún recuerda permisos de escritura que acabamos
        // de retirar: purgarlos, o la primera escritura NO haría fault.
        tlb_flush_all();
        child
    }

    /// Rompe el copy-on-write de la página que contiene `va`.
    ///
    /// Devuelve `false` si esa página no está marcada COW (el fault era
    /// genuino y el agente merece su destino). Si lo está: con más dueños,
    /// copia el marco y nos quedamos la copia; si ya somos el único dueño
    /// (el otro copió antes, o murió), basta devolverle el permiso de
    /// escritura a la página original.
    pub fn break_cow(&mut self, va: u64) -> bool {
        let va_page = va & !(PAGE_SIZE - 1);
        let entry_ptr = self.walk(va_page);
        let entry = unsafe { entry_ptr.read() };
        if entry & PTE_VALID == 0 || entry & PTE_COW == 0 {
            return false;
        }
        let pa = entry & PA_MASK;
        let flags = (entry & !PA_MASK) & !(PTE_AP_RO | PTE_COW);
        let mut shared = SHARED.lock();
        if shared.sole_owner(pa) {
            unsafe { entry_ptr.write(pa | flags) };
        } else {
            // Sin marcos para la copia: el proceso muere (el fault se
            // tratará como genuino), el kernel sigue en pie (cap. 43).
            // Es nuestro OOM-killer: ajusticia exactamente al culpable.
            let Some(new_pa) = FRAMES.lock().alloc() else { return false };
            unsafe {
                core::ptr::copy_nonoverlapping(
                    pa_to_va(pa) as *const u8,
                    pa_to_va(new_pa) as *mut u8,
                    PAGE_SIZE as usize,
                );
            }
            shared.release(pa);
            // Nuestro inventario apuntaba al marco compartido: ahora, a la copia.
            match self.frames.iter_mut().find(|f| **f == pa) {
                Some(mine) => *mine = new_pa,
                None => crate::println!("[kernel] BUG: COW de {:#x} sin registro", pa),
            }
            unsafe { entry_ptr.write(new_pa | flags) };
        }
        tlb_flush_page(va_page);
        true
    }

    /// Visita cada entrada hoja (L3 válida) con su VA y un puntero a la
    /// entrada misma (para poder reescribirla in situ).
    fn walk_leaves(table_pa: u64, level: usize, va_base: u64, f: &mut impl FnMut(u64, *mut u64)) {
        let table = pa_to_va(table_pa) as *mut u64;
        for idx in 0..512usize {
            let entry_ptr = unsafe { table.add(idx) };
            let entry = unsafe { entry_ptr.read() };
            if entry & PTE_VALID == 0 {
                continue;
            }
            let shift = 39 - 9 * level;
            let va = va_base | (idx as u64) << shift;
            if level == 3 {
                f(va, entry_ptr);
            } else {
                Self::walk_leaves(entry & PA_MASK, level + 1, va, f);
            }
        }
    }
}

impl AddrSpace {
    /// Diagnóstico: imprime el walk completo de `va` (una línea por nivel).
    pub fn dump_walk(&self, va: u64) {
        let mut table_pa = self.l0_pa;
        for level in 0..4 {
            let shift = 39 - 9 * level;
            let idx = ((va >> shift) & 0x1ff) as usize;
            let entry = unsafe { (pa_to_va(table_pa) as *const u64).add(idx).read() };
            crate::println!("[kernel]   L{} tabla={:#x} [{}] = {:#018x}", level, table_pa, idx, entry);
            if entry & PTE_VALID == 0 {
                return;
            }
            table_pa = entry & PA_MASK;
        }
    }
}

/// Purga completa del TLB (tras degradar permisos en masa en duplicate).
/// Variante `is`: con SMP (cap. 19), el broadcast a los demás cores no
/// es opcional — su TLB también recuerda permisos que ya no existen.
fn tlb_flush_all() {
    unsafe { core::arch::asm!("tlbi vmalle1is", "dsb ish", "isb") };
}

/// Purga una sola página (todas las ASID, todos los cores).
fn tlb_flush_page(va: u64) {
    unsafe { core::arch::asm!("tlbi vaae1is, {0}", "dsb ish", "isb", in(reg) va >> 12) };
}

impl AddrSpace {
    /// Vista prestada de este dominio (cap. 44): mismas tablas, cero
    /// propiedad. El hilo la usa para read/write/walk; al morir, su
    /// Drop es un no-op. SOLO válida mientras viva el dueño — el PEA
    /// garantiza ese orden (exit_group mata a los hilos primero).
    pub fn borrow_view(&self) -> AddrSpace {
        AddrSpace { l0_pa: self.l0_pa, frames: Vec::new(), borrowed: true }
    }
}

impl Drop for AddrSpace {
    fn drop(&mut self) {
        // Una vista prestada (hilos, cap. 44) no libera NADA: las tablas
        // y los marcos son del líder del grupo, y caerán con él.
        if self.borrowed {
            return;
        }
        // Un marco compartido por fork solo se libera cuando lo suelta su
        // último dueño; los privados (tablas incluidas) se liberan siempre.
        let mut shared = SHARED.lock();
        let mut fa = FRAMES.lock();
        for &pa in &self.frames {
            if shared.release(pa) && !fa.free(pa) {
                crate::println!("[kernel] BUG: doble free de {:#x} al soltar un dominio", pa);
            }
        }
    }
}
