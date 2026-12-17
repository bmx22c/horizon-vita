//! Terrain for a machine without memory for the full block-model tables: the PS Vita, whose game
//! holds about 200 of its 243 MiB once a world is open, where the PC renderer's baked models
//! (34 MB), face visibility (16 MB) and block sprites (20 MB) don't fit.
//!
//! [`LeanModels`] keeps, for each block state, the quads its baked models draw: the same bake the
//! PC renderer makes (`models::prepare_with_models`), 32 bytes a quad and shared by the states that
//! draw the same model, after which the full tables are dropped. [`mesh_section`] turns a section
//! into 16-byte vertices with flat lighting (vanilla's with smooth lighting off) in three passes:
//! opaque, cut-out (alpha-tested) and translucent.
//!
//! Smooth lighting ([`set_smooth_lighting`]), animated textures (stepped in `vita_hud`), sloped
//! flowing fluids and biome colours ([`set_biome_tints`]: each biome's, no blending across
//! biomes) and random variants by position (`LeanModels::models_at`, vanilla's draw) are in.

use crate::chunk::Chunk;
use crate::models::StateModels;
use horizon_core::position::BlockPos;
use horizon_world::registry::{BlockRegistry, BlockStateId};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

/// Vertex positions per block: 1/256 block, a sixteenth of a model pixel. A section spans 4,096,
/// with room for models reaching past their block.
pub const POSITION_STEPS: f32 = 256.0;
/// Sprite-local UV steps per unit, as the PC mesher's (`mesher::UV_STEPS`).
const UV_STEPS: u32 = 32768;
/// `LeanFace::cull` of a quad no neighbour hides.
const NO_CULL: u8 = 6;
/// The six directions in `Direction` order (down, up, north, south, west, east).
const STEPS: [[i32; 3]; 6] = [
    [0, -1, 0],
    [0, 1, 0],
    [0, 0, -1],
    [0, 0, 1],
    [-1, 0, 0],
    [1, 0, 0],
];
/// `ModelBlockRenderer`'s directional shade by face (`Level.getShade` in the overworld).
const SHADE: [f32; 6] = [0.5, 1.0, 0.8, 0.8, 0.6, 0.6];

/// Which pass draws a quad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    /// Every texel under it is opaque: no alpha test, no blending.
    Opaque = 0,
    /// Holes (leaves, plants, glass panes): alpha-tested.
    Cutout = 1,
    /// Fractional alpha (water, stained glass): blended after the others.
    Translucent = 2,
}

/// One quad of a baked model, as the lean mesher draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeanFace {
    /// Corners in block space, `POSITION_STEPS` per block, in the baked quad's order.
    pub corners: [[i16; 3]; 4],
    /// Sprite-local UVs, `UV_STEPS` per unit.
    pub uv: [[u16; 2]; 4],
    /// The sprite: an index into [`LeanModels::layer_names`].
    pub layer: u16,
    /// The direction whose neighbour can hide it (`Direction` order), [`NO_CULL`] when none.
    pub cull: u8,
    /// Directional shade, 255 for none.
    pub shade: u8,
    pub tinted: bool,
    pub pass: Pass,
    /// The least block light it is drawn with: its emission.
    pub emission: u8,
}

/// The start of a [`LeanModels::to_cache`] file; its last byte is the format's version.
/// 2: seagrass and kelp hold water.
const CACHE_MAGIC: &[u8; 4] = b"HZL\x04";

/// The state [`Region`] reads in a column not here yet.
const UNKNOWN: u32 = u32::MAX;

/// A block's fluid: its amount (`FluidState.getAmount`, 1 to 8: a source 8) in the low bits and
/// [`FALLING`] for falling fluid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fluid {
    #[default]
    None,
    Water(u8),
    Lava(u8),
}

/// [`Fluid`]'s bit for falling fluid (`FlowingFluid.FALLING`).
const FALLING: u8 = 16;

impl Fluid {
    fn same_kind(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Water(_), Self::Water(_)) | (Self::Lava(_), Self::Lava(_))
        )
    }
    fn bits(self) -> u8 {
        match self {
            Self::Water(bits) | Self::Lava(bits) => bits,
            Self::None => 0,
        }
    }
    /// `FluidState.getOwnHeight`: its amount over 9.
    fn own_height(self) -> f32 {
        f32::from(self.bits() & 15) / 9.0
    }
    fn falling(self) -> bool {
        self.bits() & FALLING != 0
    }
}

/// A block state's look.
#[derive(Clone, Copy, Debug, Default)]
struct StateLook {
    /// Its models: a range of `LeanModels::state_models`.
    models: (u32, u16),
    /// Bit `d` set where its face toward direction `d` is a whole opaque square, which hides the
    /// neighbour's face against it.
    occludes: u8,
    /// `0xRRGGBB` its tinted quads are multiplied by.
    tint: u32,
    fluid: Fluid,
    /// `HalfTransparentBlock.skipRendering`: a face against the same state is hidden (glass, ice).
    hides_against_itself: bool,
    /// For a state whose models are drawn by position (a weighted list: grass, sand, stone):
    /// its parts, a range of `LeanModels::choices`. `models` holds the draw at the origin.
    choices: (u32, u16),
    /// Whether those parts are a multipart root's (one seed, reset before each part).
    multipart: bool,
}

/// One part of a state drawn by position: its alternatives, a range of
/// `LeanModels::choice_models`, and their weights' sum (0: a single model, no draw).
#[derive(Clone, Copy, Debug)]
struct LeanChoice {
    start: u32,
    count: u16,
    total: i32,
}

/// No model: an alternative whose model didn't bake.
const NO_MODEL: u32 = u32::MAX;

/// Every block state's quads, for [`mesh_section`].
pub struct LeanModels {
    states: Vec<StateLook>,
    /// Lean model ids, a range per state.
    state_models: Vec<u32>,
    /// Each lean model's quads: a range of `faces`.
    models: Vec<(u32, u32)>,
    faces: Vec<LeanFace>,
    /// The parts of the states drawn by position (`StateLook::choices`).
    choices: Vec<LeanChoice>,
    /// Each part's alternatives: a lean model id and its weight's running total.
    choice_models: Vec<(u32, i32)>,
    /// Each sprite layer's texture (`minecraft:block/stone`), for the renderer's atlas.
    pub layer_names: Vec<String>,
    water: u16,
    lava: u16,
    water_flow: u16,
    lava_flow: u16,
}

impl LeanModels {
    /// The lean form of `catalog` (baked over `registry` with sprites whose layers `layers`
    /// names), the fluids drawn with the `water` and `lava` sprite layers: `[still, flow]` each.
    pub fn build(
        catalog: &StateModels,
        registry: &BlockRegistry,
        layers: &BTreeMap<String, u32>,
        [water, water_flow]: [u32; 2],
        [lava, lava_flow]: [u32; 2],
    ) -> Self {
        let mut models = Self {
            states: Vec::with_capacity(registry.len()),
            state_models: Vec::new(),
            models: Vec::new(),
            faces: Vec::new(),
            choices: Vec::new(),
            choice_models: Vec::new(),
            layer_names: layer_names(layers),
            water: water as u16,
            lava: lava as u16,
            water_flow: water_flow as u16,
            lava_flow: lava_flow as u16,
        };
        let mut lean_of_slot: HashMap<u32, u32> = HashMap::new();
        // The lean model of a baked slot, its quads kept the first time.
        let mut lean_for = |slot: u32, models: &mut Self| -> Option<u32> {
            let model = catalog.model_by_slot(slot)?;
            Some(*lean_of_slot.entry(slot).or_insert_with(|| {
                let first = models.faces.len() as u32;
                models.faces.extend(model.faces.iter().map(lean_face));
                models.models.push((first, models.faces.len() as u32));
                models.models.len() as u32 - 1
            }))
        };
        let mut slots = smallvec::SmallVec::<[u32; 8]>::new();
        for id in 0..registry.len() {
            let Some(state) = registry.state(BlockStateId(id as u32)) else {
                models.states.push(StateLook::default());
                continue;
            };
            let name = state.name.strip_prefix("minecraft:").unwrap_or(&state.name);
            let property = |key: &str| state.properties.get(key).map(String::as_str);
            let start = models.state_models.len() as u32;
            let mut occludes = 0u8;
            if catalog
                .model_slots_at_small(BlockStateId(id as u32), BlockPos::new(0, 0, 0), &mut slots)
                .is_ok()
            {
                for &slot in &slots {
                    let Some(model) = catalog.model_by_slot(slot) else {
                        continue;
                    };
                    let Some(lean) = lean_for(slot, &mut models) else {
                        continue;
                    };
                    models.state_models.push(lean);
                    for face in &model.faces {
                        let shape = &face.shapes[0];
                        if let Some(cull) = face.quad.cull
                            && face.opaque
                            && !face.translucent
                            && shape.cubic
                            && !shape.partial
                        {
                            occludes |= 1 << cull as u8;
                        }
                    }
                }
            }
            let first_choice = models.choices.len() as u32;
            let mut multipart = false;
            if let Some((root, parts)) = catalog.random_parts(BlockStateId(id as u32)) {
                multipart = root;
                for (alternatives, weights) in parts {
                    let start = models.choice_models.len() as u32;
                    for (k, &slot) in alternatives.iter().enumerate() {
                        let lean = lean_for(slot, &mut models).unwrap_or(NO_MODEL);
                        let end = weights.map_or(0, |(ends, _)| ends[k]);
                        models.choice_models.push((lean, end));
                    }
                    models.choices.push(LeanChoice {
                        start,
                        count: alternatives.len() as u16,
                        total: weights.map_or(0, |(_, total)| total),
                    });
                }
            }
            models.states.push(StateLook {
                models: (start, (models.state_models.len() as u32 - start) as u16),
                occludes,
                tint: tint(name, &property),
                fluid: fluid(name, &property),
                hides_against_itself: half_transparent(name),
                choices: (
                    first_choice,
                    (models.choices.len() as u32 - first_choice) as u16,
                ),
                multipart,
            });
        }
        models
    }

