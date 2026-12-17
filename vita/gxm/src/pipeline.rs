//! Pipelines: a vertex and a fragment program linked by the shader patcher for one vertex layout
//! and one blend mode, with their depth and cull state, and the draws made with them.

use crate::gpu::{Frame, Gpu};
use crate::mem::GpuAlloc;
use crate::shader::Program;
use crate::shader_name::Stage;
use crate::texture::Texture;
use crate::{GxmError, check};
use std::collections::HashMap;
use std::ffi::CStr;
use vitasdk_sys::*;

/// How one attribute is stored in the vertex.
#[derive(Clone, Copy, Debug)]
pub enum AttributeFormat {
    F32,
    /// 8-bit unsigned, normalised to 0..1 (colours).
    U8Normalized,
    /// 16-bit unsigned, normalised to 0..1 (texture coordinates in an atlas).
    U16Normalized,
    /// 16-bit signed integer, read as is (block positions within a section).
    S16,
}

impl AttributeFormat {
    fn gxm(self) -> u8 {
        (match self {
            Self::F32 => SCE_GXM_ATTRIBUTE_FORMAT_F32,
            Self::U8Normalized => SCE_GXM_ATTRIBUTE_FORMAT_U8N,
            Self::U16Normalized => SCE_GXM_ATTRIBUTE_FORMAT_U16N,
            Self::S16 => SCE_GXM_ATTRIBUTE_FORMAT_S16,
        }) as u8
    }
}

/// One attribute: the shader's parameter name, its byte offset, format and component count.
#[derive(Clone, Copy, Debug)]
pub struct VertexAttribute {
    pub name: &'static CStr,
    pub offset: u16,
    pub format: AttributeFormat,
    pub components: u8,
}

/// The vertex layout of one stream with 16-bit indices.
#[derive(Clone, Copy, Debug)]
pub struct VertexLayout {
    pub stride: u16,
    pub attributes: &'static [VertexAttribute],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blend {
    /// Writes the colour as is: no blending cost at all on the tile.
    Opaque,
    /// Standard alpha blending (UI, water, glass).
    Alpha,
    /// `RenderPipelines.CROSSHAIR`: `ONE_MINUS_DST_COLOR, ONE_MINUS_SRC_COLOR`, the colour behind
    /// inverted where the source is white. The fragment premultiplies its alpha, so transparent
    /// texels leave the colour behind as it is.
    Invert,
    /// `RenderPipelines.CRUMBLING`: `DST_COLOR, SRC_COLOR`, twice source times destination (mid
    /// grey leaves the colour behind as it is).
    Multiply,
    /// `SRC_ALPHA, ONE`: added to the colour behind (`BlendFunction.ADDITIVE` and
    /// `LIGHTNING`-style glows; the GUI's nausea swirl and text highlight).
    Add,
    /// `RenderPipelines.VIGNETTE`: `ZERO, ONE_MINUS_SRC_COLOR`, the colour behind darkened by the
    /// source.
    Darken,
    /// No colour written: the depth alone (`RenderTypes.waterMask`, a boat's water patch).
    DepthOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepthTest {
    /// Not tested, not written (UI on top).
    Off,
    /// Tested against nearer fragments and written (solid geometry).
    TestWrite,
    /// Tested but not written (translucent geometry over solid).
    TestOnly,
    /// Always passes and writes (the clear).
    AlwaysWrite,
    /// Passes only at the depth already written, not written (`RenderPipelines.GLINT`: the
    /// shimmer lands only where its item drew).
    Equal,
}

/// What a draw does with the stencil (`Gpu`'s depth surface carries 8 bits, 0 at each scene's
/// start): the glowing entities' outline marks their silhouettes, then draws around them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stencil {
    /// Not tested, not written: every other draw.
    Keep,
    /// Always passes and writes 1 where a fragment lands (a discarded one writes nothing).
    Mark,
    /// Passes only where the stencil isn't 1, writes nothing.
    Outside,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cull {
    None,
    /// Culls clockwise triangles: counter-clockwise ones face the camera.
    Back,
}

pub struct PipelineDesc<'a> {
    pub vertex: &'a Program,
    pub fragment: &'a Program,
    pub layout: VertexLayout,
    pub blend: Blend,
    pub depth: DepthTest,
    pub cull: Cull,
}

