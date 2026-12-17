//! The world's terrain on the PS Vita, through sceGxm: the sections around the camera meshed by
//! [`crate::lean_terrain`] on worker threads, their vertices in VMEM, drawn each frame in three
//! passes (opaque, cut-out, translucent) with the HUD atlas's block sprites, before the overlay.
//!
//! - **Meshing:** a section is meshed when its column and its four neighbours are in (or past the
//!   render distance), again when the game marks it dirty (`World::dirty_sections`: a block set,
//!   with the neighbours a border block touches, or new light) and when it replaces its storage,
//!   nearest first, a few at a time.
//! - **Memory:** each pass of a section is one VMEM allocation. When VMEM would drop below
//!   [`VRAM_RESERVE`] the farther sections wait ([VMEM-bound], logged once).
//! - **Culling:** a section's box against the view frustum on the CPU; translucent sections drawn
//!   far to near. Opaque and cut-out quads facing away are culled, as vanilla's terrain is (a flat
//!   model's up and down faces share a plane: leaf litter); translucent ones aren't, so water's
//!   surface shows from below.
//! - **Entities and the hand** through their own pipeline (`entity_v.cg`: the hurt red and the white
//!   flash); **the breaking cracks** after the cut-out pass, multiplied over the block
//!   (`crack_f.cg`) at the terrain's own vertex positions.

use crate::chunk::Chunk;
use crate::chunk_map::ChunkMap;
use crate::hud::HudAtlas;
use crate::lean_terrain::{self, LayerRect, LeanMesh, LeanModels, LeanVertex, Pass};
use crate::vita_far::{FarEvent, FarKey, FarMesh, FarVertex};
use horizon_vita_gxm::{
    AttributeFormat, Blend, Cull, DepthTest, Draw, Frame, Gpu, GpuAlloc, GxmError, Pipeline,
    PipelineDesc, Program, Stage, Stencil, Texture, VertexAttribute, VertexLayout, sources,
};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// The sky's screen quad: clip-space corners.
const SKY_LAYOUT: VertexLayout = VertexLayout {
    stride: 8,
    attributes: &[VertexAttribute {
        name: c"aPosition",
        offset: 0,
        format: AttributeFormat::F32,
        components: 2,
    }],
};

/// The sky behind the terrain (`sky_v`/`sky_f`), all the uniforms it reads.
pub struct SkyView {
    /// The inverse of [`TerrainView::view_projection`], column-major.
    pub inverse: [f32; 16],
    /// The sky colour, and the stars' brightness.
    pub sky: [f32; 4],
    /// The fog colour (the horizon's).
    pub fog: [f32; 4],
    /// The sunrise or sunset glow's colour and strength.
    pub sunrise: [f32; 4],
    /// The sun's direction, and what rain leaves of the sun, moon and stars.
    pub sun: [f32; 4],
    /// The star rotation's cosine and sine.
    pub stars: [f32; 4],
    /// The sun's and the moon's phase's place in the atlas (u0, v0, u1, v1), zero without them.
    pub sun_rect: [f32; 4],
    pub moon_rect: [f32; 4],
    /// The clouds (`sky_f`'s `uClouds`): the camera on the cloud texture in blocks (x, z, wrapped
    /// at 3072), the layer's height above the camera, how far they show (0: off); their colour
    /// and sprite.
    pub clouds: [f32; 4],
    pub cloud_color: [f32; 4],
    pub cloud_rect: [f32; 4],
    /// The End's sky box (`sky_f`'s `uEndRect`): `end_sky.png`'s place in the atlas, which turns
    /// the sky into the End's; empty elsewhere.
    pub end_rect: [f32; 4],
}

const LAYOUT: VertexLayout = VertexLayout {
    stride: size_of::<LeanVertex>() as u16,
    attributes: &[
        VertexAttribute {
            name: c"aPosition",
            offset: 0,
            format: AttributeFormat::S16,
            components: 4,
        },
        VertexAttribute {
            name: c"aTexcoord",
            offset: 8,
            format: AttributeFormat::U16Normalized,
            components: 2,
        },
        VertexAttribute {
            name: c"aColor",
            offset: 12,
            format: AttributeFormat::U8Normalized,
            components: 4,
        },
    ],
};

/// Far terrain (`vita_far::FarVertex`): the terrain's vertices without the atlas UV.
const FAR_LAYOUT: VertexLayout = VertexLayout {
    stride: size_of::<FarVertex>() as u16,
    attributes: &[
        VertexAttribute {
            name: c"aPosition",
            offset: 0,
            format: AttributeFormat::S16,
            components: 4,
        },
        VertexAttribute {
            name: c"aColor",
            offset: 8,
            format: AttributeFormat::U8Normalized,
            components: 4,
        },
    ],
};
/// The most VMEM far terrain holds while it's on, kept from the near sections
/// ([`VitaTerrain::upload`] counts what far tiles don't use yet as reserved): at render distance 4
/// the near terrain filled VMEM in Vita3K and, let to take the far tiles' room, left none
/// (2026-12-09). Its tiles take about 20 KiB each, 127 in 2.5 MiB at 48 chunks in hills.
const FAR_VRAM_BUDGET: u32 = 4 << 20;
/// The share of the terrain's VMEM (what the overlay and the atlas leave, less the reserve) far
/// terrain may hold, one part in this many: the console gets 96 MiB, of which the overlay and the
/// atlas take about 82, so far terrain holds about 2.4 MiB there and the near sections keep 7.
const FAR_VRAM_SHARE: u32 = 4;
/// Far tiles that found no room, tried again at most this many a frame.
const FAR_RETRIES_PER_FRAME: usize = 2;

/// Quads one draw takes: 16-bit indices, four vertices a quad.
const DRAW_QUADS: u32 = 16_383;
/// VMEM left free for the overlay's streams and what a resource reload uploads.
const VRAM_RESERVE: u32 = 4 << 20;
/// Sections being meshed at once.
const IN_FLIGHT: usize = 6;
/// Meshing threads. Each stack ([`horizon_guest_stack::VITA_DATA_STACK`]) is system memory outside
/// the arena.
const WORKERS: usize = 2;

/// A section: its column's x and z, and its index among the column's sections.
type SectionKey = (i32, i32, usize);

struct Job {
    key: SectionKey,
    generation: u64,
    models: Arc<LeanModels>,
    rects: Arc<[LayerRect]>,
    region: [[Option<Arc<Chunk>>; 3]; 3],
    /// The world position of the section's lowest corner.
    origin: [i32; 3],
}

struct Meshed {
    key: SectionKey,
    generation: u64,
    origin: [i32; 3],
    mesh: LeanMesh,
}

/// A section's vertices in VMEM, by pass: the allocation and its quad count.
struct Uploaded {
    origin: [i32; 3],
    passes: [Option<(GpuAlloc, u32)>; 3],
}

/// A column as last scheduled: its storage and each section's, and which of its four
/// neighbours were there (bits in `NEIGHBOURS` order).
struct Column {
    chunk: usize,
    sections: Vec<usize>,
    neighbours: u8,
}

/// The four neighbours whose blocks decide which of a column's side faces show.
const NEIGHBOURS: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
/// How long a column waits for a neighbour inside the render distance before it is meshed
/// without it (then again when it comes): 3 s at 30 FPS. The server sends a rounded area, so the
/// square's corners never come, and a slow server's columns come late.
const NEIGHBOUR_WAIT_FRAMES: u64 = 90;