    /// The quads drawn by state `state`, and its fluid. [`UNKNOWN`] looks like a solid block
    /// that draws nothing: no face is drawn against a column not here yet (vanilla draws no
    /// section until its neighbours are in), and the column is meshed again when it comes.
    fn look(&self, state: u32) -> &StateLook {
        static SOLID: StateLook = StateLook {
            models: (0, 0),
            occludes: 0x3F,
            tint: 0xFF_FFFF,
            fluid: Fluid::None,
            hides_against_itself: false,
            choices: (0, 0),
            multipart: false,
        };
        if state == UNKNOWN {
            return &SOLID;
        }
        static NONE: StateLook = StateLook {
            models: (0, 0),
            occludes: 0,
            tint: 0xFF_FFFF,
            fluid: Fluid::None,
            hides_against_itself: false,
            choices: (0, 0),
            multipart: false,
        };
        self.states.get(state as usize).unwrap_or(&NONE)
    }

    /// The lean models state `look` draws at `pos`: vanilla's draw from the position's seed
    /// (`BlockStateModel.collectParts`, `WeightedVariants` and `MultiPartModel`) for a state
    /// with random variants, its one set of models otherwise.
    fn models_at<'a>(
        &'a self,
        look: &StateLook,
        pos: BlockPos,
        scratch: &'a mut smallvec::SmallVec<[u32; 8]>,
    ) -> &'a [u32] {
        let (start, count) = look.choices;
        if count == 0 {
            let (start, count) = look.models;
            return &self.state_models[start as usize..start as usize + count as usize];
        }
        use horizon_core::random::{LegacyRandom, RandomSource, position_seed};
        scratch.clear();
        let mut random = LegacyRandom::new(position_seed(pos));
        let pick = |choice: &LeanChoice, random: &mut LegacyRandom| {
            let alternatives =
                &self.choice_models[choice.start as usize..][..choice.count as usize];
            let i = if choice.total == 0 {
                0
            } else {
                let index = random.next_int_bound(choice.total).unwrap_or(0);
                alternatives.partition_point(|&(_, end)| end <= index)
            };
            alternatives
                .get(i)
                .map(|&(model, _)| model)
                .filter(|&m| m != NO_MODEL)
        };
        let choices = &self.choices[start as usize..start as usize + count as usize];
        if look.multipart {
            let seed = random.next_long();
            for choice in choices {
                random.set_seed(seed);
                scratch.extend(pick(choice, &mut random));
            }
        } else {
            scratch.extend(pick(&choices[0], &mut random));
        }
        scratch
    }

    /// A lean model's quads.
    fn model_faces(&self, model: u32) -> &[LeanFace] {
        let (first, end) = self.models[model as usize];
        &self.faces[first as usize..end as usize]
    }

    fn faces(&self, look: &StateLook) -> impl Iterator<Item = &LeanFace> {
        let (start, count) = look.models;
        self.state_models[start as usize..start as usize + count as usize]
            .iter()
            .flat_map(|&model| {
                let (first, end) = self.models[model as usize];
                &self.faces[first as usize..end as usize]
            })
    }

    /// These tables as a cache file for `key` (`LeanModels::from_cache`): the PS Vita baked them
    /// in 7 s at every start.
    pub fn to_cache(&self, key: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.faces.len() * 44 + self.states.len() * 12);
        let u8_ = |out: &mut Vec<u8>, v: u8| out.push(v);
        let u16_ = |out: &mut Vec<u8>, v: u16| out.extend_from_slice(&v.to_le_bytes());
        let u32_ = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
        out.extend_from_slice(CACHE_MAGIC);
        out.extend_from_slice(&key.to_le_bytes());
        for v in [self.water, self.lava, self.water_flow, self.lava_flow] {
            u16_(&mut out, v);
        }
        u32_(&mut out, self.layer_names.len() as u32);
        for name in &self.layer_names {
            u32_(&mut out, name.len() as u32);
            out.extend_from_slice(name.as_bytes());
        }
        u32_(&mut out, self.states.len() as u32);
        for s in &self.states {
            u32_(&mut out, s.models.0);
            u16_(&mut out, s.models.1);
            u8_(&mut out, s.occludes);
            u32_(&mut out, s.tint);
            let (kind, bits) = match s.fluid {
                Fluid::None => (0, 0),
                Fluid::Water(bits) => (1, bits),
                Fluid::Lava(bits) => (2, bits),
            };
            u8_(&mut out, kind);
            u8_(&mut out, bits);
            u8_(&mut out, u8::from(s.hides_against_itself));
            u32_(&mut out, s.choices.0);
            u16_(&mut out, s.choices.1);
            u8_(&mut out, u8::from(s.multipart));
        }
        u32_(&mut out, self.choices.len() as u32);
        for c in &self.choices {
            u32_(&mut out, c.start);
            u16_(&mut out, c.count);
            u32_(&mut out, c.total as u32);
        }
        u32_(&mut out, self.choice_models.len() as u32);
        for &(model, end) in &self.choice_models {
            u32_(&mut out, model);
            u32_(&mut out, end as u32);
        }
        u32_(&mut out, self.state_models.len() as u32);
        for &m in &self.state_models {
            u32_(&mut out, m);
        }
        u32_(&mut out, self.models.len() as u32);
        for &(first, end) in &self.models {
            u32_(&mut out, first);
            u32_(&mut out, end);
        }
        u32_(&mut out, self.faces.len() as u32);
        for f in &self.faces {
            for c in f.corners.iter().flatten() {
                out.extend_from_slice(&c.to_le_bytes());
            }
            for uv in f.uv.iter().flatten() {
                u16_(&mut out, *uv);
            }
            u16_(&mut out, f.layer);
            u8_(&mut out, f.cull);
            u8_(&mut out, f.shade);
            u8_(&mut out, u8::from(f.tinted));
            u8_(&mut out, f.pass as u8);
            u8_(&mut out, f.emission);
        }
        out
    }

    /// The tables [`Self::to_cache`] wrote for `key`, or `None` for another key or a damaged file.
    pub fn from_cache(bytes: &[u8], key: u64) -> Option<Self> {
        let mut at = 0usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let slice = bytes.get(at..at + n)?;
            at += n;
            Some(slice)
        };
        if take(4)? != CACHE_MAGIC || u64::from_le_bytes(take(8)?.try_into().ok()?) != key {
            return None;
        }
        macro_rules! read {
            (u8) => {
                take(1)?[0]
            };
            (u16) => {
                u16::from_le_bytes(take(2)?.try_into().ok()?)
            };
            (i16) => {
                i16::from_le_bytes(take(2)?.try_into().ok()?)
            };
            (u32) => {
                u32::from_le_bytes(take(4)?.try_into().ok()?)
            };
        }
        let (water, lava, water_flow, lava_flow) = (read!(u16), read!(u16), read!(u16), read!(u16));
        let limit = bytes.len();
        let count = |n: u32| (n as usize <= limit).then_some(n as usize);
        let mut layer_names = Vec::new();
        for _ in 0..count(read!(u32))? {
            let len = read!(u32) as usize;
            layer_names.push(String::from_utf8(take(len)?.to_vec()).ok()?);
        }
        let mut states = Vec::new();
        for _ in 0..count(read!(u32))? {
            let models = (read!(u32), read!(u16));
            let occludes = read!(u8);
            let tint = read!(u32);
            let (kind, bits) = (read!(u8), read!(u8));
            let fluid = match kind {
                1 => Fluid::Water(bits),
                2 => Fluid::Lava(bits),
                _ => Fluid::None,
            };
            let hides_against_itself = read!(u8) != 0;
            states.push(StateLook {
                models,
                occludes,
                tint,
                fluid,
                hides_against_itself,
                choices: (read!(u32), read!(u16)),
                multipart: read!(u8) != 0,
            });
        }
        let mut choices = Vec::new();
        for _ in 0..count(read!(u32))? {
            choices.push(LeanChoice {
                start: read!(u32),
                count: read!(u16),
                total: read!(u32) as i32,
            });
        }
        let mut choice_models = Vec::new();
        for _ in 0..count(read!(u32))? {
            choice_models.push((read!(u32), read!(u32) as i32));
        }
        let mut state_models = Vec::new();
        for _ in 0..count(read!(u32))? {
            state_models.push(read!(u32));
        }
        let mut models = Vec::new();
        for _ in 0..count(read!(u32))? {
            models.push((read!(u32), read!(u32)));
        }
        let mut faces = Vec::new();
        for _ in 0..count(read!(u32))? {
            let mut corners = [[0i16; 3]; 4];
            for c in corners.iter_mut().flatten() {
                *c = read!(i16);
            }
            let mut uv = [[0u16; 2]; 4];
            for v in uv.iter_mut().flatten() {
                *v = read!(u16);
            }
            let layer = read!(u16);
            let cull = read!(u8);
            let shade = read!(u8);
            let tinted = read!(u8) != 0;
            let pass = match read!(u8) {
                0 => Pass::Opaque,
                1 => Pass::Cutout,
                _ => Pass::Translucent,
            };
            faces.push(LeanFace {
                corners,
                uv,
                layer,
                cull,
                shade,
                tinted,
                pass,
                emission: read!(u8),
            });
        }
        (at == bytes.len()).then_some(Self {
            states,
            state_models,
            models,
            faces,
            choices,
            choice_models,
            layer_names,
            water,
            lava,
            water_flow,
            lava_flow,
        })
    }

    /// Heap bytes held, for the startup trace.
    pub fn bytes(&self) -> usize {
        self.states.len() * size_of::<StateLook>()
            + self.state_models.len() * 4
            + self.models.len() * 8
            + self.faces.len() * size_of::<LeanFace>()
            + self.choices.len() * size_of::<LeanChoice>()
            + self.choice_models.len() * 8
            + self.layer_names.iter().map(|n| n.len() + 24).sum::<usize>()
    }

    /// How many distinct models and quads it keeps.
    pub fn counts(&self) -> (usize, usize) {
        (self.models.len(), self.faces.len())
    }
}

