//! The PS Vita stand-in for `mimalloc::MiMalloc`, the game's global allocator.
//!
//! mimalloc maps its arenas with `mmap`, which the Vita doesn't have. And newlib's heap, the
//! system allocator, is one block sized before `main` runs, so it can't use memory the game is
//! granted later. This allocator, on its first call:
//! 1. asks the system for a bigger main-memory budget ([`GROW_BYTES`] more, through
//!    `sceAppMgrGrowMemory`, which the DMR kernel plugin opens to games: up to 381 MiB in all);
//! 2. takes everything then free but [`RESERVE_BYTES`] (thread stacks, sceGxm's parameter buffer,
//!    the shader compiler) as one block, the arena;
//! 3. hands out the arena through the system's own allocator (`sceClibMspace`), under a kernel
//!    lightweight mutex;
//! 4. keeps a small cache of freed small blocks for each thread ([`imp`]'s `Cache`), so most
//!    allocations and frees don't take that mutex. Without it the loading threads waited for one
//!    another's allocations: 413 s of waiting in all by a world's spawn at 176 s in Vita3K,
//!    30 million times (2026-12-01).
//!
//! A full arena, or no arena at all (no DMR and no room), falls back to newlib's heap, so nothing
//! fails that would have worked before. Off the Vita it is the system allocator.

use std::alloc::{GlobalAlloc, Layout, System};

/// Same shape as `mimalloc::MiMalloc`.
#[derive(Clone, Copy, Debug, Default)]
pub struct MiMalloc;

/// The budget increases the allocator asks for, largest first, until one is granted. DMR's ceiling is
/// 381 MiB in all and a game's standard budget is already near 360 MiB, so the largest that fits
/// is often small; a refused one changes nothing.
pub const GROW_STEPS: [u32; 5] = [125 << 20, 64 << 20, 32 << 20, 16 << 20, 8 << 20];

/// Main memory left out of the arena for what isn't allocated through it: every thread's stack
/// (2 MiB each, the main thread's 8 MiB), sceGxm's 16 MiB parameter buffer, the shader compiler's
/// module. The startup trace shows what's left free, to tune it: at 32 MiB a world's start ran it
/// out ("No more processes": no room for a thread's stack, 2026-11-30).
pub const RESERVE_BYTES: u32 = 48 * 1024 * 1024;

/// Main memory the spill arena leaves free. The reserve above is sized for the threads a world
/// starts, which run by then: on the console, 24 MiB of it was still free at a world's spawn while
/// the arena refused a block (2026-12-02). When the arena is full, a second one takes what is free
/// but this much, so a thread started later still finds its stack.
pub const SPILL_KEEP_BYTES: u32 = 10 * 1024 * 1024;

/// What the arena did, for the startup trace.
#[derive(Clone, Copy, Debug, Default)]
pub struct ArenaStats {
    /// `sceAppMgrGrowMemory`'s last result: 0 when the budget grew; negative when every step was
    /// refused (no DMR, or no room under its ceiling).
    pub grow_result: i32,
    /// The increase granted, in bytes; 0 when none was.
    pub grown_bytes: u32,
    /// The arena's size in bytes; 0 when there is none.
    pub arena_bytes: u32,
    /// Bytes the game holds in the arena now, as requested.
    pub used_bytes: usize,
    /// The most it held at once.
    pub peak_bytes: usize,
    /// Allocations that went to newlib's heap because the arena was full or absent.
    pub fallbacks: usize,
    /// Calls that found the arena's lock held by another thread, and the time they waited for it
    /// in all (microseconds): what serialising every thread's allocations costs.
    pub contended: usize,
    pub waited_us: u64,
    /// What the mspace itself holds, headers and kept blocks included (`MallocStatsFast`).
    pub mspace_in_use: usize,
    /// The spill arena's size in bytes, made when the arena first filled; 0 when there is none.
    pub spill_bytes: u32,
}

#[cfg(not(target_os = "vita"))]
mod imp {
    pub fn stats() -> super::ArenaStats {
        super::ArenaStats::default()
    }
    pub fn take_window_peak() -> usize {
        0
    }
    pub fn release_spill() -> u32 {
        0
    }
    pub fn spill_live() -> usize {
        0
    }
}

/// Gives the spill arena back to the system when nothing in it is live; the bytes given back.
pub fn release_spill() -> u32 {
    imp::release_spill()
}

/// Live blocks in the spill arena.
pub fn spill_live() -> usize {
    imp::spill_live()
}

/// The arena's state, for the startup trace.
pub fn stats() -> ArenaStats {
    imp::stats()
}

/// The most the arena held since the last call (the first call: since the start), then starts
/// the next window at what it holds now: the periodic memory line's peak.
pub fn take_window_peak() -> usize {
    imp::take_window_peak()
}