/// A linked pipeline. Its programs must stay registered while it lives.
pub struct Pipeline {
    vertex: *mut SceGxmVertexProgram,
    fragment: *mut SceGxmFragmentProgram,
    vertex_program: *const SceGxmProgram,
    fragment_program: *const SceGxmProgram,
    name: String,
    depth: DepthTest,
    cull: Cull,
    stencil: Stencil,
    parameters: HashMap<(&'static CStr, bool), *const SceGxmProgramParameter>,
}

impl Pipeline {
    pub fn new(gpu: &mut Gpu, desc: &PipelineDesc<'_>) -> Result<Self, GxmError> {
        debug_assert!(desc.vertex.stage == Stage::Vertex && desc.fragment.stage == Stage::Fragment);
        let name = format!("{}+{}", desc.vertex.name, desc.fragment.name);
        let mut attributes = Vec::with_capacity(desc.layout.attributes.len());
        for attribute in desc.layout.attributes {
            // SAFETY: the program is registered and alive; the name is NUL-terminated.
            let parameter = unsafe {
                sceGxmProgramFindParameterByName(desc.vertex.gxm(), attribute.name.as_ptr())
            };
            if parameter.is_null() {
                return Err(GxmError::MissingParameter {
                    program: desc.vertex.name.clone(),
                    parameter: attribute.name.to_str().unwrap_or("?"),
                });
            }
            attributes.push(SceGxmVertexAttribute {
                streamIndex: 0,
                offset: attribute.offset,
                format: attribute.format.gxm(),
                componentCount: attribute.components,
                // SAFETY: `parameter` is an attribute of the program above.
                regIndex: unsafe { sceGxmProgramParameterGetResourceIndex(parameter) } as u16,
            });
        }
        let stream = SceGxmVertexStream {
            stride: desc.layout.stride,
            indexSource: SCE_GXM_INDEX_SOURCE_INDEX_16BIT as u16,
        };
        let mut vertex = std::ptr::null_mut();
        // SAFETY: the attributes and stream describe the program's inputs; the patcher owns the result.
        check("sceGxmShaderPatcherCreateVertexProgram", unsafe {
            sceGxmShaderPatcherCreateVertexProgram(
                gpu.patcher,
                desc.vertex.id,
                attributes.as_ptr(),
                attributes.len() as u32,
                &stream,
                1,
                &mut vertex,
            )
        })?;
        // SAFETY: zeroed blend info is overwritten field by field below.
        let mut blend: SceGxmBlendInfo = unsafe { std::mem::zeroed() };
        blend.colorMask = SCE_GXM_COLOR_MASK_ALL as u8;
        blend.set_colorFunc(SCE_GXM_BLEND_FUNC_ADD as u8);
        blend.set_alphaFunc(SCE_GXM_BLEND_FUNC_ADD as u8);
        blend.set_colorSrc(SCE_GXM_BLEND_FACTOR_SRC_ALPHA as u8);
        blend.set_colorDst(SCE_GXM_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA as u8);
        blend.set_alphaSrc(SCE_GXM_BLEND_FACTOR_ONE as u8);
        blend.set_alphaDst(SCE_GXM_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA as u8);
        match desc.blend {
            Blend::Invert => {
                blend.set_colorSrc(SCE_GXM_BLEND_FACTOR_ONE_MINUS_DST_COLOR as u8);
                blend.set_colorDst(SCE_GXM_BLEND_FACTOR_ONE_MINUS_SRC_COLOR as u8);
                blend.set_alphaSrc(SCE_GXM_BLEND_FACTOR_ONE as u8);
                blend.set_alphaDst(SCE_GXM_BLEND_FACTOR_ZERO as u8);
            }
            Blend::Multiply => {
                blend.set_colorSrc(SCE_GXM_BLEND_FACTOR_DST_COLOR as u8);
                blend.set_colorDst(SCE_GXM_BLEND_FACTOR_SRC_COLOR as u8);
                blend.set_alphaSrc(SCE_GXM_BLEND_FACTOR_ZERO as u8);
                blend.set_alphaDst(SCE_GXM_BLEND_FACTOR_ONE as u8);
            }
            Blend::Add => {
                blend.set_colorSrc(SCE_GXM_BLEND_FACTOR_SRC_ALPHA as u8);
                blend.set_colorDst(SCE_GXM_BLEND_FACTOR_ONE as u8);
                blend.set_alphaSrc(SCE_GXM_BLEND_FACTOR_ZERO as u8);
                blend.set_alphaDst(SCE_GXM_BLEND_FACTOR_ONE as u8);
            }
            Blend::Darken => {
                blend.set_colorSrc(SCE_GXM_BLEND_FACTOR_ZERO as u8);
                blend.set_colorDst(SCE_GXM_BLEND_FACTOR_ONE_MINUS_SRC_COLOR as u8);
                blend.set_alphaSrc(SCE_GXM_BLEND_FACTOR_ZERO as u8);
                blend.set_alphaDst(SCE_GXM_BLEND_FACTOR_ONE as u8);
            }
            Blend::DepthOnly => blend.colorMask = SCE_GXM_COLOR_MASK_NONE as u8,
            Blend::Opaque | Blend::Alpha => {}
        }
        let blend_ptr = match desc.blend {
            Blend::Opaque => std::ptr::null(),
            Blend::Alpha
            | Blend::Invert
            | Blend::Multiply
            | Blend::Add
            | Blend::Darken
            | Blend::DepthOnly => &raw const blend,
        };
        let mut fragment = std::ptr::null_mut();
        // SAFETY: links the fragment program against the vertex program's outputs, for 8-bit RGBA.
        check("sceGxmShaderPatcherCreateFragmentProgram", unsafe {
            sceGxmShaderPatcherCreateFragmentProgram(
                gpu.patcher,
                desc.fragment.id,
                SCE_GXM_OUTPUT_REGISTER_FORMAT_UCHAR4,
                SCE_GXM_MULTISAMPLE_NONE,
                blend_ptr,
                desc.vertex.gxm(),
                &mut fragment,
            )
        })?;
        Ok(Self {
            vertex,
            fragment,
            vertex_program: desc.vertex.gxm(),
            fragment_program: desc.fragment.gxm(),
            name,
            depth: desc.depth,
            cull: desc.cull,
            stencil: Stencil::Keep,
            parameters: HashMap::new(),
        })
    }

