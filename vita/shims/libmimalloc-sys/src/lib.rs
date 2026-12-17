//! The PS Vita stand-in for the `libmimalloc-sys` functions Horizon calls.
//! There is no mimalloc on the Vita (see the `mimalloc` stand-in), so options are
//! accepted and ignored, collection is a no-op, process info reads as zero and
//! the statistics JSON is absent (null), which callers already treat as "unknown".
#![allow(non_camel_case_types, clippy::missing_safety_doc)]

use std::ffi::{c_char, c_int, c_long, c_void};

pub type mi_option_t = c_int;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

/// Allocates from the system heap.
pub unsafe fn mi_malloc(size: usize) -> *mut c_void {
    // SAFETY: newlib's malloc.
    unsafe { malloc(size) }
}

/// Frees a block from [`mi_malloc`].
pub unsafe fn mi_free(p: *mut c_void) {
    // SAFETY: the caller passes a block from `mi_malloc` or null.
    unsafe { free(p) }
}

/// Nothing to give back: the system heap keeps its own free lists.
pub unsafe fn mi_collect(_force: bool) {}

/// Options are ignored; every option reads as 0.
pub unsafe fn mi_option_set(_option: mi_option_t, _value: c_long) {}

/// Options are ignored; every option reads as 0.
pub unsafe fn mi_option_get(_option: mi_option_t) -> c_long {
    0
}

/// No allocator statistics on the Vita: all eight values are written as 0.
#[allow(clippy::too_many_arguments)]
pub unsafe fn mi_process_info(
    elapsed_msecs: *mut usize,
    user_msecs: *mut usize,
    system_msecs: *mut usize,
    current_rss: *mut usize,
    peak_rss: *mut usize,
    current_commit: *mut usize,
    peak_commit: *mut usize,
    page_faults: *mut usize,
) {
    for out in [
        elapsed_msecs,
        user_msecs,
        system_msecs,
        current_rss,
        peak_rss,
        current_commit,
        peak_commit,
        page_faults,
    ] {
        if !out.is_null() {
            // SAFETY: the caller passes valid pointers or null.
            unsafe { *out = 0 };
        }
    }
}

/// No statistics on the Vita: returns null, which callers read as "not available".
pub unsafe fn mi_stats_get_json(_buf_size: usize, _buf: *mut c_char) -> *mut c_char {
    std::ptr::null_mut()
}