/// A far tile's vertices in VMEM.
struct FarUploaded {
    origin: [i32; 3],
    /// Blocks across, and the lowest and highest y.
    size: i32,
    heights: [i32; 2],
    alloc: GpuAlloc,
    quads: u32,
}

/// What the game gives a frame of terrain.
pub struct TerrainView<'a> {
    /// Far tiles meshed or dropped since the last frame (`vita_far`), and whether far terrain is
    /// on: off, its tiles go and its VMEM goes back to the near sections.
    pub far_events: &'a [FarEvent],
    pub far_on: bool,
    pub chunks: &'a ChunkMap,
    /// Which level `chunks` are of (a dimension's key): another drops every mesh.
    pub level: u64,
    /// Sections changed since the last frame (column x, section index, column z), to mesh again.
    pub dirty: &'a [(i32, i32, usize)],
    /// The camera's world position.
    pub camera: [f64; 3],
    /// Projection times the view rotation, column-major: positions relative to the camera.
    pub view_projection: [f32; 16],
    /// Render distance in chunks.
    pub radius: i32,
    /// `Level.getSkyDarken`: 0 by day, up to 11 at night.
    pub sky_darken: f32,
    /// The fog's (and the sky's) colour, RGBA 0..1.
    pub fog: [f32; 4],
    /// Fog from this distance to the next, in blocks.
    pub fog_range: [f32; 2],
    /// The Brightness option (`gamma`), 0 (Moody) to 1 (Bright).
    pub brightness: f32,
    /// The Smooth Lighting option: off, faces are lit flat (meshes again when it changes).
    pub smooth_lighting: bool,
    /// The world's biome colours changed (`lean_terrain::set_biome_tints`): mesh again.
    pub remesh: bool,
    /// The light's effects (`uEffects`): night vision's strength, the darkness effect's pulse.
    pub effects: [f32; 4],
    /// Entity quads (`lean_terrain::entity_quads`): the world's, from `portal_start` the End
    /// portals' and gateways' faces (their starfield), from `bodies_start` the translucent render
    /// types' bodies (blended, depth-writing), from `translucent_start` the other translucent
    /// ones and from `additive_start` the additive ones (both after the translucent terrain),
    /// from `glint_start` the world's glint, from `mask_start` the boats' water patches (drawn
    /// into the depth alone, before the water), then from `hand_start` the first-person hand's
    /// and from `hand_glint_start` its glint.
    pub entities: &'a [LeanVertex],
    pub portal_start: usize,
    pub bodies_start: usize,
    pub translucent_start: usize,
    pub additive_start: usize,
    /// Glint quads over the world's items and armour, from `glint_start` to `mask_start`, and
    /// over the hand's, from `hand_glint_start` to `outline_start` (`glint_f`).
    pub glint_start: usize,
    pub mask_start: usize,
    pub hand_glint_start: usize,
    /// `enchanted_glint_item`'s place in the atlas, and Glint Strength in x.
    pub glint_rect: [f32; 4],
    pub glint: [f32; 4],
    /// The portals' starfield (`portal_f`'s `uPortal`): GameTime (the day's ticks over 24000).
    pub portal: [f32; 4],
    /// `end_sky.png`'s and `end_portal.png`'s places in the atlas (u0, v0, u1, v1).
    pub portal_rects: [[f32; 4]; 2],
    pub hand_start: usize,
    /// The glowing entities' silhouettes in their team colours (`Game::mark_outline`), from
    /// `outline_start` to `crack_start`, after the hand's glint.
    pub outline_start: usize,
    /// Where the cracks' quads begin in `entities` (after the outline's), and each crack's.
    pub crack_start: usize,
    pub cracks: &'a [CrackDraw],
    /// The hand's own projection times its view, column-major, its depth pressed in front of
    /// the world's (vanilla clears the depth before the hand).
    pub hand_matrix: [f32; 16],
    /// The sky to draw behind the terrain; `None` leaves the clear colour (under water).
    pub sky: Option<SkyView>,
}

/// A breaking crack's quads (`lean_terrain::crack_quads`): their range in `TerrainView::entities`,
/// in quads, and the lowest corner of the section their positions are relative to.
pub struct CrackDraw {
    pub quads: std::ops::Range<u32>,
    pub section: [i32; 3],
}

pub struct VitaTerrain {
    pipelines: [Pipeline; 3],
    /// Entities and the hand: cut-out, both sides, with the overlay.
    entity: Pipeline,
    /// The boats' water patches: the entities' programs, the depth alone.
    mask: Pipeline,
    /// Additive entity quads (the dragon's eyes and death rays), after the translucent terrain.
    additive: Pipeline,
    /// The translucent render types' bodies (`OIT_ENTITY`: the player, piglins, allays, wind
    /// charges, slimes' shells), blended and writing depth as vanilla's `ENTITY_TRANSLUCENT`,
    /// after the translucent terrain.
    bodies: Pipeline,
    /// Shadows and translucent particles and items: blended, not writing depth, after the
    /// bodies.
    translucent: Pipeline,
    /// End portals and gateways: their starfield (`portal_f`).
    portal: Pipeline,
    /// Enchantment glint over items and armour (`glint_f`), at their depth.
    glint: Pipeline,
    /// The breaking cracks.
    crack: Pipeline,
    /// The glowing entities' outline: their silhouettes into the stencil alone, then the team
    /// colour shifted around them where the stencil is clear (`outline_v`, `outline_f`).
    outline_mark: Pipeline,
    outline: Pipeline,
    /// The sky, and its screen quad.
    sky: Pipeline,
    sky_quad: GpuAlloc,
    /// Far terrain's columns (`far_v`, `far_f`), and the tiles in VMEM.
    far: Pipeline,
    far_tiles: HashMap<FarKey, FarUploaded>,
    far_bytes: u32,
    far_full_logged: bool,
    /// Far tiles that found no room yet, and whether far terrain holds its budget.
    far_waiting: HashMap<FarKey, FarMesh>,
    far_active: bool,
    /// The VMEM far tiles may hold ([`VitaTerrain::far_budget`], set as far terrain starts).
    far_limit: u32,
    _programs: [Program; 18],
    /// 0, 1, 2, 0, 2, 3, then the same for each next quad: [`DRAW_QUADS`] of them.
    indices: GpuAlloc,
    models: Option<Arc<LeanModels>>,
    /// Each sprite layer's place in the atlas, and the atlas revision it was read from.
    rects: Option<(u64, Arc<[LayerRect]>)>,
    /// Raised when the models or the atlas change: meshes made before are dropped.
    generation: u64,
    columns: HashMap<(i32, i32), Column>,
    sections: HashMap<SectionKey, Uploaded>,
    queued: HashSet<SectionKey>,
    jobs: Sender<Job>,
    done: Receiver<Meshed>,
    /// The nearest-first order of column offsets within the radius it was made for.
    spiral: (i32, Vec<(i32, i32)>),
    /// Set when a mesh found no room: no new section is meshed until something lets go (the
    /// sections drawn still are, when they change).
    vram_full: bool,
    vram_full_logged: bool,
    /// Sections dropped while scheduling, freed on the next update.
    released: Vec<Uploaded>,
    meshed: u64,
    /// Frames updated so far, and when each column still waiting for a neighbour began to.
    frame: u64,
    waiting: HashMap<(i32, i32), u64>,
    /// The camera at the last update: the nearer sections take VMEM first.
    camera: [f64; 3],
    /// The level the meshes are of ([`TerrainView::level`]).
    level: Option<u64>,
}