    /// This pipeline with `stencil` ([`Stencil::Keep`] unless set).
    pub fn with_stencil(mut self, stencil: Stencil) -> Self {
        self.stencil = stencil;
        self
    }

    /// The uniform `name` of the vertex (`vertex = true`) or fragment program, looked up once.
    fn parameter(
        &mut self,
        name: &'static CStr,
        vertex: bool,
    ) -> Result<*const SceGxmProgramParameter, GxmError> {
        let program = if vertex {
            self.vertex_program
        } else {
            self.fragment_program
        };
        let found = *self.parameters.entry((name, vertex)).or_insert_with(|| {
            // SAFETY: the program is registered and alive; the name is NUL-terminated.
            unsafe { sceGxmProgramFindParameterByName(program, name.as_ptr()) }
        });
        if found.is_null() {
            return Err(GxmError::MissingParameter {
                program: self.name.clone(),
                parameter: name.to_str().unwrap_or("?"),
            });
        }
        Ok(found)
    }

    /// Releases the linked programs; the patcher may reuse them for another pipeline until then.
    pub fn release(self, gpu: &mut Gpu) {
        // SAFETY: both were created by this patcher and no frame in flight uses them (the caller
        // releases pipelines only after `sceGxmFinish`, at shutdown or a resource reload).
        unsafe {
            sceGxmShaderPatcherReleaseFragmentProgram(gpu.patcher, self.fragment);
            sceGxmShaderPatcherReleaseVertexProgram(gpu.patcher, self.vertex);
        }
    }
}

/// One indexed draw.
pub struct Draw<'a> {
    pub vertices: &'a GpuAlloc,
    pub indices: &'a GpuAlloc,
    pub index_count: u32,
    pub textures: &'a [&'a Texture],
    pub vertex_uniforms: &'a [(&'static CStr, &'a [f32])],
    pub fragment_uniforms: &'a [(&'static CStr, &'a [f32])],
}