/// Each sprite layer's name, the first by name order where identical textures share a layer.
fn layer_names(layers: &BTreeMap<String, u32>) -> Vec<String> {
    let count = layers.values().map(|&l| l as usize + 1).max().unwrap_or(0);
    let mut names = vec![String::new(); count];
    for (name, &layer) in layers {
        let slot = &mut names[layer as usize];
        if slot.is_empty() {
            slot.clone_from(name);
        }
    }
    names
}

fn lean_face(face: &crate::models::catalog::BakedFace) -> LeanFace {
    let quad = &face.quad;
    let corners = quad
        .positions
        .map(|p| p.map(|v| (v * POSITION_STEPS).round().clamp(-32768.0, 32767.0) as i16));
    let shade = if quad.shade {
        SHADE[quad.shade_direction_override.unwrap_or(quad.facing) as usize]
    } else {
        1.0
    };
    LeanFace {
        corners,
        uv: face.uv_fixed,
        layer: face.layer.min(u32::from(u16::MAX)) as u16,
        cull: quad.cull.map_or(NO_CULL, |d| d as u8),
        shade: (shade * 255.0).round() as u8,
        tinted: quad.tint_index >= 0,
        pass: if face.translucent {
            Pass::Translucent
        } else if face.opaque {
            Pass::Opaque
        } else {
            Pass::Cutout
        },
        emission: quad.light[0].max(quad.light_emission).min(15),
    }
}

/// A tint's kind, in its top byte: the biome colour it follows ([`BiomeTints`]); 0 for a fixed
/// colour. The low 24 bits are the plains' colour, which stands in without a table.
const GRASS: u32 = 1 << 24;
const FOLIAGE: u32 = 2 << 24;
const DRY_FOLIAGE: u32 = 3 << 24;
const WATER: u32 = 4 << 24;

/// Each biome's colours by its id in the world's table: grass (its modifier applied), foliage,
/// dry foliage, water. The meshers read the table [`set_biome_tints`] last gave them.
pub type BiomeTints = Vec<[u32; 4]>;
static BIOME_TINTS: std::sync::RwLock<Option<std::sync::Arc<BiomeTints>>> =
    std::sync::RwLock::new(None);

/// Gives the meshers the world's biome colours; `true` when they differ from those before (the
/// meshes made before are coloured by the old ones).
pub fn set_biome_tints(tints: std::sync::Arc<BiomeTints>) -> bool {
    let mut current = BIOME_TINTS.write().unwrap_or_else(PoisonError::into_inner);
    if current.as_deref() == Some(&*tints) {
        return false;
    }
    *current = Some(tints);
    true
}

/// How the meshers pick and blend biome colours: the level's biome zoom
/// (`BiomeManager.getBiome`, its obfuscated seed) and the Biome Blend option's radius
/// (`biomeBlendRadius`, 0 to 7: each block takes the mean over a `(2r+1)^2` square).
static BIOME_BLEND: std::sync::RwLock<Option<(horizon_core::biome::BiomeZoom, i32)>> =
    std::sync::RwLock::new(None);

/// Gives the meshers the level's biome zoom and the Biome Blend radius; `true` when they differ
/// from those before (the meshes made before are coloured otherwise).
pub fn set_biome_blend(zoom: horizon_core::biome::BiomeZoom, radius: i32) -> bool {
    let radius = radius.clamp(0, 7);
    let mut current = BIOME_BLEND.write().unwrap_or_else(PoisonError::into_inner);
    // `BiomeZoom` holds only its seed and compares by nothing else; its debug form shows it.
    let same =
        current.is_some_and(|(old, r)| r == radius && format!("{old:?}") == format!("{zoom:?}"));
    if same {
        return false;
    }
    *current = Some((zoom, radius));
    true
}

fn biome_blend() -> Option<(horizon_core::biome::BiomeZoom, i32)> {
    *BIOME_BLEND.read().unwrap_or_else(PoisonError::into_inner)
}

/// Tinted colours a section's blocks take, as `ClientLevel.calculateBlockTint` gives them: each
/// block's biome from `BiomeManager.getBiome` (the eight jittered quart corners), the mean of the
/// colours over a `(2r+1)^2` square at the block's own height. Each height's biomes and colours
/// are worked out once, when a tinted block there asks.
struct Blend<'a> {
    region: &'a [[Option<&'a Chunk>; 3]; 3],
    zoom: horizon_core::biome::BiomeZoom,
    radius: i32,
    tints: &'a BiomeTints,
    /// Chunk x, chunk z, the section's lowest y.
    origin: [i32; 3],
    layers: [Option<Box<BlendLayer>>; 16],
}

struct BlendLayer {
    /// The zoomed biome of each column of the section and its margin, `(16 + 2r)^2`.
    biomes: Vec<u16>,
    /// The one biome they all have, if they do.
    uniform: Option<u16>,
    /// Blended colours by kind (grass, foliage, dry foliage, water) and column, [`UNSET`] until
    /// asked.
    colors: [[u32; 256]; 4],
}

const UNSET: u32 = u32::MAX;

impl<'a> Blend<'a> {
    /// The blended colour of `tint`'s kind at section-local block `x`, `ly`, `z`.
    fn get(&mut self, tint: u32, x: i32, ly: i32, z: i32) -> u32 {
        let kind = (tint >> 24) as usize;
        if !(1..=4).contains(&kind) {
            return tint & 0xFF_FFFF;
        }
        let (r, tints) = (self.radius, self.tints);
        let layer = self.layer(ly);
        if let Some(biome) = layer.uniform {
            return biome_tint(tint, Some(tints), biome);
        }
        let slot = (z * 16 + x) as usize;
        let known = layer.colors[kind - 1][slot];
        if known != UNSET {
            return known;
        }
        let dim = 16 + 2 * r;
        let mut sum = [0u32; 3];
        for dz in -r..=r {
            for dx in -r..=r {
                let at = ((z + dz + r) * dim + x + dx + r) as usize;
                let colour = biome_tint(tint, Some(tints), layer.biomes[at]);
                sum[0] += colour >> 16 & 255;
                sum[1] += colour >> 8 & 255;
                sum[2] += colour & 255;
            }
        }
        let n = ((2 * r + 1) * (2 * r + 1)) as u32;
        let colour = (sum[0] / n) << 16 | (sum[1] / n) << 8 | (sum[2] / n);
        let layer = self.layers[ly as usize].as_deref_mut().expect("made above");
        layer.colors[kind - 1][slot] = colour;
        colour
    }

    fn layer(&mut self, ly: i32) -> &BlendLayer {
        let [cx, cz, base_y] = self.origin;
        let (r, zoom, region) = (self.radius, self.zoom, self.region);
        self.layers[ly as usize].get_or_insert_with(|| {
            let dim = 16 + 2 * r;
            let mut biomes = Vec::with_capacity((dim * dim) as usize);
            for z in -r..16 + r {
                for x in -r..16 + r {
                    let q =
                        zoom.quart_at_block(BlockPos::new(cx * 16 + x, base_y + ly, cz * 16 + z));
                    let (rx, rz) = ((q[0] >> 2) - cx + 1, (q[2] >> 2) - cz + 1);
                    let chunk = ((0..3).contains(&rx) && (0..3).contains(&rz))
                        .then(|| region[rz as usize][rx as usize])
                        .flatten();
                    // A column not here yet: the section's own biome there stands in.
                    let biome = match chunk {
                        Some(c) => c.biome((q[0] & 3) * 4, q[1] * 4, (q[2] & 3) * 4),
                        None => region[1][1]
                            .map_or(0, |c| c.biome(x.clamp(0, 15), base_y + ly, z.clamp(0, 15))),
                    };
                    biomes.push(biome);
                }
            }
            let uniform = biomes.iter().all(|&b| b == biomes[0]).then(|| biomes[0]);
            Box::new(BlendLayer {
                biomes,
                uniform,
                colors: [[UNSET; 256]; 4],
            })
        })
    }
}

pub fn biome_tints() -> Option<std::sync::Arc<BiomeTints>> {
    BIOME_TINTS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// `tint` in biome `biome` (`BiomeColors`): a biome-following kind takes that biome's colour.
pub fn biome_tint(tint: u32, tints: Option<&BiomeTints>, biome: u16) -> u32 {
    let kind = tint >> 24;
    match tints.and_then(|t| t.get(usize::from(biome))) {
        Some(colors) if kind != 0 && kind <= 4 => colors[kind as usize - 1],
        _ => tint & 0xFF_FFFF,
    }
}

/// The colour a block's tinted quads take, in the plains (`BlockColors`), and in its top byte
/// the biome colour it follows ([`biome_tint`]).
fn tint<'a>(name: &str, property: &impl Fn(&str) -> Option<&'a str>) -> u32 {
    let level = |key: &str| {
        property(key)
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0)
    };
    match name {
        "grass_block" | "short_grass" | "tall_grass" | "fern" | "large_fern" | "potted_fern"
        | "sugar_cane" | "bush" => GRASS | 0x91_BD59,
        "oak_leaves" | "jungle_leaves" | "acacia_leaves" | "dark_oak_leaves"
        | "mangrove_leaves" | "vine" => FOLIAGE | 0x77_AB2F,
        // The dry foliage colormap (`BlockColors`: leaf litter).
        "leaf_litter" => DRY_FOLIAGE | 0xA3_7546,
        "birch_leaves" => 0x80_A755,
        "spruce_leaves" => 0x61_9961,
        "water" | "bubble_column" | "water_cauldron" => WATER | 0x3F_76E4,
        "lily_pad" => 0x20_8030,
        // RedStoneWireBlock.getColorForPower.
        "redstone_wire" => {
            let f = level("power") as f32 / 15.0;
            let r = f * 0.6 + if f > 0.0 { 0.4 } else { 0.3 };
            let g = (f * f * 0.7 - 0.5).clamp(0.0, 1.0);
            let b = (f * f * 0.6 - 0.7).clamp(0.0, 1.0);
            rgb([r, g, b])
        }
        // StemBlock's colour by age; an attached stem is fully grown.
        "pumpkin_stem" | "melon_stem" | "attached_pumpkin_stem" | "attached_melon_stem" => {
            let age = if name.starts_with("attached") {
                7
            } else {
                level("age").min(7)
            };
            (age * 32) << 16 | (255 - age * 8) << 8 | age * 4
        }
        _ => 0xFF_FFFF,
    }
}

