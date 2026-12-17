//! Scheduling hints for the game's threads and its allocator: the few OS calls
//! that the other crates, which forbid unsafe code, can't make themselves.

#![cfg_attr(target_os = "vita", feature(thread_spawn_hook))]

// The PS Vita stand-ins under mimalloc's names, so the code below reads the same on every target.
#[cfg(target_os = "vita")]
extern crate horizon_vita_mimalloc as mimalloc;
#[cfg(target_os = "vita")]
extern crate horizon_vita_mimalloc_sys as libmimalloc_sys;

pub mod alloc_count;
#[cfg(feature = "test-allocation-probe")]
pub mod allocation_probe;
pub mod allocator_stats;
/// The game window's boot screen, before wgpu's first frame paints over it.
#[cfg(target_os = "windows")]
pub mod boot_paint;
pub mod callgrind;
#[cfg(target_os = "macos")]
pub mod file_acl;
#[cfg(windows)]
pub mod file_publish;
pub mod heap_census;
#[cfg(target_os = "linux")]
pub mod heap_sample;
pub mod jobs;
#[cfg(windows)]
pub mod process_job;
pub mod process_memory;
#[cfg(target_os = "linux")]
pub mod profile;
#[cfg(target_os = "linux")]
pub mod sampler;
pub mod server_core;
pub mod sizing;
pub mod stack_dump;
/// Alt+Space and a bare Alt never open the window's system menu, as in GLFW.
#[cfg(target_os = "windows")]
pub mod system_menu;
#[cfg(feature = "test-game-dir")]
pub mod test_game_dir;
pub mod unwind;
#[cfg(target_os = "vita")]
pub mod vita_audio;
#[cfg(target_os = "vita")]
mod vita_posix;
#[cfg(target_os = "vita")]
pub mod vita_folder;
#[cfg(target_os = "vita")]
pub mod vita_threads;
pub mod work;

use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};

/// The worker threads the machine offers this process: `available_parallelism`'s
/// answer (its share of the cores — CPU affinity, a container's quota), resolved
/// once, since it doesn't change under a run and asking again on a later path
/// can only disagree with the pools already started. `HORIZON_WORKER_THREADS`
/// sets it instead, to cap every pool on a machine whose OS reports more cores
/// than a run should take; a value that isn't a positive number is ignored.
/// Each pool keeps its own share of the count (the streaming pool all but one,
/// far decoration a third of it).
pub fn worker_count() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        parse_worker_count(std::env::var("HORIZON_WORKER_THREADS").ok())
            .unwrap_or_else(|| available_parallelism().map_or(1, |n| n.get()))
    })
}

/// The CPUs this process may use, for sizing a pool: `std::thread::available_parallelism`,
/// except while the server thread holds a core of its own ([`server_core`]), when the calling
/// thread's own mask is narrower than the process's (the server thread's is that core alone,
/// the threads moved off it have the rest): then the whole set the reservation was taken from.
pub fn available_parallelism() -> std::io::Result<std::num::NonZeroUsize> {
    server_core::whole_set().map_or_else(machine_parallelism, Ok)
}

/// `std::thread::available_parallelism`, except on the PS Vita, whose cores std can't count (it
/// answers an error, and every pool ran one worker).
fn machine_parallelism() -> std::io::Result<std::num::NonZeroUsize> {
    #[cfg(target_os = "vita")]
    return Ok(vita_cpu::WORKERS);
    #[cfg(not(target_os = "vita"))]
    std::thread::available_parallelism()
}

/// `HORIZON_SERIAL_TICK=all`: every [`par_chunks_mut`] keeps its chunks on the
/// calling thread, in order — the serial reference a parallel phase of the
/// tick is checked against, tick by tick (#8158).
pub fn serial_tick_all() -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    *ALL.get_or_init(|| {
        std::env::var("HORIZON_SERIAL_TICK").is_ok_and(|v| v.eq_ignore_ascii_case("all"))
    })
}

/// Runs `f` over `items` in chunks of `chunk`, in place. Helper threads take
/// the next chunk as they finish one under a scope, the calling thread working
/// too; a helper the system refuses to start leaves its chunks to the others,
/// and the calling thread does all of it at worst (the region writer's
/// `share_out` shape). A chunk runs on whatever thread takes it, so `f` must
/// not depend on the order; nothing is shared out while one chunk is the
/// whole slice, or while [`serial_tick_all`] holds the tick serial. The
/// thread-locals the tick relies on do not follow a helper: set them in `f`,
/// as `block_contact::in_level` wraps a level's own.
pub fn par_chunks_mut<T: Send>(items: &mut [T], chunk: usize, f: impl Fn(&mut [T]) + Send + Sync) {
    par_chunks_mut_with(items, chunk, f, !serial_tick_all());
}

/// [`par_chunks_mut`] with whether the work is shared out (its test).
pub fn par_chunks_mut_with<T: Send>(
    items: &mut [T],
    chunk: usize,
    f: impl Fn(&mut [T]) + Send + Sync,
    parallel: bool,
) {
    let chunk = chunk.max(1);
    let count = items.len().div_ceil(chunk);
    if !parallel || count < 2 {
        for slice in items.chunks_mut(chunk) {
            f(slice);
        }
        return;
    }
    // A helper takes a chunk whole, so no thread sees another's half of one;
    // the lock is only held while a chunk is taken, never while it runs.
    let pending: std::sync::Mutex<Vec<&mut [T]>> =
        std::sync::Mutex::new(items.chunks_mut(chunk).collect());
    let work = || {
        while let Some(slice) = pending.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            f(slice);
        }
    };
    std::thread::scope(|scope| {
        let helpers = worker_count().saturating_sub(1).clamp(1, count - 1);
        let threads: Vec<_> = (0..helpers)
            .filter_map(|_| {
                horizon_guest_stack::builder()
                    .spawn_scoped(scope, || {
                        server_core::leave_reserved();
                        work()
                    })
                    .ok()
            })
            .collect();
        work();
        for t in threads {
            t.join().unwrap_or_else(|e| std::panic::resume_unwind(e));
        }
    });
}

#[cfg(test)]
mod par_chunks_tests {
    use super::par_chunks_mut_with;

    /// Every item is visited exactly once, in parallel and on the caller
    /// alone: each adds one to itself, whatever thread its chunk ran on.
    #[test]
    fn every_item_runs_once_shared_out_or_not() {
        for parallel in [true, false] {
            let mut items: Vec<usize> = (0..10_000).collect();
            par_chunks_mut_with(
                &mut items,
                16,
                |chunk| {
                    for i in chunk {
                        *i += 1;
                    }
                },
                parallel,
            );
            assert_eq!(items, (1..=10_000).collect::<Vec<_>>(), "{parallel}");
        }
    }

    /// A slice one chunk long never starts a helper, whichever way it is
    /// asked for.
    #[test]
    fn one_chunk_stays_whole() {
        let mut items = vec![0usize; 3];
        par_chunks_mut_with(
            &mut items,
            16,
            |chunk| {
                assert_eq!(chunk.len(), 3);
                for i in chunk {
                    *i = 7;
                }
            },
            true,
        );
        assert_eq!(items, vec![7, 7, 7]);
    }
}

/// The chunk worker pool's automatic size (`jobs::default_threads`, Graphics > Worker
/// threads on Auto): every core but one, as vanilla's `Util.maxAllowedExecutorThreads`,
/// counting on Apple silicon only its performance cores. Its efficiency cores are slower,
/// and workers there kept the render and server threads waiting for a performance core: on
/// a base M4 (4 performance and 6 efficiency cores) a fast flight's p99 frame went from
/// 20 ms with 9 workers to 7 ms with 3 (#11294).
pub fn default_workers() -> usize {
    workers_for(worker_count(), performance_cores)
}

/// The cores this process has for its pools: [`worker_count`]'s share, narrowed to
/// the performance cores where the machine tells them apart (its efficiency cores
/// don't carry a worker, see [`default_workers`]).
pub(crate) fn usable_cores() -> usize {
    usable_cores_for(worker_count(), performance_cores)
}

/// [`usable_cores`] for `cores` cores, of which `performance` (asked only here, the
/// sysctl) are performance cores where the machine tells them apart (`None` elsewhere).
fn usable_cores_for(cores: usize, performance: impl FnOnce() -> Option<usize>) -> usize {
    let fast = performance().filter(|&n| n > 0).unwrap_or(cores);
    cores.min(fast)
}

/// [`default_workers`] for `cores` cores, of which `performance` (asked only here, the
/// sysctl) are performance cores where the machine tells them apart (`None` elsewhere):
/// one less than the smaller count, at least 1.
fn workers_for(cores: usize, performance: impl FnOnce() -> Option<usize>) -> usize {
    usable_cores_for(cores, performance)
        .saturating_sub(1)
        .max(1)
}

