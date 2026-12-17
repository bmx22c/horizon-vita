//! Far terrain for the PS Vita: the ground past the render distance, sampled from the world
//! generator as the PC's far terrain is (`LodSampler::grid`, so it matches the seed), drawn as
//! columns in each block's colour: the average of its top texture, tinted by the biome as the near
//! terrain is, with its side texture and the material under it on the slopes ([`FarPalette`]).
//!
//! The PC's far terrain (`lod`) needs the full block models and their sprites, which the Vita
//! drops to fit its memory, and threads and caches sized for a desktop. This is its small form:
//!
//! - **Tiles:** 16 x 16 cells of one height and colour each. Level 0 cells are 4 blocks
//!   ([`FINE_STRIDE`]) out to [`FINE_RANGE`] chunks; level 1 cells are a chunk out to the far
//!   distance. Cells inside the render distance (`in_view_distance`, the area the server sends)
//!   are left to the near terrain, and level 1 leaves a level 0 tile's chunks to it once that tile
//!   is sampled, so no hole opens while the finer one comes.
//! - **One thread** samples, nearest tile first, at the lowest priority the game's threads take
//!   (`far_terrain_current`), and only while the arena has a few MiB free
//!   (`far_terrain_may_run`): the near chunks, the ticks and the frame never wait for it.
//! - **Memory:** a sampled tile keeps 256 cells of 20 bytes; its mesh goes to the game, which
//!   uploads it to VMEM within its own budget (`vita_terrain`) and drops it.

/// A far vertex: 12 bytes, the terrain's [`crate::lean_terrain::LeanVertex`] without its atlas
/// UV, which far tiles don't sample. Positions at [`POSITION_STEPS`] per block with the light in
/// `w` (`far_v.cg`), then RGBA.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FarVertex {
    pub position: [i16; 4],
    pub color: [u8; 4],
}
use crate::lod::Column;
use crate::streaming::{LodSampler, LodSource, in_view_distance};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Cells a tile side.
const SIDE: usize = 16;
/// Level 0's cell width in blocks: a tile is 64 blocks, four chunks.
pub const FINE_STRIDE: i32 = 4;
/// Level 1's: a chunk; a tile is 256 blocks.
pub const COARSE_STRIDE: i32 = 16;
/// How far level 0 reaches, in chunks.
pub const FINE_RANGE: i32 = 16;
/// The farthest far terrain reaches on the Vita, in chunks.
pub const MAX_DISTANCE: i32 = 48;
/// Positions in a far vertex: 1/32 block, so a tile's 256 blocks across and the world's height
/// (-64 to 320) fit in 16 bits (`far_v.cg` scales them back).
pub const POSITION_STEPS: f32 = 32.0;
/// Sky light 15 at all four corners, no block light (`terrain_v.cg`'s `w`).
const FULL_SKY: i16 = 60 * 64;
/// How far a side whose neighbour isn't sampled reaches down, in cells.
const SKIRT_CELLS: i32 = 4;
/// How long the thread waits to look again while the arena is short.
const MEMORY_WAIT: Duration = Duration::from_millis(500);
/// `MapColor.WATER`'s id, drawn in the default water colour (the map's is a saturated blue).
const WATER_MAP_COLOR: u8 = 12;
const WATER_RGB: u32 = 0x3F76E4;

/// A tile: its level and its place in tiles of that level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FarKey {
    pub level: u8,
    pub x: i32,
    pub z: i32,
}

impl FarKey {
    pub fn stride(self) -> i32 {
        if self.level == 0 {
            FINE_STRIDE
        } else {
            COARSE_STRIDE
        }
    }
    /// Blocks across.
    pub fn size(self) -> i32 {
        self.stride() * SIDE as i32
    }
    /// Chunks across.
    fn chunks(self) -> i32 {
        self.size() / 16
    }
    /// The lowest corner's block x and z.
    pub fn origin(self) -> [i32; 2] {
        [self.x * self.size(), self.z * self.size()]
    }
    /// The chunk a cell lies in.
    fn cell_chunk(self, cx: usize, cz: usize) -> (i32, i32) {
        let [x, z] = self.origin();
        let stride = self.stride();
        (
            (x + cx as i32 * stride).div_euclid(16),
            (z + cz as i32 * stride).div_euclid(16),
        )
    }
}