impl VitaTerrain {
    pub fn new(gpu: &mut Gpu) -> Result<Self, GxmError> {
        let vertex = Program::load(gpu, "terrain_v", Stage::Vertex, sources::TERRAIN_V)?;
        let opaque = Program::load(gpu, "terrain_f", Stage::Fragment, sources::TERRAIN_F)?;
        let cutout = Program::load(
            gpu,
            "terrain_cutout_f",
            Stage::Fragment,
            sources::TERRAIN_CUTOUT_F,
        )?;
        let translucent = Program::load(
            gpu,
            "terrain_translucent_f",
            Stage::Fragment,
            sources::TERRAIN_TRANSLUCENT_F,
        )?;
        let entity_vertex = Program::load(gpu, "entity_v", Stage::Vertex, sources::ENTITY_V)?;
        let entity_fragment = Program::load(gpu, "entity_f", Stage::Fragment, sources::ENTITY_F)?;
        let crack_fragment = Program::load(gpu, "crack_f", Stage::Fragment, sources::CRACK_F)?;
        let pipeline = |gpu: &mut Gpu, vertex: &Program, fragment: &Program, blend, depth, cull| {
            Pipeline::new(
                gpu,
                &PipelineDesc {
                    vertex,
                    fragment,
                    layout: LAYOUT,
                    blend,
                    depth,
                    cull,
                },
            )
        };
        // Baked quads and fluids wind counter-clockwise seen from their front, as vanilla's
        // (`Cull::Back`); plants and panes carry a quad for each side.
        let pipelines = [
            pipeline(
                gpu,
                &vertex,
                &opaque,
                Blend::Opaque,
                DepthTest::TestWrite,
                Cull::Back,
            )?,
            pipeline(
                gpu,
                &vertex,
                &cutout,
                Blend::Opaque,
                DepthTest::TestWrite,
                Cull::Back,
            )?,
            pipeline(
                gpu,
                &vertex,
                &translucent,
                Blend::Alpha,
                DepthTest::TestOnly,
                Cull::None,
            )?,
        ];
        // Entity models aren't all wound one way, so both sides draw.
        let entity = pipeline(
            gpu,
            &entity_vertex,
            &entity_fragment,
            Blend::Opaque,
            DepthTest::TestWrite,
            Cull::None,
        )?;
        let mask = pipeline(
            gpu,
            &entity_vertex,
            &entity_fragment,
            Blend::DepthOnly,
            DepthTest::TestWrite,
            Cull::None,
        )?;
        let additive_fragment =
            Program::load(gpu, "entity_add_f", Stage::Fragment, sources::ENTITY_ADD_F)?;
        let additive = pipeline(
            gpu,
            &entity_vertex,
            &additive_fragment,
            Blend::Add,
            DepthTest::TestOnly,
            Cull::None,
        )?;
        let translucent_fragment = Program::load(
            gpu,
            "entity_translucent_f",
            Stage::Fragment,
            sources::ENTITY_TRANSLUCENT_F,
        )?;
        let translucent_entities = pipeline(
            gpu,
            &entity_vertex,
            &translucent_fragment,
            Blend::Alpha,
            DepthTest::TestOnly,
            Cull::None,
        )?;
        let bodies = pipeline(
            gpu,
            &entity_vertex,
            &translucent_fragment,
            Blend::Alpha,
            DepthTest::TestWrite,
            Cull::None,
        )?;
        let glint_fragment = Program::load(gpu, "glint_f", Stage::Fragment, sources::GLINT_F)?;
        let glint = pipeline(
            gpu,
            &entity_vertex,
            &glint_fragment,
            Blend::Add,
            DepthTest::Equal,
            Cull::None,
        )?;
        let portal_vertex = Program::load(gpu, "portal_v", Stage::Vertex, sources::PORTAL_V)?;
        let portal_fragment = Program::load(gpu, "portal_f", Stage::Fragment, sources::PORTAL_F)?;
        // `rendertype_end_portal` culls back faces; the quads carry the PC's outward winding.
        let portal = pipeline(
            gpu,
            &portal_vertex,
            &portal_fragment,
            Blend::Opaque,
            DepthTest::TestWrite,
            Cull::None,
        )?;
        let crack = pipeline(
            gpu,
            &vertex,
            &crack_fragment,
            Blend::Multiply,
            DepthTest::TestOnly,
            Cull::Back,
        )?;
        // `RenderTypes.outline`: no depth test, so walls don't hide the outline.
        let outline_vertex = Program::load(gpu, "outline_v", Stage::Vertex, sources::OUTLINE_V)?;
        let outline_fragment =
            Program::load(gpu, "outline_f", Stage::Fragment, sources::OUTLINE_F)?;
        let outline_mark = pipeline(
            gpu,
            &outline_vertex,
            &outline_fragment,
            Blend::DepthOnly,
            DepthTest::Off,
            Cull::None,
        )?
        .with_stencil(Stencil::Mark);
        let outline = pipeline(
            gpu,
            &outline_vertex,
            &outline_fragment,
            Blend::Opaque,
            DepthTest::Off,
            Cull::None,
        )?
        .with_stencil(Stencil::Outside);
        let sky_vertex = Program::load(gpu, "sky_v", Stage::Vertex, sources::SKY_V)?;
        let sky_fragment = Program::load(gpu, "sky_f", Stage::Fragment, sources::SKY_F)?;
        let sky = Pipeline::new(
            gpu,
            &PipelineDesc {
                vertex: &sky_vertex,
                fragment: &sky_fragment,
                layout: SKY_LAYOUT,
                blend: Blend::Opaque,
                depth: DepthTest::Off,
                cull: Cull::None,
            },
        )?;
        let far_vertex = Program::load(gpu, "far_v", Stage::Vertex, sources::FAR_V)?;
        let far_fragment = Program::load(gpu, "far_f", Stage::Fragment, sources::FAR_F)?;
        let far = Pipeline::new(
            gpu,
            &PipelineDesc {
                vertex: &far_vertex,
                fragment: &far_fragment,
                layout: FAR_LAYOUT,
                blend: Blend::Opaque,
                depth: DepthTest::TestWrite,
                cull: Cull::Back,
            },
        )?;
        // Drawn with the quads' indices (0, 1, 2, 0, 2, 3): corners around the screen.
        let sky_quad = gpu.upload(&[[-1.0f32, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]])?;
        let indices: Vec<u16> = (0..DRAW_QUADS as u16)
            .flat_map(|q| {
                let v = q * 4;
                [v, v + 1, v + 2, v, v + 2, v + 3]
            })
            .collect();
        let indices = gpu.upload(&indices)?;
        let (jobs, job_rx) = channel::<Job>();
        let (done_tx, done) = channel();
        let job_rx = Arc::new(Mutex::new(job_rx));
        for n in 0..WORKERS {
            let (job_rx, done_tx) = (job_rx.clone(), done_tx.clone());
            let _ = std::thread::Builder::new()
                .stack_size(horizon_guest_stack::VITA_DATA_STACK)
                .name(format!("vita-mesher-{n}"))
                .spawn(move || mesh_jobs(&job_rx, &done_tx));
        }
        Ok(Self {
            pipelines,
            entity,
            mask,
            additive,
            bodies,
            translucent: translucent_entities,
            portal,
            glint,
            crack,
            outline_mark,
            outline,
            sky,
            sky_quad,
            far,
            far_tiles: HashMap::new(),
            far_bytes: 0,
            far_full_logged: false,
            far_waiting: HashMap::new(),
            far_active: false,
            far_limit: 0,
            _programs: [
                vertex,
                opaque,
                cutout,
                translucent,
                entity_vertex,
                entity_fragment,
                crack_fragment,
                sky_vertex,
                sky_fragment,
                additive_fragment,
                translucent_fragment,
                glint_fragment,
                portal_vertex,
                portal_fragment,
                outline_vertex,
                outline_fragment,
                far_vertex,
                far_fragment,
            ],
            indices,
            models: None,
            rects: None,
            generation: 0,
            columns: HashMap::new(),
            sections: HashMap::new(),
            queued: HashSet::new(),
            jobs,
            done,
            spiral: (-1, Vec::new()),
            vram_full: false,
            vram_full_logged: false,
            released: Vec::new(),
            meshed: 0,
            frame: 0,
            waiting: HashMap::new(),
            camera: [0.0; 3],
            level: None,
        })
    }