/// The machine's performance cores:
/// - on Apple silicon via `hw.perflevel0.physicalcpu`
/// - on Linux by comparing max frequencies in `/sys/devices/system/cpu/cpu*/cpufreq/cpuinfo_max_freq`
///   (Intel Alder Lake, Raptor Lake, Meteor Lake, big.LITTLE ARM)
#[cfg(target_vendor = "apple")]
fn performance_cores() -> Option<usize> {
    let mut count: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: a NUL-terminated name; `count` and `size` are live locals of the size passed.
    let read = unsafe {
        libc::sysctlbyname(
            c"hw.perflevel0.physicalcpu".as_ptr(),
            (&raw mut count).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (read == 0 && count > 0).then_some(count as usize)
}

#[cfg(target_os = "linux")]
fn performance_cores() -> Option<usize> {
    // Read max frequencies across CPUs from sysfs
    let mut max_freq = 0u64;
    let mut freqs = Vec::new();
    let mut cpu_idx = 0;
    loop {
        let path = format!("/sys/devices/system/cpu/cpu{cpu_idx}/cpufreq/cpuinfo_max_freq");
        match std::fs::read_to_string(path) {
            Ok(content) => {
                if let Ok(freq) = content.trim().parse::<u64>() {
                    max_freq = max_freq.max(freq);
                    freqs.push(freq);
                }
                cpu_idx += 1;
            }
            Err(_) => break,
        }
    }

    if freqs.is_empty() {
        return None;
    }

    // Check if there is frequency disparity indicating asymmetric cores (hybrid architecture)
    let min_freq = *freqs.iter().min()?;
    if min_freq < max_freq {
        // Count performance cores (within 5% of max frequency)
        let threshold = max_freq.saturating_sub(max_freq / 20);
        let p_threads = freqs.iter().filter(|&&f| f >= threshold).count();
        if p_threads > 0 && p_threads < freqs.len() {
            return Some(p_threads);
        }
    }
    None
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
fn performance_cores() -> Option<usize> {
    None
}

/// `Some(n)` when `value` names a positive count (`" 4 "` counts; `"0"`,
/// `"lots"`, a missing variable don't).
fn parse_worker_count(value: Option<String>) -> Option<usize> {
    value?.trim().parse().ok().filter(|&n| n > 0)
}

/// `true` only for `1` (`" 1 "` counts): `HORIZON_DECODER_PRIORITY` off where
/// a run doesn't ask for it, and off for a value someone mistyped.
fn parse_decoder_priority(value: Option<String>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Ask the OS to run the calling thread ahead of the process's other
/// threads, as vanilla's `MinecraftServer.spin` does for its server thread
/// (`Thread.setPriority(8)` when there are more than four processors), so
/// world generation and chunk encoding on every other core don't hold a tick
/// back (the client asks the same for its render thread, so they don't hold
/// a frame back either): user-interactive quality of service on macOS,
/// above-normal priority on Windows. Nothing elsewhere: Linux lets an
/// unprivileged thread lower its priority but not raise it (and the JVM
/// leaves it there too). Whether the OS took it.
pub fn favour_current() -> bool {
    // The PS Vita's four cores are shared by the render and server threads and every pool, all at
    // one priority unless raised: a frame or a tick waited behind generation.
    if cfg!(target_os = "vita") {
        return favour();
    }
    if available_parallelism().map_or(1, |n| n.get()) <= 4 {
        return false;
    }
    favour()
}

/// Called by the thread that feeds the sound output. On the PS Vita it goes ahead of the render
/// and server threads too: it has no spare buffer, so any wait longer than one (21 ms) is a click.
/// Elsewhere it is [`favour_current`].
pub fn audio_current() -> bool {
    #[cfg(target_os = "vita")]
    return vita_priority::set(vita_priority::AUDIO);
    #[cfg(not(target_os = "vita"))]
    favour_current()
}

#[cfg(target_vendor = "apple")]
fn favour() -> bool {
    // SAFETY: sets the calling thread's own QoS class; no pointers.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0) == 0
    }
}

#[cfg(windows)]
fn favour() -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    // SAFETY: GetCurrentThread's pseudo handle needs no closing.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) != 0 }
}

#[cfg(target_os = "vita")]
fn favour() -> bool {
    vita_priority::set(vita_priority::FAVOURED)
}

#[cfg(not(any(target_vendor = "apple", windows, target_os = "vita")))]
fn favour() -> bool {
    false
}

/// Called by a chunk decoder thread as it starts (the `ChunkDecoder` worker,
/// up to four): the calling thread stays at the ordinary priority, below the
/// one that ticks and draws a frame, as a decoder should. `HORIZON_DECODER_PRIORITY=1`
/// gives the old raise back for an A/B run ([`favour_current`]); a value read
/// once, like [`worker_count`]. Whether the OS took a raise it still asked for.
pub fn chunk_decoder_current() -> bool {
    static SWITCH: OnceLock<bool> = OnceLock::new();
    let asked = *SWITCH
        .get_or_init(|| parse_decoder_priority(std::env::var("HORIZON_DECODER_PRIORITY").ok()));
    asked && favour_current()
}

/// The CPU time the calling thread has used, where only an OS call gives it
/// precisely. Windows counts it exactly only in cycles of the time-stamp
/// counter (`QueryThreadCycleTime`; `GetThreadTimes` moves in scheduler ticks
/// of ~15.6 ms), so the counter's rate is measured once against the wall
/// clock and cycles convert to time. `None` elsewhere: unix callers read
/// `CLOCK_THREAD_CPUTIME_ID` themselves.
#[cfg(all(windows, target_arch = "x86_64"))]
pub fn thread_cpu() -> Option<std::time::Duration> {
    use std::{
        sync::OnceLock,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::System::{
        Threading::GetCurrentThread, WindowsProgramming::QueryThreadCycleTime,
    };
    // Time-stamp counter cycles per nanosecond.
    static RATE: OnceLock<f64> = OnceLock::new();
    let rate = *RATE.get_or_init(|| {
        // SAFETY: RDTSC has no preconditions on x86_64.
        let tsc = || unsafe { core::arch::x86_64::_rdtsc() };
        let (wall, start) = (Instant::now(), tsc());
        std::thread::sleep(Duration::from_millis(20));
        (tsc() - start) as f64 / wall.elapsed().as_nanos() as f64
    });
    let mut cycles = 0;
    // SAFETY: GetCurrentThread's pseudo handle needs no closing; a valid out pointer.
    if unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) } == 0 {
        return None;
    }
    Some(Duration::from_nanos((cycles as f64 / rate) as u64))
}

/// The PS Vita: the thread's run clock (`SceKernelThreadInfo::runClocks`, microseconds).
#[cfg(target_os = "vita")]
pub fn thread_cpu() -> Option<std::time::Duration> {
    use vitasdk_sys::{SceKernelThreadInfo, sceKernelGetThreadId, sceKernelGetThreadInfo};
    // SAFETY: a zeroed info with its size set, filled by the kernel for the calling thread.
    unsafe {
        let mut info: SceKernelThreadInfo = std::mem::zeroed();
        info.size = size_of::<SceKernelThreadInfo>() as u32;
        if sceKernelGetThreadInfo(sceKernelGetThreadId(), &mut info) < 0 {
            return None;
        }
        // Vita3K keeps no run clock (0): no CPU time there.
        (info.runClocks > 0).then(|| std::time::Duration::from_micros(info.runClocks))
    }
}

#[cfg(not(any(all(windows, target_arch = "x86_64"), target_os = "vita")))]
pub fn thread_cpu() -> Option<std::time::Duration> {
    None
}

/// Clones the file or the whole folder `from` as `to`, which must not exist, in one call
/// that shares the data (APFS `clonefile`, folders included). `Unsupported` where there is
/// no such call: the caller copies the files itself.
pub fn clone_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = |p: &std::path::Path| {
            std::ffi::CString::new(p.as_os_str().as_bytes())
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
        };
        let (from, to) = (path(from)?, path(to)?);
        // SAFETY: both paths are NUL-terminated strings that outlive the call.
        if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Ok(());
        }
        Err(std::io::Error::last_os_error())
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = (from, to);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Set once as the game starts, before its helper threads do: they then go
/// behind the server thread and the render thread (`behind_server`).
static HELPERS_BEHIND: AtomicBool = AtomicBool::new(false);

/// How many nice levels a helper thread goes below the process on Linux and Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
const BEHIND: i32 = 10;

/// From now on, the helper threads that call `behind_server` as they start
/// go behind the server thread (a dedicated server's or single player's)
/// and the render thread. Call it before they start.
pub fn put_helpers_behind() {
    HELPERS_BEHIND.store(true, Ordering::Relaxed);
}

/// Called by a helper thread as it starts (world generation, lighting and
/// meshing, a connection's packet writer): work no tick or frame waits for.
/// Once `put_helpers_behind` was called, on Linux and Android, where the server and
/// render threads can't be raised (`favour_current`), the helper lowers
/// itself instead, which an unprivileged thread may: 10 nice levels below
/// the process, or, where nice runs out (a game started under nice 10 or
/// more), the idle class, which runs the thread only when no ordinary thread
/// wants its core. A tick or a frame then gets a core when it starts instead
/// of waiting behind them. Nothing elsewhere. Whether the OS took it.
pub fn behind_server() -> bool {
    // Avoid the server core when this thread's existing selection permits it.
    server_core::leave_reserved();
    HELPERS_BEHIND.load(Ordering::Relaxed) && behind()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn idle_sched_param() -> libc::sched_param {
    // SAFETY: `sched_param` is a plain C struct; zero-init also covers musl's extra fields.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    param.sched_priority = 0;
    param
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn behind() -> bool {
    // SAFETY: these read and set the calling thread's own nice value or
    // policy (who 0, pid 0 is the calling thread on Linux and Android); `param` lives
    // across the call.
    unsafe {
        let nice = libc::getpriority(libc::PRIO_PROCESS as _, 0);
        if nice + BEHIND <= 19 {
            libc::setpriority(libc::PRIO_PROCESS as _, 0, nice + BEHIND) == 0
        } else {
            let param = idle_sched_param();
            libc::sched_setscheduler(0, libc::SCHED_IDLE, &param) == 0
        }
    }
}

#[cfg(target_os = "vita")]
fn behind() -> bool {
    vita_priority::set(vita_priority::BEHIND)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "vita")))]