/// A tile's mesh, its vertices relative to `origin` at [`POSITION_STEPS`].
pub struct FarMesh {
    pub key: FarKey,
    pub origin: [i32; 3],
    /// The lowest and highest y its quads reach.
    pub heights: [i32; 2],
    pub vertices: Vec<FarVertex>,
}

pub enum FarEvent {
    /// A tile to draw, replacing what it drew before.
    Mesh(FarMesh),
    /// A tile to draw no more.
    Remove(FarKey),
}

/// Where the camera is and how far to draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FarView {
    /// The camera's chunk.
    pub center: (i32, i32),
    /// The render distance: the near terrain's.
    pub near: i32,
    /// The far distance, in chunks.
    pub far: i32,
}

/// One cell: the top face's height, its colour ([`DRAWN`] in the top byte, 0 for nothing), the
/// colour its sides show for the top block, and below it the colour of the material under.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cell {
    pub top: i16,
    pub color: u32,
    pub side: u32,
    pub under: u32,
    /// The top block's state: colours blend between cells of one block ([`blend_cells`]).
    pub state: u32,
}

/// [`Cell::color`]'s mark of a cell that draws.
pub const DRAWN: u32 = 0xFF << 24;

/// What far terrain colours blocks with: each state's top and side textures' average colours,
/// tinted by the biome as the near terrain is (`lean_terrain::far_looks`, once the block models
/// and the atlas are in), and the map colour (`MapColor`) of a state with none.
pub struct FarPalette {
    pub map_colors: Arc<[u8]>,
    pub looks: Option<Arc<[crate::lean_terrain::FarLook]>>,
    /// Biome Blend on: colours fade between cells ([`blend_cells`]).
    pub blend: bool,
}

impl FarPalette {
    fn known(&self, state: u32) -> bool {
        self.map_colors.get(state as usize).is_some_and(|&c| c != 0)
            || self.look(state).is_some_and(|l| l.top[0] != 0)
    }
    fn look(&self, state: u32) -> Option<&crate::lean_terrain::FarLook> {
        self.looks.as_ref()?.get(state as usize)
    }
    /// A state's colour in biome `biome`, from its top (`side` false) or side face, [`DRAWN`]
    /// marked; 0 when it has none.
    fn color(
        &self,
        state: u32,
        biome: u16,
        side: bool,
        tints: Option<&crate::lean_terrain::BiomeTints>,
    ) -> u32 {
        if let Some(look) = self.look(state) {
            let [rgb, tint] = if side { look.side } else { look.top };
            if rgb != 0 {
                let tint = crate::lean_terrain::biome_tint(tint, tints, biome);
                return multiply(rgb, tint) | DRAWN;
            }
        }
        match self.map_colors.get(state as usize) {
            Some(&color) if color != 0 => cell_rgb(color) | DRAWN,
            _ => 0,
        }
    }
}

/// Two `0xRRGGBB` colours multiplied channel by channel.
fn multiply(a: u32, b: u32) -> u32 {
    let channel = |shift: u32| (((a >> shift) & 255) * ((b >> shift) & 255) + 127) / 255;
    channel(16) << 16 | channel(8) << 8 | channel(0)
}

struct Shared {
    view: Mutex<Option<FarView>>,
    wake: Condvar,
    stop: AtomicBool,
}