    /// Takes in what the workers meshed, schedules what changed or came into range, and lets go
    /// of what left it. Before the frame begins: uploads write VMEM no frame in flight reads.
    pub fn update(&mut self, gpu: &mut Gpu, atlas: &HudAtlas, view: &TerrainView<'_>) {
        self.frame += 1;
        self.camera = view.camera;
        self.sync_tables(gpu, atlas);
        // Another dimension: its sections at the same places would show until each was meshed
        // again, and those farther than it loads stayed (the Nether's in the Overworld).
        if self.level.replace(view.level) != Some(view.level) {
            self.reset(gpu);
            self.clear_far(gpu);
        }
        if !view.far_on && self.far_active {
            self.clear_far(gpu);
        }
        // Legacy Gamma turned on with VMEM full: its surface needs a whole free 2 MiB, which
        // letting go of a few scattered sections rarely leaves. Everything goes once and is meshed
        // again around the pass.
        let gamma = gpu.gamma_waiting();
        if gamma > 0
            && !(self.sections.is_empty() && self.far_tiles.is_empty())
            && gpu.vram().size() - gpu.vram().used() < gamma + VRAM_RESERVE
        {
            log::info!("Vita terrain: meshed again to make room for Legacy Gamma");
            self.reset(gpu);
            self.clear_far(gpu);
        }
        if !view.far_events.is_empty() && !self.far_active {
            self.far_active = true;
            self.far_limit = self.far_budget(gpu);
            log::info!(
                "Vita far terrain: {:.1} MiB of VMEM ({})",
                f64::from(self.far_limit) / f64::from(1u32 << 20),
                gpu.vram_line()
            );
        }
        for event in view.far_events {
            match event {
                FarEvent::Mesh(mesh) => {
                    self.far_waiting.remove(&mesh.key);
                    self.upload_far(gpu, mesh);
                }
                FarEvent::Remove(key) => {
                    self.far_waiting.remove(key);
                    self.remove_far(gpu, *key);
                }
            }
        }
        let retry: Vec<FarKey> = self
            .far_waiting
            .keys()
            .copied()
            .take(FAR_RETRIES_PER_FRAME)
            .collect();
        for key in retry {
            if let Some(mesh) = self.far_waiting.remove(&key) {
                self.upload_far(gpu, &mesh);
            }
        }
        if lean_terrain::set_smooth_lighting(view.smooth_lighting) || view.remesh {
            self.reset(gpu);
        }
        while let Ok(meshed) = self.done.try_recv() {
            self.queued.remove(&meshed.key);
            if meshed.generation != self.generation
                || !self.columns.contains_key(&(meshed.key.0, meshed.key.1))
            {
                continue;
            }
            self.meshed += 1;
            self.upload(gpu, meshed);
        }
        let center = [
            (view.camera[0].floor() as i32) >> 4,
            (view.camera[2].floor() as i32) >> 4,
        ];
        self.release_far(gpu, center, view.radius + 1);
        if self.frame % 15 == 0 {
            self.release_unloaded(gpu, view.chunks);
        }
        self.mark_dirty(view.dirty);
        self.schedule(view, center);
        for uploaded in self.released.drain(..) {
            retire(gpu, uploaded);
        }
    }

    /// Reads the lean models and places their sprites in `atlas`: again after a resource reload.
    fn sync_tables(&mut self, gpu: &mut Gpu, atlas: &HudAtlas) {
        let models = lean_terrain::current();
        let models_changed = match (&self.models, &models) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        let atlas_changed = self
            .rects
            .as_ref()
            .is_none_or(|(revision, _)| *revision != atlas.revision);
        if !models_changed && !atlas_changed {
            return;
        }
        let rects: Option<Arc<[LayerRect]>> = models
            .as_ref()
            .map(|models| lean_terrain::layer_rects(models, atlas).into());
        // The atlas takes a new revision for more than a resource reload (the creative screen's
        // item pictures): the meshes stay when the block sprites are where they were.
        let same_places = !models_changed
            && matches!((&self.rects, &rects), (Some((_, old)), Some(new)) if old == new);
        self.models = models;
        self.rects = rects.map(|rects| (atlas.revision, rects));
        if same_places {
            return;
        }
        if let Some(models) = &self.models {
            let (distinct, quads) = models.counts();
            log::info!(
                "Vita terrain: {} sprite layers, {distinct} models, {quads} quads, {:.1} MiB",
                models.layer_names.len(),
                models.bytes() as f64 / (1 << 20) as f64
            );
        }
        self.reset(gpu);
    }

    /// The world closed: every section and far tile leaves VMEM, and the next world, even in a
    /// level with the same key, starts from none. Nothing to do once forgotten.
    pub fn forget_world(&mut self, gpu: &mut Gpu) {
        if self.level.take().is_none()
            && self.sections.is_empty()
            && self.far_tiles.is_empty()
            && self.released.is_empty()
        {
            return;
        }
        self.reset(gpu);
        self.clear_far(gpu);
        for uploaded in self.released.drain(..) {
            retire(gpu, uploaded);
        }
        self.waiting.clear();
        self.vram_full_logged = false;
        log::info!("Vita terrain: the world's meshes let go ({})", gpu.vram_line());
    }

    /// Drops every mesh: the next frames schedule them all again.
    fn reset(&mut self, gpu: &mut Gpu) {
        self.generation += 1;
        for (_, uploaded) in self.sections.drain() {
            retire(gpu, uploaded);
        }
        self.columns.clear();
        self.queued.clear();
        self.vram_full = false;
    }