fn behind() -> bool {
    false
}

/// Called by a far terrain thread as it starts (sampling, meshing and decorating
/// distant tiles): work the near chunks, the ticks and the frames must never
/// wait behind. On Linux and Android that is `behind_server`. On macOS and
/// Windows, where `behind_server` changes nothing, the thread lowers itself one
/// step: utility quality of service on macOS (background would throttle it to a
/// crawl on battery) and below-normal priority on Windows, so the helpers that
/// mesh and light the chunks around the player go first. Whether the OS took it.
pub fn far_terrain_current() -> bool {
    far()
}

#[cfg(not(any(target_vendor = "apple", windows)))]
fn far() -> bool {
    behind_server()
}

#[cfg(target_vendor = "apple")]
fn far() -> bool {
    // SAFETY: sets the calling thread's own QoS class; no pointers.
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) == 0 }
}

#[cfg(windows)]
fn far() -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: GetCurrentThread's pseudo handle needs no closing.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) != 0 }
}

/// For a far terrain thread that `far_terrain_current` lowered: behind the
/// near terrain while it loads (`behind`), and back to the default once it
/// is in. Kept at utility quality of service for good, macOS ran the far
/// terrain on the efficiency cores long after the near chunks were in, and
/// it took minutes to settle. On Linux and Android an unprivileged thread
/// can't raise its priority again: it stays behind (`behind_server`), as it
/// always has there, and this changes nothing. On Windows it stays below
/// normal for good too: back at normal, the far threads stood level with the
/// game's other helpers and the rest of the desktop, the suspected cause of a
/// world entry freezing a 16-thread PC (#19952). Whether the OS took it.
#[cfg(target_vendor = "apple")]
pub fn far_terrain_behind(behind: bool) -> bool {
    // Both set the class outright: calling again is harmless.
    if behind { far() } else { far_back() }
}

#[cfg(not(target_vendor = "apple"))]
pub fn far_terrain_behind(_behind: bool) -> bool {
    false
}

#[cfg(target_vendor = "apple")]
fn far_back() -> bool {
    // SAFETY: sets the calling thread's own QoS class; no pointers.
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_DEFAULT, 0) == 0 }
}

/// Run the calling thread only on a core nothing else wants: work that may
/// take seconds and that nothing waits for yet (the stronghold rings while a
/// world opens). The idle class on Linux, background quality of service on
/// macOS, idle priority on Windows. Whether the OS took it.
pub fn idle_current() -> bool {
    idle()
}

#[cfg(target_os = "linux")]
fn idle() -> bool {
    let param = idle_sched_param();
    // SAFETY: sets the calling thread's own policy (pid 0); `param` lives
    // across the call.
    unsafe { libc::sched_setscheduler(0, libc::SCHED_IDLE, &param) == 0 }
}

#[cfg(target_vendor = "apple")]
fn idle() -> bool {
    // SAFETY: sets the calling thread's own QoS class; no pointers.
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0) == 0 }
}

#[cfg(windows)]
fn idle() -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE,
    };
    // SAFETY: GetCurrentThread's pseudo handle needs no closing.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE) != 0 }
}

#[cfg(target_os = "vita")]
fn idle() -> bool {
    vita_priority::set(vita_priority::IDLE)
}

#[cfg(not(any(
    target_os = "linux",
    target_vendor = "apple",
    windows,
    target_os = "vita"
)))]
fn idle() -> bool {
    false
}

/// How many stop requests (Ctrl-C, SIGTERM, SIGHUP) arrived since `catch_stop_signals`.
pub fn stop_requests() -> u32 {
    STOP_REQUESTS.load(std::sync::atomic::Ordering::SeqCst)
}

static STOP_REQUESTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Count stop requests from outside instead of dying on them: vanilla's "Client Shutdown Thread"
/// (`Main.java`) halts the integrated server when the JVM shuts down, and the JVM does that on
/// these signals, so a killed game still saves. The caller's event loop turns the first request
/// into a normal quit; a second one (the save is stuck) ends the process at once.
#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
pub fn catch_stop_signals() {
    extern "C" fn handle(_: libc::c_int) {
        if STOP_REQUESTS.fetch_add(1, Ordering::SeqCst) >= 1 {
            // SAFETY: _exit is async-signal-safe; 130 is the shell's code for a Ctrl-C death.
            unsafe { libc::_exit(130) }
        }
    }
    let handler = handle as extern "C" fn(libc::c_int);
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only touches an atomic and calls _exit, both async-signal-safe.
        unsafe {
            // A signal ignored from the start stays ignored, as the JVM leaves it (`nohup`'s SIGHUP:
            // a server started that way outlives its terminal).
            if libc::signal(signal, handler as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
    }
}

/// Windows and the other systems keep their default: a closed window is a `CloseRequested`.
#[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
pub fn catch_stop_signals() {}

/// The running executable's path. The PS Vita's std can't name it, so there it is the one path
/// every Vita application runs from.
pub fn current_exe() -> std::io::Result<std::path::PathBuf> {
    #[cfg(target_os = "vita")]
    return Ok(std::path::PathBuf::from(VITA_EXECUTABLE));
    #[cfg(not(target_os = "vita"))]
    std::env::current_exe()
}

/// Every PS Vita application's executable; the slash makes `app0:` its parent folder.
#[cfg(target_os = "vita")]
pub const VITA_EXECUTABLE: &str = "app0:/eboot.bin";

/// The game folder on the PS Vita: saves, options, logs and caches, as the working directory holds
/// them elsewhere. Prepared vanilla resources go in its `.local/horizon-client/26.3`.
#[cfg(target_os = "vita")]
pub const VITA_GAME_DIR: &str = "ux0:/data/horizon";

/// On the PS Vita, makes [`VITA_GAME_DIR`] the working directory, creating it if needed: a Vita
/// application starts in its read-only `app0:`. Elsewhere it does nothing: the folder the player
/// starts the game in is the game folder.
///
/// On the Vita it also starts the startup trace ([`startup_trace`]) and a panic hook that writes
/// to it. Calling it again does nothing.
pub fn enter_platform_game_dir() {
    #[cfg(target_os = "vita")]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let entered = std::fs::create_dir_all(VITA_GAME_DIR)
                .and_then(|()| std::env::set_current_dir(VITA_GAME_DIR));
            // A fresh trace per start.
            let _ = std::fs::write(VITA_STARTUP_TRACE, "");
            startup_trace("Horizon starting");
            if let Err(error) = entered {
                startup_trace(&format!(
                    "cannot use {VITA_GAME_DIR} as the game folder: {error}"
                ));
            }
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                startup_trace(&format!("panic: {info}"));
                previous(info);
            }));
            move_vita_resources();
            vita_exit::install();
            startup_trace(&vita_cpu::prepare());
        });
    }
}

/// The PS Vita's CPU: its clocks and the cores the pools spread over.
/// Thread priorities on the PS Vita: a number from 64 (first) to 191 (last), a thread running
/// ahead of any with a larger one. Every thread starts at the main thread's; the render and
/// server threads go [`FAVOURED`] steps from it, the helpers (generation, light, meshing) and
/// idle work behind. Set from the main thread's priority, so asking twice changes nothing.
#[cfg(target_os = "vita")]
mod vita_priority {
    use std::sync::atomic::{AtomicI32, Ordering};
    use vitasdk_sys::{sceKernelChangeThreadPriority, sceKernelGetThreadCurrentPriority};

    pub const FAVOURED: i32 = -16;
    /// The sound output's feeder, ahead of the render and server threads: it works a moment
    /// every 21 ms, and missing one is heard as a click.
    pub const AUDIO: i32 = -24;
    pub const BEHIND: i32 = 16;
    pub const IDLE: i32 = 32;
    /// The main thread's priority, read as the game starts (0: not read yet).
    static BASE: AtomicI32 = AtomicI32::new(0);

    pub fn remember_base() {
        // SAFETY: reads the calling thread's own priority.
        let priority = unsafe { sceKernelGetThreadCurrentPriority() };
        if priority > 0 {
            BASE.store(priority, Ordering::Relaxed);
        }
    }

    /// Moves the calling thread `offset` from the main thread's priority. Whether it took.
    pub fn set(offset: i32) -> bool {
        let base = BASE.load(Ordering::Relaxed);
        if base == 0 {
            return false;
        }
        let priority = (base + offset).clamp(64, 191);
        // SAFETY: changes the calling thread's (0) own priority, within the user range.
        let result = unsafe { sceKernelChangeThreadPriority(0, priority) };
        // The first change of each kind goes to the startup trace, to show the console took it.
        static TRACED: AtomicI32 = AtomicI32::new(0);
        let bit = 1 << (offset.rem_euclid(64) / 8);
        if TRACED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
            crate::startup_trace(&format!(
                "priority {base} {offset:+} -> {priority} for {}: {result:#x}",
                std::thread::current().name().unwrap_or("?")
            ));
        }
        result >= 0
    }
}