/// The game's side: what to draw, and the meshes that come back.
pub struct FarTerrain {
    shared: Arc<Shared>,
    done: Receiver<FarEvent>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FarTerrain {
    /// Starts sampling `source` (a level's generator), coloured by `palette`; `approximate`:
    /// Far Detail's Reduced (one biome per 4 x 4 columns, density near the surface).
    pub fn new(
        source: Arc<dyn LodSource>,
        palette: FarPalette,
        approximate: bool,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            view: Mutex::new(None),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let (tx, done) = channel();
        let worker = shared.clone();
        // A chunk worker's stack: sampling runs the same density functions.
        let thread = std::thread::Builder::new()
            .name("Far terrain".into())
            .stack_size(2 << 20)
            .spawn(move || {
                horizon_threads::far_terrain_current();
                let mut sampler = source.sampler();
                sampler.set_approximate(approximate);
                run(&worker, sampler.as_mut(), &palette, &tx);
            })?;
        Ok(Self {
            shared,
            done,
            thread: Some(thread),
        })
    }

    /// Where to draw from now on.
    pub fn set_view(&self, view: FarView) {
        let mut current = self.shared.view.lock().unwrap();
        if *current != Some(view) {
            *current = Some(view);
            self.shared.wake.notify_one();
        }
    }

    /// What the thread finished, at most `limit` meshes (removals all come).
    pub fn take(&self, limit: usize) -> Vec<FarEvent> {
        let mut out = Vec::new();
        let mut meshes = 0;
        while meshes < limit {
            match self.done.try_recv() {
                Ok(event) => {
                    meshes += usize::from(matches!(event, FarEvent::Mesh(_)));
                    out.push(event);
                }
                Err(_) => break,
            }
        }
        out
    }
}

impl Drop for FarTerrain {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A sampled tile and the cells its last mesh left out.
struct Tile {
    cells: Box<[Cell; SIDE * SIDE]>,
    drawn: [u64; 4],
}

fn run(shared: &Shared, sampler: &mut dyn LodSampler, palette: &FarPalette, tx: &Sender<FarEvent>) {
    let mut tiles: HashMap<FarKey, Tile> = HashMap::new();
    let mut seen: Option<FarView> = None;
    let mut wanted: Vec<FarKey> = Vec::new();
    let mut sampled = 0u32;
    let mut sample_time = Duration::ZERO;
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let view = *shared.view.lock().unwrap();
        let Some(view) = view else {
            let guard = shared.view.lock().unwrap();
            if guard.is_none() && !shared.stop.load(Ordering::Relaxed) {
                drop(shared.wake.wait(guard).unwrap());
            }
            continue;
        };
        if seen != Some(view) {
            seen = Some(view);
            wanted = wanted_tiles(view);
            let keep: std::collections::HashSet<FarKey> = wanted.iter().copied().collect();
            tiles.retain(|key, _| {
                let stays = keep.contains(key);
                if !stays {
                    let _ = tx.send(FarEvent::Remove(*key));
                }
                stays
            });
            remesh_changed(view, &mut tiles, tx);
        }
        // The nearest tile not sampled yet that draws something.
        let next = wanted
            .iter()
            .copied()
            .find(|key| !tiles.contains_key(key) && drawn_cells(view, *key, &tiles) != [0; 4]);
        let Some(key) = next else {
            let guard = shared.view.lock().unwrap();
            if *guard == seen && !shared.stop.load(Ordering::Relaxed) {
                drop(shared.wake.wait(guard).unwrap());
            }
            continue;
        };
        if !horizon_threads::far_terrain_may_run() {
            let guard = shared.view.lock().unwrap();
            drop(shared.wake.wait_timeout(guard, MEMORY_WAIT).unwrap());
            continue;
        }
        let started = std::time::Instant::now();
        let cells = sample_tile(sampler, key, palette);
        sample_time += started.elapsed();
        sampled += 1;
        if sampled.is_multiple_of(16) {
            log::info!(
                "Vita far terrain: {sampled} tiles sampled, {:.0} ms each, {} kept",
                sample_time.as_secs_f64() * 1000.0 / f64::from(sampled),
                tiles.len() + 1
            );
        }
        tiles.insert(
            key,
            Tile {
                cells,
                drawn: [0; 4],
            },
        );
        // This tile, and a coarse one whose chunks a fine tile now covers.
        remesh_changed(view, &mut tiles, tx);
        // Its neighbours' sides toward it reach down to its ground now, not a skirt's depth.
        for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let beside = FarKey {
                level: key.level,
                x: key.x + dx,
                z: key.z + dz,
            };
            if tiles.contains_key(&beside) {
                let event = match mesh_tile(beside, &tiles) {
                    Some(mesh) => FarEvent::Mesh(mesh),
                    None => FarEvent::Remove(beside),
                };
                let _ = tx.send(event);
            }
        }
    }
}