/// The `HalfTransparentBlock`s, whose faces against the same block are not drawn.
fn half_transparent(name: &str) -> bool {
    matches!(
        name,
        "glass" | "tinted_glass" | "ice" | "frosted_ice" | "slime_block" | "honey_block"
    ) || name.ends_with("_stained_glass")
}

fn rgb([r, g, b]: [f32; 3]) -> u32 {
    let byte = |v: f32| (v * 255.0).round() as u32;
    byte(r) << 16 | byte(g) << 8 | byte(b)
}

/// A state's fluid: water and lava by their level (`FlowingFluid.getOwnHeight`: `(8 - level) / 9`
/// of a block, a source 8/9, falling fluid full), and the water of a waterlogged block.
fn fluid<'a>(name: &str, property: &impl Fn(&str) -> Option<&'a str>) -> Fluid {
    // LiquidBlock's `level`: 0 a source (amount 8), 1 to 7 flowing (8 - level), 8 and up falling
    // (amount 8).
    let bits = || {
        let level: u8 = property("level").and_then(|v| v.parse().ok()).unwrap_or(0);
        if level >= 8 { 8 | FALLING } else { 8 - level }
    };
    match name {
        "water" => Fluid::Water(bits()),
        "lava" => Fluid::Lava(bits()),
        // Always in water, with no `waterlogged` property: `SeagrassBlock`, `TallSeagrassBlock`
        // and `KelpBlock`/`KelpPlantBlock` return a still water source as their fluid state.
        "bubble_column" | "seagrass" | "tall_seagrass" | "kelp" | "kelp_plant" => Fluid::Water(8),
        _ if property("waterlogged") == Some("true") => Fluid::Water(8),
        _ => Fluid::None,
    }
}

/// A terrain vertex: 16 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeanVertex {
    /// Section-relative position (`POSITION_STEPS` per block), then the light. Terrain: the sum
    /// of four sky light levels times 64 plus the sum of four block light levels (the smooth
    /// lighting's four samples, [`flat_light`] for one); entities: sky light times 16 plus block
    /// light, with the overlay above.
    pub position: [i16; 4],
    /// Atlas UV, 0..65535 across the atlas.
    pub uv: [u16; 2],
    /// RGBA: the tint times the shade.
    pub color: [u8; 4],
}

/// How far from the camera an entity quad may be in the terrain's vertex form: 16-bit positions
/// at [`POSITION_STEPS`] per block reach 128 blocks.
const ENTITY_REACH: f32 = 127.0;

/// Entity quads (`render_geometry::Vertex`, camera-relative, four vertices each) in the terrain's
/// vertex form, so the PS Vita draws them with the terrain's cut-out pipeline: positions relative
/// to the camera, the light levels in `w`, and the model's directional shade (`entity.wgsl`'s
/// `entity_light`, the Nether's second light from below) multiplied into the colour. Quads
/// beyond [`ENTITY_REACH`] are left out. The overlay (the hurt red, the white flash) rides above
/// the light in `w` ([`overlay_bits`]); glint isn't carried.
pub fn entity_quads(
    vertices: &[crate::render_geometry::Vertex],
    nether: bool,
    out: &mut Vec<LeanVertex>,
) {
    entity_quads_and_masks(
        vertices,
        nether,
        &mut EntitySplit {
            opaque: out,
            masks: &mut Vec::new(),
            portals: &mut Vec::new(),
            bodies: None,
            translucent: None,
        },
    );
}

/// Where [`entity_quads_and_masks`] puts each kind of quad.
pub struct EntitySplit<'a> {
    /// Cut out, as the terrain's cut-out blocks.
    pub opaque: &'a mut Vec<LeanVertex>,
    /// The boats' water patches (`WATER_MASK_OVERLAY`, `RenderTypes.waterMask`): drawn into the
    /// depth alone, before the water, they keep it out of the hulls.
    pub masks: &'a mut Vec<LeanVertex>,
    /// End portals' and gateways' faces (`END_PORTAL_LAYER`, `END_GATEWAY_LAYER`), whose shader
    /// draws their starfield.
    pub portals: &'a mut Vec<LeanVertex>,
    /// The translucent render types' quads (`OIT_ENTITY`: `entityTranslucent`, `breezeWind`):
    /// the player's body, piglins', allays'... Blended and depth-writing, as vanilla's
    /// `ENTITY_TRANSLUCENT`: without the depth a body's far faces showed through its near ones,
    /// the model inside out. Without it they go to `translucent`.
    pub bodies: Option<&'a mut Vec<LeanVertex>>,
    /// Shadows, translucent particles and items, and the translucent render types' quads when
    /// there is no `bodies`: blended by their alpha, never writing depth. Without it they go
    /// with the others.
    pub translucent: Option<&'a mut Vec<LeanVertex>>,
}

/// [`entity_quads`], each kind of quad to its part of `split`.
pub fn entity_quads_and_masks(
    vertices: &[crate::render_geometry::Vertex],
    nether: bool,
    split: &mut EntitySplit<'_>,
) {
    let l0 = glam::Vec3::new(0.2, 1.0, -0.7).normalize();
    let l1 = glam::Vec3::new(-0.2, if nether { -1.0 } else { 1.0 }, 0.7).normalize();
    // A quad's corners share their normal, and a model's quads few normals: the shade is worked
    // out again only when the normal changes (a square root and a division per vertex was most
    // of this function on the console).
    let mut last: Option<([i8; 4], f32)> = None;
    let mut shade_of = |n: [i8; 4]| -> f32 {
        if let Some((normal, shade)) = last
            && normal == n
        {
            return shade;
        }
        // Normal w: 0 (or the small cull marks) keeps the baked colour, +-127 shades.
        let shade = if n[3].unsigned_abs() >= 64 {
            let n = glam::Vec3::new(f32::from(n[0]), f32::from(n[1]), f32::from(n[2]))
                .normalize_or_zero();
            ((l0.dot(n).max(0.0) + l1.dot(n).max(0.0)) * 0.6 + 0.4).min(1.0)
        } else {
            1.0
        };
        last = Some((n, shade));
        shade
    };
    for quad in vertices.chunks_exact(4) {
        if quad
            .iter()
            .any(|v| v.pos.iter().any(|c| !(c.abs() < ENTITY_REACH)))
        {
            continue;
        }
        // Quads the PC draws in passes of their own, whose texture or colour bytes mean something
        // else: the charged creeper's swirl, the dragon's death rays. A boat's water patch is
        // depth only (drawn as the rest, it filled the hull with white): to `masks`.
        let overlay = quad[0].layer & 0xffff;
        if matches!(
            overlay,
            crate::gfx::ENERGY_SWIRL_OVERLAY | crate::gfx::DRAGON_RAYS_OVERLAY
        ) {
            continue;
        }
        let into = match overlay {
            crate::gfx::WATER_MASK_OVERLAY => &mut *split.masks,
            crate::block_entity_render::END_PORTAL_LAYER
            | crate::block_entity_render::END_GATEWAY_LAYER => &mut *split.portals,
            _ if quad[0].layer & crate::gfx::OIT_ENTITY != 0 && split.bodies.is_some() => {
                match split.bodies.as_mut() {
                    Some(bodies) => &mut **bodies,
                    None => &mut *split.opaque,
                }
            }
            // Shadows, translucent particles and translucent items: blended as their render
            // types are (a shadow's texels are all under the cut-out's 0.5).
            _ if quad[0].layer & crate::gfx::OIT_ENTITY != 0
                || matches!(
                    overlay,
                    crate::gfx::SHADOW_OVERLAY
                        | crate::gfx::TRANSLUCENT_PARTICLE_OVERLAY
                        | crate::gfx::TRANSLUCENT_ITEM_OVERLAY
                        | crate::gfx::TRANSLUCENT_GLINT_ITEM_OVERLAY
                ) =>
            {
                match split.translucent.as_mut() {
                    Some(translucent) => &mut **translucent,
                    None => &mut *split.opaque,
                }
            }
            _ => &mut *split.opaque,
        };
        into.extend(quad.iter().map(|v| {
            let [r, g, b, a] = v.color.to_le_bytes();
            let shade = shade_of(v.normal);
            let shaded = |c: u8| (f32::from(c) * shade).round() as u8;
            // 16 per level: sky in bits 0..8, block in bits 8..16.
            let sky = ((v.light & 0xff) / 16).min(15) as i16;
            let block = (((v.light >> 8) & 0xff) / 16).min(15) as i16;
            let [x, y, z] = v.pos.map(|c| (c * POSITION_STEPS).round() as i16);
            LeanVertex {
                position: [x, y, z, sky * 16 + block + overlay_bits(v.layer & 0xffff)],
                uv: v
                    .uv
                    .map(|c| (c * 65535.0).round().clamp(0.0, 65535.0) as u16),
                color: [shaded(r), shaded(g), shaded(b), a],
            }
        }));
    }
}

