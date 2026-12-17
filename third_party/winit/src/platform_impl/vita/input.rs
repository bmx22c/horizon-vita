//! The PS Vita's input as a desktop's: the front touchscreen is the mouse (a touch moves the
//! pointer there and holds the left button) and the buttons are keys, so menus built for a mouse
//! and keyboard work as they are.
//!
//! Each poll also keeps the pad's sample (buttons, sticks, the rear touchpad's corners) for a game
//! that reads the pad itself ([`crate::platform::vita::pad`]). Once it says so
//! ([`crate::platform::vita::set_buttons_as_keys`]), the buttons stop arriving as keys (those held
//! are let go first), so one press doesn't act twice.
//!
//! | Vita | Key |
//! |---|---|
//! | ✕ | Enter |
//! | ○, START | Escape |
//! | D-pad | arrow keys |
//! | △ | Tab |
//! | □ | Backspace |

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use smol_str::SmolStr;
use vitasdk_sys::*;

use crate::event::{self, ElementState, MouseButton};
use crate::keyboard::{Key, KeyCode, KeyLocation, NamedKey, PhysicalKey};

use super::{DeviceId, KeyEventExtra, SCREEN_HEIGHT, SCREEN_WIDTH};

/// The touchscreen reports in units of half a pixel (1920 x 1088 over 960 x 544).
const TOUCH_SCALE: f64 = 0.5;

const KEYS: [(u32, KeyCode, NamedKey, Option<&str>); 9] = [
    (SCE_CTRL_CROSS, KeyCode::Enter, NamedKey::Enter, Some("\r")),
    (SCE_CTRL_CIRCLE, KeyCode::Escape, NamedKey::Escape, None),
    (SCE_CTRL_START, KeyCode::Escape, NamedKey::Escape, None),
    (SCE_CTRL_UP, KeyCode::ArrowUp, NamedKey::ArrowUp, None),
    (SCE_CTRL_DOWN, KeyCode::ArrowDown, NamedKey::ArrowDown, None),
    (SCE_CTRL_LEFT, KeyCode::ArrowLeft, NamedKey::ArrowLeft, None),
    (SCE_CTRL_RIGHT, KeyCode::ArrowRight, NamedKey::ArrowRight, None),
    (SCE_CTRL_TRIANGLE, KeyCode::Tab, NamedKey::Tab, Some("\t")),
    (SCE_CTRL_SQUARE, KeyCode::Backspace, NamedKey::Backspace, None),
];

/// The last pad sample's buttons (`SCE_CTRL_*` bits).
static BUTTONS: AtomicU32 = AtomicU32::new(0);
/// The last sample's sticks: left x, left y, right x, right y, a byte each (0 to 255, 128 centred,
/// 0 at the top).
static STICKS: AtomicU32 = AtomicU32::new(0x8080_8080);
/// The rear touchpad's corners touched in the last sample: bit 0 top left, 1 top right, 2 bottom
/// left, 3 bottom right.
static REAR: AtomicU32 = AtomicU32::new(0);
/// Whether the buttons arrive as keys.
static BUTTONS_AS_KEYS: AtomicBool = AtomicBool::new(true);

/// The rear touchpad's middle, in its own units (1920 x 890 from y 108).
const REAR_MIDDLE: (i16, i16) = (960, 553);

pub(crate) fn pad() -> crate::platform::vita::PadSample {
    let sticks = STICKS.load(Ordering::Relaxed).to_le_bytes();
    crate::platform::vita::PadSample {
        buttons: BUTTONS.load(Ordering::Relaxed),
        left: [sticks[0], sticks[1]],
        right: [sticks[2], sticks[3]],
        rear: REAR.load(Ordering::Relaxed) as u8,
    }
}

pub(crate) fn set_buttons_as_keys(on: bool) {
    BUTTONS_AS_KEYS.store(on, Ordering::Relaxed);
}

/// What was held at the last poll, to send only changes.
#[derive(Default)]
pub(crate) struct Input {
    started: bool,
    buttons: u32,
    touch: Option<(f64, f64)>,
}