/// Meshes again every tile whose drawn cells changed, and its neighbours' sides with it.
fn remesh_changed(view: FarView, tiles: &mut HashMap<FarKey, Tile>, tx: &Sender<FarEvent>) {
    let changed: Vec<(FarKey, [u64; 4])> = tiles
        .iter()
        .filter_map(|(key, tile)| {
            let drawn = drawn_cells(view, *key, tiles);
            (drawn != tile.drawn).then_some((*key, drawn))
        })
        .collect();
    for (key, drawn) in changed {
        if let Some(tile) = tiles.get_mut(&key) {
            tile.drawn = drawn;
        }
        let event = match mesh_tile(key, tiles) {
            Some(mesh) => FarEvent::Mesh(mesh),
            None => FarEvent::Remove(key),
        };
        if tx.send(event).is_err() {
            return;
        }
    }
}

/// Every tile within the far distance, nearest first: level 0 within [`FINE_RANGE`], level 1
/// past it.
pub fn wanted_tiles(view: FarView) -> Vec<FarKey> {
    let far = view.far.min(MAX_DISTANCE);
    let mut out = Vec::new();
    let fine = far.min(FINE_RANGE);
    let mut add = |level: u8, reach: i32| {
        let chunks = if level == 0 { 4 } else { 16 };
        let (cx, cz) = view.center;
        for tx in (cx - reach).div_euclid(chunks)..=(cx + reach).div_euclid(chunks) {
            for tz in (cz - reach).div_euclid(chunks)..=(cz + reach).div_euclid(chunks) {
                out.push(FarKey {
                    level,
                    x: tx,
                    z: tz,
                });
            }
        }
    };
    add(0, fine);
    if far > fine {
        add(1, far);
    }
    let distance = |key: &FarKey| {
        let size = key.chunks();
        let gap = |c: i32, t: i32| (t * size - c).max(c - (t * size + size - 1)).max(0);
        let (dx, dz) = (gap(view.center.0, key.x), gap(view.center.1, key.z));
        (dx.max(dz), key.level)
    };
    out.sort_by_key(distance);
    out
}

/// Which of a tile's cells it draws, a bit each (row-major): not the near terrain's, within the
/// far distance, and on level 1 not a sampled level 0 tile's.
fn drawn_cells(view: FarView, key: FarKey, tiles: &HashMap<FarKey, Tile>) -> [u64; 4] {
    let far = view.far.min(MAX_DISTANCE);
    let fine = far.min(FINE_RANGE);
    let (cx, cz) = view.center;
    let within =
        |(x, z): (i32, i32), reach: i32| (x - cx).abs() <= reach && (z - cz).abs() <= reach;
    let fine_tile = |(x, z): (i32, i32)| FarKey {
        level: 0,
        x: x.div_euclid(4),
        z: z.div_euclid(4),
    };
    let fine_tiles_reach = |(x, z): (i32, i32)| {
        // The level 0 tiles `wanted_tiles` asks for cover whole tiles past `fine`.
        let t = fine_tile((x, z));
        let lo = |c: i32| (c - fine).div_euclid(4);
        let hi = |c: i32| (c + fine).div_euclid(4);
        (lo(cx)..=hi(cx)).contains(&t.x) && (lo(cz)..=hi(cz)).contains(&t.z)
    };
    let mut bits = [0u64; 4];
    for cz_ in 0..SIDE {
        for cx_ in 0..SIDE {
            let chunk = key.cell_chunk(cx_, cz_);
            if in_view_distance(view.center, view.near, chunk.0, chunk.1) {
                continue;
            }
            let ok = if key.level == 0 {
                fine_tiles_reach(chunk) && within(chunk, far.max(fine))
            } else {
                within(chunk, far)
                    && !(fine_tiles_reach(chunk) && tiles.contains_key(&fine_tile(chunk)))
            };
            if ok {
                let i = cz_ * SIDE + cx_;
                bits[i / 64] |= 1 << (i % 64);
            }
        }
    }
    bits
}

fn is_drawn(bits: &[u64; 4], i: usize) -> bool {
    bits[i / 64] & (1 << (i % 64)) != 0
}

/// Samples a tile's cells: the highest material run's top and its colours.
fn sample_tile(
    sampler: &mut dyn LodSampler,
    key: FarKey,
    palette: &FarPalette,
) -> Box<[Cell; SIDE * SIDE]> {
    let [x, z] = key.origin();
    let columns = sampler.grid(x, z, key.stride(), SIDE);
    let tints = crate::lean_terrain::biome_tints();
    let mut cells = Box::new([Cell::default(); SIDE * SIDE]);
    for (cell, column) in cells.iter_mut().zip(&columns) {
        *cell = column_cell(column, palette, tints.as_deref());
    }
    if palette.blend {
        blend_cells(&mut cells);
    }
    cells
}

