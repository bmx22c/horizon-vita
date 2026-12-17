/// At the reporter's measured ceiling of about 1.8 KB per frame, 128 MiB
/// covers about 70k plain frames, including Java's deepest reported 59k case.
#[cfg(not(target_os = "vita"))]
pub const GUEST_STACK_BYTES: usize = 128 * 1024 * 1024;
/// The PS Vita runs no wasm guests (horizon-mod-wasm refuses them there), and a thread's stack is
/// committed memory there, not a reservation: no guest room.
#[cfg(target_os = "vita")]
pub const GUEST_STACK_BYTES: usize = 0;
/// Room for Rust host frames below the guest and synchronous host imports above it.
#[cfg(not(target_os = "vita"))]
pub const HOST_HEADROOM: usize = 8 * 1024 * 1024;
/// On the PS Vita, each thread's whole stack: Rust's default thread stack, since all of it is
/// allocated up front. The main thread gets more (`sceUserMainThreadStackSize` in lib.rs).
#[cfg(target_os = "vita")]
pub const HOST_HEADROOM: usize = 2 * 1024 * 1024;
