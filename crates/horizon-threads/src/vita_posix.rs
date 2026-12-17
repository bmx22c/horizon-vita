//! C functions the Rust standard library for the PS Vita calls but the Vita's newlib lacks:
//! `symlink`, `readlink` and `fchown`. The Vita's storage has no symlinks and no file owners, so
//! each fails as a C function does when the system doesn't support it (-1, errno `ENOSYS`), and
//! the std call returns that error. [`keep`] makes the linker keep them for std to find.
//!
//! Also `pthread_create`'s wrapper (`-Wl,--wrap=pthread_create`, horizon-game's build script):
//! VitaSDK creates threads with the default core mask, and the game's threads then shared one core
//! (2026-11-30: loads run on five threads took as long as the five one after another). Each new
//! thread first allows itself every user core.

use std::ffi::{c_char, c_int, c_uint, c_void};

/// newlib's `ENOSYS` ("function not implemented").
const ENOSYS: c_int = 88;

unsafe extern "C" {
    /// newlib's per-thread errno.
    fn __errno() -> *mut c_int;
}

fn unsupported() -> c_int {
    // SAFETY: newlib returns the calling thread's errno slot.
    unsafe { *__errno() = ENOSYS };
    -1
}

/// No symlinks on the Vita.
#[unsafe(no_mangle)]
pub extern "C" fn symlink(_target: *const c_char, _link: *const c_char) -> c_int {
    unsupported()
}

/// No symlinks to read on the Vita.
#[unsafe(no_mangle)]
pub extern "C" fn readlink(_path: *const c_char, _buf: *mut c_char, _size: usize) -> isize {
    unsupported() as isize
}

/// No file owners on the Vita.
#[unsafe(no_mangle)]
pub extern "C" fn fchown(_fd: c_int, _owner: c_uint, _group: c_uint) -> c_int {
    unsupported()
}

/// A thread's start routine, as pthreads takes it.
type Start = extern "C" fn(*mut c_void) -> *mut c_void;

unsafe extern "C" {
    /// newlib's own `pthread_create`, under the name `--wrap` gives it.
    fn __real_pthread_create(
        thread: *mut c_void,
        attr: *const c_void,
        start: Start,
        arg: *mut c_void,
    ) -> c_int;
}

/// What a new thread runs once its core mask is set.
struct Launch {
    start: Start,
    arg: *mut c_void,
}

/// The user cores: 0 to 2, and 3 where CapUnlocker opens it to games.
const ALL_CORES: c_int = 0xF_0000;
const GAME_CORES: c_int = 0x7_0000;

/// Lets the calling thread run on any user core, the fourth too when the system allows it.
pub(crate) fn spread_current() {
    // SAFETY: changes the calling thread's (0) mask to user cores only.
    unsafe {
        if vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(0, ALL_CORES) < 0 {
            vitasdk_sys::sceKernelChangeThreadCpuAffinityMask(0, GAME_CORES);
        }
    }
}

extern "C" fn launch(raw: *mut c_void) -> *mut c_void {
    // SAFETY: `__wrap_pthread_create` passed a `Box<Launch>` it gave up.
    let Launch { start, arg } = *unsafe { Box::from_raw(raw.cast::<Launch>()) };
    spread_current();
    start(arg)
}

/// `pthread_create` for every caller (std's threads among them): the thread spreads over the
/// cores ([`spread_current`]) before it runs `start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wrap_pthread_create(
    thread: *mut c_void,
    attr: *const c_void,
    start: Start,
    arg: *mut c_void,
) -> c_int {
    let raw = Box::into_raw(Box::new(Launch { start, arg })).cast::<c_void>();
    // SAFETY: the caller's arguments, with `launch` taking `raw` over.
    let result = unsafe { __real_pthread_create(thread, attr, launch, raw) };
    if result != 0 {
        // SAFETY: the thread wasn't created, so `raw` is still ours.
        drop(unsafe { Box::from_raw(raw.cast::<Launch>()) });
    }
    result
}

/// Refers to the stand-ins, so the linker takes them from this crate before it reaches std.
pub(crate) fn keep() {
    let functions: (
        extern "C" fn(*const c_char, *const c_char) -> c_int,
        extern "C" fn(*const c_char, *mut c_char, usize) -> isize,
        extern "C" fn(c_int, c_uint, c_uint) -> c_int,
        unsafe extern "C" fn(*mut c_void, *const c_void, Start, *mut c_void) -> c_int,
    ) = (symlink, readlink, fchown, __wrap_pthread_create);
    std::hint::black_box(functions);
}
