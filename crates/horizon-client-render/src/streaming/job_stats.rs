use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
pub const KINDS: [&str; 8] = [
    "load", "generate", "decorate", "finish", "light", "mesh", "other", "release",
];
/// [`KINDS`]' index of the PS Vita's per-chunk release of the generator's caches.
pub const RELEASE: usize = 7;
static ENABLED: AtomicBool = AtomicBool::new(false);
static NANOS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static COUNT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
pub fn enable(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}
pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}
/// The clock a job is timed with: the thread's CPU time, or the wall clock where the platform
/// keeps none (Vita3K, which emulates the PS Vita without its thread run clocks).
pub(crate) fn clock() -> std::time::Duration {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    crate::spans::thread_cpu()
        .unwrap_or_else(|| EPOCH.get_or_init(std::time::Instant::now).elapsed())
}
pub(crate) fn add(kind: usize, nanos: u64) {
    NANOS[kind].fetch_add(nanos, Ordering::Relaxed);
    COUNT[kind].fetch_add(1, Ordering::Relaxed);
}
/// (kind, nanoseconds, count) since the last call; resets them.
pub fn take() -> Vec<(&'static str, u64, u64)> {
    (0..KINDS.len())
        .map(|i| {
            (
                KINDS[i],
                NANOS[i].swap(0, Ordering::Relaxed),
                COUNT[i].swap(0, Ordering::Relaxed),
            )
        })
        .collect()
}