#[cfg(target_os = "vita")]
mod vita_cpu {
    use std::num::NonZeroUsize;
    use vitasdk_sys::{
        sceKernelGetThreadCpuAffinityMask, scePowerGetArmClockFrequency,
        scePowerGetGpuClockFrequency, scePowerSetArmClockFrequency, scePowerSetBusClockFrequency,
        scePowerSetGpuClockFrequency, scePowerSetGpuXbarClockFrequency,
    };

    /// The pools' worker count: a game's three user cores. CapUnlocker's fourth is left to the
    /// render and server threads: every thread's stack (2 MiB) is committed system memory, which
    /// went as low as 13 MiB free while a world loaded (2026-11-30).
    pub const WORKERS: NonZeroUsize = NonZeroUsize::new(3).unwrap();
    /// The stock clocks' highest settings, which any game may ask for: an application starts at
    /// 333 MHz CPU. A player's overclock (above these) is kept.
    const CPU_MHZ: i32 = 444;
    const BUS_MHZ: i32 = 222;
    const GPU_MHZ: i32 = 222;
    const GPU_XBAR_MHZ: i32 = 166;

    /// Raises the clocks to the stock maximum where they are lower, and says what it found: the
    /// clocks, the worker count and the cores the main thread and a new one may run on (every user
    /// core, `vita_posix::spread_current`).
    pub fn prepare() -> String {
        // SAFETY: plain power and thread-manager calls with valid frequencies and thread ids
        // (0 is the calling thread).
        unsafe {
            let (cpu, gpu) = (
                scePowerGetArmClockFrequency(),
                scePowerGetGpuClockFrequency(),
            );
            if cpu < CPU_MHZ {
                scePowerSetArmClockFrequency(CPU_MHZ);
                scePowerSetBusClockFrequency(BUS_MHZ);
            }
            if gpu < GPU_MHZ {
                scePowerSetGpuClockFrequency(GPU_MHZ);
                scePowerSetGpuXbarClockFrequency(GPU_XBAR_MHZ);
            }
            crate::vita_posix::spread_current();
            let main = sceKernelGetThreadCpuAffinityMask(0);
            let spawned = std::thread::spawn(|| sceKernelGetThreadCpuAffinityMask(0))
                .join()
                .unwrap_or(-1);
            format!(
                "clocks: CPU {cpu} -> {} MHz, GPU {gpu} -> {} MHz; {WORKERS} workers; \
                 core masks: main {main:#x}, new thread {spawned:#x}",
                scePowerGetArmClockFrequency(),
                scePowerGetGpuClockFrequency(),
            )
        }
    }
}

/// The PS Vita's memory, for the startup trace: newlib's heap (every Rust allocation lives in it)
/// and the system's free main memory beside it.
#[cfg(target_os = "vita")]
mod vita_memory {
    use std::ffi::c_int;

    /// newlib's heap: one block of this many bytes, reserved before `main` (VitaSDK reads this
    /// symbol; its default is 128 MiB). The game's own allocations go to the arena its allocator
    /// grows (`horizon_vita_mimalloc`), so this serves only C code: the shader compiler and the
    /// shader patcher, and the arena's overflow.
    #[unsafe(no_mangle)]
    #[used]
    pub static _newlib_heap_size_user: u32 = HEAP_BYTES;
    // 0.3 MiB used at most on the console once the shaders are cached (2026-11-30); the 16 MiB this
    // gave up went to the thread stacks (`horizon_vita_mimalloc::RESERVE_BYTES`).
    pub const HEAP_BYTES: u32 = 8 * 1024 * 1024;

    #[repr(C)]
    struct MallInfo {
        arena: usize,
        ordblks: usize,
        smblks: usize,
        hblks: usize,
        hblkhd: usize,
        usmblks: usize,
        fsmblks: usize,
        uordblks: usize,
        fordblks: usize,
        keepcost: usize,
    }

    #[repr(C)]
    struct FreeMemory {
        size: c_int,
        user: c_int,
        cdram: c_int,
        phycont: c_int,
    }

    unsafe extern "C" {
        fn mallinfo() -> MallInfo;
        fn sceKernelGetFreeMemorySize(info: *mut FreeMemory) -> c_int;
    }

    pub(super) const MIB: f64 = 1024.0 * 1024.0;

    /// `[heap 81.2 of 128 MiB, system free 20.5 MiB]`.
    pub fn summary() -> String {
        // Keeps the heap size's object file in the link: newlib only names it weakly.
        std::hint::black_box(&_newlib_heap_size_user);
        // SAFETY: newlib's mallinfo takes the heap lock and returns a plain struct.
        let heap = unsafe { mallinfo() };
        let mut free = FreeMemory {
            size: size_of::<FreeMemory>() as c_int,
            user: 0,
            cdram: 0,
            phycont: 0,
        };
        // SAFETY: `free` is sized for the call.
        let system = unsafe { sceKernelGetFreeMemorySize(&mut free) } >= 0;
        let arena = mimalloc::stats();
        format!(
            "[arena {:.1} of {:.0} MiB (heap {:.1}, peak {:.1}, grew {} MiB, last grow 0x{:08X}{}), lock waits {} ({:.1} s), C heap {:.1} of {:.0} MiB{}]",
            arena.used_bytes as f64 / MIB,
            f64::from(arena.arena_bytes) / MIB,
            arena.mspace_in_use as f64 / MIB,
            arena.peak_bytes as f64 / MIB,
            arena.grown_bytes >> 20,
            arena.grow_result as u32,
            match (arena.spill_bytes, arena.fallbacks) {
                (0, 0) => String::new(),
                (spill, 0) => format!(", spill {} MiB", spill >> 20),
                (0, fallbacks) => format!(", {fallbacks} overflowed"),
                (spill, fallbacks) =>
                    format!(", spill {} MiB, {fallbacks} overflowed", spill >> 20),
            },
            arena.contended,
            arena.waited_us as f64 / 1e6,
            heap.uordblks as f64 / MIB,
            f64::from(HEAP_BYTES) / MIB,
            if system {
                format!(
                    ", system free {:.1} MiB, {} threads",
                    free.user as f64 / MIB,
                    super::vita_threads::count()
                )
            } else {
                String::new()
            }
        )
    }
}

/// Ending the process on the PS Vita. VitaSDK's `_exit` frees newlib's whole heap block and only
/// then calls `sceKernelExitProcess`, so a thread still running in between (the log writer, a
/// worker) faults on its next `free`: a crash dump on every quit. An `atexit` handler runs before
/// `_exit`, on every way out (returning from `main`, `std::process::exit`), and ends the process,
/// every thread with it, while the heap is still there.
#[cfg(target_os = "vita")]
mod vita_exit {
    use std::ffi::c_int;

    unsafe extern "C" {
        fn atexit(function: extern "C" fn()) -> c_int;
        fn sceKernelExitProcess(result: c_int) -> c_int;
    }

    extern "C" fn end_process() {
        crate::startup_trace("exiting");
        // SAFETY: ends this process; nothing runs after it.
        unsafe { sceKernelExitProcess(0) };
    }

    pub(super) fn install() {
        // SAFETY: registers a handler that takes no state.
        if unsafe { atexit(end_process) } != 0 {
            crate::startup_trace(
                "atexit refused the exit handler: quitting may leave a crash dump",
            );
        }
    }
}

/// Names the startup step this thread runs until the label is dropped, for the PS Vita's
/// out-of-memory report (which can't allocate to find out). Elsewhere it holds nothing.
#[must_use = "the label ends when this is dropped"]
pub struct StepLabel {
    #[cfg(target_os = "vita")]
    previous: &'static str,
}

/// Labels this thread with `name` (see [`StepLabel`]).
pub fn step_label(name: &'static str) -> StepLabel {
    #[cfg(not(target_os = "vita"))]
    let _ = name;
    StepLabel {
        #[cfg(target_os = "vita")]
        previous: mimalloc::swap_step(name),
    }
}

impl Drop for StepLabel {
    fn drop(&mut self) {
        #[cfg(target_os = "vita")]
        mimalloc::swap_step(self.previous);
    }
}

/// Whether the resource tables load beside each other on several threads (with more than one
/// worker). Not on the PS Vita: loaded together they held 225 of its 243 MiB at once, against 158
/// one after another, and the menu's atlas waited for the others (121 s to the menu against 22 s).
/// Its workers serve world generation and chunks instead.
pub fn loads_in_parallel() -> bool {
    !cfg!(target_os = "vita")
}

/// Whether this build draws the world (terrain, block entities, mobs): not on the PS Vita yet,
/// whose renderer is the 2D overlay only. Without it the game loads the world's tables as a server
/// does and meshes no chunks, which is about 70 MB the Vita doesn't have.
/// `HORIZON_NO_WORLD_RENDER=1` makes a desktop build load the same way, to test that path with
/// `--headless` (a window would draw from tables that aren't there).
pub fn draws_world() -> bool {
    !cfg!(target_os = "vita") && std::env::var_os("HORIZON_NO_WORLD_RENDER").is_none()
}

/// [`std::path::absolute`], also right on the PS Vita ([`horizon_core::platform_path`]).
pub fn absolute(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    horizon_core::platform_path::absolute(path)
}

/// [`std::path::Path::is_absolute`], counting a PS Vita device path as absolute there.
pub fn is_absolute(path: &std::path::Path) -> bool {
    horizon_core::platform_path::is_absolute(path)
}