    fn upload(&mut self, gpu: &mut Gpu, meshed: Meshed) {
        // A section meshed again (a block broken or placed) replaces what it had: it may dip into
        // half the reserve, as its old buffers go a few frames later.
        let reserve = if self.sections.contains_key(&meshed.key) {
            VRAM_RESERVE / 2
        } else {
            VRAM_RESERVE
        };
        let mut passes: [Option<(GpuAlloc, u32)>; 3] = [None, None, None];
        for (pass, vertices) in meshed.mesh.passes.iter().enumerate() {
            if vertices.is_empty() {
                continue;
            }
            let bytes = std::mem::size_of_val(vertices.as_slice()) as u32;
            // The far tiles' budget that they don't use yet stays theirs.
            let held = if self.far_active {
                self.far_limit.saturating_sub(self.far_bytes)
            } else {
                0
            } + gpu.gamma_waiting();
            let vram = gpu.vram();
            if vram.size() - vram.used() < bytes + reserve + held
                && reserve == VRAM_RESERVE
                && self.evict_beyond(gpu, self.distance(meshed.origin), bytes)
            {
                // Farther sections went to make room; theirs comes back once the frames still
                // drawing them are shown, by when this one is meshed again.
                if let Some(column) = self.columns.get_mut(&(meshed.key.0, meshed.key.1)) {
                    column.chunk = 0;
                    if let Some(section) = column.sections.get_mut(meshed.key.2) {
                        *section = 0;
                    }
                }
                for (alloc, _) in passes.into_iter().flatten() {
                    gpu.retire(alloc);
                }
                return;
            }
            let vram = gpu.vram();
            if vram.size() - vram.used() < bytes + reserve + held {
                if !self.vram_full_logged {
                    self.vram_full_logged = true;
                    log::warn!(
                        "Vita terrain: [VMEM-bound] {} sections drawn, the farther ones wait ({})",
                        self.sections.len(),
                        gpu.vram_line()
                    );
                }
                // A new section is meshed again once something lets go; a section drawn already
                // keeps its old mesh rather than retrying each frame.
                self.vram_full = true;
                if reserve == VRAM_RESERVE
                    && let Some(column) = self.columns.get_mut(&(meshed.key.0, meshed.key.1))
                {
                    column.chunk = 0;
                    if let Some(section) = column.sections.get_mut(meshed.key.2) {
                        *section = 0;
                    }
                }
                for (alloc, _) in passes.into_iter().flatten() {
                    gpu.retire(alloc);
                }
                return;
            }
            match gpu.upload(vertices) {
                Ok(alloc) => passes[pass] = Some((alloc, vertices.len() as u32 / 4)),
                Err(error) => log::warn!("Vita terrain: upload failed: {error:?}"),
            }
        }
        let uploaded = Uploaded {
            origin: meshed.origin,
            passes,
        };
        if let Some(old) = self.sections.insert(meshed.key, uploaded) {
            retire(gpu, old);
        }
    }

    /// Squared distance from the camera to the centre of the section whose lowest corner is
    /// `origin`, in blocks.
    fn distance(&self, origin: [i32; 3]) -> f64 {
        distance_from(self.camera, origin)
    }

    /// The sections farther than `distance` (squared), farthest first, until `bytes` are let go:
    /// their columns are meshed again when there is room. Whether any went.
    fn evict_beyond(&mut self, gpu: &mut Gpu, distance: f64, bytes: u32) -> bool {
        let mut far: Vec<(f64, SectionKey)> = self
            .sections
            .iter()
            .map(|(key, uploaded)| (self.distance(uploaded.origin), *key))
            .filter(|(d, _)| *d > distance)
            .collect();
        far.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut freed = 0u32;
        let mut any = false;
        for (_, key) in far {
            if freed >= bytes {
                break;
            }
            let Some(uploaded) = self.sections.remove(&key) else {
                continue;
            };
            freed += uploaded
                .passes
                .iter()
                .flatten()
                .map(|(alloc, _)| alloc.size())
                .sum::<u32>();
            retire(gpu, uploaded);
            if let Some(column) = self.columns.get_mut(&(key.0, key.1)) {
                column.chunk = 0;
                if let Some(section) = column.sections.get_mut(key.2) {
                    *section = 0;
                }
            }
            any = true;
        }
        if any {
            self.vram_full = false;
        }
        any
    }

    /// The VMEM far terrain may hold: [`FAR_VRAM_SHARE`] of what the terrain has, at most
    /// [`FAR_VRAM_BUDGET`].
    fn far_budget(&self, gpu: &mut Gpu) -> u32 {
        let near: u32 = (self.sections.values())
            .flat_map(|uploaded| uploaded.passes.iter().flatten())
            .map(|(alloc, _)| alloc.size())
            .sum();
        let vram = gpu.vram();
        let others = vram.used().saturating_sub(near + self.far_bytes);
        let terrain = vram.size().saturating_sub(others + VRAM_RESERVE);
        (terrain / FAR_VRAM_SHARE).min(FAR_VRAM_BUDGET)
    }

    /// Puts a far tile in VMEM in place of its last mesh, within `far_limit`; without
    /// room it waits (`far_waiting`) and is tried again on later frames.
    fn upload_far(&mut self, gpu: &mut Gpu, mesh: &FarMesh) {
        self.remove_far(gpu, mesh.key);
        let bytes = std::mem::size_of_val(mesh.vertices.as_slice()) as u32;
        let gamma = gpu.gamma_waiting();
        let vram = gpu.vram();
        let free = vram.size() - vram.used();
        // Past the budget a tile isn't drawn (kept waiting, they'd hold the arena's memory);
        // short of free VMEM within it, it waits for the near sections' retired buffers to go.
        let over = self.far_bytes + bytes > self.far_limit;
        if over || free < bytes + VRAM_RESERVE / 2 + gamma {
            if !over {
                self.far_waiting.insert(
                    mesh.key,
                    FarMesh {
                        key: mesh.key,
                        origin: mesh.origin,
                        heights: mesh.heights,
                        vertices: mesh.vertices.clone(),
                    },
                );
            }
            if over && !self.far_full_logged {
                self.far_full_logged = true;
                log::warn!(
                    "Vita far terrain: [VMEM-bound] {} tiles in {:.1} MiB, the rest wait ({})",
                    self.far_tiles.len(),
                    f64::from(self.far_bytes) / f64::from(1u32 << 20),
                    gpu.vram_line()
                );
            }
            return;
        }
        match gpu.upload(&mesh.vertices) {
            Ok(alloc) => {
                self.far_bytes += alloc.size();
                self.far_tiles.insert(
                    mesh.key,
                    FarUploaded {
                        origin: mesh.origin,
                        size: mesh.key.size(),
                        heights: mesh.heights,
                        alloc,
                        quads: mesh.vertices.len() as u32 / 4,
                    },
                );
            }
            Err(error) => log::warn!("Vita far terrain: upload failed: {error:?}"),
        }
    }

    fn remove_far(&mut self, gpu: &mut Gpu, key: FarKey) {
        if let Some(old) = self.far_tiles.remove(&key) {
            self.far_bytes -= old.alloc.size();
            gpu.retire(old.alloc);
        }
    }

    /// Drops every far tile (another level, or far terrain off) and its budget.
    fn clear_far(&mut self, gpu: &mut Gpu) {
        let keys: Vec<FarKey> = self.far_tiles.keys().copied().collect();
        for key in keys {
            self.remove_far(gpu, key);
        }
        self.far_waiting.clear();
        self.far_active = false;
        self.far_full_logged = false;
    }

    /// Forgets what `dirty`'s sections were meshed from, so the next scheduling meshes them again,
    /// whether the game replaced their storage or wrote into it in place.
    fn mark_dirty(&mut self, dirty: &[(i32, i32, usize)]) {
        for &(x, z, s) in dirty {
            if let Some(column) = self.columns.get_mut(&(x, z)) {
                column.chunk = 0;
                if let Some(section) = column.sections.get_mut(s) {
                    *section = 0;
                }
            }
        }
    }

    fn release_far(&mut self, gpu: &mut Gpu, center: [i32; 2], keep: i32) {
        let far = |x: i32, z: i32| (x - center[0]).abs() > keep || (z - center[1]).abs() > keep;
        self.columns.retain(|&(x, z), _| !far(x, z));
        self.waiting.retain(|&(x, z), _| !far(x, z));
        let gone: Vec<SectionKey> = self
            .sections
            .keys()
            .filter(|(x, z, _)| far(*x, *z))
            .copied()
            .collect();
        if !gone.is_empty() {
            self.vram_full = false;
        }
        for key in gone {
            if let Some(uploaded) = self.sections.remove(&key) {
                retire(gpu, uploaded);
            }
        }
    }

