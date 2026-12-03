//! Gestión de memoria: constantes del espacio de direcciones y los
//! allocators (de marcos físicos y de heap).

pub mod frames;
pub mod list_alloc;
pub mod shared;

/// Donde empieza la mitad alta: el kernel ve toda la memoria física como
/// VA = PA + KERNEL_BASE (mapa lineal montado por boot.s).
pub const KERNEL_BASE: u64 = 0xffff_0000_0000_0000;

pub const PAGE_SIZE: u64 = 4096;

/// Dirección virtual (del kernel) de una dirección física.
#[inline]
pub const fn pa_to_va(pa: u64) -> u64 {
    KERNEL_BASE + pa
}

/// Dirección física detrás de una VA del mapa lineal del kernel.
#[inline]
pub const fn va_to_pa(va: u64) -> u64 {
    va - KERNEL_BASE
}