/// Where the PS Vita keeps the startup trace: nothing the game prints shows on the console, so
/// startup steps, early errors and panics are written here before (and beside) the game's log.
#[cfg(target_os = "vita")]
pub const VITA_STARTUP_TRACE: &str = "ux0:data/horizon/startup.log";

/// Where the PS Vita keeps the prepared game files: `ux0:horizon-mc-data`, at the top of the
/// memory card. The console won't make or open a folder more than 10 levels below `ux0:`
/// (`Invalid argument`, VitaShell too: 0x80010016, 2026-12-15), and the game files hold folders
/// 9 levels deep (vanilla's trade-rebalance data pack; 8 for everything else), so only a folder
/// 1 level down holds them all. Under the game folder's `.local/horizon-client/<version>`, 5
/// levels down as on other systems, the music, villages' and bastions' structures and part of
/// the GUI textures were out of reach. The name has no version in it, so it stays the same folder
/// across versions (the transfers replace what changed, by each file's size and SHA-256).
pub fn vita_resources_dir() -> std::path::PathBuf {
    std::path::PathBuf::from("ux0:horizon-mc-data")
}

/// Moves the game files from where earlier builds kept them to [`vita_resources_dir`]: one
/// rename on the same card, nothing copied. Before 2026-12-15 19:00 they were in
/// `.local/horizon-client/<version>` in the game folder, then for a few builds in
/// `ux0:data/horizon-mc-data`.
#[cfg(target_os = "vita")]
fn move_vita_resources() {
    let new = vita_resources_dir();
    if new.exists() {
        return;
    }
    let earlier = [
        std::path::Path::new(VITA_GAME_DIR)
            .join(".local/horizon-client")
            .join(horizon_core::VANILLA_VERSION),
        std::path::PathBuf::from("ux0:data/horizon-mc-data"),
    ];
    let Some(old) = earlier.iter().find(|old| old.is_dir()) else {
        return;
    };
    match std::fs::rename(old, &new) {
        Ok(()) => startup_trace(&format!(
            "game files moved from {} to {}",
            old.display(),
            new.display()
        )),
        Err(error) => startup_trace(&format!(
            "cannot move the game files from {} to {}: {error}",
            old.display(),
            new.display()
        )),
    }
}

/// The PS Vita's memory in one line, for the log every few seconds: what the arena holds, the
/// mspace's own count (headers, kept blocks and slab pages included; 0 in Vita3K), the most it held
/// since the previous line, and its size (`arena 180.2 MiB (heap 201.0), peak 219.5 since last, of 242`).
#[cfg(target_os = "vita")]
pub fn vita_memory_line() -> String {
    let arena = mimalloc::stats();
    let window = mimalloc::take_window_peak();
    format!(
        "arena {:.1} MiB (heap {:.1}), peak {:.1} since last, of {:.0}{}{}",
        arena.used_bytes as f64 / vita_memory::MIB,
        arena.mspace_in_use as f64 / vita_memory::MIB,
        window as f64 / vita_memory::MIB,
        f64::from(arena.arena_bytes) / vita_memory::MIB,
        if arena.spill_bytes > 0 {
            format!(
                ", spill {} MiB ({} blocks live)",
                arena.spill_bytes >> 20,
                mimalloc::spill_live()
            )
        } else {
            String::new()
        },
        if arena.fallbacks > 0 {
            format!(", {} overflowed", arena.fallbacks)
        } else {
            String::new()
        },
    )
}

/// A LiveArea link's parameter (`<target>psla:-account</target>` gives `-account`), when the
/// PS Vita delivered one since the last call: the shell sends it as an application event of type
/// 5 (`sceAppUtilReceiveAppEvent`, read with `sceAppUtilAppEventParseLiveArea`), at start or while
/// the application runs, as ONEMenu's and EasyVPK's buttons use it. A `psgm:play?...&param=`
/// target did nothing on the console (2026-12-09).
pub fn vita_take_livearea_param() -> Option<String> {
    #[cfg(target_os = "vita")]
    {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            // SAFETY: plain parameter structs, zeroed as the samples do, alive for the call.
            unsafe {
                let mut init: vitasdk_sys::SceAppUtilInitParam = core::mem::zeroed();
                let mut boot: vitasdk_sys::SceAppUtilBootParam = core::mem::zeroed();
                vitasdk_sys::sceAppUtilInit(&mut init, &mut boot);
            }
        });
        // SAFETY: a plain output struct for the call to fill.
        let mut event: vitasdk_sys::SceAppUtilAppEventParam = unsafe { core::mem::zeroed() };
        // SAFETY: `event` lives for the call.
        if unsafe { vitasdk_sys::sceAppUtilReceiveAppEvent(&mut event) } < 0 || event.type_ != 5 {
            return None;
        }
        // 2048 bytes, as EasyVPK gives the parse.
        let mut buffer = [0 as core::ffi::c_char; 2048];
        // SAFETY: the parse writes a NUL-terminated string within the buffer.
        if unsafe { vitasdk_sys::sceAppUtilAppEventParseLiveArea(&event, buffer.as_mut_ptr()) } < 0
        {
            return None;
        }
        buffer[2047] = 0;
        // SAFETY: NUL-terminated above.
        let text = unsafe { core::ffi::CStr::from_ptr(buffer.as_ptr()) };
        Some(text.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "vita"))]
    None
}

#[cfg(target_os = "vita")]
unsafe extern "C" {
    /// SceLiveArea's frame update, which vitasdk-sys links but doesn't declare: the `<frame>`
    /// elements in `frame_xml` replace the LiveArea's frames of the same id, their images read
    /// from `dirpath_top`.
    fn sceLiveAreaUpdateFrameSync(
        format_ver: *const core::ffi::c_char,
        frame_xml: *const core::ffi::c_char,
        frame_xml_len: core::ffi::c_int,
        dirpath_top: *const core::ffi::c_char,
        flag: u32,
    ) -> core::ffi::c_int;
}

/// Replaces frames of this application's LiveArea with `frame_xml` (`<frame id="...">` elements,
/// the template's form), their images in `dir` (`sceLiveAreaUpdateFrameSync`). The call's
/// result: 0, or the system's negative error; none elsewhere.
pub fn vita_update_livearea(frame_xml: &str, dir: &str) -> Option<i32> {
    #[cfg(target_os = "vita")]
    {
        let (Ok(xml), Ok(dir)) = (
            std::ffi::CString::new(frame_xml),
            std::ffi::CString::new(dir),
        ) else {
            return Some(-1);
        };
        // SAFETY: loads a system module; no pointers.
        unsafe { vitasdk_sys::sceSysmoduleLoadModule(vitasdk_sys::SCE_SYSMODULE_LIVEAREA) };
        // SAFETY: NUL-terminated strings alive for the call, the XML's length without its NUL.
        Some(unsafe {
            sceLiveAreaUpdateFrameSync(
                c"01.00".as_ptr(),
                xml.as_ptr(),
                frame_xml.len() as core::ffi::c_int,
                dir.as_ptr(),
                0,
            )
        })
    }
    #[cfg(not(target_os = "vita"))]
    {
        let _ = (frame_xml, dir);
        None
    }
}

/// Starts the PS Vita's network library with a memory pool of `bytes` (rounded up to 4 KiB),
/// before any socket would start it. newlib starts it on the first socket (`_vita_net_init`) with
/// a pool of 140 KiB, which holds a download to a few KB a second and, once a few stalled
/// connections hold it, leaves nothing for DNS: the account page's 41 MB download ran out of it
/// on the console (2026-12-10). newlib takes a library already started as it is. Returns
/// whether this call started it; nothing elsewhere.
pub fn vita_net_start(bytes: u32) -> bool {
    #[cfg(target_os = "vita")]
    {
        use vitasdk_sys as sys;
        let bytes = bytes.next_multiple_of(4096);
        // SAFETY: plain calls; the pool is a block of `bytes` kept for the process's life (the
        // library keeps using it), and `param` lives for the call.
        unsafe {
            if sys::sceSysmoduleIsLoaded(sys::SCE_SYSMODULE_NET) != 0
                && sys::sceSysmoduleLoadModule(sys::SCE_SYSMODULE_NET) < 0
            {
                return false;
            }
            let uid = sys::sceKernelAllocMemBlock(
                c"horizon_net".as_ptr(),
                sys::SCE_KERNEL_MEMBLOCK_TYPE_USER_RW,
                bytes,
                core::ptr::null_mut(),
            );
            if uid < 0 {
                return false;
            }
            let mut memory = core::ptr::null_mut();
            if sys::sceKernelGetMemBlockBase(uid, &mut memory) < 0 {
                sys::sceKernelFreeMemBlock(uid);
                return false;
            }
            let mut param = sys::SceNetInitParam {
                memory,
                size: bytes as i32,
                flags: 0,
            };
            if sys::sceNetInit(&mut param) < 0 {
                // Started already: its pool stays.
                sys::sceKernelFreeMemBlock(uid);
                return false;
            }
            sys::sceNetCtlInit();
            true
        }
    }
    #[cfg(not(target_os = "vita"))]
    {
        let _ = bytes;
        false
    }
}

