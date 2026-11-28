//! The guest's global allocator: the target's own, handing out only zeroed memory. Some external
//! scanners read state they never wrote (tree-sitter-cmake's `create` leaves its token unset), so
//! reused memory would make a parse depend on what the instance parsed before. Zeroed memory
//! gives every parse what a fresh instance would. It also counts the bytes it holds, so the host
//! can tell live trees from memory a parse grew and freed.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Bytes allocated and not yet freed.
pub(crate) fn live_bytes() -> usize {
    LIVE_BYTES.load(Ordering::Relaxed)
}

fn counted(block: *mut u8, size: usize) -> *mut u8 {
    if !block.is_null() {
        LIVE_BYTES.fetch_add(size, Ordering::Relaxed);
    }
    block
}

struct Zeroed;

// SAFETY: every method forwards to `System` with the pointer and layout its caller passed, so
// `System` upholds the trait's contract; `realloc` only also zeroes the bytes it added.
unsafe impl GlobalAlloc for Zeroed {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `alloc_zeroed` has the same contract as `alloc`, which the caller upholds.
        counted(unsafe { System.alloc_zeroed(layout) }, layout.size())
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc_zeroed`'s contract.
        counted(unsafe { System.alloc_zeroed(layout) }, layout.size())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `dealloc`'s contract, and every block came from `System`.
        unsafe { System.dealloc(ptr, layout) };
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller upholds `realloc`'s contract, and every block came from `System`.
        let grown = unsafe { System.realloc(ptr, layout, new_size) };
        if grown.is_null() {
            return grown;
        }
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        LIVE_BYTES.fetch_add(new_size, Ordering::Relaxed);
        if new_size > layout.size() {
            // SAFETY: `grown` holds `new_size` bytes, of which the old size were copied over.
            unsafe {
                grown
                    .add(layout.size())
                    .write_bytes(0, new_size - layout.size())
            };
        }
        grown
    }
}

#[global_allocator]
static ALLOCATOR: Zeroed = Zeroed;
