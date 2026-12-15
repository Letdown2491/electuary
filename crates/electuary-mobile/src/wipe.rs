//! An allocator that clears memory as it's freed.
//!
//! Recovery phrases reach the library through UniFFI's buffers, which are freed as they are, and
//! JSON and key code make copies of their own along the way. Clearing every block on its way out
//! covers all of them. It can't cover the stack, or the copies the app holds.

use std::alloc::{GlobalAlloc, Layout, System};

pub struct Wiping;

// SAFETY: every call goes to the system allocator with the caller's own arguments. `dealloc`
// writes only inside the block being freed, which the caller still owns. `realloc` is left to
// its default, which moves the data to a new block and frees the old one through `dealloc`.
unsafe impl GlobalAlloc for Wiping {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract is the same as ours.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract is the same as ours.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller owns `layout.size()` bytes at `ptr` and won't use them again.
        unsafe {
            wipe(ptr, layout.size());
            System.dealloc(ptr, layout);
        }
    }
}

/// Zero `len` bytes at `ptr`, even if nothing reads them again.
///
/// # Safety
/// `ptr` must be valid for writing `len` bytes.
unsafe fn wipe(ptr: *mut u8, len: usize) {
    // SAFETY: the caller promises the range is writable. The empty assembly may read it as far
    // as the compiler knows, so the write can't be dropped as useless before the memory is freed.
    unsafe {
        std::ptr::write_bytes(ptr, 0, len);
        #[cfg(not(target_arch = "wasm32"))]
        std::arch::asm!("/* {0} */", in(reg) ptr, options(nostack, preserves_flags, readonly));
        // WebAssembly has no such assembly. Handing the bytes to `black_box` has the same effect.
        #[cfg(target_arch = "wasm32")]
        std::hint::black_box(std::slice::from_raw_parts(ptr, len));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wiping_clears_exactly_the_given_bytes() {
        let mut secret = *b"abandon abandon art!";
        // SAFETY: the array is 20 bytes long.
        unsafe { super::wipe(secret.as_mut_ptr(), 19) };
        assert_eq!(&secret, b"\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0!");
    }
}
