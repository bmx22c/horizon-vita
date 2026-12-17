//! The decoded block facts kept on disk (`BlockFacts::load_with_projection_cached`): what the
//! 55 MB `gameplay-facts.json` decodes to, a few MB, read back in a fraction of the decode's
//! time and memory. The PS Vita decoded the JSON for 18 s at every start, holding about 100 MiB
//! while it did.
//!
//! Valid while the two JSON files it came from keep their size and modification time, the
//! registry its length and this format its [`VERSION`]; otherwise it is decoded again and
//! rewritten. Strings, class chains and outline shapes are written once each and shared again
//! on reading, as the decode shares them.

use super::{
    BlockFacts, Fluid, GameplayProjection, RenderShape, SignTextDefaults, Sounds, StateFacts,
};
use horizon_world::registry::BlockStateId;
use std::{collections::HashMap, path::Path, sync::Arc};

const MAGIC: &[u8; 4] = b"HZBF";
/// Raised whenever what is written changes.
const VERSION: u32 = 1;

/// What the cache was made from: the sources' sizes and modification times, the registry length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key {
    sources: [(u64, u64); 2],
    states: u32,
}

impl Key {
    pub(super) fn of(root: &Path, states: usize) -> Self {
        let stamp = |name: &str| {
            std::fs::metadata(root.join(name)).map_or((0, 0), |m| {
                let modified = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos() as u64);
                (m.len(), modified)
            })
        };
        Self {
            sources: [stamp("gameplay-facts.json"), stamp("block-behaviours.json")],
            states: states as u32,
        }
    }
}

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    strings: HashMap<Arc<str>, u32>,
    string_list: Vec<Arc<str>>,
    chains: HashMap<usize, u32>,
    chain_list: Vec<Arc<[Arc<str>]>>,
    shapes: HashMap<usize, u32>,
    shape_list: Vec<Arc<[[f64; 6]]>>,
}