/// Whether the PS Vita has an internet connection (`sceNetCtlInetGetState`: connected, with an
/// address); `None` elsewhere or when it can't tell. The network library is started first the
/// way newlib starts it for a socket (`_vita_net_init`), by opening one.
pub fn vita_internet_connected() -> Option<bool> {
    #[cfg(target_os = "vita")]
    {
        drop(std::net::UdpSocket::bind("0.0.0.0:0"));
        let mut state = 0;
        // SAFETY: `state` lives for the call.
        if unsafe { vitasdk_sys::sceNetCtlInetGetState(&mut state) } < 0 {
            return None;
        }
        Some(state == vitasdk_sys::SCE_NETCTL_STATE_CONNECTED as i32)
    }
    #[cfg(not(target_os = "vita"))]
    None
}

/// Keeps the PS Vita awake for a while (`sceKernelPowerTick`): call it every few seconds during a
/// long transfer, which the console's auto-sleep would cut. It counts as the player touching the
/// console, so the screen doesn't dim or go dark either: the progress stays in sight. Nothing
/// elsewhere.
pub fn vita_keep_awake() {
    #[cfg(target_os = "vita")]
    // SAFETY: no pointers.
    unsafe {
        vitasdk_sys::sceKernelPowerTick(vitasdk_sys::SCE_KERNEL_POWER_TICK_DEFAULT);
    }
}

/// This PS Vita's own ID (`sceKernelGetOpenPsId`), to seal data on the card to this console;
/// none elsewhere.
pub fn vita_console_id() -> Option<Vec<u8>> {
    #[cfg(target_os = "vita")]
    {
        // SAFETY: a plain output struct for the call to fill.
        let mut id: vitasdk_sys::SceKernelOpenPsId = unsafe { core::mem::zeroed() };
        // SAFETY: `id` lives for the call.
        if unsafe { vitasdk_sys::sceKernelGetOpenPsId(&mut id) } < 0 {
            return None;
        }
        Some(id.id.iter().map(|&b| b as u8).collect())
    }
    #[cfg(not(target_os = "vita"))]
    None
}

/// Whether the job pool's spare worker ([`jobs::Pool::with_spare`]) may take a job now: on the
/// PS Vita while the arena has [`SPARE_HEADROOM_BYTES`] free by what the game holds, the mspace
/// (what the game holds plus headers, kept blocks and fragmentation) [`SPARE_HEAP_HEADROOM_BYTES`],
/// and it hasn't spilled. A third chunk worker there uses a core the other two leave partly idle,
/// but its buffers and the chunk it holds cost a few MiB the console's arena doesn't always have:
/// exploring, the mspace reached 233 of 242 MiB while the game held 215.
pub fn spare_worker_may_run() -> bool {
    #[cfg(target_os = "vita")]
    {
        let arena = mimalloc::stats();
        let size = arena.arena_bytes as usize;
        // The mspace's count is 0 in Vita3K, which has no such call: the game's count decides there.
        size > 0
            && arena.spill_bytes == 0
            && arena.used_bytes + SPARE_HEADROOM_BYTES < size
            && arena.mspace_in_use + SPARE_HEAP_HEADROOM_BYTES < size
    }
    #[cfg(not(target_os = "vita"))]
    true
}

/// The arena a spare worker leaves free by what the game holds: see [`spare_worker_may_run`].
pub const SPARE_HEADROOM_BYTES: usize = 28 * 1024 * 1024;
/// The arena a spare worker leaves free by the mspace's own count: see [`spare_worker_may_run`].
pub const SPARE_HEAP_HEADROOM_BYTES: usize = 12 * 1024 * 1024;

/// Whether the PS Vita's far terrain may sample its next tile: while the arena has
/// [`FAR_HEADROOM_BYTES`] free by what the game holds, the mspace [`FAR_HEAP_HEADROOM_BYTES`], and
/// no block lives in the spill arena (an empty one stays made until the world closes). A tile
/// keeps 256 cells of 20 bytes and its mesh goes to the game, a few hundred KiB for all of them,
/// not a chunk worker's buffers: under the spare worker's headroom it never sampled at render
/// distance 4 on the console, where the mspace stays near 233 of 241 MiB.
pub fn far_terrain_may_run() -> bool {
    #[cfg(target_os = "vita")]
    {
        let arena = mimalloc::stats();
        let size = arena.arena_bytes as usize;
        // The mspace's count is 0 in Vita3K, which has no such call: the game's count decides there.
        size > 0
            && mimalloc::spill_live() == 0
            && arena.used_bytes + FAR_HEADROOM_BYTES < size
            && arena.mspace_in_use + FAR_HEAP_HEADROOM_BYTES < size
    }
    #[cfg(not(target_os = "vita"))]
    true
}

/// The arena far terrain leaves free by what the game holds: see [`far_terrain_may_run`].
pub const FAR_HEADROOM_BYTES: usize = 12 * 1024 * 1024;
/// The arena far terrain leaves free by the mspace's own count: see [`far_terrain_may_run`].
pub const FAR_HEAP_HEADROOM_BYTES: usize = 4 * 1024 * 1024;

/// Notes a startup step or error. On the PS Vita it is appended to [`VITA_STARTUP_TRACE`], with the
/// seconds since the trace began; elsewhere it does nothing, since the terminal shows stderr.
pub fn startup_trace(line: &str) {
    #[cfg(target_os = "vita")]
    {
        use std::io::Write as _;
        static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let seconds = STARTED
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_secs_f64();
        let line = format!("{line} {}", vita_memory::summary());
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(VITA_STARTUP_TRACE)
        {
            let _ = writeln!(file, "[{seconds:7.3}s] {line}");
        }
    }
    #[cfg(not(target_os = "vita"))]
    let _ = line;
}

/// The game's global allocator (`#[global_allocator]` in `horizon-client`'s library).
/// World generation, meshing and the tick allocate and free small blocks on
/// every worker at once; the system heaps serialise them (Windows' heap was
/// 16% of a chunk's generation time), mimalloc keeps a heap per thread.
/// On Linux it samples allocations while a capture runs (`heap_sample`).
#[cfg(all(target_os = "linux", not(feature = "test-allocation-count")))]
pub type Allocator = heap_sample::SamplingAllocator;
#[cfg(all(not(target_os = "linux"), not(feature = "test-allocation-count")))]
pub type Allocator = mimalloc::MiMalloc;
/// The game's mimalloc allocator.
#[cfg(not(feature = "test-allocation-count"))]
pub const ALLOCATOR: Allocator = Allocator {};

/// The game's global allocator: the census, else counting mimalloc, else [`Allocator`].
#[cfg(feature = "alloc-census")]
pub type GameAllocator = heap_census::CensusAllocator;
#[cfg(all(feature = "alloc-count", not(feature = "alloc-census")))]
pub type GameAllocator = alloc_count::CountingAllocator;
#[cfg(not(any(feature = "alloc-count", feature = "alloc-census")))]
pub type GameAllocator = Allocator;
/// The value of [`GameAllocator`].
pub const GAME_ALLOCATOR: GameAllocator = GameAllocator {};

#[cfg(feature = "test-allocation-count")]
pub mod allocation_count;
#[cfg(feature = "test-allocation-count")]
pub use allocation_count::{ALLOCATOR, Allocator};

/// The global allocator of a build with the `alloc-census` feature: live
/// heap bytes by startup step and thread, for `horizon-ctl memory`.
pub use heap_census::CensusAllocator;
/// Whether this build counts the heap by tag (feature `alloc-census`).
pub const HEAP_CENSUS: bool = cfg!(feature = "alloc-census");
/// Tag the calling thread's allocations `name` while the guard lives, in a
/// build that counts the heap ([`HEAP_CENSUS`]); nothing otherwise.
#[inline]
pub fn heap_tag(name: &'static str) -> Option<heap_census::Tag> {
    HEAP_CENSUS.then(|| heap_census::tag(name))
}

/// `mi_option_purge_delay` in mimalloc.h (index 15 in v2 and v3); the bindings
/// don't name it.
const PURGE_DELAY: libmimalloc_sys::mi_option_t = 15;
/// `mi_option_allow_thp` in mimalloc.h (index 43 in v3); unnamed in the bindings too.
#[cfg(target_os = "linux")]
const ALLOW_THP: libmimalloc_sys::mi_option_t = 43;

