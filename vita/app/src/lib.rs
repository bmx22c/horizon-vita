//! Horizon on the PS Vita: shared parts of the probe and the GPU bring-up.

pub mod bench;
#[cfg(target_os = "vita")]
pub mod font;
#[cfg(target_os = "vita")]
pub mod screen;
