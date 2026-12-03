//! El generic timer de AArch64: el metrónomo del futuro planificador.
//!
//! Usamos el timer físico de EL1 (CNTP). Tres registros lo gobiernan:
//! CNTFRQ_EL0 (frecuencia, la fija la plataforma), CNTP_TVAL_EL0 (cuenta
//! atrás) y CNTP_CTL_EL0 (enable/mask). Al llegar a cero dispara la PPI 14
//! (IRQ 30) y hay que rearmarlo.

use crate::cpu::{read_sysreg, write_sysreg};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Ticks por segundo del planificador.
pub const HZ: u64 = 100;

/// La IRQ del timer según el Device Tree (la fija init()).
pub static IRQ: AtomicU32 = AtomicU32::new(u32::MAX);

/// Ticks desde el arranque.
pub static TICKS: AtomicU64 = AtomicU64::new(0);

static TVAL: AtomicU64 = AtomicU64::new(0);

pub fn init(irq: u32) {
    IRQ.store(irq, Ordering::Relaxed);
    let freq = read_sysreg!(cntfrq_el0); // 62.5 MHz en QEMU virt
    TVAL.store(freq / HZ, Ordering::Relaxed);
    init_cpu();
}

/// Cada core arma SU timer (los registros CNTP son por-CPU) y habilita
/// la PPI 30 en SU banco del distribuidor (cap. 19).
pub fn init_cpu() {
    write_sysreg!(cntp_tval_el0, TVAL.load(Ordering::Relaxed));
    write_sysreg!(cntp_ctl_el0, 1); // ENABLE=1, IMASK=0
    crate::gic::enable(IRQ.load(Ordering::Relaxed));
}

/// Atiende el tick: rearma, cuenta y avisa al planificador.
pub fn handle() {
    write_sysreg!(cntp_tval_el0, TVAL.load(Ordering::Relaxed));
    TICKS.fetch_add(1, Ordering::Relaxed);
    crate::task::on_tick();
}