impl Input {
    /// Reads the pad and the front touchscreen and returns the window events since the last call.
    pub(crate) fn poll(&mut self) -> Vec<event::WindowEvent> {
        if !self.started {
            self.started = true;
            // SAFETY: plain configuration calls.
            unsafe {
                sceCtrlSetSamplingMode(SCE_CTRL_MODE_ANALOG);
                sceTouchSetSamplingState(SCE_TOUCH_PORT_FRONT, SCE_TOUCH_SAMPLING_STATE_START);
                sceTouchSetSamplingState(SCE_TOUCH_PORT_BACK, SCE_TOUCH_SAMPLING_STATE_START);
            }
        }
        let mut events = Vec::new();
        let device_id = event::DeviceId(DeviceId);

        // SAFETY: zeroed pad and touch records are valid out-parameters; each call fills one.
        let (pad, touch, rear) = unsafe {
            let mut pad: SceCtrlData = std::mem::zeroed();
            let mut touch: SceTouchData = std::mem::zeroed();
            let mut rear: SceTouchData = std::mem::zeroed();
            sceCtrlPeekBufferPositive(0, &mut pad, 1);
            sceTouchPeek(SCE_TOUCH_PORT_FRONT, &mut touch, 1);
            sceTouchPeek(SCE_TOUCH_PORT_BACK, &mut rear, 1);
            (pad, touch, rear)
        };
        BUTTONS.store(pad.buttons, Ordering::Relaxed);
        STICKS.store(u32::from_le_bytes([pad.lx, pad.ly, pad.rx, pad.ry]), Ordering::Relaxed);
        let mut corners = 0u32;
        for report in rear.report.iter().take(rear.reportNum as usize) {
            let right = report.x >= REAR_MIDDLE.0;
            let bottom = report.y >= REAR_MIDDLE.1;
            corners |= 1 << (u32::from(right) | u32::from(bottom) << 1);
        }
        REAR.store(corners, Ordering::Relaxed);

        // The first finger is the pointer.
        let now = (touch.reportNum > 0).then(|| {
            let report = touch.report[0];
            (
                (f64::from(report.x) * TOUCH_SCALE).clamp(0.0, f64::from(SCREEN_WIDTH - 1)),
                (f64::from(report.y) * TOUCH_SCALE).clamp(0.0, f64::from(SCREEN_HEIGHT - 1)),
            )
        });
        if let Some((x, y)) = now {
            if self.touch != now {
                events.push(event::WindowEvent::CursorMoved { device_id, position: (x, y).into() });
            }
            if self.touch.is_none() {
                events.push(event::WindowEvent::MouseInput {
                    device_id,
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                });
            }
        } else if self.touch.is_some() {
            events.push(event::WindowEvent::MouseInput {
                device_id,
                state: ElementState::Released,
                button: MouseButton::Left,
            });
        }
        self.touch = now;

        // A game reading the pad itself: the buttons let go as keys, then stay out of them.
        let pressed = if BUTTONS_AS_KEYS.load(Ordering::Relaxed) { pad.buttons } else { 0 };
        let changed = pressed ^ self.buttons;
        for (button, code, named, text) in KEYS {
            if changed & button == 0 {
                continue;
            }
            let state =
                if pressed & button != 0 { ElementState::Pressed } else { ElementState::Released };
            let logical_key = Key::Named(named);
            events.push(event::WindowEvent::KeyboardInput {
                device_id,
                event: event::KeyEvent {
                    physical_key: PhysicalKey::Code(code),
                    logical_key: logical_key.clone(),
                    text: (state == ElementState::Pressed).then(|| text.map(SmolStr::new)).flatten(),
                    location: KeyLocation::Standard,
                    state,
                    repeat: false,
                    platform_specific: KeyEventExtra {
                        key_without_modifiers: logical_key,
                        text_with_all_modifiers: None,
                    },
                },
                is_synthetic: false,
            });
        }
        self.buttons = pressed;
        events
    }
}
