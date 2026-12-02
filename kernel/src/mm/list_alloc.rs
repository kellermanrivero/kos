//! Heap del kernel: un allocator de lista enlazada de regiones libres.
//!
//! Los nodos de la lista viven *dentro* de la propia memoria libre (no hay
//! metadatos aparte). `alloc` busca first-fit y parte la región; `dealloc`
//! reinserta ordenado por dirección y fusiona con los vecinos, así el heap
//! no se fragmenta sin remedio. Lógica pura con punteros crudos: se testea
//! en el host sobre un arena de Vec.

use core::alloc::Layout;
use core::mem;
use core::ptr::NonNull;

struct Node {
    size: usize,
    next: Option<NonNull<Node>>,
}

/// Tamaño/alineación mínimos de un bloque: tiene que caber un Node.
fn min_block() -> (usize, usize) {
    (mem::size_of::<Node>(), mem::align_of::<Node>())
}

/// Normaliza un layout: al menos un Node, alineado a Node.
fn pad(layout: Layout) -> (usize, usize) {
    let (min_size, min_align) = min_block();
    let align = layout.align().max(min_align);
    let size = layout.size().max(min_size);
    // Redondear el tamaño al alineamiento de Node para que el resto de una
    // partición siempre pueda albergar un Node.
    let size = (size + min_align - 1) & !(min_align - 1);
    (size, align)
}

pub struct ListAlloc {
    head: Option<NonNull<Node>>,
}

// SAFETY: el allocator siempre se usa detrás de un SpinLock.
unsafe impl Send for ListAlloc {}

impl ListAlloc {
    pub const fn new() -> ListAlloc {
        ListAlloc { head: None }
    }

    /// Entrega una región de memoria al heap.
    ///
    /// # Safety
    /// [start, start+size) debe ser memoria válida, no usada por nadie más,
    /// y sobrevivir al allocator.
    pub unsafe fn add_region(&mut self, start: usize, size: usize) {
        let (min_size, min_align) = min_block();
        let aligned = (start + min_align - 1) & !(min_align - 1);
        let size = size.saturating_sub(aligned - start);
        if size < min_size {
            return;
        }
        self.insert(aligned, size);
    }

    /// Inserta [addr, addr+size) ordenado por dirección, fusionando vecinos.
    unsafe fn insert(&mut self, addr: usize, size: usize) {
        let mut prev: Option<NonNull<Node>> = None;
        let mut cur = self.head;
        while let Some(c) = cur {
            if c.as_ptr() as usize > addr {
                break;
            }
            prev = cur;
            cur = c.as_ref().next;
        }

        let mut addr = addr;
        let mut size = size;

        // ¿Fusiona con el anterior?
        if let Some(mut p) = prev {
            let p_addr = p.as_ptr() as usize;
            let p_size = p.as_ref().size;
            debug_assert!(p_addr + p_size <= addr, "solapamiento en el heap");
            if p_addr + p_size == addr {
                addr = p_addr;
                size += p_size;
                // Quitar `prev` de la lista: su hueco se refunde.
                prev = self.unlink_before(p_addr);
                let _ = p;
            }
        }
        // ¿Fusiona con el siguiente?
        if let Some(n) = cur {
            let n_addr = n.as_ptr() as usize;
            if addr + size == n_addr {
                size += n.as_ref().size;
                cur = n.as_ref().next;
            }
        }

        let node = addr as *mut Node;
        node.write(Node { size, next: cur });
        let node = NonNull::new_unchecked(node);
        match prev {
            Some(mut p) => p.as_mut().next = Some(node),
            None => self.head = Some(node),
        }
    }

    /// Desengancha el nodo en `addr` y devuelve su predecesor.
    unsafe fn unlink_before(&mut self, addr: usize) -> Option<NonNull<Node>> {
        let mut prev: Option<NonNull<Node>> = None;
        let mut cur = self.head;
        while let Some(c) = cur {
            if c.as_ptr() as usize == addr {
                match prev {
                    Some(mut p) => p.as_mut().next = c.as_ref().next,
                    None => self.head = c.as_ref().next,
                }
                return prev;
            }
            prev = cur;
            cur = c.as_ref().next;
        }
        prev
    }

