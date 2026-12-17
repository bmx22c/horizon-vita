//! Textures in VMEM.

use crate::gpu::Gpu;
use crate::mem::GpuAlloc;
use crate::{GxmError, check};
use vitasdk_sys::*;

/// An RGBA8 texture, sampled with nearest-neighbour filtering (Minecraft's look, and the cheapest
/// filter on the SGX) and repeating at its edges.
pub struct Texture {
    pub(crate) gxm: SceGxmTexture,
    memory: GpuAlloc,
    width: u32,
    height: u32,
}

impl Texture {
    /// Uploads `pixels` (RGBA, row by row). A linear texture's rows are padded to 8 texels.
    pub fn rgba8(gpu: &mut Gpu, width: u32, height: u32, pixels: &[u8]) -> Result<Self, GxmError> {
        assert_eq!(
            pixels.len(),
            (width * height * 4) as usize,
            "pixels must be width x height RGBA"
        );
        let stride = width.next_multiple_of(8);
        let memory = gpu.vram().alloc(stride * height * 4, 256)?;
        for row in 0..height as usize {
            let source = &pixels[row * width as usize * 4..][..width as usize * 4];
            // SAFETY: the destination row lies inside the new allocation; the GPU hasn't seen it yet.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    source.as_ptr(),
                    memory.ptr().add(row * stride as usize * 4),
                    source.len(),
                );
            }
        }
        // SAFETY: an all-zero texture is a valid out-parameter for its initializer.
        let mut gxm: SceGxmTexture = unsafe { std::mem::zeroed() };
        // SAFETY: the memory holds `stride x height` RGBA8 texels; formats and sizes are in range.
        unsafe {
            check(
                "sceGxmTextureInitLinear",
                sceGxmTextureInitLinear(
                    &mut gxm,
                    memory.ptr().cast(),
                    SCE_GXM_TEXTURE_FORMAT_U8U8U8U8_ABGR,
                    // The real width: sceGxm pads each row to 8 texels itself, as laid out above.
                    width,
                    height,
                    0,
                ),
            )?;
            sceGxmTextureSetMinFilter(&mut gxm, SCE_GXM_TEXTURE_FILTER_POINT);
            sceGxmTextureSetMagFilter(&mut gxm, SCE_GXM_TEXTURE_FILTER_POINT);
            sceGxmTextureSetUAddrMode(&mut gxm, SCE_GXM_TEXTURE_ADDR_REPEAT);
            sceGxmTextureSetVAddrMode(&mut gxm, SCE_GXM_TEXTURE_ADDR_REPEAT);
        }
        Ok(Self {
            gxm,
            memory,
            width,
            height,
        })
    }

    /// A texture over `memory`, a `width` x `height` RGBA8 colour surface the GPU draws into
    /// (`width` a multiple of 8, the surface's row length), read texel for texel: point
    /// filtering, clamped at the edges.
    pub(crate) fn over_surface(
        memory: GpuAlloc,
        width: u32,
        height: u32,
    ) -> Result<Self, GxmError> {
        debug_assert!(width.is_multiple_of(8));
        // SAFETY: an all-zero texture is a valid out-parameter for its initializer.
        let mut gxm: SceGxmTexture = unsafe { std::mem::zeroed() };
        // SAFETY: the memory holds `width x height` RGBA8 texels, rows unpadded at this width.
        unsafe {
            check(
                "sceGxmTextureInitLinear",
                sceGxmTextureInitLinear(
                    &mut gxm,
                    memory.ptr().cast(),
                    SCE_GXM_TEXTURE_FORMAT_U8U8U8U8_ABGR,
                    width,
                    height,
                    0,
                ),
            )?;
            sceGxmTextureSetMinFilter(&mut gxm, SCE_GXM_TEXTURE_FILTER_POINT);
            sceGxmTextureSetMagFilter(&mut gxm, SCE_GXM_TEXTURE_FILTER_POINT);
            sceGxmTextureSetUAddrMode(&mut gxm, SCE_GXM_TEXTURE_ADDR_CLAMP);
            sceGxmTextureSetVAddrMode(&mut gxm, SCE_GXM_TEXTURE_ADDR_CLAMP);
        }
        Ok(Self {
            gxm,
            memory,
            width,
            height,
        })
    }

    /// Copies `rgba` (`w` by `h` texels, row by row) into the texture at `x, y`: glyphs rasterized
    /// into the font atlas while the game runs. Texels outside the texture are skipped.
    ///
    /// The GPU may be sampling other parts of the texture for frames in flight; this writes only
    /// texels no earlier frame drew with (new glyphs go into free space), so it needs no wait.
    pub fn write_rect(&mut self, x: u32, y: u32, w: u32, h: u32, rgba: &[u8]) {
        let stride = self.width.next_multiple_of(8) as usize * 4;
        let w_in = w.min(self.width.saturating_sub(x)) as usize;
        for row in 0..h.min(self.height.saturating_sub(y)) as usize {
            let source = &rgba[row * w as usize * 4..][..w_in * 4];
            let offset = (y as usize + row) * stride + x as usize * 4;
            // SAFETY: the destination row stays inside the texture's allocation (clamped above).
            unsafe {
                std::ptr::copy_nonoverlapping(
                    source.as_ptr(),
                    self.memory.ptr().add(offset),
                    source.len(),
                );
            }
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Frees the texture once the frames in flight are done with it.
    pub fn release(self, gpu: &mut Gpu) {
        gpu.retire(self.memory);
    }
}
