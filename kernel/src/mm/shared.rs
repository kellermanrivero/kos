//! Contador de dueños de marcos compartidos (para copy-on-write).
//!
//! La regla de economía: un marco con UN solo dueño no aparece aquí.
//! Solo cuando fork() comparte un marco entre padre e hijo se anota
//! cuántos lo tienen. Así el mapa suele estar casi vacío y la pregunta
//! más frecuente — "¿soy el único dueño?" — es un miss barato.
//!
//! Lógica pura: se testea en el host.

use alloc::collections::BTreeMap;

#[derive(Default)]
pub struct SharedFrames {
    /// pa → nº total de dueños (solo entradas con 2 o más).
    owners: BTreeMap<u64, u32>,
}

impl SharedFrames {
    pub const fn new() -> SharedFrames {
        SharedFrames { owners: BTreeMap::new() }
    }

    /// Un dueño más para el marco `pa` (fork compartiendo una página).
    pub fn share(&mut self, pa: u64) {
        *self.owners.entry(pa).or_insert(1) += 1;
    }

    /// ¿Tiene el marco un único dueño? (ausente del mapa = sí)
    pub fn sole_owner(&self, pa: u64) -> bool {
        !self.owners.contains_key(&pa)
    }

    /// Un dueño suelta el marco. Devuelve `true` si era el último y hay
    /// que liberar el marco de verdad; si quedan otros, solo descuenta.
    /// Cuando queda exactamente uno, la entrada desaparece del mapa
    /// (vuelve a la normalidad de "un marco, un dueño").
    pub fn release(&mut self, pa: u64) -> bool {
        match self.owners.get_mut(&pa) {
            None => true, // único dueño: libéralo
            Some(n) => {
                *n -= 1;
                if *n == 1 {
                    self.owners.remove(&pa);
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_solo_dueno_se_libera() {
        let mut s = SharedFrames::new();
        assert!(s.sole_owner(0x1000));
        assert!(s.release(0x1000), "sin compartir, release debe liberar");
    }

    #[test]
    fn compartir_y_soltar_en_orden() {
        let mut s = SharedFrames::new();
        s.share(0x2000); // padre + hijo = 2 dueños
        assert!(!s.sole_owner(0x2000));
        assert!(!s.release(0x2000), "queda otro dueño: no liberar");
        // Ahora el superviviente es único dueño otra vez.
        assert!(s.sole_owner(0x2000));
        assert!(s.release(0x2000), "el último sí libera");
    }

    #[test]
    fn tres_duenos_fork_de_fork() {
        let mut s = SharedFrames::new();
        s.share(0x3000); // fork 1: 2 dueños
        s.share(0x3000); // fork 2 (el hijo forkea): 3 dueños
        assert!(!s.release(0x3000));
        assert!(!s.sole_owner(0x3000), "aún quedan 2");
        assert!(!s.release(0x3000));
        assert!(s.sole_owner(0x3000));
        assert!(s.release(0x3000));
    }
}
