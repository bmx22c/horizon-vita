//! The PS Vita's own controls as the game's controller ([`PadState`]): its sticks, buttons and
//! rear touchpad, read from winit's pad sample, so play and menus run through the same pad code as
//! a controller on the PC (docs/controllers.md).
//!
//! | Vita | Pad button | By default |
//! |---|---|---|
//! | Left / right stick | sticks | move / look |
//! | ✕ ○ □ △ | south, east, west, north | jump, back, swap offhand, inventory |
//! | L / R | left / right trigger | use / attack (the Vita reports its shoulders as L2 and R2) |
//! | Rear touchpad, top left / top right | left / right bumper | hotbar left / right |
//! | Rear touchpad, bottom left / bottom right | left / right stick click | sprint / sneak |
//! | D-pad, START, SELECT | D-pad, start, select | as on a controller |
//!
//! The pad is read with `sceCtrlPeekBufferPositive`, which reports a PS TV controller's L1 and R1
//! as the shoulders (`L`, `R`); its L2, R2, L3 and R3 would need the `Ext2` read. Vita3K's own L1
//! and R1 keys (`Q`, `E` by default) come as `SCE_CTRL_L1` and `SCE_CTRL_R1`, which no handheld
//! sends: they are the shoulders too, so use and attack answer the keys a Vita3K player presses.

use horizon_client::gamepad::{Button, GlyphStyle, PadState};
use winit::platform::vita::{PadSample, pad, set_buttons_as_keys};

/// `SCE_CTRL_*` bits (VitaSDK's `ctrl.h`) and the pad buttons they are.
const BUTTONS: [(u32, Button); 16] = [
    (0x0000_0001, Button::Select),
    (0x0000_0002, Button::LeftStick),
    (0x0000_0004, Button::RightStick),
    (0x0000_0008, Button::Start),
    (0x0000_0010, Button::DPadUp),
    (0x0000_0020, Button::DPadRight),
    (0x0000_0040, Button::DPadDown),
    (0x0000_0080, Button::DPadLeft),
    (0x0000_0100, Button::LeftTrigger),
    (0x0000_0200, Button::RightTrigger),
    (0x0000_0400, Button::LeftTrigger),
    (0x0000_0800, Button::RightTrigger),
    (0x0000_1000, Button::North),
    (0x0000_2000, Button::East),
    (0x0000_4000, Button::South),
    (0x0000_8000, Button::West),
];

/// The rear touchpad's corners (`PadSample::rear` bits) and the buttons the handheld lacks.
const REAR: [(u8, Button); 4] = [
    (1, Button::LeftBumper),
    (2, Button::RightBumper),
    (4, Button::LeftStick),
    (8, Button::RightStick),
];

/// The pad as the game reads it. The first read takes the buttons away from the keyboard input
/// winit gives them for the menus before the game starts.
pub(super) fn read(style: &mut GlyphStyle) -> PadState {
    set_buttons_as_keys(false);
    *style = GlyphStyle::PlayStation;
    state(pad())
}

/// The buttons held now, the shoulders as the triggers, without taking them from the keys: the
/// title menu before a world reads the buttons as keys, and its Controller Settings' binds list
/// asks this for the button a binding waits on (`startup_menu.rs`).
pub(in crate::game) fn held_buttons() -> Vec<Button> {
    let state = state(pad());
    let mut held: Vec<Button> = Button::ALL
        .into_iter()
        .filter(|b| state.held(*b))
        .collect();
    for (pulled, trigger) in state
        .triggers
        .into_iter()
        .zip([Button::LeftTrigger, Button::RightTrigger])
    {
        if pulled > 0.5 {
            held.push(trigger);
        }
    }
    held
}

fn state(sample: PadSample) -> PadState {
    // Each button's bit the first time it is pressed: which bits a console or an emulator sends.
    static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let new = sample.buttons & !SEEN.fetch_or(sample.buttons, std::sync::atomic::Ordering::Relaxed);
    if new != 0 {
        log::info!("Vita pad: first press of buttons {new:#06x}");
    }
    let mut state = PadState::default();
    for (bit, button) in BUTTONS {
        if sample.buttons & bit != 0 {
            state.set(button, true);
        }
    }
    for (bit, button) in REAR {
        if sample.rear & bit != 0 {
            state.set(button, true);
        }
    }
    // The triggers are analog on a controller and kept in `triggers`, not the buttons; the
    // Vita's shoulders are pulled all the way.
    state.triggers = [Button::LeftTrigger, Button::RightTrigger].map(|trigger| {
        let pulled = state.held(trigger);
        state.set(trigger, false);
        if pulled { 1.0 } else { 0.0 }
    });
    state.left = stick(sample.left);
    state.right = stick(sample.right);
    state
}

/// A stick's bytes (128 centred, 0 at the left and the top) as -1..1, up positive. The game's
/// dead zone (Controller Settings) takes the Vita sticks' rest wobble.
fn stick([x, y]: [u8; 2]) -> [f32; 2] {
    let axis = |v: u8| ((f32::from(v) - 128.0) / 127.0).clamp(-1.0, 1.0);
    [axis(x), -axis(y)]
}
