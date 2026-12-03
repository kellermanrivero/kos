//! Allocator de marcos físicos: un bitmap sobre la RAM.
//!
//! Cada bit representa un marco de 4 KB (1 = ocupado). Es el allocator más
//! simple que funciona, y sus números son humildes pero suficientes: con
//! 1 GB de RAM el bitmap ocupa 32 KB y una búsqueda recorre como mucho
//! 4096 palabras. Lógica pura: se testea en el host.

use super::PAGE_SIZE;

/// Capacidad máxima: 1 GB de RAM gestionada (262 144 marcos).
const MAX_FRAMES: usize = (1 << 30) / PAGE_SIZE as usize;
const WORDS: usize = MAX_FRAMES / 64;

pub struct FrameAllocator {
    /// bit a 1 = marco ocupado.
    bitmap: [u64; WORDS],
    base: u64,
    nframes: usize,
    /// Pista de búsqueda: por dónde ir mirando.
    hint: usize,
}

impl FrameAllocator {
    pub const fn empty() -> FrameAllocator {
        FrameAllocator { bitmap: [u64::MAX; WORDS], base: 0, nframes: 0, hint: 0 }
    }

    /// Inicializa con la RAM real: todo libre salvo lo que no existe.
    pub fn init(&mut self, ram_base: u64, ram_size: u64) {
        self.base = ram_base;
        self.nframes = core::cmp::min((ram_size / PAGE_SIZE) as usize, MAX_FRAMES);
        self.hint = 0;
        for w in self.bitmap.iter_mut() {
            *w = 0;
        }
        // Marcar como ocupado el espacio más allá del final de la RAM.
        for f in self.nframes..MAX_FRAMES {
            self.set(f);
        }
    }

    #[inline]
    fn set(&mut self, frame: usize) {
        self.bitmap[frame / 64] |= 1 << (frame % 64);
    }

    #[inline]
    fn clear(&mut self, frame: usize) {
        self.bitmap[frame / 64] &= !(1 << (frame % 64));
    }

    #[inline]
    fn is_set(&self, frame: usize) -> bool {
        self.bitmap[frame / 64] & (1 << (frame % 64)) != 0
    }

    fn frame_of(&self, pa: u64) -> Option<usize> {
        if pa < self.base {
            return None;
        }
        let f = ((pa - self.base) / PAGE_SIZE) as usize;
        (f < self.nframes).then_some(f)
    }

    /// Reserva un rango físico [start, end) — kernel, DTB, initrd...
    /// Redondea hacia fuera: nada que toque el rango queda libre.
    pub fn reserve(&mut self, start: u64, end: u64) {
        if end <= self.base || start >= self.base + self.nframes as u64 * PAGE_SIZE {
            return; // fuera de la RAM gestionada
        }
        let first = match self.frame_of(start & !(PAGE_SIZE - 1)) {
            Some(f) => f,
            None => 0,
        };
        let last = ((end + PAGE_SIZE - 1 - self.base) / PAGE_SIZE) as usize;
        for f in first..core::cmp::min(last, self.nframes) {
            self.set(f);
        }
    }

    /// Un marco libre, como dirección física. O(nframes) en el peor caso.
    pub fn alloc(&mut self) -> Option<u64> {
        let words = self.bitmap.len();
        for i in 0..words {
            let w = (self.hint / 64 + i) % words;
            if self.bitmap[w] != u64::MAX {
                let bit = self.bitmap[w].trailing_ones() as usize;
                let frame = w * 64 + bit;
                if frame >= self.nframes {
                    continue;
                }
                self.set(frame);
                self.hint = frame;
                return Some(self.base + frame as u64 * PAGE_SIZE);
            }
        }
        None
    }

    /// `count` marcos contiguos (para DMA, heap inicial, tablas grandes).
    pub fn alloc_contiguous(&mut self, count: usize) -> Option<u64> {
        let mut run = 0;
        let mut start = 0;
        for f in 0..self.nframes {
            if self.is_set(f) {
                run = 0;
            } else {
                if run == 0 {
                    start = f;
                }
                run += 1;
                if run == count {
                    for g in start..start + count {
                        self.set(g);
                    }
                    return Some(self.base + start as u64 * PAGE_SIZE);
                }
            }
        }
        None
    }

    /// Devuelve false si el marco ya estaba libre (doble free).
    pub fn free(&mut self, pa: u64) -> bool {
        if let Some(f) = self.frame_of(pa) {
            let was_set = self.is_set(f);
            debug_assert!(was_set, "doble free del marco {f}");
            self.clear(f);
            return was_set;
        }
        true
    }

    pub fn free_count(&self) -> usize {
        let used: u32 = self.bitmap.iter().map(|w| w.count_ones()).sum::<u32>();
        self.nframes - (used as usize - (MAX_FRAMES - self.nframes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fa() -> Box<FrameAllocator> {
        let mut fa = Box::new(FrameAllocator::empty());
        fa.init(0x4000_0000, 64 * 1024 * 1024); // 64 MB
        fa
    }

    #[test]
    fn alloc_and_free_roundtrip() {
        let mut fa = fa();
        let total = fa.free_count();
        assert_eq!(total, 16384); // 64 MB / 4 KB
        let a = fa.alloc().unwrap();
        let b = fa.alloc().unwrap();
        assert_ne!(a, b);
        assert!(a >= 0x4000_0000);
        assert_eq!(fa.free_count(), total - 2);
        fa.free(a);
        fa.free(b);
        assert_eq!(fa.free_count(), total);
    }

    #[test]
    fn reserve_excludes_frames() {
        let mut fa = fa();
        // Reservar 1 MB en medio, desalineado a propósito.
        fa.reserve(0x4010_0001, 0x4020_0000);
        let before = fa.free_count();
        // El byte inicial desalineado cae dentro del marco 256; el final,
        // alineado, no añade ninguno: 256 marcos reservados en total.
        assert_eq!(before, 16384 - 256);
        for _ in 0..before {
            let pa = fa.alloc().unwrap();
            assert!(
                !(0x4010_0000..0x4020_0000).contains(&pa),
                "entregó un marco reservado: {pa:#x}"
            );
        }
        assert!(fa.alloc().is_none(), "no debería quedar nada");
    }

    #[test]
    fn contiguous_runs_are_contiguous() {
        let mut fa = fa();
        let base = fa.alloc_contiguous(256).unwrap(); // 1 MB
        let single = fa.alloc().unwrap();
        assert!(single >= base + 256 * 4096 || single < base);
    }

    #[test]
    fn exhaustion_returns_none() {
        let mut fa = Box::new(FrameAllocator::empty());
        fa.init(0, 16 * 4096);
        for _ in 0..16 {
            assert!(fa.alloc().is_some());
        }
        assert!(fa.alloc().is_none());
    }
}
