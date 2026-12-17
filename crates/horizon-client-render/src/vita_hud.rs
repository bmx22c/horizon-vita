//! The 2D overlay on the PS Vita, through sceGxm (`horizon-vita-gxm`): the same [`HudBatch`] and
//! [`HudAtlas`] the wgpu renderer draws, so every screen built on them (menus, the title screen,
//! the HUD, text) reaches the Vita without the game knowing which renderer it has.
//!
//! The vertices go to the GPU as they are ([`HudVertex`] is the vertex format), streamed into one
//! VMEM region per frame slot. Runs the Vita can't draw yet are skipped and named once in the log.

use crate::hud::{Blend, HudAtlas, HudBatch, HudVertex};
use crate::vita_terrain::{TerrainView, VitaTerrain};
use horizon_vita_gxm::{
    AttributeFormat, Cull, DepthTest, Draw, FrameStream, Gpu, GpuAlloc, GpuConfig, GxmError,
    Pipeline, PipelineDesc, Program, Stage, Texture, VertexAttribute, VertexLayout, sources,
};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Streamed overlay vertices per frame slot: 2 MiB, about 58,000 vertices (9,700 quads).
const STREAM_BYTES: u32 = 2 * 1024 * 1024;
/// Streamed entity and hand vertices per frame slot: 512 KiB, 8,192 quads.
const ENTITY_STREAM_BYTES: u32 = 512 * 1024;
/// The most vertices one draw takes: 16-bit indices, rounded down to whole triangles.
const DRAW_VERTICES: u32 = 65_535 / 3 * 3;

const LAYOUT: VertexLayout = VertexLayout {
    stride: size_of::<HudVertex>() as u16,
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
        VertexAttribute {
            name: c"aColor",
            offset: 16,
            format: AttributeFormat::U8Normalized,
            components: 4,
        },
    ],
};

/// [`LAYOUT`]'s position and atlas UV, with the glint coordinates (`HudVertex::glint_uv`).
const GLINT_LAYOUT: VertexLayout = VertexLayout {
    stride: size_of::<HudVertex>() as u16,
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
        VertexAttribute {
            name: c"aGlint",
            offset: 24,
            format: AttributeFormat::F32,
            components: 2,
        },
    ],
};

/// The Vita's overlay renderer.
pub struct VitaHud {
    gpu: Gpu,
    pipeline: Pipeline,
    /// The crosshair's runs (`Blend::Invert`).
    invert: Pipeline,
    /// Additive runs (`Blend::Additive`, `AlphaAdd`: the nausea swirl, text highlight).
    add: Pipeline,
    /// The vignette's runs (`Blend::Vignette`): the screen darkened by the texture.
    darken: Pipeline,
    /// An item's enchantment glint in a menu (`Blend::DepthGlint`), added over it.
    glint: Pipeline,
    _programs: (Program, Program, Program, Program, Program),
    /// The atlas texture and the atlas revision it holds.
    atlas: Option<(u64, Texture)>,
    stream: FrameStream,
    /// The frame's entity quads (`TerrainView::entities`).
    entity_stream: FrameStream,
    /// 0, 1, 2 ... as 16-bit indices: the overlay is a plain triangle list.
    indices: GpuAlloc,
    skipped: HashSet<&'static str>,
    last_log: Instant,
    /// The world's terrain, made the first time a frame has a world.
    terrain: Option<VitaTerrain>,
    /// Set when the terrain could not be made: the frames go on without it.
    terrain_failed: bool,
    /// Legacy Gamma's failure, once logged.
    gamma_logged: bool,
    /// The live threads as last logged (`vita_threads::line`), logged again when they change.
    threads_logged: String,
    /// The frame each of the atlas's animated sprites shows (`HudAtlas::sprite_animations`),
    /// `usize::MAX` before its first, and the 20 Hz tick they were last stepped at.
    animated: Vec<usize>,
    animated_tick: u64,
    /// When the overlay started: the animations' clock.
    started: Instant,
}