/// The overlay code of an entity vertex (`entity.wgsl`'s `overlay_texel`) as the PS Vita's entity
/// shader reads it above the light in `w`: the overlay's share of the colour (1 less its alpha) in
/// 63rds from bit 8, and bit 14 for white rather than red. 0 for no overlay.
/// One block of `state` as entity quads ([`entity_quads`]' form): its lean model's faces, all of
/// them (nothing beside it hides one), its lowest corner at `at` blocks from the camera, lit flat
/// by `light` (sky light times 16 plus block light) and shaded by face: a falling block or one a
/// piston moves (`FallingBlockRenderer`, `PistonHeadRenderer`), which the PS Vita has no baked
/// block models for. Left out beyond [`ENTITY_REACH`].
pub fn block_quads(
    models: &LeanModels,
    rects: &[LayerRect],
    state: u32,
    at: [f32; 3],
    light: u8,
    out: &mut Vec<LeanVertex>,
) {
    if at.iter().any(|c| !(c.abs() < ENTITY_REACH - 1.0)) {
        return;
    }
    let look = models.look(state);
    let origin = at.map(|c| (c * POSITION_STEPS).round() as i32);
    let sky = i16::from(light >> 4);
    for face in models.faces(look) {
        let tint = if face.tinted {
            look.tint & 0xFF_FFFF
        } else {
            0xFF_FFFF
        };
        let color = shaded(tint, face.shade);
        let rect = rects.get(face.layer as usize).copied().unwrap_or_default();
        let block = i16::from((light & 15).max(face.emission));
        for corner in 0..4 {
            let c = face.corners[corner];
            let [x, y, z] = [0, 1, 2].map(|i| {
                (origin[i] + i32::from(c[i])).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
            });
            out.push(LeanVertex {
                position: [x, y, z, sky * 16 + block],
                uv: atlas_uv(rect, face.uv[corner]),
                color,
            });
        }
    }
}

/// The block outline's edges (camera-relative, from and to) as entity quads: each a strip facing
/// the camera, about 1.5 pixels wide on the PS Vita's screen at any distance, a little longer
/// than the edge so the corners meet, and pulled a little towards the camera so the faces
/// under it don't hide half of it (vanilla draws them as lines a little in front). `uv` is a
/// plain texel, `color` the line's.
pub fn line_quads(edges: &[[f32; 6]], uv: [u16; 2], color: [u8; 4], out: &mut Vec<LeanVertex>) {
    for e in edges {
        let a = glam::Vec3::new(e[0], e[1], e[2]) * 0.998;
        let b = glam::Vec3::new(e[3], e[4], e[5]) * 0.998;
        let along = b - a;
        let length = along.length();
        if length <= 0.0 {
            continue;
        }
        let dir = along / length;
        let middle = (a + b) * 0.5;
        // A pixel of the 544-row screen at 70 degrees spans about 0.0026 of the distance.
        let half = (middle.length() * 0.0019).max(1.0 / POSITION_STEPS);
        let side = dir.cross(middle).normalize_or_zero() * half;
        let (a, b) = (a - dir * half, b + dir * half);
        let corners = [a - side, a + side, b + side, b - side];
        if corners
            .iter()
            .any(|p| !(p.abs().max_element() < ENTITY_REACH))
        {
            continue;
        }
        for p in corners {
            let [x, y, z] = p.to_array().map(|c| (c * POSITION_STEPS).round() as i16);
            out.push(LeanVertex {
                position: [x, y, z, 15 * 16 + 15],
                uv,
                color,
            });
        }
    }
}

/// Each sprite layer of `models` placed in `atlas` (the PS Vita's terrain samples the menu atlas).
pub fn layer_rects(models: &LeanModels, atlas: &crate::hud::HudAtlas) -> Vec<LayerRect> {
    models
        .layer_names
        .iter()
        .map(|name| {
            let key = name.strip_prefix("minecraft:").unwrap_or(name);
            atlas.sprite_or_missing(key).map_or([0; 4], |r| {
                let q = |v: f32| (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
                [q(r.u0), q(r.v0), q(r.u1), q(r.v1)]
            })
        })
        .collect()
}

fn overlay_bits(overlay: u32) -> i16 {
    let (alpha, white) = match overlay {
        1 | 8 => (crate::overlay::HURT_TEXEL[3], false),
        5 => (crate::overlay::white_alpha(15), true),
        16..32 => (crate::overlay::white_alpha(overlay - 16), true),
        _ => return 0,
    };
    let share = ((255 - u32::from(alpha)) * 63 + 127) / 255;
    ((share as i16) << 8) | (i16::from(white) << 14)
}

/// The breaking crack over block state `state` (`ModelBlockRenderer` with
/// `SheetedDecalTextureGenerator`): each quad of its lean model, at block `local` of its section
/// (the terrain's own vertex positions, so the crack lands on the same depths), with the decal UV
/// in `sprite` (`[u0, v0, width, height]` across the atlas). The PC wraps the decal per pixel; one
/// quad spans at most a block, so here each quad's UV starts at its own whole unit.
pub fn crack_quads(
    models: &LeanModels,
    state: u32,
    local: [i32; 3],
    sprite: [f32; 4],
    out: &mut Vec<LeanVertex>,
) {
    use horizon_assets::model::Direction;
    let origin = local.map(|v| (v * POSITION_STEPS as i32) as i16);
    let look = models.look(state);
    for face in models.faces(look) {
        let corners = face
            .corners
            .map(|c| glam::Vec3::from(c.map(f32::from)) / POSITION_STEPS);
        let normal = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
        let mut facing = Direction::North;
        let mut best = f32::from_bits(1);
        for (direction, dot) in [
            (Direction::Down, -normal.y),
            (Direction::Up, normal.y),
            (Direction::North, -normal.z),
            (Direction::South, normal.z),
            (Direction::West, -normal.x),
            (Direction::East, normal.x),
        ] {
            if dot > best {
                facing = direction;
                best = dot;
            }
        }
        let uv = corners.map(|c| crate::breaking::decal_uv(c.to_array(), facing));
        let low =
            |axis: usize| (uv.iter().map(|t| t[axis]).fold(f32::MAX, f32::min) + 1e-3).floor();
        let low = [low(0), low(1)];
        for (corner, t) in face.corners.iter().zip(uv) {
            let along = |axis: usize| {
                let t = (t[axis] - low[axis]).clamp(0.0, 1.0);
                ((sprite[axis] + t * sprite[axis + 2]) * 65535.0)
                    .round()
                    .clamp(0.0, 65535.0) as u16
            };
            out.push(LeanVertex {
                position: [
                    origin[0].saturating_add(corner[0]),
                    origin[1].saturating_add(corner[1]),
                    origin[2].saturating_add(corner[2]),
                    flat_light(0xF0),
                ],
                uv: [along(0), along(1)],
                color: [255; 4],
            });
        }
    }
}

/// A section's quads, four vertices each, by pass.
#[derive(Default)]
pub struct LeanMesh {
    pub passes: [Vec<LeanVertex>; 3],
}

impl LeanMesh {
    pub fn clear(&mut self) {
        self.passes.iter_mut().for_each(Vec::clear);
    }
    pub fn is_empty(&self) -> bool {
        self.passes.iter().all(Vec::is_empty)
    }
}

/// Each sprite layer's place in the renderer's atlas: u0, v0, u1, v1 in 65535ths of it.
pub type LayerRect = [u16; 4];

/// The blocks and light around a meshed section: the column and its eight neighbours
/// (`region[dz][dx]`, the column at `[1][1]`). A missing neighbour reads as air in full sky.
struct Region<'a> {
    chunks: &'a [[Option<&'a Chunk>; 3]; 3],
}

impl Region<'_> {
    /// The chunk holding column-relative `x`, `z` (-16..32), and their place in it.
    #[inline]
    fn chunk(&self, x: i32, z: i32) -> Option<&Chunk> {
        self.chunks[((z >> 4) + 1) as usize][((x >> 4) + 1) as usize]
    }
    /// The state at column-relative `x`, `y`, `z`; [`UNKNOWN`] in a column not here yet.
    #[inline]
    fn state(&self, x: i32, y: i32, z: i32) -> u32 {
        self.chunk(x, z)
            .map_or(UNKNOWN, |c| c.get(x & 15, y, z & 15))
    }
    #[inline]
    fn light(&self, x: i32, y: i32, z: i32) -> u8 {
        self.chunk(x, z)
            .map_or(0xF0, |c| c.light(x & 15, y, z & 15))
    }
}

/// A terrain vertex's light from one packed level (sky light times 16 plus block light), as
/// four equal samples: see [`LeanVertex::position`].
#[inline]
fn flat_light(light: u8) -> i16 {
    i16::from(light >> 4) * 256 + i16::from(light & 15) * 4
}

/// `ModelBlockRenderer.AmbientOcclusionRenderStorage` for one face: the light and whether a
/// block occludes at the eight blocks around the one the face looks into (`centre`), in the
/// face's plane. Index `(s1 + 1) + (s2 + 1) * 3` for the steps along the face's two axes.
struct Around {
    light: [u8; 9],
    opaque: [bool; 9],
    /// The face's two in-plane axes.
    axes: [usize; 2],
}

impl Around {
    fn sample(
        region: &Region<'_>,
        models: &LeanModels,
        centre: [i32; 3],
        direction: usize,
        centre_light: u8,
    ) -> Self {
        let normal = match direction {
            0 | 1 => 1,
            2 | 3 => 2,
            _ => 0,
        };
        let axes = match normal {
            0 => [1, 2],
            1 => [0, 2],
            _ => [0, 1],
        };
        let mut light = [centre_light; 9];
        let mut opaque = [false; 9];
        for s2 in -1..=1 {
            for s1 in -1..=1 {
                if s1 == 0 && s2 == 0 {
                    continue;
                }
                let mut at = centre;
                at[axes[0]] += s1;
                at[axes[1]] += s2;
                let i = (s1 + 1 + (s2 + 1) * 3) as usize;
                light[i] = region.light(at[0], at[1], at[2]);
                opaque[i] = models.look(region.state(at[0], at[1], at[2])).occludes == 0x3F;
            }
        }
        Self {
            light,
            opaque,
            axes,
        }
    }

