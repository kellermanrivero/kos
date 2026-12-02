//! El heap global del kernel: habilita `alloc` (Vec, Box, String...)
//! enchufando el ListAlloc detrás de un SpinLock como GlobalAlloc.

use crate::sync::SpinLock;
use core::alloc::{GlobalAlloc, Layout};
use kernel::mm::list_alloc::ListAlloc;

pub struct KernelHeap(SpinLock<ListAlloc>);

#[global_allocator]
static HEAP: KernelHeap = KernelHeap(SpinLock::new(ListAlloc::new()));

/// Tamaño del heap del kernel: 8 MB bastan y sobran por ahora.
pub const HEAP_SIZE: usize = 8 * 1024 * 1024;

/// # Safety
/// `start..start+size` debe ser memoria del kernel, mapeada y de nadie más.
pub unsafe fn init(start: usize, size: usize) {
    HEAP.0.lock().add_region(start, size);
}

pub fn free_bytes() -> usize {
    HEAP.0.lock().free_bytes()
}

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.0.lock().alloc(layout).map(|p| p.as_ptr()).unwrap_or(core::ptr::null_mut())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(p) = core::ptr::NonNull::new(ptr) {
            self.0.lock().dealloc(p, layout);
        }
    }
}