    /// Drops the meshes of columns the game no longer has: unloaded behind the player, or of a
    /// world left.
    fn release_unloaded(&mut self, gpu: &mut Gpu, chunks: &ChunkMap) {
        self.columns.retain(|key, _| chunks.get(key).is_some());
        let gone: Vec<SectionKey> = self
            .sections
            .keys()
            .filter(|(x, z, _)| chunks.get(&(*x, *z)).is_none())
            .copied()
            .collect();
        if !gone.is_empty() {
            self.vram_full = false;
        }
        for key in gone {
            if let Some(uploaded) = self.sections.remove(&key) {
                retire(gpu, uploaded);
            }
        }
    }

    fn schedule(&mut self, view: &TerrainView<'_>, center: [i32; 2]) {
        let (Some(models), Some((_, rects))) = (&self.models, &self.rects) else {
            return;
        };
        if self.spiral.0 != view.radius {
            let r = view.radius;
            let mut offsets: Vec<(i32, i32)> = (-r..=r)
                .flat_map(|x| (-r..=r).map(move |z| (x, z)))
                .collect();
            offsets.sort_by_key(|&(x, z)| x * x + z * z);
            self.spiral = (r, offsets);
        }
        // The farthest section drawn: with VMEM full, a nearer new one may still take its place.
        let farthest = if self.vram_full {
            self.sections
                .values()
                .map(|uploaded| self.distance(uploaded.origin))
                .fold(0.0, f64::max)
        } else {
            0.0
        };
        let camera = self.camera;
        let spiral = std::mem::take(&mut self.spiral.1);
        for &(dx, dz) in &spiral {
            if self.queued.len() >= IN_FLIGHT {
                break;
            }
            let (x, z) = (center[0] + dx, center[1] + dz);
            let Some(chunk) = view.chunks.get(&(x, z)) else {
                continue;
            };
            let pointer = Arc::as_ptr(chunk) as usize;
            let present = NEIGHBOURS
                .iter()
                .enumerate()
                .filter(|(_, (ox, oz))| view.chunks.get(&(x + ox, z + oz)).is_some())
                .fold(0u8, |mask, (i, _)| mask | 1 << i);
            if let Some(column) = self.columns.get_mut(&(x, z))
                && column.chunk == pointer
            {
                // Meshed already: again only when a neighbour came since, which hides the faces
                // toward it.
                if present & !column.neighbours == 0 {
                    continue;
                }
                column.chunk = 0;
                column.sections.fill(0);
            }
            // Its neighbours' blocks decide which of its faces show: wait for those inside the
            // render distance, for a while.
            let missing = NEIGHBOURS.iter().any(|&(ox, oz)| {
                let inside = (dx + ox).abs() <= view.radius && (dz + oz).abs() <= view.radius;
                inside && view.chunks.get(&(x + ox, z + oz)).is_none()
            });
            if missing {
                let since = *self.waiting.entry((x, z)).or_insert(self.frame);
                if self.frame - since < NEIGHBOUR_WAIT_FRAMES {
                    continue;
                }
            }
            let region: [[Option<Arc<Chunk>>; 3]; 3] = std::array::from_fn(|rz| {
                std::array::from_fn(|rx| {
                    view.chunks
                        .get(&(x + rx as i32 - 1, z + rz as i32 - 1))
                        .cloned()
                })
            });
            let column = self.columns.entry((x, z)).or_insert(Column {
                chunk: 0,
                sections: Vec::new(),
                neighbours: 0,
            });
            column.neighbours = present;
            column.sections.resize(chunk.sections.len(), 0);
            let mut all_queued = true;
            for (s, section) in chunk.sections.iter().enumerate() {
                let section_pointer = Arc::as_ptr(section) as usize;
                if column.sections[s] == section_pointer {
                    continue;
                }
                let key = (x, z, s);
                // With VMEM full only the sections already drawn are meshed again (a changed
                // block must show), and new ones nearer than the farthest drawn (which make room
                // by evicting it); the rest wait for room.
                let origin = [x * 16, chunk.min_y() + 16 * s as i32, z * 16];
                let waits = self.vram_full
                    && !self.sections.contains_key(&key)
                    && distance_from(camera, origin) >= farthest;
                if waits || self.queued.len() >= IN_FLIGHT || self.queued.contains(&key) {
                    all_queued = false;
                    continue;
                }
                column.sections[s] = section_pointer;
                if section.is_uniform(0) {
                    if let Some(old) = self.sections.remove(&key) {
                        self.released.push(old);
                    }
                    continue;
                }
                self.queued.insert(key);
                let _ = self.jobs.send(Job {
                    key,
                    generation: self.generation,
                    models: models.clone(),
                    rects: rects.clone(),
                    region: region.clone(),
                    origin,
                });
            }
            if all_queued {
                column.chunk = pointer;
                self.waiting.remove(&(x, z));
            }
        }
        self.spiral.1 = spiral;
    }