    /// The light ([`LeanVertex::position`]'s w) and the occlusion-darkened colour at a corner of
    /// the face (block space, `POSITION_STEPS` per block): the centre, the two blocks beside the
    /// corner and the one diagonal to it (the first side's when both sides are opaque, which
    /// hide it), each light of 0 taken as the centre's; occluding blocks shade 0.2, others 1.
    fn corner(&self, corner: [i16; 3], color: [u8; 4]) -> (i16, [u8; 4]) {
        let half = (POSITION_STEPS / 2.0) as i16;
        let step = |axis: usize| if corner[self.axes[axis]] > half { 2 } else { 0 };
        let (s1, s2) = (step(0), step(1));
        let side1 = s1 + 3;
        let side2 = 1 + s2 * 3;
        let diagonal = if self.opaque[side1] && self.opaque[side2] {
            side1
        } else {
            s1 + s2 * 3
        };
        let centre = self.light[4];
        let (mut sky, mut block, mut shade) = (0i16, 0i16, 0u32);
        for i in [4, side1, side2, diagonal] {
            let light = if self.light[i] == 0 {
                centre
            } else {
                self.light[i]
            };
            sky += i16::from(light >> 4);
            block += i16::from(light & 15);
            shade += if self.opaque[i] { 2 } else { 10 };
        }
        // shade is the four brightnesses' sum in tenths: 40 when nothing occludes.
        let scale = |c: u8| (u32::from(c) * shade / 40) as u8;
        (
            sky * 64 + block,
            [scale(color[0]), scale(color[1]), scale(color[2]), color[3]],
        )
    }
}

/// The Smooth Lighting option for [`mesh_section`] (on by default).
static SMOOTH_LIGHTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Sets the Smooth Lighting option the meshers read; `true` when it changed (the meshes made
/// before are the other kind).
pub fn set_smooth_lighting(on: bool) -> bool {
    SMOOTH_LIGHTING.swap(on, std::sync::atomic::Ordering::Relaxed) != on
}

/// Meshes section `section` (an index into the centre column's sections) of `region` into `out`
/// (cleared first), with UVs placed by `rects`.
pub fn mesh_section(
    models: &LeanModels,
    rects: &[LayerRect],
    region: &[[Option<&Chunk>; 3]; 3],
    section: usize,
    out: &mut LeanMesh,
) {
    out.clear();
    let Some(center) = region[1][1] else {
        return;
    };
    let Some(blocks) = center.sections.get(section) else {
        return;
    };
    if blocks.is_uniform(0) {
        return;
    }
    let region = Region { chunks: region };
    let base_y = center.min_y() + 16 * section as i32;
    let mut values = [0u32; 4096];
    blocks.unpack(&mut values);
    // The tints that follow the biome: blended as vanilla's once the level's zoom is known
    // (`set_biome_blend`), else each 4x4x4 cell's own.
    let tints = biome_tints();
    let biome_at = |x: i32, ly: i32, z: i32| -> u16 { blocks_biome(center, section, x, ly, z) };
    let mut blend = match (biome_blend(), tints.as_deref()) {
        (Some((zoom, radius)), Some(tints)) => Some(Blend {
            region: region.chunks,
            zoom,
            radius,
            tints,
            origin: [center.x, center.z, base_y],
            layers: Default::default(),
        }),
        _ => None,
    };
    let mut chosen = smallvec::SmallVec::<[u32; 8]>::new();
    for (i, &state) in values.iter().enumerate() {
        let look = models.look(state);
        if look.models.1 == 0 && look.fluid == Fluid::None {
            continue;
        }
        let (x, z, ly) = ((i & 15) as i32, (i >> 4 & 15) as i32, (i >> 8) as i32);
        let y = base_y + ly;
        let origin = [x, ly, z].map(|v| (v * POSITION_STEPS as i32) as i16);
        let at = BlockPos::new(center.x * 16 + x, y, center.z * 16 + z);
        let faces = models
            .models_at(look, at, &mut chosen)
            .iter()
            .flat_map(|&model| models.model_faces(model));
        for face in faces {
            let light_at = if face.cull == NO_CULL {
                [x, y, z]
            } else {
                let [dx, dy, dz] = STEPS[face.cull as usize];
                let neighbour_state = region.state(x + dx, y + dy, z + dz);
                let neighbour = models.look(neighbour_state);
                if neighbour.occludes & 1 << (face.cull ^ 1) != 0
                    || look.hides_against_itself && neighbour_state == state
                {
                    continue;
                }
                [x + dx, y + dy, z + dz]
            };
            let light = region.light(light_at[0], light_at[1], light_at[2]);
            let light = light & 0xF0 | (light & 15).max(face.emission);
            let tint = if !face.tinted {
                0xFF_FFFF
            } else if look.tint >> 24 == 0 {
                look.tint
            } else if let Some(blend) = &mut blend {
                blend.get(look.tint, x, ly, z)
            } else {
                biome_tint(look.tint, tints.as_deref(), biome_at(x, ly, z))
            };
            let color = shaded(tint, face.shade);
            // Smooth lighting where vanilla has it: a face toward a neighbour, not glowing.
            let around = (face.cull != NO_CULL
                && face.emission == 0
                && SMOOTH_LIGHTING.load(std::sync::atomic::Ordering::Relaxed))
            .then(|| Around::sample(&region, models, light_at, face.cull as usize, light));
            let rect = rects.get(face.layer as usize).copied().unwrap_or_default();
            let pass = &mut out.passes[face.pass as usize];
            for corner in 0..4 {
                let c = face.corners[corner];
                let (w, color) = match &around {
                    Some(around) => around.corner(c, color),
                    None => (flat_light(light), color),
                };
                pass.push(LeanVertex {
                    position: [
                        origin[0].saturating_add(c[0]),
                        origin[1].saturating_add(c[1]),
                        origin[2].saturating_add(c[2]),
                        w,
                    ],
                    uv: atlas_uv(rect, face.uv[corner]),
                    color,
                });
            }
        }
        if look.fluid != Fluid::None {
            // `BiomeColors.getAverageWaterColor`: blended as the blocks' tints are.
            let water = match &mut blend {
                Some(blend) => blend.get(WATER | 0x3F_76E4, x, ly, z),
                None => biome_tint(WATER | 0x3F_76E4, tints.as_deref(), biome_at(x, ly, z)),
            };
            fluid_quads(
                models,
                rects,
                &region,
                look.fluid,
                [x, y, z],
                origin,
                water,
                out,
            );
        }
    }
}

/// The biome of the cell of block `x, ly, z` (section-local `ly`) in section `section`.
fn blocks_biome(center: &Chunk, section: usize, x: i32, ly: i32, z: i32) -> u16 {
    center.sections.get(section).map_or(0, |s| {
        s.biomes
            .get(((ly >> 2) << 4 | (z >> 2) << 2 | x >> 2) as usize) as u16
    })
}

/// The tint times the shade, as RGBA.
fn shaded(tint: u32, shade: u8) -> [u8; 4] {
    let s = u32::from(shade);
    let channel = |shift: u32| ((tint >> shift & 0xFF) * s / 255) as u8;
    [channel(16), channel(8), channel(0), 255]
}

/// A sprite-local UV inside its atlas rectangle, kept a step (1/65535 of the atlas, a sixteenth
/// of a texel in a 4096-texel atlas) inside its edges, as vanilla shrinks block UVs towards the
/// sprite's middle (`TextureAtlasSprite.uvShrinkRatio`): a face's edge sampled exactly on the
/// sprite's border showed the neighbouring sprite's texels along block edges.
fn atlas_uv(rect: LayerRect, uv: [u16; 2]) -> [u16; 2] {
    let along = |lo: u16, hi: u16, t: u16| {
        let span = i64::from(hi) - i64::from(lo);
        let at = i64::from(lo) + span * i64::from(t) / i64::from(UV_STEPS);
        let at = if span > 2 {
            at.clamp(i64::from(lo) + 1, i64::from(hi) - 1)
        } else {
            at
        };
        at.clamp(0, 65535) as u16
    };
    [
        along(rect[0], rect[2], uv[0]),
        along(rect[1], rect[3], uv[1]),
    ]
}

/// A fluid block's faces (`LiquidBlockRenderer.tesselate`): its top at each corner's average
/// height with its neighbours (`calculateAverageHeight`), with the still texture where it lies
/// flat among the same fluid and the flowing one turned along `FlowingFluid.getFlow` where it
/// flows; each side the flowing texture up to its corners' heights; its bottom unless the same
/// fluid or a whole face is under it. Simplified: a block "blocks motion" where it has a whole
/// opaque face, and the light is the neighbour's on each face, as for blocks.
#[allow(clippy::too_many_arguments)]
fn fluid_quads(
    models: &LeanModels,
    rects: &[LayerRect],
    region: &Region<'_>,
    fluid: Fluid,
    [x, y, z]: [i32; 3],
    origin: [i16; 3],
    water: u32,
    out: &mut LeanMesh,
) {
    let (still, flow, tint, pass, emission) = match fluid {
        Fluid::Water(_) => (models.water, models.water_flow, water, Pass::Translucent, 0),
        Fluid::Lava(_) => (models.lava, models.lava_flow, 0xFF_FFFF, Pass::Opaque, 15),
        Fluid::None => return,
    };
    let state_at = |dx: i32, dy: i32, dz: i32| region.state(x + dx, y + dy, z + dz);
    let look_at = |dx: i32, dy: i32, dz: i32| models.look(state_at(dx, dy, dz));
    let same = |other: Fluid| fluid.same_kind(other);
    // FluidRenderer.getHeight: 1 under the same fluid, its own height, 0 where it could flow,
    // -1 against a solid block.
    let height = |dx: i32, dz: i32| -> f32 {
        let look = look_at(dx, 0, dz);
        if same(look.fluid) {
            if same(look_at(dx, 1, dz).fluid) {
                1.0
            } else {
                look.fluid.own_height()
            }
        } else if look.occludes == 0 {
            0.0
        } else {
            -1.0
        }
    };
    let own = height(0, 0);
    let (mut nw, mut sw, mut se, mut ne) = (1.0f32, 1.0f32, 1.0f32, 1.0f32);
    if own < 1.0 {
        let (n, s, e, w) = (height(0, -1), height(0, 1), height(1, 0), height(-1, 0));
        let average = |h2: f32, h1: f32, corner: (i32, i32)| -> f32 {
            if h1 >= 1.0 || h2 >= 1.0 {
                return 1.0;
            }
            let mut sum = [0f32; 2];
            let mut add = |h: f32| {
                if h >= 0.8 {
                    sum[0] += h * 10.0;
                    sum[1] += 10.0;
                } else if h >= 0.0 {
                    sum[0] += h;
                    sum[1] += 1.0;
                }
            };
            if h1 > 0.0 || h2 > 0.0 {
                let hc = height(corner.0, corner.1);
                if hc >= 1.0 {
                    return 1.0;
                }
                add(hc);
            }
            add(own);
            add(h1);
            add(h2);
            if sum[1] == 0.0 { 0.0 } else { sum[0] / sum[1] }
        };
        ne = average(n, e, (1, -1));
        nw = average(n, w, (-1, -1));
        se = average(s, e, (1, 1));
        sw = average(s, w, (-1, 1));
    }
    let to_steps = |h: f32| (h.clamp(0.0, 1.0) * POSITION_STEPS).round() as i16;
    let full = POSITION_STEPS as i16;
    let uv_steps = |v: f32| (v.clamp(0.0, 1.0) * UV_STEPS as f32).round() as u16;
    let mut push = |corners: [[i16; 3]; 4], uvs: [[f32; 2]; 4], layer: u16, d: usize| {
        let [dx, dy, dz] = STEPS[d];
        let light = region.light(x + dx, y + dy, z + dz);
        let light = light & 0xF0 | (light & 15).max(emission);
        let color = shaded(tint, (SHADE[d] * 255.0) as u8);
        let rect = rects.get(layer as usize).copied().unwrap_or_default();
        let pass = &mut out.passes[pass as usize];
        for (c, uv) in corners.iter().zip(uvs) {
            pass.push(LeanVertex {
                position: [
                    origin[0] + c[0],
                    origin[1] + c[1],
                    origin[2] + c[2],
                    flat_light(light),
                ],
                uv: atlas_uv(rect, uv.map(uv_steps)),
                color,
            });
        }
    };
    // Top: unless the same fluid is above, or a whole face is right on it (a full fluid under a
    // solid block).
    let above = look_at(0, 1, 0);
    let covered = above.occludes & 1 != 0 && nw.min(sw).min(se).min(ne) >= 1.0;
    if !same(above.fluid) && !covered {
        let me = state_at(0, 0, 0);
        let still_flat = !fluid.falling()
            && fluid.own_height() > 0.0
            && [(0, -1), (0, 1), (-1, 0), (1, 0)]
                .iter()
                .all(|&(dx, dz)| state_at(dx, 0, dz) == me);
        let flow_vector = if still_flat {
            (0.0, 0.0)
        } else {
            // FlowingFluid.getFlow, toward lower neighbours.
            let mut v = (0.0f32, 0.0f32);
            for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                let look = look_at(dx, 0, dz);
                if !(look.fluid == Fluid::None || same(look.fluid)) {
                    continue;
                }
                let h = if same(look.fluid) {
                    look.fluid.own_height()
                } else {
                    0.0
                };
                let mut diff = 0.0;
                if h == 0.0 {
                    if look.occludes == 0 {
                        let below = look_at(dx, -1, dz).fluid;
                        if same(below) && below.own_height() > 0.0 {
                            diff = fluid.own_height() - (below.own_height() - 0.888_888_9);
                        }
                    }
                } else {
                    diff = fluid.own_height() - h;
                }
                v.0 += dx as f32 * diff;
                v.1 += dz as f32 * diff;
            }
            v
        };
        let (layer, uvs) = if flow_vector == (0.0, 0.0) {
            (still, [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]])
        } else {
            let angle = flow_vector.1.atan2(flow_vector.0) - std::f32::consts::FRAC_PI_2;
            let (s, c) = (angle.sin() * 0.25, angle.cos() * 0.25);
            (
                flow,
                [
                    [0.5 + (-c - s), 0.5 + (-c + s)],
                    [0.5 + (-c + s), 0.5 + (c + s)],
                    [0.5 + (c + s), 0.5 + (c - s)],
                    [0.5 + (c - s), 0.5 + (-c - s)],
                ],
            )
        };
        let [hnw, hsw, hse, hne] = [nw, sw, se, ne].map(to_steps);
        push(
            [
                [0, hnw, 0],
                [0, hsw, full],
                [full, hse, full],
                [full, hne, 0],
            ],
            uvs,
            layer,
            1,
        );
    }
    // Bottom.
    let below = look_at(0, -1, 0);
    if !same(below.fluid) && below.occludes & 1 << 1 == 0 {
        push(
            [[0, 0, 0], [full, 0, 0], [full, 0, full], [0, 0, full]],
            [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            still,
            0,
        );
    }
    // Sides: north, south, west, east, each from the corner its texture starts at.
    let [hnw, hsw, hse, hne] = [nw, sw, se, ne].map(to_steps);
    let ([vnw, vsw, vse, vne], bottom_v) = ([nw, sw, se, ne].map(|h| (1.0 - h) * 0.5), 0.5);
    for d in 2..6 {
        let [dx, _, dz] = STEPS[d];
        let neighbour = look_at(dx, 0, dz);
        if same(neighbour.fluid) || neighbour.occludes & 1 << (d ^ 1) != 0 {
            continue;
        }
        let (corners, uvs) = match d {
            2 => (
                [[0, hnw, 0], [full, hne, 0], [full, 0, 0], [0, 0, 0]],
                [[0.0, vnw], [0.5, vne], [0.5, bottom_v], [0.0, bottom_v]],
            ),
            3 => (
                [
                    [0, hsw, full],
                    [0, 0, full],
                    [full, 0, full],
                    [full, hse, full],
                ],
                [[0.5, vsw], [0.5, bottom_v], [0.0, bottom_v], [0.0, vse]],
            ),
            4 => (
                [[0, hnw, 0], [0, 0, 0], [0, 0, full], [0, hsw, full]],
                [[0.5, vnw], [0.5, bottom_v], [0.0, bottom_v], [0.0, vsw]],
            ),
            _ => (
                [
                    [full, hne, 0],
                    [full, hse, full],
                    [full, 0, full],
                    [full, 0, 0],
                ],
                [[0.0, vne], [0.5, vse], [0.5, bottom_v], [0.0, bottom_v]],
            ),
        };
        push(corners, uvs, flow, d);
    }
}