impl Frame<'_> {
    /// Draws triangles with `pipeline`.
    pub fn draw(&mut self, pipeline: &mut Pipeline, draw: &Draw<'_>) -> Result<(), GxmError> {
        let context = self.gpu.context;
        let (depth_func, depth_write) = match pipeline.depth {
            DepthTest::Off => (SCE_GXM_DEPTH_FUNC_ALWAYS, SCE_GXM_DEPTH_WRITE_DISABLED),
            DepthTest::TestWrite => (SCE_GXM_DEPTH_FUNC_LESS_EQUAL, SCE_GXM_DEPTH_WRITE_ENABLED),
            DepthTest::TestOnly => (SCE_GXM_DEPTH_FUNC_LESS_EQUAL, SCE_GXM_DEPTH_WRITE_DISABLED),
            DepthTest::AlwaysWrite => (SCE_GXM_DEPTH_FUNC_ALWAYS, SCE_GXM_DEPTH_WRITE_ENABLED),
            DepthTest::Equal => (SCE_GXM_DEPTH_FUNC_EQUAL, SCE_GXM_DEPTH_WRITE_DISABLED),
        };
        let cull = match pipeline.cull {
            Cull::None => SCE_GXM_CULL_NONE,
            Cull::Back => SCE_GXM_CULL_CW,
        };
        let (stencil_func, stencil_op, stencil_write) = match pipeline.stencil {
            Stencil::Keep => (SCE_GXM_STENCIL_FUNC_ALWAYS, SCE_GXM_STENCIL_OP_KEEP, 0),
            Stencil::Mark => (
                SCE_GXM_STENCIL_FUNC_ALWAYS,
                SCE_GXM_STENCIL_OP_REPLACE,
                0xFF,
            ),
            Stencil::Outside => (SCE_GXM_STENCIL_FUNC_NOT_EQUAL, SCE_GXM_STENCIL_OP_KEEP, 0),
        };
        // SAFETY: a scene is open on this context; the programs are linked and alive.
        unsafe {
            sceGxmSetVertexProgram(context, pipeline.vertex);
            sceGxmSetFragmentProgram(context, pipeline.fragment);
            sceGxmSetFrontDepthFunc(context, depth_func);
            sceGxmSetFrontDepthWriteEnable(context, depth_write);
            sceGxmSetCullMode(context, cull);
            sceGxmSetFrontStencilFunc(
                context,
                stencil_func,
                stencil_op,
                stencil_op,
                stencil_op,
                0xFF,
                stencil_write,
            );
            sceGxmSetFrontStencilRef(context, 1);
        }
        if !draw.vertex_uniforms.is_empty() {
            let mut buffer = std::ptr::null_mut();
            // SAFETY: reserves this draw's vertex uniforms in the context's ring.
            check("sceGxmReserveVertexDefaultUniformBuffer", unsafe {
                sceGxmReserveVertexDefaultUniformBuffer(context, &mut buffer)
            })?;
            for &(name, data) in draw.vertex_uniforms {
                let parameter = pipeline.parameter(name, true)?;
                // SAFETY: writes `data.len()` floats into the reserved buffer at the parameter.
                unsafe {
                    sceGxmSetUniformDataF(buffer, parameter, 0, data.len() as u32, data.as_ptr())
                };
            }
        }
        if !draw.fragment_uniforms.is_empty() {
            let mut buffer = std::ptr::null_mut();
            // SAFETY: as above, for the fragment stage.
            check("sceGxmReserveFragmentDefaultUniformBuffer", unsafe {
                sceGxmReserveFragmentDefaultUniformBuffer(context, &mut buffer)
            })?;
            for &(name, data) in draw.fragment_uniforms {
                let parameter = pipeline.parameter(name, false)?;
                // SAFETY: as above.
                unsafe {
                    sceGxmSetUniformDataF(buffer, parameter, 0, data.len() as u32, data.as_ptr())
                };
            }
        }
        for (unit, texture) in draw.textures.iter().enumerate() {
            // SAFETY: the texture's memory is in the mapped heap and outlives the frame (`Gpu::retire`).
            check("sceGxmSetFragmentTexture", unsafe {
                sceGxmSetFragmentTexture(context, unit as u32, &texture.gxm)
            })?;
        }
        // SAFETY: the buffers are in the mapped heap and hold `index_count` indices into the vertices.
        unsafe {
            check(
                "sceGxmSetVertexStream",
                sceGxmSetVertexStream(context, 0, draw.vertices.ptr().cast()),
            )?;
            check(
                "sceGxmDraw",
                sceGxmDraw(
                    context,
                    SCE_GXM_PRIMITIVE_TRIANGLES,
                    SCE_GXM_INDEX_FORMAT_U16,
                    draw.indices.ptr().cast(),
                    draw.index_count,
                ),
            )?;
        }
        Ok(())
    }
}