std::thread_local! {
    /// The startup step this thread runs, named in an out-of-memory report.
    static STEP: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

/// Names the step this thread runs from now on (`""`: none) and returns the one it replaces.
pub fn swap_step(name: &'static str) -> &'static str {
    STEP.try_with(|step| step.replace(name)).unwrap_or("")
}

/// The step this thread runs, `""` when none (or while the thread ends).
#[cfg(target_os = "vita")]
fn current_step() -> &'static str {
    STEP.try_with(std::cell::Cell::get).unwrap_or("")
}

#[cfg(not(target_os = "vita"))]
// SAFETY: every call forwards its unchanged arguments to the system allocator.
unsafe impl GlobalAlloc for MiMalloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract is passed on unchanged.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[cfg(target_os = "vita")]
mod imp {
    use super::{ArenaStats, GROW_STEPS, RESERVE_BYTES, SPILL_KEEP_BYTES};
    use std::cell::UnsafeCell;
    use std::ffi::{c_int, c_void};
    use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
    use vitasdk_sys::*;

    unsafe extern "C" {
        /// SceAppMgr's budget grow, opened to games by DMR (not in the Rust bindings).
        fn sceAppMgrGrowMemory(size: u32, kill_mini_apps: c_int) -> c_int;
    }

    /// The arena block is sized in whole MiB.
    const MIB: u32 = 1024 * 1024;
    /// The mspace's own minimum alignment; larger alignments go through `Memalign`.
    const MSPACE_ALIGN: usize = 8;

    const UNSET: u32 = 0;
    const STARTING: u32 = 1;
    const READY: u32 = 2;

    static STATE: AtomicU32 = AtomicU32::new(UNSET);
    static GROW: AtomicI32 = AtomicI32::new(0);
    static GROWN: AtomicU32 = AtomicU32::new(0);
    static BASE: AtomicUsize = AtomicUsize::new(0);
    static SIZE: AtomicUsize = AtomicUsize::new(0);
    static MSPACE: AtomicUsize = AtomicUsize::new(0);
    static USED: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);
    static WINDOW_PEAK: AtomicUsize = AtomicUsize::new(0);
    static FALLBACKS: AtomicUsize = AtomicUsize::new(0);
    static CONTENDED: AtomicUsize = AtomicUsize::new(0);
    static WAITED_US: AtomicU64 = AtomicU64::new(0);
    /// The spill arena (`SPILL_KEEP_BYTES`): its state, block and mspace. It shares `LOCK`.
    static SPILL_STATE: AtomicU32 = AtomicU32::new(UNSET);
    static SPILL_BASE: AtomicUsize = AtomicUsize::new(0);
    static SPILL_SIZE: AtomicUsize = AtomicUsize::new(0);
    static SPILL: AtomicUsize = AtomicUsize::new(0);
    /// The spill arena's memory block, to give back, and how many of its blocks are live.
    static SPILL_BLOCK: AtomicI32 = AtomicI32::new(0);
    static SPILL_LIVE: AtomicUsize = AtomicUsize::new(0);

    struct Lock(UnsafeCell<SceKernelLwMutexWork>);
    // SAFETY: the work area is only touched by the kernel's lightweight-mutex calls.
    unsafe impl Sync for Lock {}
    static LOCK: Lock = Lock(UnsafeCell::new(SceKernelLwMutexWork { data: [0; 4] }));

    /// Sets the arena up once; other threads wait for whoever got there first. Nothing here
    /// allocates.
    fn ready() -> bool {
        match STATE.compare_exchange(UNSET, STARTING, AcqRel, Acquire) {
            Ok(_) => {
                start();
                STATE.store(READY, Release);
            }
            Err(READY) => {}
            Err(_) => {
                while STATE.load(Acquire) != READY {
                    // SAFETY: sleeps this thread for 50 µs.
                    unsafe { sceKernelDelayThread(50) };
                }
            }
        }
        MSPACE.load(Acquire) != 0
    }

    fn start() {
        // SAFETY: plain system calls on memory this function owns.
        unsafe {
            for step in GROW_STEPS {
                let result = sceAppMgrGrowMemory(step, 1);
                GROW.store(result, Relaxed);
                if result >= 0 {
                    GROWN.store(step, Relaxed);
                    break;
                }
            }
            let mut free = SceKernelFreeMemorySizeInfo {
                size: size_of::<SceKernelFreeMemorySizeInfo>() as i32,
                size_user: 0,
                size_cdram: 0,
                size_phycont: 0,
            };
            if sceKernelGetFreeMemorySize(&mut free) < 0 {
                return;
            }
            let size = (free.size_user.max(0) as u32).saturating_sub(RESERVE_BYTES) / MIB * MIB;
            if size < 16 * MIB {
                return;
            }
            let block = sceKernelAllocMemBlock(
                c"horizon_arena".as_ptr(),
                SCE_KERNEL_MEMBLOCK_TYPE_USER_RW,
                size,
                std::ptr::null_mut(),
            );
            if block < 0 {
                return;
            }
            let mut base: *mut c_void = std::ptr::null_mut();
            if sceKernelGetMemBlockBase(block, &mut base) < 0 {
                return;
            }
            if sceKernelCreateLwMutex(
                LOCK.0.get(),
                c"horizon_arena".as_ptr(),
                0,
                0,
                std::ptr::null(),
            ) < 0
            {
                return;
            }
            let mspace = sceClibMspaceCreate(base, size);
            if mspace.is_null() {
                return;
            }
            // Each thread's cache hangs off a pthread key, whose destructor gives the cache back
            // when the thread ends. newlib's own heap serves the key's bookkeeping.
            let mut key: *mut c_void = std::ptr::null_mut();
            if pthread_key_create(&mut key, Some(cache_done)) == 0 {
                KEY.store(key as usize, Relaxed);
            }
            BASE.store(base as usize, Relaxed);
            SIZE.store(size as usize, Relaxed);
            MSPACE.store(mspace as usize, Release);
        }
    }

    fn in_arena(ptr: *mut u8) -> bool {
        let (base, size) = (BASE.load(Relaxed), SIZE.load(Relaxed));
        (ptr as usize).wrapping_sub(base) < size
    }

    fn in_spill(ptr: *mut u8) -> bool {
        let (base, size) = (SPILL_BASE.load(Acquire), SPILL_SIZE.load(Acquire));
        (ptr as usize).wrapping_sub(base) < size
    }

    /// Makes the spill arena once, from what main memory has free but `SPILL_KEEP_BYTES`. Nothing
    /// here allocates; other threads wait for whoever got there first.
    fn spill_ready() -> bool {
        match SPILL_STATE.compare_exchange(UNSET, STARTING, AcqRel, Acquire) {
            Ok(_) => {
                spill_start();
                SPILL_STATE.store(READY, Release);
            }
            Err(READY) => {}
            Err(_) => {
                while SPILL_STATE.load(Acquire) != READY {
                    // SAFETY: sleeps this thread for 50 µs.
                    unsafe { sceKernelDelayThread(50) };
                }
            }
        }
        SPILL.load(Acquire) != 0
    }

    fn spill_start() {
        // SAFETY: plain system calls on memory this function owns.
        unsafe {
            let mut free = SceKernelFreeMemorySizeInfo {
                size: size_of::<SceKernelFreeMemorySizeInfo>() as i32,
                size_user: 0,
                size_cdram: 0,
                size_phycont: 0,
            };
            if sceKernelGetFreeMemorySize(&mut free) < 0 {
                return;
            }
            let size = (free.size_user.max(0) as u32).saturating_sub(SPILL_KEEP_BYTES) / MIB * MIB;
            if size < 2 * MIB {
                return;
            }
            let block = sceKernelAllocMemBlock(
                c"horizon_spill".as_ptr(),
                SCE_KERNEL_MEMBLOCK_TYPE_USER_RW,
                size,
                std::ptr::null_mut(),
            );
            if block < 0 {
                return;
            }
            let mut base: *mut c_void = std::ptr::null_mut();
            if sceKernelGetMemBlockBase(block, &mut base) < 0 {
                return;
            }
            let mspace = sceClibMspaceCreate(base, size);
            if mspace.is_null() {
                return;
            }
            SPILL_BLOCK.store(block, Release);
            SPILL_BASE.store(base as usize, Release);
            SPILL_SIZE.store(size as usize, Release);
            SPILL.store(mspace as usize, Release);
        }
    }

    /// Gives the spill arena's memory back to the system when nothing in it is live: thread
    /// stacks come from that memory, and the next world's start needs them (2026-12-15: the
    /// second world's threads were refused with 9 MiB held here, empty or nearly). It is made
    /// again when the arena next fills. Returns the bytes given back.
    pub fn release_spill() -> u32 {
        if SPILL_STATE.load(Acquire) != READY {
            return 0;
        }
        locked(|_| {
            let spill = SPILL.load(Acquire) as SceClibMspace;
            if spill.is_null() || SPILL_LIVE.load(Relaxed) != 0 {
                return 0;
            }
            let size = SPILL_SIZE.load(Acquire) as u32;
            SPILL.store(0, Release);
            SPILL_BASE.store(0, Release);
            SPILL_SIZE.store(0, Release);
            // SAFETY: no block of it is live, and allocations read `SPILL` under this lock.
            unsafe {
                sceClibMspaceDestroy(spill);
                sceKernelFreeMemBlock(SPILL_BLOCK.swap(0, AcqRel));
            }
            SPILL_STATE.store(UNSET, Release);
            size
        })
    }

    /// Live blocks in the spill arena, for the log when it can't be given back.
    pub fn spill_live() -> usize {
        SPILL_LIVE.load(Relaxed)
    }

    /// A block from the spill arena (made on the first call), or null when it has no room.
    pub(super) fn spill_alloc(layout: std::alloc::Layout) -> *mut u8 {
        if MSPACE.load(Acquire) == 0 || !spill_ready() {
            return std::ptr::null_mut();
        }
        let size = layout.size().max(1);
        // SAFETY: the spill mspace is valid while set, read under the lock `release_spill` takes;
        // sizes and alignments come from a valid layout.
        let ptr = locked(|_| unsafe {
            let spill = SPILL.load(Acquire) as SceClibMspace;
            if spill.is_null() {
                return std::ptr::null_mut();
            }
            let ptr = if layout.align() <= MSPACE_ALIGN {
                sceClibMspaceMalloc(spill, size as u32)
            } else {
                sceClibMspaceMemalign(spill, layout.align() as u32, size as u32)
            };
            if !ptr.is_null() {
                SPILL_LIVE.fetch_add(1, Relaxed);
            }
            ptr
        });
        if !ptr.is_null() {
            counted(layout.size());
        }
        ptr.cast()
    }

    /// Runs `f` on the mspace under the lock.
    fn locked<R>(f: impl FnOnce(SceClibMspace) -> R) -> R {
        let mspace = MSPACE.load(Acquire) as SceClibMspace;
        // SAFETY: the mutex was created before the mspace was published. A held lock is timed
        // while this thread waits for it (`ArenaStats::waited_us`).
        unsafe {
            if sceKernelTryLockLwMutex(LOCK.0.get(), 1) < 0 {
                let started = sceKernelGetProcessTimeWide();
                sceKernelLockLwMutex(LOCK.0.get(), 1, std::ptr::null_mut());
                CONTENDED.fetch_add(1, Relaxed);
                WAITED_US.fetch_add(sceKernelGetProcessTimeWide() - started, Relaxed);
            }
        }
        let result = f(mspace);
        // SAFETY: as above; this thread holds it.
        unsafe { sceKernelUnlockLwMutex(LOCK.0.get(), 1) };
        result
    }

    fn counted(size: usize) {
        let now = USED.fetch_add(size, Relaxed) + size;
        PEAK.fetch_max(now, Relaxed);
        WINDOW_PEAK.fetch_max(now, Relaxed);
    }

    pub fn take_window_peak() -> usize {
        WINDOW_PEAK.swap(USED.load(Relaxed), Relaxed)
    }

    /// Small blocks (up to [`SMALL`] bytes) are asked of the mspace at their bin's size, the
    /// request rounded up to 8 bytes, so a block's bin follows from its layout; freed ones are
    /// kept by bin and handed to the next request of the bin. An empty bin is refilled with
    /// [`BATCH`] blocks under one lock. Multiples of 8
    /// cost nothing on the console, whose mspace puts an 8-byte header on 8-byte chunks: classes
    /// of 16 bytes, then 8k + 4, added 8 bytes to half the small blocks, and its arena ran out
    /// at 200 MiB in use where it had held 219 (2026-12-01). Vita3K's mspace is its own, so it
    /// never showed.
    const SMALL: usize = 1024;
    const BINS: usize = SMALL / 8 + 1;
    /// What one bin may hold in a thread's cache: freeing past it takes the lock.
    const BIN_BYTES: usize = 2 * 1024;
    const BATCH: usize = 16;

    static KEY: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" {
        fn pthread_key_create(
            key: *mut *mut c_void,
            destructor: Option<unsafe extern "C" fn(*mut c_void)>,
        ) -> c_int;
        fn pthread_getspecific(key: *mut c_void) -> *mut c_void;
        fn pthread_setspecific(key: *mut c_void, value: *const c_void) -> c_int;
    }

    /// One thread's freed small blocks, by class: lists threaded through the blocks themselves.
    /// Only its thread touches it (and its destructor, on that thread, as it ends).
    struct Cache {
        heads: [*mut u8; BINS],
        counts: [u16; BINS],
    }

    /// The bin whose blocks all hold `size` bytes: `ceil(size / 8)`.
    fn bin_for_request(size: usize) -> usize {
        size.max(1).div_ceil(8)
    }

    fn capacity(bin: usize) -> u16 {
        (BIN_BYTES / (bin * 8).max(8)).max(2) as u16
    }

    /// Small blocks live on slab pages: [`PAGE`] bytes from the mspace, aligned to their size,
    /// each holding blocks of one bin behind a [`Page`] header, so a block's page is its address
    /// rounded down. The mspace puts an 8-byte header on every block it hands out; millions of
    /// small blocks carried 27 MiB of headers at a world's spawn on the console, and its arena
    /// ran out right after (2026-12-02). Pages are taken and given under the arena's lock, by the
    /// caches' refills and drains.
    const PAGE: usize = 16 * 1024;
    /// Where a page's first block starts: past the header, 8-byte aligned.
    const FIRST: usize = 24;
    /// Pages come [`CHUNK_PAGES`] at a time from one plain mspace block, aligned inside it: an
    /// aligned block per page (`MspaceMemalign`) cost Vita3K the alignment again for each page
    /// and filled its arena with 176 MiB in use.
    /// 64: the alignment costs one page in 65 (1.5%); at 16 it cost one in 17, about 3 MiB of
    /// the console's 220 at spawn.
    const CHUNK_PAGES: usize = 64;

    /// A run of pages: the mspace block they lie in and its free pages.
    struct Chunk {
        raw: *mut c_void,
        /// Free pages, threaded through their first word.
        free: *mut Page,
        free_count: u16,
        /// Chunks with free pages, both ways.
        next: *mut Chunk,
        prev: *mut Chunk,
        listed: bool,
    }

    struct Chunks(UnsafeCell<*mut Chunk>);
    // SAFETY: only touched under the arena's lock.
    unsafe impl Sync for Chunks {}
    static CHUNKS: Chunks = Chunks(UnsafeCell::new(std::ptr::null_mut()));

    /// Links `chunk` into the chunks with free pages. Under the lock.
    unsafe fn chunk_push(chunk: *mut Chunk) {
        // SAFETY: the caller holds the lock.
        unsafe {
            let head = &mut *CHUNKS.0.get();
            (*chunk).prev = std::ptr::null_mut();
            (*chunk).next = *head;
            if !(*head).is_null() {
                (**head).prev = chunk;
            }
            *head = chunk;
            (*chunk).listed = true;
        }
    }

    unsafe fn chunk_remove(chunk: *mut Chunk) {
        // SAFETY: the caller holds the lock; `chunk` is listed.
        unsafe {
            let head = &mut *CHUNKS.0.get();
            if (*chunk).prev.is_null() {
                *head = (*chunk).next;
            } else {
                (*(*chunk).prev).next = (*chunk).next;
            }
            if !(*chunk).next.is_null() {
                (*(*chunk).next).prev = (*chunk).prev;
            }
            (*chunk).listed = false;
        }
    }

    /// A free page from a chunk, or from a new chunk. Under the lock.
    unsafe fn page_take(mspace: SceClibMspace) -> *mut Page {
        // SAFETY: the caller holds the lock; chunks and pages are this module's.
        unsafe {
            let mut chunk = *CHUNKS.0.get();
            if chunk.is_null() {
                let raw = sceClibMspaceMalloc(mspace, ((CHUNK_PAGES + 1) * PAGE) as u32);
                if raw.is_null() {
                    return std::ptr::null_mut();
                }
                chunk = sceClibMspaceMalloc(mspace, size_of::<Chunk>() as u32).cast::<Chunk>();
                if chunk.is_null() {
                    sceClibMspaceFree(mspace, raw);
                    return std::ptr::null_mut();
                }
                let first = (raw as usize).next_multiple_of(PAGE);
                chunk.write(Chunk {
                    raw,
                    free: std::ptr::null_mut(),
                    free_count: 0,
                    next: std::ptr::null_mut(),
                    prev: std::ptr::null_mut(),
                    listed: false,
                });
                for i in (0..CHUNK_PAGES).rev() {
                    let page = (first + i * PAGE) as *mut Page;
                    (*page).free = (*chunk).free.cast();
                    (*page).chunk = chunk;
                    (*chunk).free = page;
                    (*chunk).free_count += 1;
                }
                chunk_push(chunk);
            }
            let page = (*chunk).free;
            (*chunk).free = (*page).free.cast();
            (*chunk).free_count -= 1;
            if (*chunk).free_count == 0 {
                chunk_remove(chunk);
            }
            page
        }
    }

    /// An empty page back to its chunk; a chunk with every page free back to the mspace. Under
    /// the lock.
    unsafe fn page_give(mspace: SceClibMspace, page: *mut Page) {
        // SAFETY: the caller holds the lock; `page` is an unlisted, empty page.
        unsafe {
            let chunk = (*page).chunk;
            (*page).free = (*chunk).free.cast();
            (*chunk).free = page;
            (*chunk).free_count += 1;
            if !(*chunk).listed {
                chunk_push(chunk);
            }
            if (*chunk).free_count as usize == CHUNK_PAGES {
                chunk_remove(chunk);
                sceClibMspaceFree(mspace, (*chunk).raw);
                sceClibMspaceFree(mspace, chunk.cast());
            }
        }
    }

    #[repr(C)]
    struct Page {
        /// Freed blocks, threaded through themselves (a free page: the next free page).
        free: *mut u8,
        chunk: *mut Chunk,
        /// The bin's pages with room, both ways.
        next: *mut Page,
        prev: *mut Page,
        /// Where the next never-used block starts.
        bump: u16,
        used: u16,
        bin: u16,
        listed: bool,
    }

    struct Partial(UnsafeCell<[*mut Page; BINS]>);
    // SAFETY: only touched under the arena's lock.
    unsafe impl Sync for Partial {}
    static PARTIAL: Partial = Partial(UnsafeCell::new([std::ptr::null_mut(); BINS]));

    /// Links `page` at the head of its bin's list. Under the lock.
    unsafe fn list_push(page: *mut Page) {
        // SAFETY: the caller holds the lock; `page` is a live page.
        unsafe {
            let head = &mut (*PARTIAL.0.get())[(*page).bin as usize];
            (*page).prev = std::ptr::null_mut();
            (*page).next = *head;
            if !(*head).is_null() {
                (**head).prev = page;
            }
            *head = page;
            (*page).listed = true;
        }
    }

    /// Unlinks `page` from its bin's list. Under the lock.
    unsafe fn list_remove(page: *mut Page) {
        // SAFETY: the caller holds the lock; `page` is a listed page.
        unsafe {
            let head = &mut (*PARTIAL.0.get())[(*page).bin as usize];
            if (*page).prev.is_null() {
                *head = (*page).next;
            } else {
                (*(*page).prev).next = (*page).next;
            }
            if !(*page).next.is_null() {
                (*(*page).next).prev = (*page).prev;
            }
            (*page).listed = false;
        }
    }

    fn page_full(page: *const Page) -> bool {
        // SAFETY: a live page.
        unsafe { (*page).free.is_null() && (*page).bump as usize + (*page).bin as usize * 8 > PAGE }
    }

    /// A block of `bin` from a page with room, or a new page. Under the lock.
    unsafe fn slab_alloc(mspace: SceClibMspace, bin: usize) -> *mut u8 {
        // SAFETY: the caller holds the lock; pages are this module's.
        unsafe {
            let mut page = (*PARTIAL.0.get())[bin];
            if page.is_null() {
                page = page_take(mspace);
                if page.is_null() {
                    return std::ptr::null_mut();
                }
                let chunk = (*page).chunk;
                page.write(Page {
                    free: std::ptr::null_mut(),
                    chunk,
                    next: std::ptr::null_mut(),
                    prev: std::ptr::null_mut(),
                    bump: FIRST as u16,
                    used: 0,
                    bin: bin as u16,
                    listed: false,
                });
                list_push(page);
            }
            let block = if (*page).free.is_null() {
                let block = page.cast::<u8>().add((*page).bump as usize);
                (*page).bump += (bin * 8) as u16;
                block
            } else {
                let block = (*page).free;
                (*page).free = *block.cast::<*mut u8>();
                block
            };
            (*page).used += 1;
            if page_full(page) {
                list_remove(page);
            }
            block
        }
    }

    /// `block` back to its page; an empty page back to the mspace unless it is its bin's only
    /// one. Under the lock.
    unsafe fn slab_free(mspace: SceClibMspace, block: *mut u8) {
        // SAFETY: the caller holds the lock; `block` is a live slab block.
        unsafe {
            let page = (block as usize & !(PAGE - 1)) as *mut Page;
            *block.cast::<*mut u8>() = (*page).free;
            (*page).free = block;
            (*page).used -= 1;
            if !(*page).listed {
                list_push(page);
            }
            if (*page).used == 0 && !((*page).prev.is_null() && (*page).next.is_null()) {
                list_remove(page);
                page_give(mspace, page);
            }
        }
    }

    /// The calling thread's cache, made on its first small allocation; null without the key or
    /// room for it (the caller then takes the lock).
    fn cache() -> *mut Cache {
        let key = KEY.load(Relaxed) as *mut c_void;
        if key.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: a key made at start; its value is only ever this thread's cache.
        let cache = unsafe { pthread_getspecific(key) }.cast::<Cache>();
        if !cache.is_null() {
            return cache;
        }
        // SAFETY: a zeroed block of the cache's size from the mspace: null heads, zero counts.
        let cache =
            locked(|mspace| unsafe { sceClibMspaceCalloc(mspace, 1, size_of::<Cache>() as u32) })
                .cast::<Cache>();
        // SAFETY: as above.
        if !cache.is_null() && unsafe { pthread_setspecific(key, cache.cast()) } != 0 {
            // SAFETY: the block just made, not handed out.
            locked(|mspace| unsafe { sceClibMspaceFree(mspace, cache.cast()) });
            return std::ptr::null_mut();
        }
        cache
    }

    /// The key's destructor: a thread's cached blocks, and the cache, back to the mspace.
    unsafe extern "C" fn cache_done(cache: *mut c_void) {
        let cache = cache.cast::<Cache>();
        if cache.is_null() {
            return;
        }
        locked(|mspace| {
            // SAFETY: the ending thread's own cache; every listed block is the mspace's.
            unsafe {
                for bin in 0..BINS {
                    let mut block = (*cache).heads[bin];
                    while !block.is_null() {
                        let next = *block.cast::<*mut u8>();
                        slab_free(mspace, block);
                        block = next;
                    }
                }
                sceClibMspaceFree(mspace, cache.cast());
            }
        });
    }

    /// A block from the arena, or null when it has no room (or there is no arena).
    pub(super) fn alloc(layout: std::alloc::Layout) -> *mut u8 {
        if !ready() {
            return std::ptr::null_mut();
        }
        let size = layout.size().max(1);
        if size <= SMALL && layout.align() <= MSPACE_ALIGN {
            let cache = cache();
            if !cache.is_null() {
                let bin = bin_for_request(size);
                // SAFETY: this thread's own cache; listed blocks are free and hold `8 * bin`.
                unsafe {
                    let head = (*cache).heads[bin];
                    if !head.is_null() {
                        (*cache).heads[bin] = *head.cast::<*mut u8>();
                        (*cache).counts[bin] -= 1;
                        counted(layout.size());
                        return head;
                    }
                    // Empty: a batch of the bin's size under one lock, the first one for this
                    // request.
                    let batch = (capacity(bin) as usize / 2).clamp(1, BATCH);
                    let mut first: *mut u8 = std::ptr::null_mut();
                    locked(|mspace| {
                        for _ in 0..batch {
                            let block = slab_alloc(mspace, bin);
                            if block.is_null() {
                                break;
                            }
                            if first.is_null() {
                                first = block;
                            } else {
                                *block.cast::<*mut u8>() = (*cache).heads[bin];
                                (*cache).heads[bin] = block;
                                (*cache).counts[bin] += 1;
                            }
                        }
                    });
                    if !first.is_null() {
                        counted(layout.size());
                        return first;
                    }
                    return std::ptr::null_mut();
                }
            }
            // No cache (no key, or no room for one): one block of the bin.
            let bin = bin_for_request(size);
            // SAFETY: under the lock.
            let ptr = locked(|mspace| unsafe { slab_alloc(mspace, bin) });
            if !ptr.is_null() {
                counted(layout.size());
            }
            return ptr;
        }
        let ptr = locked(|mspace| {
            // SAFETY: the mspace is valid; sizes and alignments come from a valid layout.
            unsafe {
                if layout.align() <= MSPACE_ALIGN {
                    sceClibMspaceMalloc(mspace, size as u32)
                } else {
                    sceClibMspaceMemalign(mspace, layout.align() as u32, size as u32)
                }
            }
        });
        if !ptr.is_null() {
            counted(layout.size());
        }
        ptr.cast()
    }

    /// Frees `ptr` when the arena holds it; false when it is newlib's.
    pub(super) fn free(ptr: *mut u8, layout: std::alloc::Layout) -> bool {
        if in_spill(ptr) {
            USED.fetch_sub(layout.size(), Relaxed);
            let spill = SPILL.load(Acquire) as SceClibMspace;
            // SAFETY: the spill mspace's own block (it serves no slab), under the lock.
            locked(|_| unsafe {
                sceClibMspaceFree(spill, ptr.cast());
                SPILL_LIVE.fetch_sub(1, Relaxed);
            });
            return true;
        }
        if !in_arena(ptr) {
            return false;
        }
        USED.fetch_sub(layout.size(), Relaxed);
        if layout.size() <= SMALL && layout.align() <= MSPACE_ALIGN {
            let cache = cache();
            if !cache.is_null() {
                // Asked for at this bin's size when it was made.
                let bin = bin_for_request(layout.size());
                // SAFETY: this thread's own cache; `ptr` is free from now on, at least 8 bytes.
                unsafe {
                    if (*cache).counts[bin] < capacity(bin) {
                        *ptr.cast::<*mut u8>() = (*cache).heads[bin];
                        (*cache).heads[bin] = ptr;
                        (*cache).counts[bin] += 1;
                        return true;
                    }
                    // Full: this block and half the bin go back under one lock.
                    let drain = (*cache).counts[bin] / 2;
                    locked(|mspace| {
                        slab_free(mspace, ptr);
                        for _ in 0..drain {
                            let block = (*cache).heads[bin];
                            (*cache).heads[bin] = *block.cast::<*mut u8>();
                            (*cache).counts[bin] -= 1;
                            slab_free(mspace, block);
                        }
                    });
                    return true;
                }
            }
        }
        let small = layout.size() <= SMALL && layout.align() <= MSPACE_ALIGN;
        // SAFETY: a slab block when small, else the mspace's own; under the lock.
        locked(|mspace| unsafe {
            if small {
                slab_free(mspace, ptr);
            } else {
                sceClibMspaceFree(mspace, ptr.cast());
            }
        });
        true
    }

    pub(super) fn fell_back() {
        FALLBACKS.fetch_add(1, Relaxed);
    }

    /// A line formatted on the stack: writing about a failed allocation can't allocate.
    struct Line {
        bytes: [u8; 256],
        len: usize,
    }

    impl std::fmt::Write for Line {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let n = s.len().min(self.bytes.len() - self.len);
            self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
            self.len += n;
            Ok(())
        }
    }

    /// Appends why the game is about to stop to the startup trace (`horizon_threads::startup_trace`'s
    /// file), with the kernel's file calls: newlib's would allocate.
    pub(super) fn report_failure(layout: std::alloc::Layout) {
        use std::fmt::Write as _;
        let mut line = Line {
            bytes: [0; 256],
            len: 0,
        };
        let stats = stats();
        let _ = writeln!(
            line,
            "out of memory in step {:?}: {} bytes (align {}) refused; arena {} of {} MiB used (heap {} MiB, peak {} MiB, spill {} MiB), {} overflowed to the C heap",
            super::current_step(),
            layout.size(),
            layout.align(),
            stats.used_bytes >> 20,
            stats.arena_bytes >> 20,
            stats.mspace_in_use >> 20,
            stats.peak_bytes >> 20,
            stats.spill_bytes >> 20,
            stats.fallbacks,
        );
        // SAFETY: appends `line.len` bytes from the stack buffer to the trace file.
        unsafe {
            let fd = sceIoOpen(
                c"ux0:/data/horizon/startup.log".as_ptr(),
                (SCE_O_WRONLY | SCE_O_CREAT | SCE_O_APPEND) as c_int,
                0o666,
            );
            if fd >= 0 {
                sceIoWrite(fd, line.bytes.as_ptr().cast(), line.len as u32);
                sceIoClose(fd);
            }
        }
    }

    fn mspace_in_use() -> usize {
        let mspace = MSPACE.load(Acquire) as SceClibMspace;
        if mspace.is_null() {
            return 0;
        }
        let mut stats = SceClibMspaceStats {
            capacity: 0,
            unk: 0,
            peak_in_use: 0,
            current_in_use: 0,
        };
        // SAFETY: the mspace is valid; `stats` is sized for the call.
        unsafe { sceClibMspaceMallocStatsFast(mspace, &mut stats) };
        stats.current_in_use as usize
    }

    pub fn stats() -> ArenaStats {
        ArenaStats {
            grow_result: GROW.load(Relaxed),
            grown_bytes: GROWN.load(Relaxed),
            arena_bytes: SIZE.load(Relaxed) as u32,
            used_bytes: USED.load(Relaxed),
            peak_bytes: PEAK.load(Relaxed),
            fallbacks: FALLBACKS.load(Relaxed),
            contended: CONTENDED.load(Relaxed),
            waited_us: WAITED_US.load(Relaxed),
            mspace_in_use: mspace_in_use(),
            spill_bytes: SPILL_SIZE.load(Relaxed) as u32,
        }
    }
}

#[cfg(target_os = "vita")]
// SAFETY: blocks come from the arena or, failing that, newlib's heap, and each is freed by the one
// that owns its address; realloc copies at most the smaller size.
unsafe impl GlobalAlloc for MiMalloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = imp::alloc(layout);
        if !ptr.is_null() {
            return ptr;
        }
        let ptr = imp::spill_alloc(layout);
        if !ptr.is_null() {
            return ptr;
        }
        imp::fell_back();
        // SAFETY: the caller's layout, passed on.
        let ptr = unsafe { System.alloc(layout) };
        if ptr.is_null() {
            imp::report_failure(layout);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if !imp::free(ptr, layout) {
            // SAFETY: not the arena's, so newlib's (`alloc` returns nothing else).
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees `new_size` with `layout.align()` is a valid layout.
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        // SAFETY: as `GlobalAlloc::alloc`.
        let new = unsafe { self.alloc(new_layout) };
        if !new.is_null() {
            // SAFETY: both blocks hold at least the smaller size; they don't overlap.
            unsafe {
                std::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
        }
        new
    }
}
