//! kos-fmt: formatos de archivo compartidos entre el kernel y los agentes
//! (el agente ramfs parsea el mismo cpio que el kernel usa para el boot
//! image). no_std puro, sin allocator.

#![cfg_attr(not(test), no_std)]

pub mod cpio;
pub mod elf;
