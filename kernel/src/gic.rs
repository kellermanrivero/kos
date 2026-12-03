//! Driver del GICv2 (Generic Interrupt Controller) de la máquina virt.
//!
//! Dos mitades, descubiertas por el Device Tree:
//!   - GICD (distributor): global; habilita y encamina cada interrupción.
//!   - GICC (cpu interface): por core; de aquí se "saca" (ack) la IRQ
//!     activa y aquí se anuncia que terminó (eoi).

use core::sync::atomic::{AtomicU64, Ordering};

// Registros del distributor (offsets sobre gicd_base).
const GICD_CTLR: usize = 0x000;
const GICD_ISENABLER: usize = 0x100; // 1 bit por IRQ: habilitar
const GICD_ICENABLER: usize = 0x180; // 1 bit por IRQ: deshabilitar
const GICD_IPRIORITYR: usize = 0x400; // 1 byte por IRQ: prioridad
const GICD_ITARGETSR: usize = 0x800; // 1 byte por IRQ: a qué CPUs va

// Registros de la cpu interface (offsets sobre gicc_base).
const GICC_CTLR: usize = 0x000;
const GICC_PMR: usize = 0x004; // umbral de prioridad
const GICC_IAR: usize = 0x00c; // ack: lee el nº de IRQ activa
const GICC_EOIR: usize = 0x010; // end-of-interrupt

/// IRQ "espuria": el GIC devuelve 1023 cuando no hay nada pendiente.
const SPURIOUS: u32 = 1023;

static GICD: AtomicU64 = AtomicU64::new(0);
static GICC: AtomicU64 = AtomicU64::new(0);

#[inline]
fn write32(base: u64, off: usize, val: u32) {
    unsafe { core::ptr::write_volatile((base as usize + off) as *mut u32, val) }
}

#[inline]
fn read32(base: u64, off: usize) -> u32 {
    unsafe { core::ptr::read_volatile((base as usize + off) as *const u32) }
}

#[inline]
fn write8(base: u64, off: usize, val: u8) {
    unsafe { core::ptr::write_volatile((base as usize + off) as *mut u8, val) }
}

pub fn init(gicd_base: u64, gicc_base: u64) {
    GICD.store(gicd_base, Ordering::Relaxed);
    GICC.store(gicc_base, Ordering::Relaxed);

    write32(gicd_base, GICD_CTLR, 1); // habilitar el distributor
    init_cpu();
}

/// La mitad por-core: los registros de la cpu interface están BANQUEADOS
/// (cada CPU ve los suyos), así que cada core debe presentarse (cap. 19).
pub fn init_cpu() {
    let gicc = GICC.load(Ordering::Relaxed);
    write32(gicc, GICC_PMR, 0xff); // aceptar cualquier prioridad
    write32(gicc, GICC_CTLR, 1); // habilitar esta cpu interface
}

/// Habilita una interrupción y la encamina al core 0.
pub fn enable(irq: u32) {
    let gicd = GICD.load(Ordering::Relaxed);
    let reg = (irq / 32) as usize * 4;
    let bit = 1u32 << (irq % 32);
    write8(gicd, GICD_IPRIORITYR + irq as usize, 0x80);
    // Las SGI/PPI (irq < 32) son por-core y no tienen ITARGETSR escribible.
    if irq >= 32 {
        write8(gicd, GICD_ITARGETSR + irq as usize, 0x01);
    }
    write32(gicd, GICD_ISENABLER + reg, bit);
}

/// Enmascara una línea (hasta el próximo enable).
pub fn disable(irq: u32) {
    let gicd = GICD.load(Ordering::Relaxed);
    let reg = (irq / 32) as usize * 4;
    let bit = 1u32 << (irq % 32);
    write32(gicd, GICD_ICENABLER + reg, bit);
}

/// Toma la IRQ activa (None si fue un espejismo).
pub fn ack() -> Option<u32> {
    let iar = read32(GICC.load(Ordering::Relaxed), GICC_IAR);
    let irq = iar & 0x3ff;
    if irq == SPURIOUS {
        None
    } else {
        Some(irq)
    }
}

/// Declara terminado el manejo de `irq`.
pub fn eoi(irq: u32) {
    write32(GICC.load(Ordering::Relaxed), GICC_EOIR, irq);
}
