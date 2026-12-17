//! The PS Vita: its pad as a game reads it.

/// The pad as last sampled (the event loop samples it about every 16 ms).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadSample {
    /// The buttons held, as `SCE_CTRL_*` bits.
    pub buttons: u32,
    /// The left stick: x, then y, 0 to 255, 128 centred, 0 at the left and the top.
    pub left: [u8; 2],
    /// The right stick, as the left.
    pub right: [u8; 2],
    /// The rear touchpad's corners touched: bit 0 top left, 1 top right, 2 bottom left, 3 bottom
    /// right (as seen from the front, holding the Vita).
    pub rear: u8,
}

/// The pad's last sample.
pub fn pad() -> PadSample {
    crate::platform_impl::input::pad()
}

/// Whether the buttons also arrive as keyboard input (✕ Enter, ○ and START Escape, the D-pad the
/// arrows, △ Tab, □ Backspace); on until a game reads the pad itself and turns it off. Turning it
/// off lets go of the keys held.
pub fn set_buttons_as_keys(on: bool) {
    crate::platform_impl::input::set_buttons_as_keys(on);
}
