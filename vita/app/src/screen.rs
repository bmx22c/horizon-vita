//! Text straight to a framebuffer, without the GPU: the probe's report, and the bring-up's error
//! screen when sceGxm can't start.

use crate::font;
use std::ffi::c_void;
use std::ptr::null_mut;
use vitasdk_sys::*;

const W: usize = 960;
const H: usize = 544;
/// 960 x 544 x 4 bytes, rounded up to the 256 KiB a CDRAM block is sized in.
const FRAMEBUFFER_BYTES: u32 = 2 * 1024 * 1024;

// Colours are 0xAABBGGRR.
pub const BACKGROUND: u32 = 0xFF20_1A16;
pub const WHITE: u32 = 0xFFEE_EEEE;
pub const GOOD: u32 = 0xFF66_DD66;
pub const BAD: u32 = 0xFF55_55FF;
pub const NOTE: u32 = 0xFF55_DDFF;

pub struct Screen {
    pixels: &'static mut [u32],
    row: usize,
}

impl Screen {
    pub fn new() -> Option<Self> {
        // SAFETY: allocates a CDRAM block for the display and reads its base address.
        let base = unsafe {
            let uid = sceKernelAllocMemBlock(
                c"horizon_display".as_ptr(),
                SCE_KERNEL_MEMBLOCK_TYPE_USER_CDRAM_RW,
                FRAMEBUFFER_BYTES,
                null_mut(),
            );
            if uid < 0 {
                return None;
            }
            let mut base: *mut c_void = null_mut();
            if sceKernelGetMemBlockBase(uid, &mut base) < 0 || base.is_null() {
                return None;
            }
            base
        };
        // SAFETY: the block is FRAMEBUFFER_BYTES >= W * H * 4, mapped for this process, and never freed.
        let pixels = unsafe { std::slice::from_raw_parts_mut(base.cast::<u32>(), W * H) };
        pixels.fill(BACKGROUND);
        let frame = SceDisplayFrameBuf {
            size: size_of::<SceDisplayFrameBuf>() as u32,
            base,
            pitch: W as u32,
            pixelformat: SCE_DISPLAY_PIXELFORMAT_A8B8G8R8,
            width: W as u32,
            height: H as u32,
        };
        // SAFETY: `frame` describes the block above.
        if unsafe { sceDisplaySetFrameBuf(&frame, SCE_DISPLAY_SETBUF_NEXTFRAME) } < 0 {
            return None;
        }
        Some(Screen { pixels, row: 0 })
    }

    /// One line of text, wrapped at the screen's width.
    pub fn line(&mut self, text: &str, colour: u32) {
        let per_line = (W - 16) / 8;
        let bytes = text.as_bytes();
        let mut start = 0;
        loop {
            let end = (start + per_line).min(bytes.len());
            self.text_row(&bytes[start..end], colour);
            start = end;
            if start >= bytes.len() {
                break;
            }
        }
    }

    fn text_row(&mut self, bytes: &[u8], colour: u32) {
        let top = 8 + self.row * 18;
        if top + 16 > H {
            return;
        }
        for (column, &byte) in bytes.iter().enumerate() {
            let glyph = byte
                .checked_sub(font::FIRST)
                .and_then(|i| font::GLYPHS.get(usize::from(i)));
            let Some(glyph) = glyph else { continue };
            let left = 8 + column * 8;
            for (y, bits) in glyph.iter().enumerate() {
                let row = &mut self.pixels[(top + y) * W + left..][..8];
                for (x, pixel) in row.iter_mut().enumerate() {
                    if bits & (0x80 >> x) != 0 {
                        *pixel = colour;
                    }
                }
            }
        }
        self.row += 1;
    }
}