impl Writer {
    fn u8(&mut self, v: u8) {
        self.out.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn f64(&mut self, v: f64) {
        self.u64(v.to_bits());
    }
    fn string(&mut self, s: &Arc<str>) {
        let next = self.string_list.len() as u32;
        let id = *self.strings.entry(s.clone()).or_insert_with(|| {
            self.string_list.push(s.clone());
            next
        });
        self.u32(id);
    }
    fn chain(&mut self, chain: &Arc<[Arc<str>]>) {
        let next = self.chain_list.len() as u32;
        let id = *self
            .chains
            .entry(Arc::as_ptr(chain).cast::<u8>() as usize)
            .or_insert_with(|| {
                self.chain_list.push(chain.clone());
                next
            });
        self.u32(id);
    }
    fn shape(&mut self, shape: &Arc<[[f64; 6]]>) {
        let next = self.shape_list.len() as u32;
        let id = *self
            .shapes
            .entry(Arc::as_ptr(shape).cast::<u8>() as usize)
            .or_insert_with(|| {
                self.shape_list.push(shape.clone());
                next
            });
        self.u32(id);
    }
}

/// The cache file for `facts` and `projection`, made from `key`.
pub(super) fn encode(key: Key, facts: &BlockFacts, projection: &[GameplayProjection]) -> Vec<u8> {
    // The body first (its tables fill as it goes), then the header and tables before it.
    let mut w = Writer::default();
    w.u32(facts.air.0);
    w.u32(facts.states.len() as u32);
    for s in &facts.states {
        w.string(&s.name);
        w.u8(s.emission);
        w.u8(s.dampening);
        let flags = [
            s.dynamic_light,
            s.skylight_down,
            s.shape_occlusion,
            s.can_occlude,
            s.solid_render,
            s.requires_tool,
            s.replaceable,
            s.random_ticks,
            s.block_entity,
            s.destroy_overlay,
            s.full_collision,
            s.fluid_falling,
            s.waterlogged,
            s.random_offset,
            s.outline_offset,
            s.legacy_solid,
        ];
        w.u16(
            flags
                .iter()
                .enumerate()
                .fold(0u16, |bits, (i, &on)| bits | (u16::from(on) << i)),
        );
        w.f32(s.hardness);
        w.u8(match s.render_shape {
            RenderShape::Model => 0,
            RenderShape::Invisible => 1,
            RenderShape::Animated => 2,
        });
        w.f32(s.friction);
        w.f32(s.explosion_resistance);
        w.string(&s.item);
        w.string(&s.pick_item);
        w.f32(s.sounds.volume);
        w.f32(s.sounds.pitch);
        for sound in [
            &s.sounds.break_sound,
            &s.sounds.step,
            &s.sounds.place,
            &s.sounds.hit,
            &s.sounds.fall,
        ] {
            w.string(sound);
        }
        w.u8(match s.fluid {
            Fluid::None => 0,
            Fluid::Water => 1,
            Fluid::Lava => 2,
            Fluid::Modded => 3,
        });
        w.u8(s.fluid_level);
        w.u8(s.sturdy_full);
        w.chain(&s.classes);
        w.shape(&s.outline);
        w.shape(&s.outline_edges);
        w.u8(s.map_color);
    }
    w.u32(facts.woods.len() as u32);
    for (block, wood) in &facts.woods {
        w.string(block);
        w.string(wood);
    }
    w.u32(facts.sign_texts.len() as u32);
    for (block, text) in &facts.sign_texts {
        w.string(block);
        w.u8(text.color);
        w.u8(u8::from(text.glowing));
    }
    w.u32(projection.len() as u32);
    for p in projection {
        w.u16(p.flags);
        w.u64(p.emission);
        w.u64(p.dampening);
        w.f64(p.hardness);
        w.string(&p.push);
        w.f64(p.volume);
        w.f64(p.pitch);
        w.string(&p.place);
        w.string(&p.break_sound);
        w.string(&p.fall);
    }
    let body = std::mem::take(&mut w.out);
    w.out.extend_from_slice(MAGIC);
    w.u32(VERSION);
    for (size, modified) in key.sources {
        w.u64(size);
        w.u64(modified);
    }
    w.u32(key.states);
    let strings = std::mem::take(&mut w.string_list);
    w.u32(strings.len() as u32);
    for s in &strings {
        w.u32(s.len() as u32);
        w.out.extend_from_slice(s.as_bytes());
    }
    let chains = std::mem::take(&mut w.chain_list);
    w.u32(chains.len() as u32);
    for chain in &chains {
        w.u32(chain.len() as u32);
        for class in chain.iter() {
            let id = w.strings.get(class).copied();
            // Class names are written into the string table above only if a state used them
            // elsewhere; they are spelt out here otherwise.
            match id {
                Some(id) => {
                    w.u8(1);
                    w.u32(id);
                }
                None => {
                    w.u8(0);
                    w.u32(class.len() as u32);
                    w.out.extend_from_slice(class.as_bytes());
                }
            }
        }
    }
    let shapes = std::mem::take(&mut w.shape_list);
    w.u32(shapes.len() as u32);
    for shape in &shapes {
        w.u32(shape.len() as u32);
        for bounds in shape.iter() {
            for v in bounds {
                w.f64(*v);
            }
        }
    }
    w.out.extend_from_slice(&body);
    w.out
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.bytes.len() < n {
            return None;
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_bits(self.u32()?))
    }
    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_bits(self.u64()?))
    }
    fn str(&mut self) -> Option<Arc<str>> {
        let len = self.u32()? as usize;
        Some(Arc::from(std::str::from_utf8(self.take(len)?).ok()?))
    }
    fn len(&mut self, at_most: usize) -> Option<usize> {
        let n = self.u32()? as usize;
        (n <= at_most).then_some(n)
    }
}