impl Gpu {
    /// Copies `data` into a new VMEM allocation (vertex or index data, uniform tables).
    pub fn upload<T: Copy>(&mut self, data: &[T]) -> Result<GpuAlloc, GxmError> {
        let bytes = std::mem::size_of_val(data) as u32;
        let alloc = self.vram.alloc(bytes, 16)?;
        // SAFETY: the allocation is new, holds `bytes` bytes, and the GPU has not seen it yet.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), alloc.ptr(), bytes as usize)
        };
        Ok(alloc)
    }
}

const CLEAR_LAYOUT: VertexLayout = VertexLayout {
    stride: 8,
    attributes: &[VertexAttribute {
        name: c"aPosition",
        offset: 0,
        format: AttributeFormat::F32,
        components: 2,
    }],
};

/// The clear: GXM has no clear command, so a screen-sized quad at the far plane writes the colour
/// and resets depth. On a tile-based GPU this costs one pass the tiles make anyway.
pub(crate) struct ClearPipeline {
    pipeline: Pipeline,
    vertices: GpuAlloc,
    indices: GpuAlloc,
}

impl ClearPipeline {
    pub(crate) fn new(gpu: &mut Gpu) -> Result<Self, GxmError> {
        let vertex = Program::load(
            gpu,
            "clear_v",
            Stage::Vertex,
            include_str!("../shaders/clear_v.cg"),
        )?;
        let fragment = Program::load(
            gpu,
            "clear_f",
            Stage::Fragment,
            include_str!("../shaders/clear_f.cg"),
        )?;
        let pipeline = Pipeline::new(
            gpu,
            &PipelineDesc {
                vertex: &vertex,
                fragment: &fragment,
                layout: CLEAR_LAYOUT,
                blend: Blend::Opaque,
                depth: DepthTest::AlwaysWrite,
                cull: Cull::None,
            },
        )?;
        // The programs stay registered for the process's life: the clear runs every frame.
        std::mem::forget((vertex, fragment));
        let vertices = gpu.upload(&[[-1.0f32, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]])?;
        let indices = gpu.upload(&[0u16, 1, 2, 2, 1, 3])?;
        Ok(Self {
            pipeline,
            vertices,
            indices,
        })
    }

    pub(crate) fn draw(mut self_: Self, frame: &mut Frame<'_>, rgba: [f32; 4]) -> Self {
        let vertices = self_.vertices;
        let indices = self_.indices;
        let _ = frame.draw(
            &mut self_.pipeline,
            &Draw {
                vertices: &vertices,
                indices: &indices,
                index_count: 6,
                textures: &[],
                vertex_uniforms: &[],
                fragment_uniforms: &[(c"uColor", &rgba)],
            },
        );
        self_
    }
}