impl VitaHud {
    /// Starts sceGxm (one per process) and builds the overlay pipeline.
    pub fn new() -> Result<Self, GxmError> {
        let mut gpu = Gpu::new(GpuConfig::default())?;
        let vertex = Program::load(&mut gpu, "hud_v", Stage::Vertex, sources::HUD_V)?;
        let fragment = Program::load(&mut gpu, "hud_f", Stage::Fragment, sources::HUD_F)?;
        let invert_fragment = Program::load(
            &mut gpu,
            "hud_invert_f",
            Stage::Fragment,
            sources::HUD_INVERT_F,
        )?;
        let mut pipeline = |fragment: &Program, blend| {
            Pipeline::new(
                &mut gpu,
                &PipelineDesc {
                    vertex: &vertex,
                    fragment,
                    layout: LAYOUT,
                    blend,
                    depth: DepthTest::Off,
                    cull: Cull::None,
                },
            )
        };
        let invert = pipeline(&invert_fragment, horizon_vita_gxm::Blend::Invert)?;
        let add = pipeline(&fragment, horizon_vita_gxm::Blend::Add)?;
        let darken = pipeline(&fragment, horizon_vita_gxm::Blend::Darken)?;
        let pipeline = pipeline(&fragment, horizon_vita_gxm::Blend::Alpha)?;
        let glint_vertex =
            Program::load(&mut gpu, "hud_glint_v", Stage::Vertex, sources::HUD_GLINT_V)?;
        let glint_fragment = Program::load(
            &mut gpu,
            "hud_glint_f",
            Stage::Fragment,
            sources::HUD_GLINT_F,
        )?;
        let glint = Pipeline::new(
            &mut gpu,
            &PipelineDesc {
                vertex: &glint_vertex,
                fragment: &glint_fragment,
                layout: GLINT_LAYOUT,
                blend: horizon_vita_gxm::Blend::Add,
                depth: DepthTest::Off,
                cull: Cull::None,
            },
        )?;
        let stream = FrameStream::new(&mut gpu, STREAM_BYTES)?;
        let entity_stream = FrameStream::new(&mut gpu, ENTITY_STREAM_BYTES)?;
        let sequence: Vec<u16> = (0..DRAW_VERTICES as u16).collect();
        let indices = gpu.upload(&sequence)?;
        log::info!("Vita overlay ready: {}", gpu.vram_line());
        Ok(Self {
            gpu,
            pipeline,
            invert,
            add,
            darken,
            glint,
            _programs: (
                vertex,
                fragment,
                invert_fragment,
                glint_vertex,
                glint_fragment,
            ),
            atlas: None,
            stream,
            entity_stream,
            indices,
            skipped: HashSet::new(),
            last_log: Instant::now(),
            terrain: None,
            terrain_failed: false,
            gamma_logged: false,
            threads_logged: String::new(),
            animated: Vec::new(),
            animated_tick: 0,
            started: Instant::now(),
        })
    }

    /// The screen size the overlay is laid out for.
    pub fn size(&self) -> [u32; 2] {
        [
            horizon_vita_gxm::gpu::DISPLAY_WIDTH,
            horizon_vita_gxm::gpu::DISPLAY_HEIGHT,
        ]
    }

    /// Legacy Gamma from the next frame on (`Graphics::legacy_gamma_power`): each channel of
    /// the finished picture, this overlay included, raised to `power`; none draws it as it is.
    pub fn set_gamma(&mut self, power: Option<f32>) {
        self.gpu.set_gamma(power);
        match self.gpu.gamma_error() {
            Some(error) if !self.gamma_logged => {
                self.gamma_logged = true;
                log::warn!("Vita: Legacy Gamma is unavailable: {error}");
                horizon_threads::startup_trace(&format!("Legacy Gamma unavailable: {error}"));
            }
            // Made after all: VMEM let go (`Gpu::gamma_waiting`).
            None if self.gamma_logged => {
                self.gamma_logged = false;
                log::info!("Vita: Legacy Gamma found room ({})", self.gpu.vram_line());
            }
            _ => {}
        }
    }

    /// The world closed: its terrain leaves VMEM (Legacy Gamma's surface and the next world's
    /// sections need the room).
    pub fn forget_world(&mut self) {
        if let Some(terrain) = &mut self.terrain {
            terrain.forget_world(&mut self.gpu);
        }
    }

    /// Draws one frame: `clear` (RGBA, 0..1), then `batch` over it.
    pub fn render(
        &mut self,
        atlas: &HudAtlas,
        batch: &HudBatch,
        clear: [f32; 4],
    ) -> Result<(), GxmError> {
        self.render_world(atlas, batch, clear, None)
    }