/// Each cell's colours as the mean of its own and those of the cells around it (3 x 3) of the
/// same block: the biome's grass, leaves and water fade across a border as the near terrain's do
/// (Biome Blend), where each cell would otherwise change colour at once.
fn blend_cells(cells: &mut [Cell; SIDE * SIDE]) {
    let before = *cells;
    let mean = |colours: &mut dyn Iterator<Item = u32>| {
        let (mut sum, mut n) = ([0u32; 3], 0u32);
        for c in colours {
            sum[0] += c >> 16 & 255;
            sum[1] += c >> 8 & 255;
            sum[2] += c & 255;
            n += 1;
        }
        (sum[0] / n) << 16 | (sum[1] / n) << 8 | (sum[2] / n) | DRAWN
    };
    for z in 0..SIDE as i32 {
        for x in 0..SIDE as i32 {
            let cell = before[z as usize * SIDE + x as usize];
            if cell.color == 0 {
                continue;
            }
            let around: Vec<Cell> = (-1..=1)
                .flat_map(|dz| (-1..=1).map(move |dx| (x + dx, z + dz)))
                .filter(|&(x, z)| (0..SIDE as i32).contains(&x) && (0..SIDE as i32).contains(&z))
                .map(|(x, z)| before[z as usize * SIDE + x as usize])
                .filter(|other| other.state == cell.state && other.color != 0)
                .collect();
            let out = &mut cells[z as usize * SIDE + x as usize];
            out.color = mean(&mut around.iter().map(|c| c.color));
            if cell.side != 0 {
                out.side = mean(&mut around.iter().filter(|c| c.side != 0).map(|c| c.side));
            }
        }
    }
}

/// A column's top face and colours: its highest run's (water's too) over the run under it, or
/// its surface's.
pub fn column_cell(
    column: &Column,
    palette: &FarPalette,
    tints: Option<&crate::lean_terrain::BiomeTints>,
) -> Cell {
    let make = |top: i32, state: u32, under: u32, biome: u16| Cell {
        top: top as i16,
        state,
        color: palette.color(state, biome, false, tints),
        side: palette.color(state, biome, true, tints),
        under: palette.color(under, biome, true, tints),
    };
    let known = |span: &&crate::lod::Span| palette.known(span.state.0);
    if let Some(top) = column
        .spans
        .iter()
        .filter(known)
        .max_by_key(|span| span.max)
    {
        let under = (column.spans.iter())
            .filter(known)
            .filter(|span| span.max <= top.min)
            .max_by_key(|span| span.max)
            .map_or(top.state.0, |span| span.state.0);
        return make(i32::from(top.max), top.state.0, under, top.biome);
    }
    match column.surface {
        Some(surface) => match surface.water {
            Some((height, state)) if palette.known(state.0) => {
                make(height, state.0, surface.state.0, surface.biome)
            }
            _ => make(
                surface.height,
                surface.state.0,
                surface.state.0,
                surface.biome,
            ),
        },
        None => Cell::default(),
    }
}

/// `MapColor.col` for an id, in the default water colour for water.
fn cell_rgb(color: u8) -> u32 {
    if color == WATER_MAP_COLOR {
        return WATER_RGB;
    }
    crate::blocks::MAP_COLORS
        .get(color as usize)
        .copied()
        .unwrap_or(0)
}

/// One side face of a cell: its direction (+x, -x, +z, -z), the plane it lies in, its heights,
/// colour and extent along the plane.
struct Side {
    direction: u8,
    line: i32,
    top: i32,
    bottom: i32,
    rgb: u32,
    lower: bool,
    along: [i32; 2],
}

impl Side {
    /// What faces must share to merge, and then their order along the plane.
    fn key(&self) -> ((u8, i32, i32, i32, u32, bool), i32) {
        (
            (
                self.direction,
                self.line,
                self.top,
                self.bottom,
                self.rgb,
                self.lower,
            ),
            self.along[0],
        )
    }
}