/// The facts and projection in `bytes`, when they were made from `key`; `None` otherwise or
/// when the file is cut short or damaged.
pub(super) fn decode(bytes: &[u8], key: Key) -> Option<(BlockFacts, Vec<GameplayProjection>)> {
    let mut r = Reader { bytes };
    if r.take(4)? != MAGIC || r.u32()? != VERSION {
        return None;
    }
    let mut sources = [(0, 0); 2];
    for source in &mut sources {
        *source = (r.u64()?, r.u64()?);
    }
    let found = Key {
        sources,
        states: r.u32()?,
    };
    if found != key {
        return None;
    }
    let limit = bytes.len();
    let strings: Vec<Arc<str>> = (0..r.len(limit)?).map(|_| r.str()).collect::<Option<_>>()?;
    let string = |r: &mut Reader<'_>| strings.get(r.u32()? as usize).cloned();
    let chains: Vec<Arc<[Arc<str>]>> = (0..r.len(limit)?)
        .map(|_| {
            let classes: Vec<Arc<str>> = (0..r.len(limit)?)
                .map(|_| match r.u8()? {
                    1 => string(&mut r),
                    _ => r.str(),
                })
                .collect::<Option<_>>()?;
            Some(Arc::from(classes))
        })
        .collect::<Option<_>>()?;
    let shapes: Vec<Arc<[[f64; 6]]>> = (0..r.len(limit)?)
        .map(|_| {
            let boxes: Vec<[f64; 6]> = (0..r.len(limit)?)
                .map(|_| {
                    let mut b = [0.0; 6];
                    for v in &mut b {
                        *v = r.f64()?;
                    }
                    Some(b)
                })
                .collect::<Option<_>>()?;
            Some(Arc::from(boxes))
        })
        .collect::<Option<_>>()?;
    let air = BlockStateId(r.u32()?);
    let count = r.len(limit)?;
    let mut states = Vec::with_capacity(count);
    for _ in 0..count {
        let name = string(&mut r)?;
        let emission = r.u8()?;
        let dampening = r.u8()?;
        let bits = r.u16()?;
        let flag = |i: u16| bits & (1 << i) != 0;
        let hardness = r.f32()?;
        let render_shape = match r.u8()? {
            0 => RenderShape::Model,
            1 => RenderShape::Invisible,
            _ => RenderShape::Animated,
        };
        let friction = r.f32()?;
        let explosion_resistance = r.f32()?;
        let item = string(&mut r)?;
        let pick_item = string(&mut r)?;
        let sounds = Sounds {
            volume: r.f32()?,
            pitch: r.f32()?,
            break_sound: string(&mut r)?,
            step: string(&mut r)?,
            place: string(&mut r)?,
            hit: string(&mut r)?,
            fall: string(&mut r)?,
        };
        let fluid = match r.u8()? {
            0 => Fluid::None,
            1 => Fluid::Water,
            2 => Fluid::Lava,
            _ => Fluid::Modded,
        };
        let fluid_level = r.u8()?;
        let sturdy_full = r.u8()?;
        let classes = chains.get(r.u32()? as usize)?.clone();
        let outline = shapes.get(r.u32()? as usize)?.clone();
        let outline_edges = shapes.get(r.u32()? as usize)?.clone();
        let map_color = r.u8()?;
        states.push(StateFacts {
            name,
            emission,
            dynamic_light: flag(0),
            dampening,
            skylight_down: flag(1),
            shape_occlusion: flag(2),
            can_occlude: flag(3),
            solid_render: flag(4),
            hardness,
            requires_tool: flag(5),
            replaceable: flag(6),
            random_ticks: flag(7),
            block_entity: flag(8),
            render_shape,
            destroy_overlay: flag(9),
            full_collision: flag(10),
            friction,
            explosion_resistance,
            item,
            pick_item,
            sounds,
            fluid,
            fluid_level,
            fluid_falling: flag(11),
            waterlogged: flag(12),
            random_offset: flag(13),
            outline_offset: flag(14),
            legacy_solid: flag(15),
            sturdy_full,
            classes,
            outline,
            outline_edges,
            map_color,
        });
    }
    let woods = (0..r.len(limit)?)
        .map(|_| Some((string(&mut r)?, string(&mut r)?)))
        .collect::<Option<HashMap<_, _>>>()?;
    let sign_texts = (0..r.len(limit)?)
        .map(|_| {
            Some((
                string(&mut r)?,
                SignTextDefaults {
                    color: r.u8()?,
                    glowing: r.u8()? != 0,
                },
            ))
        })
        .collect::<Option<HashMap<_, _>>>()?;
    let projection = (0..r.len(limit)?)
        .map(|_| {
            Some(GameplayProjection {
                flags: r.u16()?,
                emission: r.u64()?,
                dampening: r.u64()?,
                hardness: r.f64()?,
                push: string(&mut r)?,
                volume: r.f64()?,
                pitch: r.f64()?,
                place: string(&mut r)?,
                break_sound: string(&mut r)?,
                fall: string(&mut r)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    r.bytes.is_empty().then_some(())?;
    Some((
        BlockFacts {
            states,
            air,
            woods,
            sign_texts,
        },
        projection,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(name: &Arc<str>, chain: &Arc<[Arc<str>]>, shape: &Arc<[[f64; 6]]>) -> StateFacts {
        StateFacts {
            name: name.clone(),
            emission: 7,
            dynamic_light: false,
            dampening: 15,
            skylight_down: true,
            shape_occlusion: false,
            can_occlude: true,
            solid_render: true,
            hardness: 1.5,
            requires_tool: true,
            replaceable: false,
            random_ticks: true,
            block_entity: false,
            render_shape: RenderShape::Animated,
            destroy_overlay: true,
            full_collision: true,
            friction: 0.98,
            explosion_resistance: 6.0,
            item: name.clone(),
            pick_item: name.clone(),
            sounds: Sounds {
                volume: 1.0,
                pitch: 0.8,
                break_sound: Arc::from("block.stone.break"),
                step: Arc::from("block.stone.step"),
                place: Arc::from("block.stone.place"),
                hit: Arc::from("block.stone.hit"),
                fall: Arc::from("block.stone.fall"),
            },
            fluid: Fluid::Lava,
            fluid_level: 8,
            fluid_falling: true,
            waterlogged: false,
            random_offset: true,
            outline_offset: false,
            legacy_solid: true,
            sturdy_full: 0b10_1010,
            classes: chain.clone(),
            outline: shape.clone(),
            outline_edges: shape.clone(),
            map_color: 11,
        }
    }

    #[test]
    fn a_cache_reads_back_what_was_written_and_only_for_its_sources() {
        let name: Arc<str> = Arc::from("minecraft:stone");
        let chain: Arc<[Arc<str>]> = Arc::from(vec![Arc::from("Block"), Arc::from("Base")]);
        let shape: Arc<[[f64; 6]]> = Arc::from(vec![[0.0, 0.0, 0.0, 1.0, 0.5, 1.0]]);
        let facts = BlockFacts {
            states: vec![state(&name, &chain, &shape), state(&name, &chain, &shape)],
            air: BlockStateId(0),
            woods: HashMap::from([(name.clone(), Arc::from("oak"))]),
            sign_texts: HashMap::from([(
                name.clone(),
                SignTextDefaults {
                    color: 3,
                    glowing: true,
                },
            )]),
        };
        let projection = vec![GameplayProjection {
            flags: 0b101,
            emission: 3,
            dampening: 1,
            hardness: 2.5,
            push: Arc::from("normal"),
            volume: 1.0,
            pitch: 1.2,
            place: Arc::from("a"),
            break_sound: Arc::from("b"),
            fall: Arc::from("c"),
        }];
        let key = Key {
            sources: [(10, 20), (30, 40)],
            states: 2,
        };
        let bytes = encode(key, &facts, &projection);
        let (back, back_projection) = decode(&bytes, key).expect("its own key reads");
        assert_eq!(back.states.len(), 2);
        let s = &back.states[1];
        assert_eq!(&*s.name, "minecraft:stone");
        assert_eq!(s.render_shape, RenderShape::Animated);
        assert_eq!(s.fluid, Fluid::Lava);
        assert!(s.fluid_falling && s.legacy_solid && !s.waterlogged);
        assert_eq!(
            (s.hardness, s.friction, s.sturdy_full),
            (1.5, 0.98, 0b10_1010)
        );
        assert_eq!(&*s.sounds.hit, "block.stone.hit");
        assert_eq!(
            s.classes.iter().map(|c| &**c).collect::<Vec<_>>(),
            ["Block", "Base"]
        );
        assert_eq!(&*s.outline_edges, &[[0.0, 0.0, 0.0, 1.0, 0.5, 1.0]]);
        // States keep sharing their chain, as the decode's do.
        assert!(Arc::ptr_eq(
            &back.states[0].classes,
            &back.states[1].classes
        ));
        assert_eq!(&*back.woods[&name], "oak");
        assert!(back.sign_texts[&name].glowing);
        assert_eq!(back_projection[0].flags, 0b101);
        assert_eq!(&*back_projection[0].fall, "c");
        // A changed source or a cut file reads nothing.
        let other = Key {
            sources: [(10, 21), (30, 40)],
            states: 2,
        };
        assert!(decode(&bytes, other).is_none());
        assert!(decode(&bytes[..bytes.len() - 1], key).is_none());
    }
}
