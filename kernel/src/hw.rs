//! Inventario de hardware: lo que el kernel necesita saber de la máquina,
//! descubierto recorriendo el Device Tree (nada de direcciones mágicas).

use crate::fdt::Fdt;

/// La máquina virt expone 32 slots virtio-mmio.
pub const MAX_VIRTIO: usize = 32;

/// En el DTB, las interrupciones del GIC se describen con 3 celdas:
/// (tipo, número, flags). Tipo 0 = SPI (se suma 32), tipo 1 = PPI (se suma 16).
fn gic_irq(type_: u32, number: u32) -> u32 {
    match type_ {
        0 => 32 + number,
        1 => 16 + number,
        _ => number,
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct VirtioSlot {
    pub base: u64,
    pub size: u64,
    pub irq: u32,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Hardware<'a> {
    pub ram_base: u64,
    pub ram_size: u64,
    pub uart_base: u64,
    pub uart_irq: u32,
    pub gicd_base: u64,
    pub gicc_base: u64,
    /// IRQ (PPI) del timer físico no-seguro de EL1.
    pub timer_irq: u32,
    pub virtio: [VirtioSlot; MAX_VIRTIO],
    pub virtio_count: usize,
    pub initrd: Option<(u64, u64)>,
    pub bootargs: Option<&'a str>,
}

impl<'a> Hardware<'a> {
    /// Recorre el árbol una sola vez y rellena el inventario.
    pub fn discover(fdt: &Fdt<'a>) -> Hardware<'a> {
        let mut hw = Hardware::default();

        // #address-cells / #size-cells de la raíz gobiernan los `reg` de sus
        // hijos. En la virt son 2/2, pero los leemos como manda la spec.
        let (mut ac, mut sc) = (2usize, 1usize);
        if let Some(root) = fdt.root() {
            if let Some(p) = root.prop("#address-cells") {
                ac = p.as_u32().unwrap_or(2) as usize;
            }
            if let Some(p) = root.prop("#size-cells") {
                sc = p.as_u32().unwrap_or(1) as usize;
            }
        }

        for node in fdt.nodes().filter(|n| n.depth == 1) {
            let reg0 = node.prop("reg").and_then(|p| p.reg_entries(ac, sc).next());
            let irq0 = node.prop("interrupts").and_then(|p| {
                let t = p.as_u32()?;
                let n = u32::from_be_bytes(p.value.get(4..8)?.try_into().ok()?);
                Some(gic_irq(t, n))
            });

            match node.base_name() {
                "memory" => {
                    if let Some((base, size)) = reg0 {
                        hw.ram_base = base;
                        hw.ram_size = size;
                    }
                }
                "chosen" => {
                    hw.bootargs = node.prop("bootargs").and_then(|p| p.as_str());
                    let start = node.prop("linux,initrd-start").and_then(|p| p.as_u64());
                    let end = node.prop("linux,initrd-end").and_then(|p| p.as_u64());
                    if let (Some(s), Some(e)) = (start, end) {
                        hw.initrd = Some((s, e));
                    }
                }
                _ if node.is_compatible("arm,pl011") => {
                    if let Some((base, _)) = reg0 {
                        hw.uart_base = base;
                    }
                    hw.uart_irq = irq0.unwrap_or(0);
                }
                _ if node.is_compatible("arm,cortex-a15-gic") => {
                    // reg = <GICD base size, GICC base size>
                    if let Some(p) = node.prop("reg") {
                        let mut entries = p.reg_entries(ac, sc);
                        if let Some((d, _)) = entries.next() {
                            hw.gicd_base = d;
                        }
                        if let Some((c, _)) = entries.next() {
                            hw.gicc_base = c;
                        }
                    }
                }
                _ if node.is_compatible("arm,armv8-timer") => {
                    // interrupts = <sec_phys, nonsec_phys, virt, hyp>,
                    // 3 celdas cada una; usamos el físico no-seguro.
                    if let Some(p) = node.prop("interrupts") {
                        if p.value.len() >= 24 {
                            let t = u32::from_be_bytes(p.value[12..16].try_into().unwrap());
                            let n = u32::from_be_bytes(p.value[16..20].try_into().unwrap());
                            hw.timer_irq = gic_irq(t, n);
                        }
                    }
                }
                _ if node.is_compatible("virtio,mmio") => {
                    if hw.virtio_count < MAX_VIRTIO {
                        if let (Some((base, size)), Some(irq)) = (reg0, irq0) {
                            hw.virtio[hw.virtio_count] = VirtioSlot { base, size, irq };
                            hw.virtio_count += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        hw
    }

    pub fn virtio_slots(&self) -> &[VirtioSlot] {
        &self.virtio[..self.virtio_count]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIRT_DTB: &[u8] = include_bytes!("../testdata/virt.dtb");

    fn hw() -> Hardware<'static> {
        let fdt = Fdt::new(VIRT_DTB).unwrap();
        Hardware::discover(&fdt)
    }

    #[test]
    fn discovers_the_virt_machine() {
        let hw = hw();
        assert_eq!(hw.ram_base, 0x4000_0000);
        assert_eq!(hw.ram_size, 512 * 1024 * 1024);
        assert_eq!(hw.uart_base, 0x0900_0000);
        assert_eq!(hw.uart_irq, 33); // SPI 1
        assert_eq!(hw.gicd_base, 0x0800_0000);
        assert_eq!(hw.gicc_base, 0x0801_0000);
        assert_eq!(hw.timer_irq, 30); // PPI 14, timer físico EL1
        assert_eq!(hw.virtio_count, 32);
        assert_eq!(hw.virtio_slots()[0].base, 0x0a00_0000);
        assert_ne!(hw.virtio_slots()[0].irq, 0);
    }
}