    /// Draws the uploaded sections around `view.camera` into `frame`, textured from `atlas`.
    /// The terrain's three passes, with the entities (`entities`: [`TerrainView::entities`] in
    /// VMEM) after the cut-out pass and the hand last.
    pub fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        atlas: &Texture,
        view: &TerrainView<'_>,
        entities: Option<&GpuAlloc>,
    ) {
        let matrix = view.view_projection;
        if let Some(sky) = &view.sky {
            let _ = frame.draw(
                &mut self.sky,
                &Draw {
                    vertices: &self.sky_quad,
                    indices: &self.indices,
                    index_count: 6,
                    textures: &[atlas],
                    vertex_uniforms: &[(c"uInverse", &sky.inverse)],
                    fragment_uniforms: &[
                        (c"uSky", &sky.sky),
                        (c"uFog", &sky.fog),
                        (c"uSunrise", &sky.sunrise),
                        (c"uSun", &sky.sun),
                        (c"uStars", &sky.stars),
                        (c"uSunRect", &sky.sun_rect),
                        (c"uMoonRect", &sky.moon_rect),
                        (c"uClouds", &sky.clouds),
                        (c"uCloudColor", &sky.cloud_color),
                        (c"uCloudRect", &sky.cloud_rect),
                        (c"uEndRect", &sky.end_rect),
                    ],
                },
            );
        }
        let clip = glam::Mat4::from_cols_array(&matrix);
        // Sections and cracks are placed from the camera's block (`base`), whole numbers that
        // f32 holds exactly, and the matrix moves by the rest of the camera's position: two
        // sections meeting at an edge then compute the same position for it. Each offset taken
        // from the camera itself rounded on its own, and the edges between sections showed
        // pinholes of the sky behind (black at night).
        let base = view.camera.map(f64::floor);
        let rest = [0, 1, 2].map(|i| (view.camera[i] - base[i]) as f32);
        let block_matrix =
            (clip * glam::Mat4::from_translation(-glam::Vec3::from(rest))).to_cols_array();
        let light = [
            view.sky_darken,
            view.fog_range[0],
            view.fog_range[1],
            view.brightness,
        ];
        let mut visible: Vec<(f32, [f32; 3], &Uploaded)> = Vec::new();
        for uploaded in self.sections.values() {
            let from_camera =
                [0, 1, 2].map(|i| (f64::from(uploaded.origin[i]) - view.camera[i]) as f32);
            if !in_frustum(&clip, from_camera) {
                continue;
            }
            let centre = from_camera.map(|v| v + 8.0);
            let distance = centre.iter().map(|v| v * v).sum::<f32>();
            let offset = [0, 1, 2].map(|i| (f64::from(uploaded.origin[i]) - base[i]) as f32);
            visible.push((distance, offset, uploaded));
        }
        visible.sort_by(|a, b| a.0.total_cmp(&b.0));
        for tile in self.far_tiles.values() {
            let from_camera =
                [0, 1, 2].map(|i| (f64::from(tile.origin[i]) - view.camera[i]) as f32);
            let low = [
                from_camera[0],
                tile.heights[0] as f32 - view.camera[1] as f32,
                from_camera[2],
            ];
            let size = tile.size as f32;
            let high = [
                low[0] + size,
                tile.heights[1] as f32 - view.camera[1] as f32,
                low[2] + size,
            ];
            if !box_in_frustum(&clip, low, high) {
                continue;
            }
            let offset = [0, 1, 2].map(|i| (f64::from(tile.origin[i]) - base[i]) as f32);
            let mut first = 0;
            while first < tile.quads {
                let n = (tile.quads - first).min(DRAW_QUADS);
                let vertices = tile
                    .alloc
                    .offset_by(first * 4 * size_of::<FarVertex>() as u32);
                let _ = frame.draw(
                    &mut self.far,
                    &Draw {
                        vertices: &vertices,
                        indices: &self.indices,
                        index_count: n * 6,
                        textures: &[],
                        vertex_uniforms: &[
                            (c"uMatrix", &block_matrix),
                            (c"uOffset", &offset),
                            (c"uLight", &light),
                            (c"uEffects", &view.effects),
                        ],
                        fragment_uniforms: &[(c"uFogColor", &view.fog)],
                    },
                );
                first += n;
            }
        }
        for pass in [Pass::Opaque, Pass::Cutout, Pass::Translucent] {
            if pass == Pass::Translucent
                && let Some(entities) = entities
            {
                // RenderPipelines.CRUMBLING over the blocks, before the entities and translucency.
                for crack in view.cracks {
                    let offset = [0, 1, 2].map(|i| (f64::from(crack.section[i]) - base[i]) as f32);
                    let at =
                        entities.offset_by(crack.quads.start * 4 * size_of::<LeanVertex>() as u32);
                    let n = crack.quads.end - crack.quads.start;
                    let _ = frame.draw(
                        &mut self.crack,
                        &Draw {
                            vertices: &at,
                            indices: &self.indices,
                            index_count: n.min(DRAW_QUADS) * 6,
                            textures: &[atlas],
                            vertex_uniforms: &[
                                (c"uMatrix", &block_matrix),
                                (c"uOffset", &offset),
                                (c"uLight", &light),
                                (c"uEffects", &view.effects),
                            ],
                            fragment_uniforms: &[],
                        },
                    );
                }
                let at = |i: usize| (i / 4) as u32;
                let fog: &[(&'static std::ffi::CStr, &[f32])] = &[(c"uFogColor", &view.fog)];
                draw_quads(
                    &mut self.entity,
                    &self.indices,
                    frame,
                    atlas,
                    view,
                    entities,
                    0..at(view.portal_start),
                    &matrix,
                    [0.0; 3],
                    fog,
                );
                draw_quads(
                    &mut self.portal,
                    &self.indices,
                    frame,
                    atlas,
                    view,
                    entities,
                    at(view.portal_start)..at(view.bodies_start),
                    &matrix,
                    [0.0; 3],
                    &[
                        (c"uFogColor", &view.fog),
                        (c"uPortal", &view.portal),
                        (c"uSkyRect", &view.portal_rects[0]),
                        (c"uPortalRect", &view.portal_rects[1]),
                    ],
                );
                draw_quads(
                    &mut self.mask,
                    &self.indices,
                    frame,
                    atlas,
                    view,
                    entities,
                    at(view.mask_start)..at(view.hand_start),
                    &matrix,
                    [0.0; 3],
                    fog,
                );
            }
            let order: Box<dyn Iterator<Item = &(f32, [f32; 3], &Uploaded)>> = match pass {
                Pass::Translucent => Box::new(visible.iter().rev()),
                _ => Box::new(visible.iter()),
            };
            for (_, offset, uploaded) in order {
                let Some((alloc, quads)) = &uploaded.passes[pass as usize] else {
                    continue;
                };
                let mut first = 0;
                while first < *quads {
                    let n = (quads - first).min(DRAW_QUADS);
                    let vertices = alloc.offset_by(first * 4 * size_of::<LeanVertex>() as u32);
                    let _ = frame.draw(
                        &mut self.pipelines[pass as usize],
                        &Draw {
                            vertices: &vertices,
                            indices: &self.indices,
                            index_count: n * 6,
                            textures: &[atlas],
                            vertex_uniforms: &[
                                (c"uMatrix", &block_matrix),
                                (c"uOffset", offset),
                                (c"uLight", &light),
                                (c"uEffects", &view.effects),
                            ],
                            fragment_uniforms: &[(c"uFogColor", &view.fog)],
                        },
                    );
                    first += n;
                }
            }
        }
        if let Some(entities) = entities {
            let fog: &[(&'static std::ffi::CStr, &[f32])] = &[(c"uFogColor", &view.fog)];
            // The translucent and additive quads over everything the world drew, the water too:
            // the bodies first, into the depth, then what blends without it over them.
            draw_quads(
                &mut self.bodies,
                &self.indices,
                frame,
                atlas,
                view,
                entities,
                (view.bodies_start / 4) as u32..(view.translucent_start / 4) as u32,
                &matrix,
                [0.0; 3],
                fog,
            );
            draw_quads(
                &mut self.translucent,
                &self.indices,
                frame,
                atlas,
                view,
                entities,
                (view.translucent_start / 4) as u32..(view.additive_start / 4) as u32,
                &matrix,
                [0.0; 3],
                fog,
            );
            draw_quads(
                &mut self.additive,
                &self.indices,
                frame,
                atlas,
                view,
                entities,
                (view.additive_start / 4) as u32..(view.glint_start / 4) as u32,
                &matrix,
                [0.0; 3],
                &[],
            );
            let glint: &[(&'static std::ffi::CStr, &[f32])] =
                &[(c"uGlintRect", &view.glint_rect), (c"uGlint", &view.glint)];
            draw_quads(
                &mut self.glint,
                &self.indices,
                frame,
                atlas,
                view,
                entities,
                (view.glint_start / 4) as u32..(view.mask_start / 4) as u32,
                &matrix,
                [0.0; 3],
                glint,
            );
            let quads = (view.hand_start / 4) as u32..(view.hand_glint_start / 4) as u32;
            draw_quads(
                &mut self.entity,
                &self.indices,
                frame,
                atlas,
                view,
                entities,
                quads,
                &view.hand_matrix,
                [0.0; 3],
                fog,
            );
            draw_quads(
                &mut self.glint,
                &self.indices,
                frame,
                atlas,
                view,
                entities,
                (view.hand_glint_start / 4) as u32..(view.outline_start / 4) as u32,
                &view.hand_matrix,
                [0.0; 3],
                glint,
            );
            // `LevelRenderer.blitEntityOutline`, after the hand: the silhouettes mark the
            // stencil, then the team colour drawn shifted 1.5 pixels each way, kept where the
            // stencil is clear, rings them; through walls, as vanilla's.
            let outline = (view.outline_start / 4) as u32..(view.crack_start / 4) as u32;
            if !outline.is_empty() {
                draw_outline(
                    &mut self.outline_mark,
                    &self.indices,
                    frame,
                    atlas,
                    entities,
                    outline.clone(),
                    &matrix,
                    [0.0; 2],
                );
                let pixel = [
                    OUTLINE_PIXELS * 2.0 / horizon_vita_gxm::gpu::DISPLAY_WIDTH as f32,
                    OUTLINE_PIXELS * 2.0 / horizon_vita_gxm::gpu::DISPLAY_HEIGHT as f32,
                ];
                for [x, y] in OUTLINE_DIRECTIONS {
                    draw_outline(
                        &mut self.outline,
                        &self.indices,
                        frame,
                        atlas,
                        entities,
                        outline.clone(),
                        &matrix,
                        [x * pixel[0], y * pixel[1]],
                    );
                }
            }
        }
    }
}

/// How far the outline reaches past a glowing entity's silhouette, in pixels of the Vita's
/// screen: vanilla's Sobel and blur make a ring about two pixels wide at 1080p.
const OUTLINE_PIXELS: f32 = 1.5;

/// The eight directions the outline's silhouette is shifted in (the diagonals shortened to the
/// same distance).
const OUTLINE_DIRECTIONS: [[f32; 2]; 8] = [
    [1.0, 0.0],
    [-1.0, 0.0],
    [0.0, 1.0],
    [0.0, -1.0],
    [0.707, 0.707],
    [-0.707, 0.707],
    [0.707, -0.707],
    [-0.707, -0.707],
];

/// The outline's quads `range` of `vertices` through `pipeline` under `matrix`, shifted `shift`
/// across the screen (clip space).
#[allow(clippy::too_many_arguments)]
fn draw_outline(
    pipeline: &mut Pipeline,
    indices: &GpuAlloc,
    frame: &mut Frame<'_>,
    atlas: &Texture,
    vertices: &GpuAlloc,
    range: std::ops::Range<u32>,
    matrix: &[f32; 16],
    shift: [f32; 2],
) {
    let mut first = range.start;
    while first < range.end {
        let n = (range.end - first).min(DRAW_QUADS);
        let at = vertices.offset_by(first * 4 * size_of::<LeanVertex>() as u32);
        let _ = frame.draw(
            pipeline,
            &Draw {
                vertices: &at,
                indices,
                index_count: n * 6,
                textures: &[atlas],
                vertex_uniforms: &[(c"uMatrix", matrix), (c"uShift", &shift)],
                fragment_uniforms: &[],
            },
        );
        first += n;
    }
}

/// Quads `range` of `vertices` (camera-relative, [`LeanVertex`]) through `pipeline` (the
/// entities') under `matrix`, moved by `offset` first.
#[allow(clippy::too_many_arguments)]
fn draw_quads(
    pipeline: &mut Pipeline,
    indices: &GpuAlloc,
    frame: &mut Frame<'_>,
    atlas: &Texture,
    view: &TerrainView<'_>,
    vertices: &GpuAlloc,
    range: std::ops::Range<u32>,
    matrix: &[f32; 16],
    offset: [f32; 3],
    fragment: &[(&'static std::ffi::CStr, &[f32])],
) {
    let light = [
        view.sky_darken,
        view.fog_range[0],
        view.fog_range[1],
        view.brightness,
    ];
    let mut first = range.start;
    while first < range.end {
        let n = (range.end - first).min(DRAW_QUADS);
        let at = vertices.offset_by(first * 4 * size_of::<LeanVertex>() as u32);
        let _ = frame.draw(
            pipeline,
            &Draw {
                vertices: &at,
                indices,
                index_count: n * 6,
                textures: &[atlas],
                vertex_uniforms: &[
                    (c"uMatrix", matrix),
                    (c"uOffset", &offset),
                    (c"uLight", &light),
                    (c"uEffects", &view.effects),
                ],
                fragment_uniforms: fragment,
            },
        );
        first += n;
    }
}

impl VitaTerrain {
    /// Sections drawn, meshed so far, and waiting for a worker.
    pub fn stats(&self) -> (usize, u64, usize) {
        (self.sections.len(), self.meshed, self.queued.len())
    }

    /// Far tiles in VMEM, and their bytes.
    pub fn far_stats(&self) -> (usize, u32) {
        (self.far_tiles.len(), self.far_bytes)
    }
}

/// Squared distance from `camera` to the centre of the section whose lowest corner is `origin`,
/// in blocks.
fn distance_from(camera: [f64; 3], origin: [i32; 3]) -> f64 {
    (0..3)
        .map(|i| f64::from(origin[i]) + 8.0 - camera[i])
        .map(|d| d * d)
        .sum()
}

fn retire(gpu: &mut Gpu, uploaded: Uploaded) {
    for (alloc, _) in uploaded.passes.into_iter().flatten() {
        gpu.retire(alloc);
    }
}

/// Whether the box from `low` to `high` (relative to the camera) can be on screen: not wholly
/// outside one side of the clip volume.
fn box_in_frustum(clip: &glam::Mat4, low: [f32; 3], high: [f32; 3]) -> bool {
    let corners: Vec<glam::Vec4> = (0..8)
        .map(|i| {
            let pick = |bit: usize, axis: usize| if i & bit != 0 { high[axis] } else { low[axis] };
            *clip * glam::Vec4::new(pick(1, 0), pick(2, 1), pick(4, 2), 1.0)
        })
        .collect();
    let outside = |test: &dyn Fn(&glam::Vec4) -> bool| corners.iter().all(test);
    !(outside(&|c| c.x < -c.w)
        || outside(&|c| c.x > c.w)
        || outside(&|c| c.y < -c.w)
        || outside(&|c| c.y > c.w)
        || outside(&|c| c.z < -c.w)
        || outside(&|c| c.z > c.w))
}

/// Whether a 16-block box at `offset` from the camera can be on screen: not wholly outside one
/// side of the clip volume.
fn in_frustum(clip: &glam::Mat4, offset: [f32; 3]) -> bool {
    let corners = (0..8).map(|i| {
        let corner = glam::Vec3::new(
            offset[0] + if i & 1 != 0 { 16.0 } else { 0.0 },
            offset[1] + if i & 2 != 0 { 16.0 } else { 0.0 },
            offset[2] + if i & 4 != 0 { 16.0 } else { 0.0 },
        );
        *clip * corner.extend(1.0)
    });
    let corners: Vec<glam::Vec4> = corners.collect();
    let outside = |test: &dyn Fn(&glam::Vec4) -> bool| corners.iter().all(test);
    !(outside(&|c| c.x < -c.w)
        || outside(&|c| c.x > c.w)
        || outside(&|c| c.y < -c.w)
        || outside(&|c| c.y > c.w)
        || outside(&|c| c.z < -c.w)
        || outside(&|c| c.z > c.w))
}

fn mesh_jobs(jobs: &Mutex<Receiver<Job>>, done: &Sender<Meshed>) {
    loop {
        let job = {
            let jobs = jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match jobs.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        let region: [[Option<&Chunk>; 3]; 3] =
            std::array::from_fn(|z| std::array::from_fn(|x| job.region[z][x].as_deref()));
        let mut mesh = LeanMesh::default();
        lean_terrain::mesh_section(&job.models, &job.rects, &region, job.key.2, &mut mesh);
        let meshed = Meshed {
            key: job.key,
            generation: job.generation,
            origin: job.origin,
            mesh,
        };
        if done.send(meshed).is_err() {
            return;
        }
    }
}
