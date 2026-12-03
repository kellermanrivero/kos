//! Acceso a registros de sistema de AArch64 (`mrs`/`msr`) y control de
//! interrupciones. Todo es `unsafe` de frontera: cada macro expande a una
//! única instrucción privilegiada.

/// Lee un registro de sistema: `let x = read_sysreg!(esr_el1);`
macro_rules! read_sysreg {
    ($reg:ident) => {{
        let value: u64;
        unsafe { core::arch::asm!(concat!("mrs {}, ", stringify!($reg)), out(reg) value) };
        value
    }};
}

/// Escribe un registro de sistema: `write_sysreg!(vbar_el1, addr);`
macro_rules! write_sysreg {
    ($reg:ident, $value:expr) => {{
        let v: u64 = $value;
        unsafe { core::arch::asm!(concat!("msr ", stringify!($reg), ", {}"), in(reg) v) };
    }};
}

pub(crate) use {read_sysreg, write_sysreg};

/// ¿En qué core corre esto? (MPIDR_EL1.Aff0: 0..3 en la virt)
#[inline]
pub fn cpu_id() -> usize {
    (read_sysreg!(mpidr_el1) & 0xff) as usize
}

/// Desenmascara las IRQ en el PSTATE (DAIF.I = 0).
#[inline]
pub fn enable_irqs() {
    unsafe { core::arch::asm!("msr daifclr, #2") };
}

/// Enmascara las IRQ (DAIF.I = 1).
#[inline]
pub fn disable_irqs() {
    unsafe { core::arch::asm!("msr daifset, #2") };
}

/// Barrera: asegura que las escrituras MMIO anteriores se completaron.
#[inline]
pub fn isb() {
    unsafe { core::arch::asm!("isb") };
}