    /// [`Self::render`] with the world's terrain (`world`) between the clear and the overlay.
    pub fn render_world(
        &mut self,
        atlas: &HudAtlas,
        batch: &HudBatch,
        clear: [f32; 4],
        world: Option<&TerrainView<'_>>,
    ) -> Result<(), GxmError> {
        self.sync_atlas(atlas)?;
        let atlas_texture = match &mut self.atlas {
            Some((_, texture)) => texture,
            None => unreachable!("sync_atlas leaves an atlas or returns an error"),
        };
        for patch in &batch.patches {
            atlas_texture.write_rect(patch.x, patch.y, patch.width, patch.height, &patch.rgba);
        }
        // The animated sprites (water, lava, fire, portals, sea lanterns...), stepped at 20 Hz as
        // the client ticks them (`TextureManager.tick`): a sprite's frame is written into the
        // atlas when it changes, without the frames' blending (a 16 x 16 sprite is 1 KB).
        let tick = self.started.elapsed().as_millis() as u64 / 50;
        if tick != self.animated_tick || self.animated.is_empty() {
            self.animated_tick = tick;
            self.animated
                .resize(atlas.sprite_animations.len(), usize::MAX);
            let size = (atlas_texture.width(), atlas_texture.height());
            for ((rect, animation), shown) in
                atlas.sprite_animations.iter().zip(self.animated.iter_mut())
            {
                let frame = animation.blend_with(tick, None).frame;
                if frame == *shown {
                    continue;
                }
                let (w, h) = rect.texels(size);
                let x = (rect.u0 * size.0 as f32).round() as u32;
                let y = (rect.v0 * size.1 as f32).round() as u32;
                atlas_texture.write_rect(x, y, w, h, &animation.resized_pixels(frame, w, h));
                *shown = frame;
            }
        }

        // Into this frame slot's region: the frame that last used it has been shown.
        let (stream, count) = self.stream.write(&self.gpu, &batch.vertices);
        if count < batch.vertices.len() {
            log::warn!(
                "[VMEM-bound] overlay stream full: {} of {} vertices drawn (2 MiB per frame slot)",
                count,
                batch.vertices.len()
            );
        }

        let transform = [
            2.0 * batch.scale / horizon_vita_gxm::gpu::DISPLAY_WIDTH as f32,
            -2.0 * batch.scale / horizon_vita_gxm::gpu::DISPLAY_HEIGHT as f32,
            -1.0,
            1.0,
        ];
        let runs = runs(&batch.blends, count as u32);
        if let Some(view) = world {
            if self.terrain.is_none() && !self.terrain_failed {
                match VitaTerrain::new(&mut self.gpu) {
                    Ok(terrain) => self.terrain = Some(terrain),
                    Err(error) => {
                        self.terrain_failed = true;
                        log::warn!("Vita terrain: not drawn: {error:?}");
                    }
                }
            }
            if let Some(terrain) = &mut self.terrain {
                crate::spans::time("vita.terrain_update", || {
                    terrain.update(&mut self.gpu, atlas, view)
                });
            }
        }
        // The entities and the hand, all or none: a stream too small for them would leave
        // quads reading past what was written.
        let entities = world
            .filter(|view| !view.entities.is_empty())
            .and_then(|view| {
                let (alloc, count) = self.entity_stream.write(&self.gpu, view.entities);
                if count < view.entities.len() {
                    log::warn!(
                        "[VMEM-bound] entity stream full: {} vertices, room for {count}",
                        view.entities.len()
                    );
                    return None;
                }
                Some(alloc)
            });
        let mut frame = self.gpu.begin_frame(clear)?;
        let Some((_, texture)) = &self.atlas else {
            unreachable!()
        };
        if let (Some(view), Some(terrain)) = (world, &mut self.terrain) {
            crate::spans::time("vita.terrain_draw", || {
                terrain.draw(&mut frame, texture, view, entities.as_ref())
            });
        }
        // The glint sprites' places in the atlas, and Glint Strength (`HudBatch::glint_alpha`).
        let rect = |name: &str| atlas.sprites.get(name).map(|r| [r.u0, r.v0, r.u1, r.v1]);
        let item_glint = rect("misc/enchanted_glint_item").unwrap_or([0.0; 4]);
        let armor_glint = rect("misc/enchanted_glint_armor").unwrap_or(item_glint);
        let glint_strength = [batch.glint_alpha, 0.0, 0.0, 0.0];
        let glint_uniforms: [(&'static std::ffi::CStr, &[f32]); 3] = [
            (c"uItemRect", &item_glint),
            (c"uArmorRect", &armor_glint),
            (c"uGlint", &glint_strength),
        ];
        for (range, blend) in runs {
            if let Some(blend) = blend
                && let Some(reason) = unsupported(blend)
            {
                if self.skipped.insert(reason) {
                    log::warn!("Vita overlay: {reason} not drawn yet");
                }
                continue;
            }
            let glinted = matches!(blend, Some(Blend::DepthGlint(_)));
            let pipeline = match blend {
                Some(Blend::DepthGlint(_)) => &mut self.glint,
                Some(Blend::Invert) => &mut self.invert,
                Some(Blend::Additive | Blend::AlphaAdd) => &mut self.add,
                Some(Blend::Vignette) => &mut self.darken,
                _ => &mut self.pipeline,
            };
            let mut start = range.start;
            while start < range.end {
                let n = (range.end - start).min(DRAW_VERTICES);
                let vertices = stream.offset_by(start * size_of::<HudVertex>() as u32);
                frame.draw(
                    pipeline,
                    &Draw {
                        vertices: &vertices,
                        indices: &self.indices,
                        index_count: n,
                        textures: &[texture],
                        vertex_uniforms: &[(c"uTransform", &transform)],
                        fragment_uniforms: if glinted { &glint_uniforms } else { &[] },
                    },
                )?;
                start += n;
            }
        }
        frame.end()?;
        if self.last_log.elapsed() >= Duration::from_secs(5) {
            log::info!("Vita overlay: {}", self.gpu.take_stats_line());
            log::info!("Vita memory: {}", horizon_threads::vita_memory_line());
            let threads = horizon_threads::vita_threads::line();
            if threads != self.threads_logged {
                log::info!("Vita threads: {threads}");
                self.threads_logged = threads;
            }
            if let Some(terrain) = &self.terrain {
                let (drawn, meshed, waiting) = terrain.stats();
                let (far_tiles, far_bytes) = terrain.far_stats();
                log::info!(
                    "Vita terrain: {drawn} sections in VMEM, {meshed} meshed so far, {waiting} meshing; \
                     {far_tiles} far tiles, {:.1} MiB",
                    f64::from(far_bytes) / f64::from(1u32 << 20)
                );
            }
            self.last_log = Instant::now();
        }
        Ok(())
    }

    /// Uploads the atlas when there is none yet or the game rebuilt it (a resource reload).
    fn sync_atlas(&mut self, atlas: &HudAtlas) -> Result<(), GxmError> {
        if self
            .atlas
            .as_ref()
            .is_some_and(|(revision, _)| *revision == atlas.revision)
        {
            return Ok(());
        }
        let expected = (atlas.width * atlas.height * 4) as usize;
        if atlas.pixels.len() != expected {
            return Err(GxmError::Shader {
                name: "hud atlas".into(),
                log: format!(
                    "atlas pixels are {} bytes, expected {expected} ({} x {}): already packed away",
                    atlas.pixels.len(),
                    atlas.width,
                    atlas.height
                ),
            });
        }
        // Far terrain's colours, while the pixels are still here (`pack_pixels` drops them).
        crate::lean_terrain::set_sprite_averages(crate::lean_terrain::sprite_averages(atlas));
        let texture = Texture::rgba8(&mut self.gpu, atlas.width, atlas.height, &atlas.pixels)?;
        // The new texture holds every animated sprite's first frame.
        self.animated.clear();
        if let Some((_, old)) = self.atlas.replace((atlas.revision, texture)) {
            old.release(&mut self.gpu);
        }
        log::info!(
            "Vita overlay atlas {} x {} uploaded: {}",
            atlas.width,
            atlas.height,
            self.gpu.vram_line()
        );
        // What the menus need from it: the sprites, the button's among them, and real glyphs
        // (a missing one comes back as the font's box).
        let glyph = |c: char| {
            let g = atlas.font.glyph(c);
            format!("{c:?} {:?} advance {}", g.rect, g.advance)
        };
        log::info!(
            "Vita overlay atlas holds {} sprites (button: {}); glyphs: {}; {}; {}",
            atlas.sprites.len(),
            atlas.sprites.contains_key("gui/sprites/widget/button"),
            glyph('A'),
            glyph('a'),
            glyph('\u{2603}')
        );
        Ok(())
    }
}

/// The batch's vertices `0..count` as runs: each listed blend range, and the default (alpha)
/// between them.
fn runs(
    blends: &[(std::ops::Range<u32>, Blend)],
    count: u32,
) -> Vec<(std::ops::Range<u32>, Option<Blend>)> {
    let mut out = Vec::new();
    let mut at = 0;
    for (range, blend) in blends {
        let start = range.start.min(count);
        let end = range.end.min(count);
        if start > at {
            out.push((at..start, None));
        }
        if end > start {
            out.push((start..end, Some(*blend)));
        }
        at = at.max(end);
    }
    if at < count {
        out.push((at..count, None));
    }
    out
}

/// Why a run isn't drawn yet, or `None` when the alpha pipeline draws it as it should (or close:
/// a scissor or an additive variant is drawn as plain alpha for now).
fn unsupported(blend: Blend) -> Option<&'static str> {
    match blend {
        Blend::Alpha
        | Blend::GuiFill(..)
        | Blend::Depth(_)
        | Blend::AlphaAdd
        | Blend::Additive
        | Blend::Invert
        | Blend::Vignette
        | Blend::DepthGlint(_) => None,
        Blend::Picture(_)
        | Blend::PackBlit(_)
        | Blend::PackBlitClipped(..)
        | Blend::PackBlitNative(_) => Some("pictures (separate textures)"),
        Blend::AlphaSubtract => Some("subtractive blending"),
        Blend::CitGlint(_) => Some("resource packs' custom glint (CIT)"),
        Blend::DepthScene { .. } | Blend::ItemModel(_) => Some("3D items and models in menus"),
        Blend::EndPortal => Some("the End portal fill"),
    }
}
