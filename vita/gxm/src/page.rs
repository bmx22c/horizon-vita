//! A page drawn by the CPU, for screens that must come up at once without the renderer: two
//! 960 x 544 framebuffers in CDRAM, one shown (`sceDisplaySetFrameBuf`) while the other is drawn,
//! no GXM, and the buttons and the front touch screen read directly. The account page the LiveArea button
//! opens uses it before the game loads anything.

use vitasdk_sys as sys;

pub const WIDTH: usize = 960;
pub const HEIGHT: usize = 544;
/// One framebuffer's size, rounded to the 256 KiB CDRAM blocks come in.
const BYTES: u32 = ((WIDTH * HEIGHT * 4) as u32).next_multiple_of(256 * 1024);
/// One framebuffer's pixels: [`BYTES`] apart in the block.
const STRIDE: usize = BYTES as usize / 4;

/// What the player did since the last [`Page::input`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Input {
    /// ✕ pressed (confirm).
    pub cross: bool,
    /// ○ pressed (back).
    pub circle: bool,
    /// Left or right on the D-pad pressed (moves between buttons side by side).
    pub left: bool,
    pub right: bool,
    /// A touch that ended where it began (within 24 pixels), in screen pixels: a tap, not a
    /// slide or a touch still held.
    pub tap: Option<(i32, i32)>,
}

pub struct Page {
    uid: sys::SceUID,
    /// Both framebuffers, one after the other.
    base: *mut u32,
    /// The framebuffer the display shows (0 or 1); [`Page::pixels`] is the other one.
    shown: usize,
    buttons: u32,
    /// Where the touch under way began and where it is now.
    touch: Option<((i32, i32), (i32, i32))>,
}

impl Page {
    /// Takes the display. `None` when the memory or the display refuses.
    pub fn new() -> Option<Self> {
        // SAFETY: a named CDRAM block of two framebuffers; its base is read back below.
        let uid = unsafe {
            sys::sceKernelAllocMemBlock(
                c"horizon_page".as_ptr(),
                sys::SCE_KERNEL_MEMBLOCK_TYPE_USER_CDRAM_RW,
                2 * BYTES,
                core::ptr::null_mut(),
            )
        };
        if uid < 0 {
            return None;
        }
        let mut base = core::ptr::null_mut();
        // SAFETY: `uid` is the block just allocated.
        if unsafe { sys::sceKernelGetMemBlockBase(uid, &mut base) } < 0 {
            return None;
        }
        // SAFETY: the front touch panel's sampling; no pointers.
        unsafe { sys::sceTouchSetSamplingState(0, 1) };
        let page = Self {
            uid,
            base: base.cast(),
            shown: 0,
            // Buttons held as the page opens (the one that opened it) don't count as presses.
            buttons: u32::MAX,
            touch: None,
        };
        // Black until the first page is drawn, not what the memory held.
        // SAFETY: the block holds both framebuffers and lives as long as `page`.
        unsafe { core::slice::from_raw_parts_mut(page.base, 2 * STRIDE) }.fill(0xFF00_0000);
        page.show(0).then_some(page)
    }

    /// The pixels of the framebuffer not shown, row by row, each `0xAABBGGRR`: draw the whole
    /// page there, then [`Page::present`] it.
    pub fn pixels(&mut self) -> &mut [u32] {
        let hidden = 1 - self.shown;
        // SAFETY: the block holds two framebuffers of at least WIDTH x HEIGHT pixels each and
        // lives as long as `self`; the hidden one isn't read by the display.
        unsafe { core::slice::from_raw_parts_mut(self.base.add(hidden * STRIDE), WIDTH * HEIGHT) }
    }

    /// Shows the framebuffer [`Page::pixels`] drew, from the next vertical blank on, and waits
    /// for it: the display never shows a page half drawn.
    pub fn present(&mut self) {
        let hidden = 1 - self.shown;
        if self.show(hidden) {
            // SAFETY: no arguments.
            unsafe { sys::sceDisplayWaitSetFrameBuf() };
            self.shown = hidden;
        }
    }

    fn show(&self, which: usize) -> bool {
        let frame = sys::SceDisplayFrameBuf {
            size: core::mem::size_of::<sys::SceDisplayFrameBuf>() as u32,
            // SAFETY: `which` is 0 or 1, inside the block.
            base: unsafe { self.base.add(which * STRIDE) }.cast(),
            pitch: WIDTH as u32,
            pixelformat: sys::SCE_DISPLAY_PIXELFORMAT_A8B8G8R8,
            width: WIDTH as u32,
            height: HEIGHT as u32,
        };
        // SAFETY: `frame` names this page's block, alive while it is shown.
        unsafe { sys::sceDisplaySetFrameBuf(&frame, sys::SCE_DISPLAY_SETBUF_NEXTFRAME) >= 0 }
    }

    /// Waits for the next vertical blank: the page's pace.
    pub fn wait(&self) {
        // SAFETY: no arguments.
        unsafe { sys::sceDisplayWaitVblankStart() };
    }

    /// The buttons newly pressed and a touch newly begun.
    pub fn input(&mut self) -> Input {
        // SAFETY: plain output structs for the calls to fill.
        let mut pad: sys::SceCtrlData = unsafe { core::mem::zeroed() };
        let mut touch: sys::SceTouchData = unsafe { core::mem::zeroed() };
        // SAFETY: one sample into each, alive for the calls.
        unsafe {
            sys::sceCtrlPeekBufferPositive(0, &mut pad, 1);
            sys::sceTouchPeek(0, &mut touch, 1);
        }
        let pressed = pad.buttons & !self.buttons;
        self.buttons = pad.buttons;
        // The front panel reports 1920 x 1088: twice the screen's pixels.
        let now = (touch.reportNum > 0).then(|| {
            let r = touch.report[0];
            (i32::from(r.x) / 2, i32::from(r.y) / 2)
        });
        let tap = match (self.touch, now) {
            (Some((start, last)), None)
                if (start.0 - last.0).abs() <= 24 && (start.1 - last.1).abs() <= 24 =>
            {
                Some(last)
            }
            _ => None,
        };
        self.touch = now.map(|at| (self.touch.map_or(at, |(start, _)| start), at));
        Input {
            cross: pressed & sys::SCE_CTRL_CROSS != 0,
            circle: pressed & sys::SCE_CTRL_CIRCLE != 0,
            left: pressed & sys::SCE_CTRL_LEFT != 0,
            right: pressed & sys::SCE_CTRL_RIGHT != 0,
            tap,
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: the block this page allocated; the process ends right after the page.
        unsafe { sys::sceKernelFreeMemBlock(self.uid) };
    }
}
