//! The PS Vita's live threads by name. Each thread's whole stack is taken from main memory outside
//! the arena when it starts (2 MiB by default), so a thread a closed world leaves running costs
//! the next world its room: [`line`] says which are running.
//!
//! A spawn hook (`std::thread::add_spawn_hook`, inherited by every thread spawned after
//! [`install`] and by theirs) records the new thread's name, and a thread-local guard takes it out
//! when the thread ends.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// The live threads: an id, the name each was spawned with and its kernel thread id.
static LIVE: Mutex<Vec<(u64, String, i32)>> = Mutex::new(Vec::new());
/// The main thread's kernel id, taken by [`install`].
static MAIN: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// Each kernel thread's run clock at the last [`cpu_line`] (microseconds).
static LAST_CLOCKS: Mutex<Vec<(i32, u64)>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

struct Guard(u64);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Ok(mut live) = LIVE.lock() {
            live.retain(|(id, ..)| *id != self.0);
        }
    }
}

thread_local! {
    static GUARD: RefCell<Option<Guard>> = const { RefCell::new(None) };
}

/// Starts recording the threads this one spawns, and theirs.
pub fn install() {
    // SAFETY: a plain query of the calling thread's id.
    MAIN.store(
        unsafe { vitasdk_sys::sceKernelGetThreadId() },
        Ordering::Relaxed,
    );
    std::thread::add_spawn_hook(|thread| {
        let name = thread.name().unwrap_or("(unnamed)").to_owned();
        move || {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            // SAFETY: as above, on the new thread.
            let kernel = unsafe { vitasdk_sys::sceKernelGetThreadId() };
            if let Ok(mut live) = LIVE.lock() {
                live.push((id, name, kernel));
            }
            GUARD.with(|guard| *guard.borrow_mut() = Some(Guard(id)));
        }
    });
}

/// `14 threads: Server thread, vita-mesher-0 x2, ...`: the live threads spawned since [`install`]
/// (the main thread not counted), by name in spawn order.
pub fn line() -> String {
    let Ok(live) = LIVE.lock() else {
        return "threads: (poisoned)".into();
    };
    let mut names: Vec<(&str, usize)> = Vec::new();
    for (_, name, _) in live.iter() {
        match names.iter_mut().find(|(n, _)| *n == name) {
            Some((_, count)) => *count += 1,
            None => names.push((name, 1)),
        }
    }
    let list: Vec<String> = names
        .iter()
        .map(|(name, count)| match count {
            1 => (*name).to_owned(),
            n => format!("{name} x{n}"),
        })
        .collect();
    format!("{} threads: {}", live.len(), list.join(", "))
}

/// How many threads [`line`] lists.
pub fn count() -> usize {
    LIVE.lock().map_or(0, |live| live.len())
}

/// `Server thread 3.1 s (p160), main 2.8 s (p144), ...`: the CPU time each thread ran since the
/// last call (`SceKernelThreadInfo::runClocks`), summed by name, most first, with its priority
/// now; the main thread too. `None` before a first reading, or where no run clock is kept
/// (Vita3K).
pub fn cpu_line() -> Option<String> {
    let threads: Vec<(String, i32)> = {
        let live = LIVE.lock().ok()?;
        std::iter::once(("main".to_owned(), MAIN.load(Ordering::Relaxed)))
            .chain(live.iter().map(|(_, name, kernel)| (name.clone(), *kernel)))
            .collect()
    };
    let mut last = LAST_CLOCKS.lock().ok()?;
    let first = last.is_empty();
    let mut now = Vec::with_capacity(threads.len());
    let mut by_name: Vec<(String, u64, i32)> = Vec::new();
    for (name, kernel) in threads {
        // SAFETY: a zeroed info with its size set, filled by the kernel; a thread that ended
        // since is an error, skipped.
        let info = unsafe {
            let mut info: vitasdk_sys::SceKernelThreadInfo = std::mem::zeroed();
            info.size = size_of::<vitasdk_sys::SceKernelThreadInfo>() as u32;
            if vitasdk_sys::sceKernelGetThreadInfo(kernel, &mut info) < 0 {
                continue;
            }
            info
        };
        now.push((kernel, info.runClocks));
        let before = last
            .iter()
            .find(|(k, _)| *k == kernel)
            .map_or(0, |(_, clocks)| *clocks);
        let ran = info.runClocks.saturating_sub(before);
        match by_name.iter_mut().find(|(n, ..)| *n == name) {
            Some(entry) => entry.1 += ran,
            None => by_name.push((name, ran, info.currentPriority)),
        }
    }
    *last = now;
    if first || by_name.iter().all(|(_, ran, _)| *ran == 0) {
        return None;
    }
    by_name.sort_by(|a, b| b.1.cmp(&a.1));
    let parts: Vec<String> = by_name
        .iter()
        .filter(|(_, ran, _)| *ran >= 50_000)
        .take(14)
        .map(|(name, ran, priority)| format!("{name} {:.1} s (p{priority})", *ran as f64 / 1e6))
        .collect();
    Some(parts.join(", "))
}
