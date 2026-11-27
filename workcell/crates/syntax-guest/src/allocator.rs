//! The guest's global allocator: the target's own, handing out only zeroed memory. Some external
//! scanners read state they never wrote (tree-sitter-cmake's `create` leaves its token unset), so
//! reused memory would make a parse depend on what the instance parsed before. Zeroed memory
//! gives every parse what a fresh instance would.

use std::alloc::{GlobalAlloc, Layout, System};

struct Zeroed;

// SAFETY: every method forwards to `System` with the pointer and layout its caller passed, so
// `System` upholds the trait's contract; `realloc` only also zeroes the bytes it added.
unsafe impl GlobalAlloc for Zeroed {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `alloc_zeroed` has the same contract as `alloc`, which the caller upholds.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc_zeroed`'s contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `dealloc`'s contract, and every block came from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller upholds `realloc`'s contract, and every block came from `System`.
        let grown = unsafe { System.realloc(ptr, layout, new_size) };
        if !grown.is_null() && new_size > layout.size() {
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
