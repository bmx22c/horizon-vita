//! Horizon's graphics foundation on the PS Vita, over sceGxm.
//!
//! The Vita's GPU (PowerVR SGX543MP4+) is a tile-based deferred renderer: it bins a whole scene's
//! triangles, then shades each 32 x 32 tile on chip and writes it out once. So this crate draws
//! each frame as one scene into the display buffer, keeps depth on chip (it is never stored back
//! to memory), and avoids anything that would split a scene and flush tiles (reading the frame
//! back, mid-frame render-target switches).
//!
//! - [`mem`]: one VMEM (CDRAM) heap for everything the GPU reads or writes, its peak use reported.
//! - [`gpu`]: start-up, the display buffers and the frame loop, locked to 30 FPS (every second
//!   vertical blank of the 59.94 Hz screen).
//! - [`shader`]: Cg shaders compiled on the console with vitaShaRK, cached as `.gxp` files, and
//!   taken from the application's own `app0:shaders/` first so players never need the compiler.
//! - [`pipeline`]: vertex layouts, blending and depth state, uniforms, draws.
//! - [`texture`]: RGBA8 textures in VMEM.
//! - `gamma`: Legacy Gamma, the one pass that draws a frame a second time (off by default).
//!
//! Off the Vita only the plain bookkeeping (and its tests) is built, so the rest of the game can
//! depend on the crate unconditionally.

pub mod free_list;
#[cfg(target_os = "vita")]
mod gamma;
#[cfg(target_os = "vita")]
pub mod gpu;
#[cfg(target_os = "vita")]
pub mod mem;
#[cfg(target_os = "vita")]
pub mod page;
#[cfg(target_os = "vita")]
pub mod pipeline;
#[cfg(target_os = "vita")]
pub mod shader;
pub mod shader_name;
#[cfg(target_os = "vita")]
pub mod texture;

pub use shader_name::Stage;

/// Cg sources of Horizon's pipelines, each with its precision choices explained in comments.
pub mod sources {
    pub const TEXTURED_V: &str = include_str!("../shaders/textured_v.cg");
    pub const TEXTURED_F: &str = include_str!("../shaders/textured_f.cg");
    pub const HUD_V: &str = include_str!("../shaders/hud_v.cg");
    pub const HUD_F: &str = include_str!("../shaders/hud_f.cg");
    pub const TERRAIN_V: &str = include_str!("../shaders/terrain_v.cg");
    pub const TERRAIN_F: &str = include_str!("../shaders/terrain_f.cg");
    pub const TERRAIN_CUTOUT_F: &str = include_str!("../shaders/terrain_cutout_f.cg");
    pub const TERRAIN_TRANSLUCENT_F: &str = include_str!("../shaders/terrain_translucent_f.cg");
    pub const HUD_INVERT_F: &str = include_str!("../shaders/hud_invert_f.cg");
    pub const ENTITY_V: &str = include_str!("../shaders/entity_v.cg");
    pub const ENTITY_F: &str = include_str!("../shaders/entity_f.cg");
    pub const CRACK_F: &str = include_str!("../shaders/crack_f.cg");
    pub const SKY_V: &str = include_str!("../shaders/sky_v.cg");
    pub const SKY_F: &str = include_str!("../shaders/sky_f.cg");
    pub const ENTITY_ADD_F: &str = include_str!("../shaders/entity_add_f.cg");
    pub const ENTITY_TRANSLUCENT_F: &str = include_str!("../shaders/entity_translucent_f.cg");
    pub const GLINT_F: &str = include_str!("../shaders/glint_f.cg");
    pub const PORTAL_V: &str = include_str!("../shaders/portal_v.cg");
    pub const PORTAL_F: &str = include_str!("../shaders/portal_f.cg");
    pub const HUD_GLINT_V: &str = include_str!("../shaders/hud_glint_v.cg");
    pub const HUD_GLINT_F: &str = include_str!("../shaders/hud_glint_f.cg");
    pub const OUTLINE_V: &str = include_str!("../shaders/outline_v.cg");
    pub const OUTLINE_F: &str = include_str!("../shaders/outline_f.cg");
    pub const FAR_V: &str = include_str!("../shaders/far_v.cg");
    pub const FAR_F: &str = include_str!("../shaders/far_f.cg");
}
#[cfg(target_os = "vita")]
pub use {
    gpu::{Frame, Gpu, GpuConfig},
    mem::{FrameStream, GpuAlloc, VramHeap},
    pipeline::{
        AttributeFormat, Blend, Cull, DepthTest, Draw, Pipeline, PipelineDesc, Stencil,
        VertexAttribute, VertexLayout,
    },
    shader::Program,
    texture::Texture,
};

/// What went wrong, with the sceGxm or kernel error code where there is one.
#[cfg(target_os = "vita")]
#[derive(Debug, Clone)]
pub enum GxmError {
    /// A system call failed: what was being done, and its (negative) result.
    Call(&'static str, i32),
    /// The VMEM heap has no room: [VMEM-bound].
    OutOfVram { wanted: u32, free: u32 },
    /// A shader could not be compiled or loaded; the compiler's messages.
    Shader { name: String, log: String },
    /// A shader lacks a parameter the pipeline names.
    MissingParameter {
        program: String,
        parameter: &'static str,
    },
}

#[cfg(target_os = "vita")]
impl std::fmt::Display for GxmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Call(what, code) => write!(f, "{what} failed: 0x{:08X}", *code as u32),
            Self::OutOfVram { wanted, free } => write!(
                f,
                "[VMEM-bound] VMEM exhausted: {wanted} bytes wanted, {free} free (largest gap smaller)"
            ),
            Self::Shader { name, log } => write!(f, "shader {name}: {log}"),
            Self::MissingParameter { program, parameter } => {
                write!(f, "shader {program} has no parameter {parameter}")
            }
        }
    }
}

#[cfg(target_os = "vita")]
impl std::error::Error for GxmError {}

#[cfg(target_os = "vita")]
/// Turns a negative sceGxm or kernel result into [`GxmError::Call`].
pub(crate) fn check(what: &'static str, result: i32) -> Result<i32, GxmError> {
    if result < 0 {
        Err(GxmError::Call(what, result))
    } else {
        Ok(result)
    }
}
