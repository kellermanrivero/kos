//! Partes "puras" del kernel de K OS: módulos sin dependencias de hardware
//! que se compilan tanto para la máquina (no_std) como para el host, donde
//! los cubrimos con tests (`make test`).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use kos_fmt::cpio;
pub use kos_fmt::elf;
pub mod fdt;
pub mod hw;
pub mod mm;
pub mod ustack;