/// The tile's drawn cells as columns: merged top faces, and the sides that face lower ground
/// (down to it, or [`SKIRT_CELLS`] where the neighbour isn't sampled). `None` when it draws
/// nothing.
fn mesh_tile(key: FarKey, tiles: &HashMap<FarKey, Tile>) -> Option<FarMesh> {
    let tile = tiles.get(&key)?;
    let stride = key.stride();
    let [ox, oz] = key.origin();
    let neighbour_top = |cx: i32, cz: i32| -> Option<i32> {
        if (0..SIDE as i32).contains(&cx) && (0..SIDE as i32).contains(&cz) {
            let cell = tile.cells[cz as usize * SIDE + cx as usize];
            return (cell.color != 0).then_some(i32::from(cell.top));
        }
        let side = SIDE as i32;
        let other = FarKey {
            level: key.level,
            x: key.x + cx.div_euclid(side),
            z: key.z + cz.div_euclid(side),
        };
        let cell = tiles.get(&other)?.cells
            [cz.rem_euclid(side) as usize * SIDE + cx.rem_euclid(side) as usize];
        (cell.color != 0).then_some(i32::from(cell.top))
    };
    let mut vertices = Vec::new();
    let mut heights = [i32::MAX, i32::MIN];
    let s = |v: i32| (v as f32 * POSITION_STEPS) as i16;
    let mut quad = |corners: [[i32; 3]; 4], rgb: u32, shade: f32, heights: &mut [i32; 2]| {
        let channel = |shift: u32| (((rgb >> shift) & 255) as f32 * shade) as u8;
        let color = [channel(16), channel(8), channel(0), 255];
        for [x, y, z] in corners {
            heights[0] = heights[0].min(y);
            heights[1] = heights[1].max(y);
            vertices.push(FarVertex {
                position: [s(x), s(y), s(z), FULL_SKY],
                color,
            });
        }
    };
    for cz in 0..SIDE {
        let mut cx = 0;
        while cx < SIDE {
            let i = cz * SIDE + cx;
            let cell = tile.cells[i];
            if !is_drawn(&tile.drawn, i) || cell.color == 0 {
                cx += 1;
                continue;
            }
            // A run of drawn cells of one height and colour: one top face.
            let mut end = cx + 1;
            while end < SIDE && is_drawn(&tile.drawn, cz * SIDE + end) {
                let next = tile.cells[cz * SIDE + end];
                if (next.top, next.color) != (cell.top, cell.color) {
                    break;
                }
                end += 1;
            }
            let rgb = cell.color;
            let y = i32::from(cell.top);
            let (x0, x1) = (cx as i32 * stride, end as i32 * stride);
            let (z0, z1) = (cz as i32 * stride, (cz as i32 + 1) * stride);
            quad(
                [[x0, y, z0], [x0, y, z1], [x1, y, z1], [x1, y, z0]],
                rgb,
                1.0,
                &mut heights,
            );
            cx = end;
        }
    }
    // Sides toward lower ground, in vanilla's directional shade: each cell's, then the ones
    // that meet along an edge at the same heights and colour merged into one face.
    let mut sides: Vec<Side> = Vec::new();
    for cz in 0..SIDE as i32 {
        for cx in 0..SIDE as i32 {
            let i = cz as usize * SIDE + cx as usize;
            let cell = tile.cells[i];
            if !is_drawn(&tile.drawn, i) || cell.color == 0 {
                continue;
            }
            let top = i32::from(cell.top);
            for (direction, (dx, dz)) in [(1, 0), (-1, 0), (0, 1), (0, -1)].into_iter().enumerate()
            {
                let bottom = neighbour_top(cx + dx, cz + dz)
                    .unwrap_or(top - SKIRT_CELLS * stride)
                    .max(top - 256);
                if bottom >= top {
                    continue;
                }
                // The face's plane, and its extent along it.
                let (line, along) = match direction {
                    0 => ((cx + 1) * stride, cz * stride),
                    1 => (cx * stride, cz * stride),
                    2 => ((cz + 1) * stride, cx * stride),
                    _ => (cz * stride, cx * stride),
                };
                // The top block's side (a grass block's), then the material under it, a little
                // darker for depth.
                let split = (top - 1).max(bottom);
                for (t, b, rgb, lower) in [
                    (top, split, cell.side, false),
                    (split, bottom, cell.under, true),
                ] {
                    if b < t {
                        sides.push(Side {
                            direction: direction as u8,
                            line,
                            top: t,
                            bottom: b,
                            rgb,
                            lower,
                            along: [along, along + stride],
                        });
                    }
                }
            }
        }
    }
    sides.sort_unstable_by_key(|side| side.key());
    let mut merged: Vec<Side> = Vec::with_capacity(sides.len());
    for side in sides {
        match merged.last_mut() {
            Some(last) if last.key().0 == side.key().0 && last.along[1] == side.along[0] => {
                last.along[1] = side.along[1];
            }
            _ => merged.push(side),
        }
    }
    for side in merged {
        let (t, b, l) = (side.top, side.bottom, side.line);
        let [a0, a1] = side.along;
        let (corners, shade) = match side.direction {
            0 => ([[l, t, a1], [l, b, a1], [l, b, a0], [l, t, a0]], 0.6),
            1 => ([[l, t, a0], [l, b, a0], [l, b, a1], [l, t, a1]], 0.6),
            2 => ([[a0, t, l], [a0, b, l], [a1, b, l], [a1, t, l]], 0.8),
            _ => ([[a1, t, l], [a1, b, l], [a0, b, l], [a0, t, l]], 0.8),
        };
        let depth = if side.lower { 0.85 } else { 1.0 };
        quad(corners, side.rgb, shade * depth, &mut heights);
    }
    if vertices.is_empty() {
        return None;
    }
    Some(FarMesh {
        key,
        origin: [ox, 0, oz],
        heights,
        vertices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(far: i32) -> FarView {
        FarView {
            center: (0, 0),
            near: 4,
            far,
        }
    }

    /// Once every wanted tile is sampled, each chunk outside the near terrain and within the far
    /// distance is drawn by one level alone: all 16 of a fine tile's cells over it, or one coarse
    /// cell; near chunks and chunks past the far distance by none.
    #[test]
    fn every_far_chunk_is_drawn_once() {
        for far in [16, 24, 48] {
            let v = view(far);
            let wanted = wanted_tiles(v);
            let empty = || Tile {
                cells: Box::new([Cell::default(); SIDE * SIDE]),
                drawn: [0; 4],
            };
            let tiles: HashMap<FarKey, Tile> = wanted.iter().map(|key| (*key, empty())).collect();
            let mut cells: HashMap<(i32, i32), [usize; 2]> = HashMap::new();
            for key in &wanted {
                let bits = drawn_cells(v, *key, &tiles);
                for cz in 0..SIDE {
                    for cx in 0..SIDE {
                        if is_drawn(&bits, cz * SIDE + cx) {
                            cells.entry(key.cell_chunk(cx, cz)).or_default()[key.level as usize] +=
                                1;
                        }
                    }
                }
            }
            for x in -far - 20..=far + 20 {
                for z in -far - 20..=far + 20 {
                    let got = cells.get(&(x, z)).copied().unwrap_or_default();
                    let shown = !in_view_distance((0, 0), 4, x, z) && x.abs().max(z.abs()) <= far;
                    if shown {
                        assert!(
                            got == [16, 0] || got == [0, 1],
                            "far {far}: chunk {x} {z} drawn by {got:?}"
                        );
                    } else {
                        assert_eq!(got, [0, 0], "far {far}: chunk {x} {z} drawn");
                    }
                }
            }
        }
    }

    /// A coarse tile keeps drawing a fine tile's chunks until that fine tile is sampled.
    #[test]
    fn coarse_tiles_hold_until_fine_ones_come() {
        let v = view(32);
        let coarse = FarKey {
            level: 1,
            x: 0,
            z: 0,
        };
        let empty = HashMap::new();
        let before = drawn_cells(v, coarse, &empty);
        // Chunk (8, 8) lies in the fine tile (2, 2), within the fine range.
        let cell = 8 * SIDE + 8;
        assert!(is_drawn(&before, cell));
        let mut tiles = HashMap::new();
        tiles.insert(
            FarKey {
                level: 0,
                x: 2,
                z: 2,
            },
            Tile {
                cells: Box::new([Cell::default(); SIDE * SIDE]),
                drawn: [0; 4],
            },
        );
        assert!(!is_drawn(&drawn_cells(v, coarse, &tiles), cell));
    }

    /// Water two biomes apart fades across their border, cell by cell; sand beside it keeps
    /// its own colour and lends none to the water.
    #[test]
    fn far_colours_blend_between_cells_of_one_block() {
        let water = |rgb: u32| Cell {
            top: 63,
            color: rgb | DRAWN,
            side: rgb | DRAWN,
            under: DRAWN,
            state: 2,
        };
        let mut cells = Box::new([Cell::default(); SIDE * SIDE]);
        for z in 0..SIDE {
            for x in 0..SIDE {
                cells[z * SIDE + x] = match x {
                    0 => Cell {
                        top: 64,
                        color: 0xDB_D3A0 | DRAWN,
                        side: 0xDB_D3A0 | DRAWN,
                        under: DRAWN,
                        state: 3,
                    },
                    1..8 => water(0x00_0090),
                    _ => water(0x00_90F0),
                };
            }
        }
        blend_cells(&mut cells);
        let at = |x: usize| cells[8 * SIDE + x].color & 0xFF_FFFF;
        assert_eq!(at(0), 0xDB_D3A0);
        assert_eq!(at(1), 0x00_0090, "sand isn't mixed in");
        assert_eq!(at(4), 0x00_0090);
        // The two cells either side of the border, a third of the way from each.
        assert_eq!(at(7), 0x00_30B0);
        assert_eq!(at(8), 0x00_60D0);
        assert_eq!(at(12), 0x00_90F0);
    }

    /// A step between two cells shows one side, facing the lower one, from the top down to it.
    #[test]
    fn a_step_shows_its_side_down_to_the_lower_cell() {
        let key = FarKey {
            level: 0,
            x: 10,
            z: 10,
        };
        let mut cells = Box::new([Cell::default(); SIDE * SIDE]);
        for (i, cell) in cells.iter_mut().enumerate() {
            *cell = Cell {
                top: if i % SIDE < 8 { 80 } else { 70 },
                color: 0x7F_B238 | DRAWN,
                side: 0x80_6040 | DRAWN,
                under: 0x70_7070 | DRAWN,
                state: 1,
            };
        }
        let mut tiles = HashMap::new();
        tiles.insert(
            key,
            Tile {
                cells,
                drawn: [u64::MAX; 4],
            },
        );
        let mesh = mesh_tile(key, &tiles).expect("a mesh");
        // Tops: one merged run a height a row (16 rows x 2). Sides: the step's, the top block's
        // side (80 to 79) over the material under it (79 to 70), plus the tile's own edges
        // (skirts); none facing up the step.
        let quads: Vec<_> = mesh.vertices.chunks(4).collect();
        let y = |q: &&[FarVertex], at: i32| q.iter().any(|v| v.position[1] == (at * 32) as i16);
        let step: Vec<_> = quads
            .iter()
            .filter(|q| q.iter().all(|v| v.position[0] == (8 * 4 * 32) as i16))
            .collect();
        // The 16 cells' faces along the step merge: one upper and one lower face, the tile long.
        assert_eq!(step.iter().filter(|q| y(q, 80) && y(q, 79)).count(), 1);
        assert_eq!(step.iter().filter(|q| y(q, 79) && y(q, 70)).count(), 1);
        assert_eq!(step.len(), 2);
        let z: Vec<i16> = step[0].iter().map(|v| v.position[2]).collect();
        assert_eq!(
            (z.iter().min(), z.iter().max()),
            (Some(&0), Some(&(64 * 32)))
        );
        // The upper part in the side colour, the lower in the under colour (shaded 0.6 facing
        // east, the lower 0.85 of that).
        let upper = step.iter().find(|q| y(q, 80)).unwrap();
        assert_eq!(
            upper[0].color,
            [
                (0x80 as f32 * 0.6) as u8,
                (0x60 as f32 * 0.6) as u8,
                (0x40 as f32 * 0.6) as u8,
                255
            ]
        );
        let tops = quads
            .iter()
            .filter(|q| q.iter().all(|v| v.position[1] == q[0].position[1]))
            .count();
        assert_eq!(tops, 32);
        // The skirts at the tile's edges reach 4 cells (16 blocks) below the lower cells' tops.
        assert_eq!(mesh.heights, [70 - 16, 80]);
    }
}