    pub unsafe fn alloc(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        let (size, align) = pad(layout);
        let mut prev: Option<NonNull<Node>> = None;
        let mut cur = self.head;

        while let Some(c) = cur {
            let region = c.as_ptr() as usize;
            let region_size = c.as_ref().size;
            let next = c.as_ref().next;

            // Dónde caería la asignación, alineada, dentro de la región.
            let mut alloc_start = (region + align - 1) & !(align - 1);
            let mut head_gap = alloc_start - region;
            let (min_size, _) = min_block();

            // Un hueco delantero demasiado pequeño para ser nodo no
            // descarta la región: se empuja la asignación hasta que el
            // hueco pueda describirse a sí mismo.
            if head_gap > 0 && head_gap < min_size {
                let bump = (min_size - head_gap).div_ceil(align) * align;
                alloc_start += bump;
                head_gap += bump;
            }

            // El hueco delantero, si existe, debe poder seguir siendo nodo.
            let usable = (head_gap == 0 || head_gap >= min_size)
                && region_size >= head_gap + size
                && {
                    let tail = region_size - head_gap - size;
                    tail == 0 || tail >= min_size
                };

            if usable {
                // Sacar la región de la lista.
                match prev {
                    Some(mut p) => p.as_mut().next = next,
                    None => self.head = next,
                }
                // Devolver los restos (delante y detrás) a la lista.
                if head_gap > 0 {
                    self.insert(region, head_gap);
                }
                let tail = region_size - head_gap - size;
                if tail > 0 {
                    self.insert(alloc_start + size, tail);
                }
                return NonNull::new(alloc_start as *mut u8);
            }

            prev = cur;
            cur = next;
        }
        None
    }

    pub unsafe fn dealloc(&mut self, ptr: NonNull<u8>, layout: Layout) {
        let (size, _) = pad(layout);
        self.insert(ptr.as_ptr() as usize, size);
    }

    /// Bytes libres totales (para diagnóstico).
    pub fn free_bytes(&self) -> usize {
        let mut total = 0;
        let mut cur = self.head;
        while let Some(c) = cur {
            unsafe {
                total += c.as_ref().size;
                cur = c.as_ref().next;
            }
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arena(size: usize) -> (ListAlloc, Vec<u64>) {
        let storage = vec![0u64; size / 8];
        let mut a = ListAlloc::new();
        unsafe { a.add_region(storage.as_ptr() as usize, size) };
        (a, storage)
    }

    #[test]
    fn alloc_dealloc_restores_all_bytes() {
        let (mut a, _keep) = arena(64 * 1024);
        let total = a.free_bytes();
        let l = Layout::from_size_align(100, 8).unwrap();
        let p1 = unsafe { a.alloc(l) }.unwrap();
        let p2 = unsafe { a.alloc(l) }.unwrap();
        assert_ne!(p1, p2);
        unsafe {
            a.dealloc(p1, l);
            a.dealloc(p2, l);
        }
        assert_eq!(a.free_bytes(), total, "la fusión debe dejar un único hueco");
    }

    #[test]
    fn aligned_alloc_from_offset_region() {
        // Regresión del arranque real: tras una asignación de 24 bytes la
        // región libre queda en offset ≡ 8 (mod 16); pedir align=16 dejaba
        // un hueco delantero de 8 bytes — demasiado pequeño para ser nodo —
        // y el allocator rechazaba la región entera.
        let (mut a, _keep) = arena(4096);
        let l24 = Layout::from_size_align(24, 8).unwrap();
        let _ = unsafe { a.alloc(l24) }.unwrap();
        let l16 = Layout::from_size_align(528, 16).unwrap();
        let p = unsafe { a.alloc(l16) }.expect("debe caber empujando el inicio");
        assert_eq!(p.as_ptr() as usize % 16, 0);
    }

    #[test]
    fn respects_alignment() {
        let (mut a, _keep) = arena(64 * 1024);
        for align in [8usize, 16, 64, 256, 4096] {
            let l = Layout::from_size_align(32, align).unwrap();
            let p = unsafe { a.alloc(l) }.unwrap();
            assert_eq!(p.as_ptr() as usize % align, 0, "alineación {align}");
        }
    }

    #[test]
    fn exhaustion_and_reuse() {
        let (mut a, _keep) = arena(4096);
        let l = Layout::from_size_align(1024, 8).unwrap();
        let mut ptrs = vec![];
        while let Some(p) = unsafe { a.alloc(l) } {
            ptrs.push(p);
        }
        assert!(ptrs.len() >= 3, "deberían caber al menos 3 KB de 4");
        assert!(unsafe { a.alloc(l) }.is_none());
        for p in ptrs.drain(..) {
            unsafe { a.dealloc(p, l) };
        }
        assert!(unsafe { a.alloc(l) }.is_some(), "tras liberar, vuelve a caber");
    }

    #[test]
    fn many_mixed_sizes_dont_corrupt() {
        let (mut a, _keep) = arena(256 * 1024);
        let total = a.free_bytes();
        let mut live = vec![];
        for i in 0..200 {
            let size = 16 + (i * 37) % 900;
            let l = Layout::from_size_align(size, 8).unwrap();
            if let Some(p) = unsafe { a.alloc(l) } {
                unsafe { core::ptr::write_bytes(p.as_ptr(), 0xAB, size) };
                live.push((p, l));
            }
            if i % 3 == 0 && !live.is_empty() {
                let (p, l) = live.swap_remove(i % live.len());
                unsafe { a.dealloc(p, l) };
            }
        }
        for (p, l) in live {
            unsafe { a.dealloc(p, l) };
        }
        assert_eq!(a.free_bytes(), total);
    }
}