/// The lean models of the resources loaded last, for the renderer: set by the resource load,
/// replaced by a reload.
static CURRENT: Mutex<Option<Arc<LeanModels>>> = Mutex::new(None);

pub fn publish(models: Arc<LeanModels>) {
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(models);
}

/// What far terrain (`vita_far`) colours a block state with: its top and side faces' sprite
/// averages (`0xRRGGBB`, [`FAR_KNOWN`] in the top byte when there is one), each with the tint its
/// face takes ([`biome_tint`]'s form: `0xFF_FFFF` untinted).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FarLook {
    pub top: [u32; 2],
    pub side: [u32; 2],
}

/// [`FarLook`]'s mark of a colour that was found.
pub const FAR_KNOWN: u32 = 0xFF << 24;

impl LeanModels {
    /// Each state's [`FarLook`], from `averages` (each block sprite's average colour by its atlas
    /// name, [`sprite_averages`]): the highest face looking up for the top and the first face
    /// looking sideways for the sides (a plant's crossed quads stand for both), the fluids' still
    /// sprites for water and lava.
    pub fn far_looks(&self, averages: &HashMap<String, u32>) -> Vec<FarLook> {
        let layer: Vec<u32> = (self.layer_names.iter())
            .map(|name| {
                let key = name.strip_prefix("minecraft:").unwrap_or(name);
                averages.get(key).map_or(0, |rgb| rgb | FAR_KNOWN)
            })
            .collect();
        let of = |index: u16| layer.get(usize::from(index)).copied().unwrap_or(0);
        self.states
            .iter()
            .map(|look| {
                let (start, count) = look.models;
                let faces = (self.state_models.iter())
                    .skip(start as usize)
                    .take(usize::from(count))
                    .filter_map(|&model| self.models.get(model as usize))
                    .flat_map(|&(a, b)| &self.faces[a as usize..b as usize]);
                let mut top: Option<(i16, &LeanFace)> = None;
                let mut side: Option<&LeanFace> = None;
                for face in faces {
                    let [a, b, c, _] = face.corners.map(|p| p.map(f32::from));
                    let (u, v) = (
                        [b[0] - a[0], b[1] - a[1], b[2] - a[2]],
                        [c[0] - a[0], c[1] - a[1], c[2] - a[2]],
                    );
                    let n = [
                        u[1] * v[2] - u[2] * v[1],
                        u[2] * v[0] - u[0] * v[2],
                        u[0] * v[1] - u[1] * v[0],
                    ];
                    let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                    if length == 0.0 || of(face.layer) == 0 {
                        continue;
                    }
                    let height = face.corners.iter().map(|p| p[1]).max().unwrap_or(0);
                    if n[1] > 0.7 * length {
                        if top.is_none_or(|(h, _)| height > h) {
                            top = Some((height, face));
                        }
                    } else if n[1].abs() < 0.3 * length && side.is_none() {
                        side = Some(face);
                    }
                }
                let take = |face: &LeanFace| {
                    let tint = if face.tinted { look.tint } else { 0xFF_FFFF };
                    [of(face.layer), tint]
                };
                let fluid = match look.fluid {
                    Fluid::Water(_) => Some([of(self.water), look.tint]),
                    Fluid::Lava(_) => Some([of(self.lava), 0xFF_FFFF]),
                    Fluid::None => None,
                };
                let top = top.map(|(_, face)| take(face)).or(side.map(take));
                let side = side.map(take).or(top);
                match (fluid, top) {
                    // A waterlogged block draws its model; water alone its surface.
                    (Some(fluid), None) => FarLook {
                        top: fluid,
                        side: fluid,
                    },
                    (_, Some(top)) => FarLook {
                        top,
                        side: side.unwrap_or(top),
                    },
                    (None, None) => FarLook::default(),
                }
            })
            .collect()
    }
}

