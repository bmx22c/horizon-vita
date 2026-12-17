//! The PS Vita backend (Horizon's addition to winit 0.30.13).
//!
//! The Vita has one screen, 960 x 544, and no window system: a "window" is that screen. The event
//! loop runs on the game's main thread and waits on a condition variable that redraw requests,
//! proxies and window changes signal. The buttons, sticks and touch panels reach the game through
//! its controller layer, not through these keyboard and mouse events; no keyboard event is sent
//! here (text entry goes through the system's IME dialog). There is no native window handle: the
//! game draws through sceGxm itself, not through a wgpu surface.

use std::fmt::{self, Display, Formatter};

use smol_str::SmolStr;

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::keyboard::{Key, NativeKeyCode, PhysicalKey};

mod event_loop;
pub(crate) mod input;
mod window;

pub(crate) use self::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy, OwnedDisplayHandle};
pub use self::window::Window;

/// The Vita's screen in pixels.
pub(crate) const SCREEN_WIDTH: u32 = 960;
pub(crate) const SCREEN_HEIGHT: u32 = 544;

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PlatformSpecificEventLoopAttributes {}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WindowId {
    id: u64,
}

impl WindowId {
    pub const fn dummy() -> Self {
        WindowId { id: u64::MAX }
    }
}

impl From<WindowId> for u64 {
    fn from(id: WindowId) -> Self {
        id.id
    }
}

impl From<u64> for WindowId {
    fn from(id: u64) -> Self {
        Self { id }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DeviceId;

impl DeviceId {
    pub const fn dummy() -> Self {
        DeviceId
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PlatformSpecificWindowAttributes;

/// The Vita backend has no failing system calls of its own; kept for the shared error types.
#[derive(Clone, Debug)]
pub struct OsError(&'static str);

impl Display for OsError {
    fn fmt(&self, fmt: &mut Formatter<'_>) -> Result<(), fmt::Error> {
        fmt.write_str(self.0)
    }
}

pub(crate) use crate::cursor::{
    NoCustomCursor as PlatformCustomCursor, NoCustomCursor as PlatformCustomCursorSource,
};
pub(crate) use crate::icon::NoIcon as PlatformIcon;

/// The built-in screen.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MonitorHandle;

impl MonitorHandle {
    pub fn name(&self) -> Option<String> {
        Some("PS Vita".to_owned())
    }

    pub fn size(&self) -> PhysicalSize<u32> {
        PhysicalSize::new(SCREEN_WIDTH, SCREEN_HEIGHT)
    }

    pub fn position(&self) -> PhysicalPosition<i32> {
        (0, 0).into()
    }

    pub fn scale_factor(&self) -> f64 {
        1.0
    }

    pub fn refresh_rate_millihertz(&self) -> Option<u32> {
        // The OLED and LCD models both refresh at 59.94 Hz.
        Some(59_940)
    }

    pub fn video_modes(&self) -> impl Iterator<Item = VideoModeHandle> {
        std::iter::once(VideoModeHandle {
            size: (SCREEN_WIDTH, SCREEN_HEIGHT),
            bit_depth: 32,
            refresh_rate_millihertz: 59_940,
            monitor: self.clone(),
        })
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct VideoModeHandle {
    size: (u32, u32),
    bit_depth: u16,
    refresh_rate_millihertz: u32,
    monitor: MonitorHandle,
}

impl VideoModeHandle {
    pub fn size(&self) -> PhysicalSize<u32> {
        self.size.into()
    }

    pub fn bit_depth(&self) -> u16 {
        self.bit_depth
    }

    pub fn refresh_rate_millihertz(&self) -> u32 {
        self.refresh_rate_millihertz
    }

    pub fn monitor(&self) -> MonitorHandle {
        self.monitor.clone()
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct KeyEventExtra {
    pub key_without_modifiers: Key,
    pub text_with_all_modifiers: Option<SmolStr>,
}

/// No keyboard scancodes on the Vita: physical keys carry none.
pub(crate) fn physicalkey_to_scancode(physical_key: PhysicalKey) -> Option<u32> {
    let _ = physical_key;
    None
}

/// No keyboard scancodes on the Vita: any code is unidentified.
pub(crate) fn scancode_to_physicalkey(scancode: u32) -> PhysicalKey {
    let _ = scancode;
    PhysicalKey::Unidentified(NativeKeyCode::Unidentified)
}