/// Set the allocator up, first thing in `main`: free pages go back to the OS
/// at once instead of a second later. With mimalloc's delay the game held a
/// quarter more memory than with the system heap; without it a few percent,
/// and generation keeps most of its speed-up.
///
/// On Linux it also turns transparent huge pages off for the process.
/// mimalloc asks for them on its arenas (`MADV_HUGEPAGE`, so `madvise` systems
/// give them too), and a 2 MiB huge page stays resident whole while one
/// 64 KiB mimalloc page in it is used: in a world at render distance 12 the
/// game held 200 MiB more that way, at the same load time and frame rate.
pub fn configure_allocator() {
    #[cfg(target_os = "vita")]
    vita_posix::keep();
    #[cfg(target_os = "vita")]
    vita_priority::remember_base();
    #[cfg(target_os = "vita")]
    vita_threads::install();
    // SAFETY: sets one integer option, which mimalloc reads at each purge.
    unsafe {
        libmimalloc_sys::mi_option_set(PURGE_DELAY, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: an integer option mimalloc reads at each new mapping, and a prctl
    // that only sets this process's flag; the kernel reads it on each page fault,
    // so the arenas mapped before `main` take small pages from now on too.
    unsafe {
        libmimalloc_sys::mi_option_set(ALLOW_THP, 0);
        libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0);
    }
}

/// The bytes the allocator has committed now and at its peak (mimalloc's
/// process info), for `horizon-ctl memory`.
pub fn allocator_commit() -> (usize, usize) {
    let mut info = [0usize; 8];
    let [
        elapsed,
        user,
        system,
        rss,
        peak_rss,
        commit,
        peak_commit,
        faults,
    ] = &mut info;
    // SAFETY: writes eight integers through pointers to them.
    unsafe {
        libmimalloc_sys::mi_process_info(
            elapsed,
            user,
            system,
            rss,
            peak_rss,
            commit,
            peak_commit,
            faults,
        );
    }
    (info[5], info[6])
}

/// Bumped by [`release_everywhere`]: each pool thread compares it with the
/// value it saw last ([`release_asked`]).
/// The names of the threads that called [`release_free_memory`], for tests.
#[cfg(test)]
static RELEASED_BY: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

static RELEASE_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How often a pool thread with nothing to do looks at [`release_asked`].
pub const RELEASE_POLL: std::time::Duration = std::time::Duration::from_secs(5);

/// Ask every pool thread to give back the memory its heap holds free, and
/// give back this thread's now. mimalloc returns a page that one thread freed
/// into another's heap only when the owning thread collects: the chunks a
/// server unloads were mostly made on the workers, encoded on the chunk
/// encoders and read on the network threads, which then sleep. Each of them
/// calls [`release_free_memory`] within [`RELEASE_POLL`].
pub fn release_everywhere() {
    RELEASE_ASKED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    release_free_memory();
}

/// [`RELEASE_ASKED`] for a pool thread to start from: a release asked before
/// it started is not its own.
pub fn release_seen() -> u64 {
    RELEASE_ASKED.load(std::sync::atomic::Ordering::SeqCst)
}

/// For a pool thread between jobs: whether [`release_everywhere`] was asked
/// since `seen`, which it updates. The thread then calls
/// [`release_free_memory`].
pub fn release_asked(seen: &mut u64) -> bool {
    let now = release_seen();
    std::mem::replace(seen, now) != now
}

/// Give back to the OS the memory the allocator holds free, after something
/// large was dropped: mimalloc's free pages, then the system heap's, which
/// native libraries still use: glibc keeps freed pages in the arena of the
/// thread that allocated them, and macOS in its zones until memory runs short.
pub fn release_free_memory() {
    #[cfg(test)]
    RELEASED_BY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(std::thread::current().name().unwrap_or_default().to_owned());
    // SAFETY: frees only pages no allocation uses (this thread's heap, shared arenas).
    unsafe {
        libmimalloc_sys::mi_collect(true);
    }
    release();
}

/// Gives the allocator's spill arena back to the system once nothing in it is live (the
/// console only; elsewhere nothing to do): the next world's thread stacks need that memory.
/// Cheap when there is none, so the title calls it every frame.
pub fn release_spill_arena() {
    #[cfg(target_os = "vita")]
    {
        let bytes = mimalloc::release_spill();
        if bytes > 0 {
            startup_trace(&format!(
                "spill arena given back: {} MiB",
                bytes >> 20
            ));
        }
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn release() {
    // SAFETY: returns free heap pages of every arena to the OS; no live
    // allocation moves.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(target_vendor = "apple")]
fn release() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    // SAFETY: a null zone means every zone and a goal of 0 as much as it can;
    // it frees only pages no allocation uses.
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

#[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_vendor = "apple")))]
fn release() {}

/// The REPARSE_DATA_BUFFER of a mount point naming `name` (UTF-16, `\??\` prefixed). The length
/// fields are 16 bits: a name too long for them is an error, so the caller copies instead.
#[cfg(windows)]
fn mount_point_buffer(name: &[u16]) -> std::io::Result<Vec<u8>> {
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    let too_long = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    let name_bytes = u16::try_from(name.len() * 2).map_err(|_| too_long())?;
    // Substitute name, its NUL, then an empty print name and its NUL.
    let print_offset = name_bytes.checked_add(2).ok_or_else(too_long)?;
    let data_len = name_bytes.checked_add(12).ok_or_else(too_long)?;
    let mut buffer = Vec::with_capacity(16 + name.len() * 2 + 4);
    buffer.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buffer.extend(data_len.to_le_bytes());
    buffer.extend(0u16.to_le_bytes());
    buffer.extend(0u16.to_le_bytes());
    buffer.extend(name_bytes.to_le_bytes());
    buffer.extend(print_offset.to_le_bytes());
    buffer.extend(0u16.to_le_bytes());
    buffer.extend(name.iter().flat_map(|c| c.to_le_bytes()));
    buffer.extend([0; 4]);
    Ok(buffer)
}

/// A directory junction, which Windows creates without privileges (a directory symlink needs
/// developer mode): the resource pack overlay links its untouched directories with them.
#[cfg(windows)]
pub fn junction(target: &std::path::Path, at: &std::path::Path) -> std::io::Result<()> {
    // What `mklink /J` does, without its ~100 ms `cmd` process per directory: an empty
    // directory given a mount point reparse point (REPARSE_DATA_BUFFER) naming the target.
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    let target = std::path::absolute(target)?;
    let target = target.as_os_str().to_string_lossy();
    let target = target.strip_prefix(r"\\?\").unwrap_or(&target);
    let name: Vec<u16> = std::ffi::OsStr::new(&format!(r"\??\{target}"))
        .encode_wide()
        .collect();
    let buffer = mount_point_buffer(&name)?;
    std::fs::create_dir(at)?;
    let set = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(at)
        .and_then(|dir| {
            let mut returned = 0;
            // SAFETY: a live directory handle, and `buffer` outlives the call.
            let ok = unsafe {
                windows_sys::Win32::System::IO::DeviceIoControl(
                    dir.as_raw_handle(),
                    FSCTL_SET_REPARSE_POINT,
                    buffer.as_ptr().cast(),
                    buffer.len() as u32,
                    std::ptr::null_mut(),
                    0,
                    &mut returned,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    if set.is_err() {
        let _ = std::fs::remove_dir(at);
    }
    set
}

/// Keep this process's standard handles out of the processes it starts. Windows hands a child
/// every inheritable handle of its parent, not only the three standard handles it is given
/// (CreateProcessW with bInheritHandles, as `std::process::Command` starts it). horizon-ctl's own
/// standard handles are inheritable when its caller gave it pipes (a script that reads its output,
/// an MCP client), so the game it launches would hold the caller's pipe open for its whole life and
/// the caller, waiting for the end of horizon-ctl's output, would wait until the game quits. A
/// child given `Stdio::inherit()` still gets them: `Command` duplicates the handles it passes.
/// Unix needs none of this: a child's 0-2 are replaced and the rest are close-on-exec.
#[cfg(windows)]
pub fn keep_stdio_from_children() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle has no preconditions; SetHandleInformation only gets a handle this
        // process holds, and when it fails (no console, a pseudo-handle) the handle stays as it was.
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Without `HORIZON_WORKER_THREADS`, the count is the machine's.
    #[test]
    fn worker_count_defaults_to_the_machine() {
        let _test = super::server_core::RESERVATION_TEST.lock().unwrap();
        if std::env::var_os("HORIZON_WORKER_THREADS").is_some() {
            return;
        }
        assert_eq!(super::worker_count(), machine());
    }

    /// The machine's count as std sees it from a thread with the main thread's CPUs. libtest
    /// starts each test on a new thread from its main thread: one started while another test's
    /// reservation had moved that main thread off the reserved core inherits the narrower mask,
    /// and lives too short for the keeper to see it. The main thread is given back, so its mask
    /// is the machine's again once that test ends (this test holds the same lock).
    fn machine() -> usize {
        std::thread::spawn(|| {
            #[cfg(target_os = "linux")]
            // SAFETY: a zeroed cpu_set_t is the empty set; the size passed is its own, and the
            // mask set is the main thread's, on this short-lived thread only.
            unsafe {
                let mut set: libc::cpu_set_t = std::mem::zeroed();
                let size = std::mem::size_of::<libc::cpu_set_t>();
                if libc::sched_getaffinity(libc::getpid(), size, &mut set) == 0 {
                    libc::sched_setaffinity(0, size, &set);
                }
            }
            std::thread::available_parallelism().map_or(1, |n| n.get())
        })
        .join()
        .unwrap()
    }

    /// The pool leaves a core, counting only the performance cores where the machine has them.
    #[test]
    fn default_workers_count_performance_cores() {
        use super::workers_for;
        // Apple silicon: base M4 (4 + 6), M1 (4 + 4), M4 Pro (10 + 4).
        assert_eq!(workers_for(10, || Some(4)), 3);
        assert_eq!(workers_for(8, || Some(4)), 3);
        assert_eq!(workers_for(14, || Some(10)), 9);
        // HORIZON_WORKER_THREADS below the performance cores still caps the pool.
        assert_eq!(workers_for(4, || Some(10)), 3);
        // Everywhere else (and a sysctl that answers nothing): every core but one, as before.
        assert_eq!(workers_for(12, || None), 11);
        assert_eq!(workers_for(14, || Some(0)), 13);
        // Never fewer than one worker.
        assert_eq!(workers_for(1, || None), 1);
        assert_eq!(workers_for(2, || Some(1)), 1);
    }

    /// Platforms without asymmetric core detection (Windows, etc.) are unchanged: the count is the one the pool always had.
    #[test]
    fn default_workers_are_unchanged_on_uniform_systems() {
        let before = super::worker_count().saturating_sub(1).max(1);
        if cfg!(any(target_vendor = "apple", target_os = "linux")) {
            assert!((1..=before).contains(&super::default_workers()));
        } else {
            assert_eq!(super::performance_cores(), None);
            assert_eq!(super::default_workers(), before);
        }
    }

    /// Only a positive number overrides the machine's count.
    #[test]
    fn worker_count_override_parses() {
        for (value, parsed) in [
            (None, None),
            (Some("4"), Some(4)),
            (Some(" 4 "), Some(4)),
            (Some("0"), None),
            (Some("-2"), None),
            (Some("lots"), None),
            (Some(""), None),
        ] {
            assert_eq!(super::parse_worker_count(value.map(String::from)), parsed);
        }
    }

    /// After it, this process's standard output is no longer handed to the processes it starts.
    #[cfg(windows)]
    #[test]
    fn standard_handles_stay_out_of_children() {
        use windows_sys::Win32::Foundation::{
            GetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
        super::keep_stdio_from_children();
        // SAFETY: reads the flags of this process's own standard output handle.
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            let mut flags = 0;
            if !handle.is_null()
                && handle != INVALID_HANDLE_VALUE
                && GetHandleInformation(handle, &mut flags) != 0
            {
                assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
            }
        }
    }

    /// The hint holds on the platforms that take it.
    #[test]
    fn favouring_a_thread_takes_where_the_os_allows_it() {
        let took = std::thread::spawn(super::favour).join().unwrap();
        assert_eq!(took, cfg!(any(target_vendor = "apple", windows)));
        #[cfg(target_vendor = "apple")]
        std::thread::spawn(|| {
            assert!(super::favour());
            let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
            let mut relative = 0;
            // SAFETY: reads the calling thread's own QoS class into locals.
            let read = unsafe {
                libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative)
            };
            assert_eq!(read, 0);
            assert!(matches!(
                class,
                libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE
            ));
        })
        .join()
        .unwrap();
    }

    /// Only `1` asks for the decoders to be raised again: a run asks, a
    /// mistyped or missing value leaves them below the frame.
    #[test]
    fn decoder_priority_switch_parses() {
        for (value, on) in [
            (None, false),
            (Some("1"), true),
            (Some(" 1 "), true),
            (Some("0"), false),
            (Some("true"), false),
            (Some("2"), false),
            (Some(""), false),
        ] {
            assert_eq!(super::parse_decoder_priority(value.map(String::from)), on);
        }
    }

    /// What #18241 is about: the thread a chunk decoder runs on stays at the
    /// ordinary priority the pools' helpers have, while a thread that asks for
    /// the raise the frame asks for goes above it — the control half, since
    /// `favour_current` asks for nothing on a machine of four cores or fewer
    /// and the first half alone would then pass without proving anything. A
    /// run that starts with `HORIZON_DECODER_PRIORITY=1` has to raise the
    /// decoder again instead, which checks the switch the same way.
    #[cfg(windows)]
    #[test]
    fn a_decoder_thread_stays_below_the_frame() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
            THREAD_PRIORITY_NORMAL,
        };
        if std::thread::available_parallelism().map_or(1, |n| n.get()) <= 4 {
            return;
        }
        // A run started with `HORIZON_DECODER_PRIORITY=1` asks for the old
        // raise: the same measurement then has to show it, which is the A/B.
        // Read here, not through the switch the code under test reads.
        let asked = std::env::var("HORIZON_DECODER_PRIORITY").is_ok_and(|v| v.trim() == "1");
        let priority = |call: fn() -> bool| {
            std::thread::spawn(move || {
                call();
                // SAFETY: reads the priority of the thread it runs on; the
                // pseudo handle needs no closing.
                unsafe { GetThreadPriority(GetCurrentThread()) }
            })
            .join()
            .unwrap()
        };
        let decoder = priority(super::chunk_decoder_current);
        let frame = priority(super::favour_current);
        assert_eq!(
            decoder,
            if asked {
                THREAD_PRIORITY_ABOVE_NORMAL
            } else {
                THREAD_PRIORITY_NORMAL
            }
        );
        assert_eq!(frame, THREAD_PRIORITY_ABOVE_NORMAL);
    }

    /// #19952: on Windows a far terrain thread stays below normal priority
    /// once the near terrain is in, so the frame, the near terrain and the
    /// desktop keep going first however many far threads there are.
    #[cfg(windows)]
    #[test]
    fn a_far_terrain_thread_stays_below_normal_once_near_terrain_is_in() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        let priority = std::thread::spawn(|| {
            assert!(super::far_terrain_current());
            super::far_terrain_behind(false);
            // SAFETY: reads the priority of the thread it runs on; the
            // pseudo handle needs no closing.
            unsafe { GetThreadPriority(GetCurrentThread()) }
        })
        .join()
        .unwrap();
        assert_eq!(priority, THREAD_PRIORITY_BELOW_NORMAL);
    }

    /// A helper goes behind only once a dedicated server asks for it, and
    /// then, on Linux and Android, 10 nice levels below the process or in the idle class.
    #[test]
    fn helpers_go_behind_only_when_asked() {
        assert!(!std::thread::spawn(super::behind_server).join().unwrap());
        super::put_helpers_behind();
        #[cfg(any(target_os = "linux", target_os = "android"))]
        std::thread::spawn(|| {
            // SAFETY: reads the calling thread's own nice value.
            let before = unsafe { libc::getpriority(libc::PRIO_PROCESS as _, 0) };
            assert!(super::behind_server());
            // SAFETY: reads the calling thread's own nice value and policy.
            let (after, policy) = unsafe {
                (
                    libc::getpriority(libc::PRIO_PROCESS as _, 0),
                    libc::sched_getscheduler(0),
                )
            };
            if before + super::BEHIND <= 19 {
                assert_eq!(after, before + super::BEHIND);
            } else {
                assert_eq!(policy, libc::SCHED_IDLE);
            }
        })
        .join()
        .unwrap();
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        assert!(!std::thread::spawn(super::behind_server).join().unwrap());
    }

    /// The idle hint holds on the three platforms.
    #[test]
    fn idling_a_thread_takes() {
        let took = std::thread::spawn(super::idle_current).join().unwrap();
        assert_eq!(
            took,
            cfg!(any(target_os = "linux", target_vendor = "apple", windows))
        );
        #[cfg(target_os = "linux")]
        std::thread::spawn(|| {
            assert!(super::idle_current());
            // SAFETY: reads the calling thread's own policy.
            assert_eq!(unsafe { libc::sched_getscheduler(0) }, libc::SCHED_IDLE);
        })
        .join()
        .unwrap();
    }

    /// The option set is the purge delay: mimalloc v3's default for it is
    /// 1000 ms, and it is 0 once configured. Configured, a Linux process also
    /// takes no transparent huge pages, whatever the system's setting.
    ///
    /// The allocator's options are the process's, and libtest runs tests in
    /// parallel: this must stay the only test here that configures it, or the
    /// default read first sees another test's setting.
    #[test]
    fn configuring_the_allocator_purges_at_once() {
        // SAFETY: reads and sets one integer option.
        let get = || unsafe { libmimalloc_sys::mi_option_get(super::PURGE_DELAY) };
        if std::env::var_os("MIMALLOC_PURGE_DELAY").is_none() {
            assert_eq!(get(), 1000);
        }
        super::configure_allocator();
        assert_eq!(get(), 0);
        #[cfg(target_os = "linux")]
        {
            // SAFETY: reads this process's flag.
            assert_eq!(
                unsafe { libc::prctl(libc::PR_GET_THP_DISABLE, 0, 0, 0, 0) },
                1
            );
            // SAFETY: reads one integer option.
            assert_eq!(
                unsafe { libmimalloc_sys::mi_option_get(super::ALLOW_THP) },
                0
            );
        }
    }
}

#[cfg(all(test, windows))]
mod junction_tests {
    #[test]
    fn mount_point_buffer_layout() {
        let name: Vec<u16> = r"\??\C:\a".encode_utf16().collect();
        let bytes = u16::try_from(name.len() * 2).unwrap();
        let buffer = super::mount_point_buffer(&name).unwrap();
        assert_eq!(buffer[..4], 0xA000_0003u32.to_le_bytes());
        assert_eq!(buffer[4..6], (bytes + 12).to_le_bytes());
        assert_eq!(buffer[8..10], 0u16.to_le_bytes());
        assert_eq!(buffer[10..12], bytes.to_le_bytes());
        assert_eq!(buffer[12..14], (bytes + 2).to_le_bytes());
        assert_eq!(buffer.len(), 16 + usize::from(bytes) + 4);
        // Past the 8-byte header, the length field counts the rest of the buffer.
        assert_eq!(usize::from(bytes) + 12, buffer.len() - 8);
    }

    #[test]
    fn names_too_long_for_the_length_fields_are_errors() {
        // 32764 units is 65528 bytes: the name fits, its length field sums do not.
        let name = vec![b'a' as u16; 32_764];
        assert!(super::mount_point_buffer(&name).is_err());
        assert!(super::mount_point_buffer(&vec![0; 32_768]).is_err());
        assert!(super::mount_point_buffer(&[0; 100]).is_ok());
    }
}