/// Each block sprite's (`block/...`) average colour over its texels, weighted by their alpha
/// (a leaf's holes don't darken it): far terrain's colours ([`LeanModels::far_looks`]). The
/// PS Vita keeps no copy of the atlas's pixels once they're in VMEM, so this is taken as it
/// uploads them ([`set_sprite_averages`]).
pub fn sprite_averages(atlas: &crate::hud::HudAtlas) -> HashMap<String, u32> {
    let (width, height) = (atlas.width as usize, atlas.height as usize);
    if atlas.pixels.len() != width * height * 4 {
        return HashMap::new();
    }
    let mut out = HashMap::new();
    for (name, rect) in &atlas.sprites {
        if !name.starts_with("block/") {
            continue;
        }
        let x = |u: f32| ((u * width as f32).round().max(0.0) as usize).min(width);
        let y = |v: f32| ((v * height as f32).round().max(0.0) as usize).min(height);
        let (x0, x1, y0, y1) = (x(rect.u0), x(rect.u1), y(rect.v0), y(rect.v1));
        let mut sum = [0u64; 4];
        for row in y0..y1 {
            for column in x0..x1 {
                let at = (row * width + column) * 4;
                let alpha = u64::from(atlas.pixels[at + 3]);
                for (c, total) in sum.iter_mut().take(3).enumerate() {
                    *total += u64::from(atlas.pixels[at + c]) * alpha;
                }
                sum[3] += alpha;
            }
        }
        if sum[3] == 0 {
            continue;
        }
        let channel = |c: usize| ((sum[c] + sum[3] / 2) / sum[3]).min(255) as u32;
        out.insert(
            name.clone(),
            channel(0) << 16 | channel(1) << 8 | channel(2),
        );
    }
    out
}

static SPRITE_AVERAGES: std::sync::RwLock<Option<Arc<HashMap<String, u32>>>> =
    std::sync::RwLock::new(None);

/// Keeps the block sprites' averages of the atlas last uploaded ([`sprite_averages`]).
pub fn set_sprite_averages(averages: HashMap<String, u32>) {
    *SPRITE_AVERAGES
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(averages));
}

pub fn current_sprite_averages() -> Option<Arc<HashMap<String, u32>>> {
    SPRITE_AVERAGES
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

pub fn current() -> Option<Arc<LeanModels>> {
    CURRENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A north-facing entity face keeps its light levels and takes vanilla's side shade
    /// (0.4 + 0.6 * 0.7 / |(0.2, 1, -0.7)|, about 0.74); a quad past 128 blocks is left out.
    #[test]
    fn entity_quads_carry_light_and_shade() {
        let vertex = |x: f32| crate::render_geometry::Vertex {
            pos: [x, 1.0, -2.0],
            uv: [0.5, 0.25],
            layer: 0,
            color: u32::from_le_bytes([200, 200, 200, 255]),
            light: 15 * 16 | (3 * 16) << 8,
            normal: [0, 0, -127, 127],
            glint_uv: [0.0; 2],
        };
        let mut out = Vec::new();
        entity_quads(&[vertex(1.0); 4], false, &mut out);
        entity_quads(&[vertex(200.0); 4], false, &mut out);
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].position, [256, 256, -512, 15 * 16 + 3]);
        assert_eq!(out[0].uv, [32768, 16384]);
        assert_eq!(out[0].color, [148, 148, 148, 255]);
    }

    /// A model of one cube with a face on each side, each culled by its neighbour.
    fn cube_models() -> LeanModels {
        let s = POSITION_STEPS as i16;
        let faces = (0..6)
            .map(|d| LeanFace {
                corners: [[0, 0, 0], [s, 0, 0], [s, s, 0], [0, s, 0]],
                uv: [[0, 0]; 4],
                layer: 0,
                cull: d,
                shade: 255,
                tinted: false,
                pass: Pass::Opaque,
                emission: 0,
            })
            .collect();
        let stone = StateLook {
            models: (0, 1),
            occludes: 0b11_1111,
            tint: 0xFF_FFFF,
            fluid: Fluid::None,
            hides_against_itself: false,
            choices: (0, 0),
            multipart: false,
        };
        LeanModels {
            states: vec![StateLook::default(), stone],
            state_models: vec![0],
            models: vec![(0, 6)],
            faces,
            choices: Vec::new(),
            choice_models: Vec::new(),
            layer_names: vec!["minecraft:block/stone".into()],
            water: 0,
            lava: 0,
            water_flow: 0,
            lava_flow: 0,
        }
    }

    #[test]
    fn cached_tables_read_back_only_for_their_key() {
        let mut models = cube_models();
        models.states[1].fluid = Fluid::Lava(8 | FALLING);
        let bytes = models.to_cache(42);
        let back = LeanModels::from_cache(&bytes, 42).expect("its own key reads");
        assert_eq!(back.faces, models.faces);
        assert_eq!(back.layer_names, models.layer_names);
        assert_eq!(back.states[1].fluid, Fluid::Lava(8 | FALLING));
        assert_eq!(back.states[1].occludes, models.states[1].occludes);
        assert_eq!(back.models, models.models);
        assert!(LeanModels::from_cache(&bytes, 43).is_none());
        assert!(LeanModels::from_cache(&bytes[..bytes.len() - 1], 42).is_none());
    }

    #[test]
    fn faces_between_two_opaque_cubes_are_hidden() {
        let models = cube_models();
        let mut chunk = Chunk::empty(0, 0);
        let y = chunk.min_y() + 5;
        chunk.set(3, y, 3, 1);
        let mut out = LeanMesh::default();
        let section = ((y - chunk.min_y()) >> 4) as usize;
        let region = [
            [None, None, None],
            [None, Some(&chunk), None],
            [None, None, None],
        ];
        mesh_section(&models, &[[0, 0, 65535, 65535]], &region, section, &mut out);
        assert_eq!(
            out.passes[Pass::Opaque as usize].len(),
            6 * 4,
            "a lone block shows six faces"
        );

        chunk.set(4, y, 3, 1);
        let region = [
            [None, None, None],
            [None, Some(&chunk), None],
            [None, None, None],
        ];
        mesh_section(&models, &[[0, 0, 65535, 65535]], &region, section, &mut out);
        assert_eq!(
            out.passes[Pass::Opaque as usize].len(),
            10 * 4,
            "two touching blocks hide the faces between them"
        );
    }

    /// Grass two biomes apart takes each biome's own colour deep inside it and a mix of the two
    /// near their border (`ClientLevel.calculateBlockTint` over the Biome Blend square).
    #[test]
    fn biome_colours_blend_across_a_border() {
        let mut chunk = Chunk::empty(0, 0);
        let y = chunk.min_y() + 64;
        // Biome 1 from block x 8 on, biome 0 west of it, at every height (the zoom picks from
        // the cells above and below too).
        for qy in 0..chunk.sections.len() as i32 * 4 {
            for qx in 0..4 {
                for qz in 0..4 {
                    chunk.set_biome_cell(qx, qy, qz, u16::from(qx >= 2));
                }
            }
        }
        let region = [
            [None, None, None],
            [None, Some(&chunk), None],
            [None, None, None],
        ];
        let tints: BiomeTints = vec![[0x00_00FF, 0, 0, 0], [0xFF_0000, 0, 0, 0]];
        let mut blend = Blend {
            region: &region,
            zoom: horizon_core::biome::BiomeZoom::new(0),
            radius: 2,
            tints: &tints,
            origin: [0, 0, y],
            layers: Default::default(),
        };
        let grass = GRASS | 0x91_BD59;
        assert_eq!(blend.get(grass, 1, 0, 8), 0x00_00FF);
        assert_eq!(blend.get(grass, 14, 0, 8), 0xFF_0000);
        let border = blend.get(grass, 8, 0, 8);
        let (red, blue) = (border >> 16 & 255, border & 255);
        assert!(red > 0 && blue > 0 && red + blue <= 255, "{border:06x}");
        // A fixed colour isn't blended.
        assert_eq!(blend.get(0x20_8030, 8, 0, 8), 0x20_8030);
    }

    #[test]
    fn a_face_edge_samples_inside_its_sprite() {
        let rect = [1000, 2000, 1016, 2016];
        let steps = UV_STEPS as u16;
        assert_eq!(atlas_uv(rect, [0, 0]), [1001, 2001]);
        assert_eq!(atlas_uv(rect, [steps, steps]), [1015, 2015]);
        assert_eq!(atlas_uv(rect, [steps / 2, steps / 2]), [1008, 2008]);
    }

    #[test]
    fn a_block_beside_a_top_face_shades_its_near_corners() {
        let mut models = cube_models();
        let s = POSITION_STEPS as i16;
        // The stand-in cube's faces all lie at z 0: give the up face its place.
        models.faces[1].corners = [[0, s, 0], [0, s, s], [s, s, s], [s, s, 0]];
        let mut chunk = Chunk::empty(0, 0);
        let y = chunk.min_y() + 5;
        chunk.set(3, y, 3, 1);
        // Above the top face's east edge: it occludes the corners on that side.
        chunk.set(4, y + 1, 3, 1);
        let mut out = LeanMesh::default();
        let section = ((y - chunk.min_y()) >> 4) as usize;
        let region = [
            [None, None, None],
            [None, Some(&chunk), None],
            [None, None, None],
        ];
        mesh_section(&models, &[[0, 0, 65535, 65535]], &region, section, &mut out);
        let block_x = 3 * POSITION_STEPS as i16;
        let top = (((y - chunk.min_y()) & 15) + 1) as i16 * POSITION_STEPS as i16;
        let corners: Vec<&LeanVertex> = out.passes[Pass::Opaque as usize]
            .chunks(4)
            .filter(|quad| quad.iter().all(|v| v.position[1] == top))
            .find(|quad| {
                quad.iter()
                    .all(|v| (block_x..=block_x + POSITION_STEPS as i16).contains(&v.position[0]))
            })
            .expect("the lower block's top face")
            .iter()
            .collect();
        let east = corners.iter().find(|v| v.position[0] > block_x).unwrap();
        let west = corners.iter().find(|v| v.position[0] == block_x).unwrap();
        // Centre, open side and open diagonal at 1, the occluding side at 0.2: 3.2 of 4.
        assert_eq!(east.color[0], (u32::from(west.color[0]) * 32 / 40) as u8);
    }
}
