//! Legacy Gamma's pass: while it is on, a frame draws into an off-screen surface, and a second
//! scene draws that surface into the display buffer with each channel raised to a power (the
//! console editions' gamma, as Legacy4J applies it after the GUI). The whole picture, menus and
//! HUD included, gets lighter, which is what keeps the game readable in bright rooms and
//! sunlight.
//!
//! It costs a second scene a frame: one 960 x 544 textured quad, the frame read back from VMEM and
//! written again. Off (the default), frames are one scene straight into the display buffer, as
//! the rest of this crate wants them.

use crate::gpu::{DISPLAY_HEIGHT, DISPLAY_STRIDE, DISPLAY_WIDTH, Frame};
use crate::mem::GpuAlloc;
use crate::pipeline::{
    AttributeFormat, Blend, Cull, DepthTest, Draw, Pipeline, PipelineDesc, VertexAttribute,
    VertexLayout,
};
use crate::shader::Program;
use crate::shader_name::Stage;
use crate::texture::Texture;
use crate::{Gpu, GxmError, check};
use vitasdk_sys::*;

const LAYOUT: VertexLayout = VertexLayout {
    stride: 16,
    attributes: &[
        VertexAttribute {
            name: c"aPosition",
            offset: 0,
            format: AttributeFormat::F32,
            components: 2,
        },
        VertexAttribute {
            name: c"aTexcoord",
            offset: 8,
            format: AttributeFormat::F32,
            components: 2,
        },
    ],
};

/// The off-screen surface a frame draws into, the same memory as a texture, and the pipeline
/// that draws it to the display.
pub(crate) struct GammaPass {
    pub(crate) surface: SceGxmColorSurface,
    texture: Texture,
    pipeline: Pipeline,
    vertices: GpuAlloc,
    indices: GpuAlloc,
}

impl GammaPass {
    /// The surface's VMEM: as the display buffers, whole MiB.
    pub(crate) const BYTES: u32 = (4 * DISPLAY_STRIDE * DISPLAY_HEIGHT).next_multiple_of(1024 * 1024);

    pub(crate) fn new(gpu: &mut Gpu) -> Result<Self, GxmError> {
        // Page aligned, as the display buffers.
        let memory = gpu.vram.alloc(Self::BYTES, 4096)?;
        // SAFETY: an all-zero surface is a valid out-parameter for its initializer.
        let mut surface: SceGxmColorSurface = unsafe { std::mem::zeroed() };
        // SAFETY: the memory holds a whole 960 x 544 RGBA8 surface.
        check("sceGxmColorSurfaceInit(gamma)", unsafe {
            sceGxmColorSurfaceInit(
                &mut surface,
                SCE_GXM_COLOR_FORMAT_A8B8G8R8,
                SCE_GXM_COLOR_SURFACE_LINEAR,
                SCE_GXM_COLOR_SURFACE_SCALE_NONE,
                SCE_GXM_OUTPUT_REGISTER_SIZE_32BIT,
                DISPLAY_WIDTH,
                DISPLAY_HEIGHT,
                DISPLAY_STRIDE,
                memory.ptr().cast(),
            )
        })?;
        let texture = Texture::over_surface(memory, DISPLAY_STRIDE, DISPLAY_HEIGHT)?;
        let vertex = Program::load(
            gpu,
            "gamma_v",
            Stage::Vertex,
            include_str!("../shaders/gamma_v.cg"),
        )?;
        let fragment = Program::load(
            gpu,
            "gamma_f",
            Stage::Fragment,
            include_str!("../shaders/gamma_f.cg"),
        )?;
        let pipeline = Pipeline::new(
            gpu,
            &PipelineDesc {
                vertex: &vertex,
                fragment: &fragment,
                layout: LAYOUT,
                blend: Blend::Opaque,
                depth: DepthTest::Off,
                cull: Cull::None,
            },
        )?;
        // The programs stay registered for the process's life, as the clear's.
        std::mem::forget((vertex, fragment));
        // Clip space y up, the surface's first row on top: the top left corner reads texel (0, 0).
        let vertices = gpu.upload(&[
            [-1.0f32, 1.0, 0.0, 0.0],
            [1.0, 1.0, 1.0, 0.0],
            [-1.0, -1.0, 0.0, 1.0],
            [1.0, -1.0, 1.0, 1.0],
        ])?;
        let indices = gpu.upload(&[0u16, 1, 2, 2, 1, 3])?;
        Ok(Self {
            surface,
            texture,
            pipeline,
            vertices,
            indices,
        })
    }

    /// Draws the off-screen frame into the scene open on `frame` (the display buffer's), each
    /// channel raised to `power`.
    pub(crate) fn draw(&mut self, frame: &mut Frame<'_>, power: f32) -> Result<(), GxmError> {
        frame.draw(
            &mut self.pipeline,
            &Draw {
                vertices: &self.vertices,
                indices: &self.indices,
                index_count: 6,
                textures: &[&self.texture],
                vertex_uniforms: &[],
                fragment_uniforms: &[(c"uPower", &[power])],
            },
        )
    }
}
