//! The game's frame on the PS Vita: the terrain (`vita_terrain`) and the 2D overlay over it,
//! through sceGxm (`vita_hud`). The loading screens, the HUD, chat, the pause menu and every screen
//! draw as on the PC. The entities (mobs, players, items, objects) and the first-person hand are
//! drawn from the same geometry the PC builds (`vita_entities`); block entities, particles and the
//! sky wait for the next stages of the renderer. The clear colour stands in for the sky, and the fog fades the
//! terrain into it.
#![cfg(target_os = "vita")]

use super::*;

thread_local! {
    /// The lean models' sprite places for [`Game::vita_moving_blocks`], by the models and the
    /// atlas revision they were read for.
    static MOVING_RECTS: std::cell::RefCell<
        Option<((usize, u64), std::sync::Arc<[horizon_client::lean_terrain::LayerRect]>)>,
    > = const { std::cell::RefCell::new(None) };
}

/// The most particle quads a PS Vita frame draws, and rain or snow quads.
const VITA_PARTICLE_QUADS: usize = 768;
const VITA_WEATHER_QUADS: usize = 1024;
/// Particles nearer the camera than this, in blocks, aren't drawn.
const VITA_PARTICLE_NEAR: f32 = 0.4;
/// How many chunks around the camera's the block entities are drawn from: 64 blocks, vanilla's
/// `BlockEntityRenderer.getViewDistance` for most of them.
pub(super) const VITA_BLOCK_ENTITY_CHUNKS: i32 = 4;
/// How long [`Game::vita_block_entity_blocks`] keeps its list: a placed block shows this late.
const VITA_BLOCK_ENTITY_REFRESH: std::time::Duration = std::time::Duration::from_millis(300);

/// The moon's textures by `Sky::moon_phase` (`MoonPhase`'s order, 0 full).
const MOON_PHASES: [&str; 8] = [
    "environment/celestial/moon/full_moon",
    "environment/celestial/moon/waning_gibbous",
    "environment/celestial/moon/third_quarter",
    "environment/celestial/moon/waning_crescent",
    "environment/celestial/moon/new_moon",
    "environment/celestial/moon/waxing_crescent",
    "environment/celestial/moon/first_quarter",
    "environment/celestial/moon/waxing_gibbous",
];

/// A daytime sky blue behind the overlay while there is no world renderer.
const SKY: [f32; 4] = [0.47, 0.65, 1.0, 1.0];
/// The menus' dark background before a world is open.
const MENU: [f32; 4] = [0.11, 0.13, 0.18, 1.0];

impl Game<'_> {
    pub(super) fn render_vita(&mut self) -> Result<bool> {
        let Some(mut vita) = self.vita.take() else {
            return Ok(false);
        };
        let result = self.render_vita_with(&mut vita);
        self.vita = Some(vita);
        // As `render_with` on the PC once the GPU holds them: the atlas's and the block
        // textures' copies in memory are compressed (no-ops once they are).
        if result.is_ok() {
            self.gui.atlas.pack_pixels();
            self.pack.render.pixels.pack();
        }
        self.frame_drawn = matches!(result, Ok(true));
        result
    }

    fn render_vita_with(&mut self, vita: &mut horizon_client::vita_hud::VitaHud) -> Result<bool> {
        self.begin_frame_draws();
        self.gui.atlas.font.begin_frame();
        // What `render_with` reads once a frame on the PC: obfuscated text's glyphs for the
        // world tick, and the glint clock and options the item geometry reads (without it no
        // item was drawn with its glint).
        if self.clock.still() {
            self.gui.atlas.font.reseed(self.visual_ticks() as i64);
        }
        self.glint_frame = self.capture_glint_frame();
        self.follow_frame();
        self.observe_screen();
        self.drop_left_screen_focus();
        let size = vita.size();
        // No world: what the last one left in VMEM goes before anything asks for room.
        if self.player.is_none() {
            vita.forget_world();
            // And the allocator's spill arena once its last block is freed (it is made again
            // when a world fills the arena), for the next world's thread stacks.
            horizon_threads::release_spill_arena();
        }
        // Legacy Gamma over the whole picture, menus and loading screens too.
        vita.set_gamma(self.settings.horizon.legacy_gamma_power());

        // Minecraft.doWorldLoad: the LevelLoadingScreen while single player's server starts.
        if let Some(starting) = &self.integrated_starting {
            let view = starting.handle.load_view().clone();
            let mut hud = HudBatch::new(size, self.settings.gui_scale_inputs());
            let (w, h) = (hud.width, hud.height);
            horizon_client::ui::menu_background(&mut hud, &self.gui.atlas, 0.0, 0.0, w, h, false);
            let status = |x: i32, z: i32| view.status(x, z);
            let progress = view.has_progress().then_some(self.loading_progress);
            horizon_client::level_loading::draw(&mut hud, &self.gui.atlas, Some(&status), progress);
            vita.render(&self.gui.atlas, &hud, MENU)?;
            return Ok(true);
        }
        // Joining the world once the server is up: the rest of the resources still loading.
        if self.pending_entry.is_some()
            && let Some(loader) = &self.rest_loader
        {
            let mut hud = HudBatch::new(size, self.settings.gui_scale_inputs());
            let (w, h) = (hud.width, hud.height);
            horizon_client::ui::menu_background(&mut hud, &self.gui.atlas, 0.0, 0.0, w, h, false);
            horizon_client::level_loading::draw_progress(
                &mut hud,
                &self.gui.atlas,
                loader.progress.line(),
                loader.progress.fraction(),
            );
            vita.render(&self.gui.atlas, &hud, MENU)?;
            return Ok(true);
        }

        let mut hud = horizon_client::spans::time("vita.hud", || self.prepare_frame_hud(size));
        // The LiveArea's account button, and a Microsoft sign-in under way (`msa`): its code shown.
        super::vita_account::poll();
        horizon_client::msa::draw(&mut hud, &self.gui.atlas);
        hud.patches.append(&mut self.map_patches);
        hud.patches.append(self.text_patches.get_mut());
        let in_world = self.player.is_some() && self.title.is_none();
        let clear = if in_world { SKY } else { MENU };
        let camera = in_world
            .then(|| horizon_client::spans::time("vita.camera", || self.vita_camera(size)))
            .flatten();
        // The day's sky and its fog (`FogRenderer.setupFog`), under water the water's: the fog
        // colour is also the clear colour, seen where the sky isn't drawn.
        let atmosphere = camera
            .as_ref()
            .map(|c| self.vita_atmosphere(c.camera, c.view_projection));
        let clear = atmosphere.as_ref().map_or(clear, |(fog, ..)| fog.color);
        let far_chunks =
            horizon_client::spans::time("vita.far", || self.vita_far_terrain(in_world));
        let result = match camera {
            Some(VitaCamera {
                camera,
                view_projection,
                hand_matrix,
                radius,
                sky_darken,
            }) => {
                // With far terrain the fog moves out to its end, as the PC's does.
                let distance = (radius.max(far_chunks) * 16) as f32;
                // FogRenderer's terrain fog: from the render distance less a tenth of it
                // (4 to 64 blocks) to the render distance.
                let fog_start = distance - (distance / 10.0).clamp(4.0, 64.0);
                // The sections block and light changes touched since the last frame, which the
                // terrain meshes again (`World::changed_sections`).
                let dirty: Vec<(i32, i32, usize)> = self
                    .world
                    .changed_sections
                    .columns()
                    .flat_map(|((x, z), mask)| mask.iter().map(move |s| (x, z, s)))
                    .collect();
                self.world.changed_sections.clear();
                let VitaEntities {
                    quads: entities,
                    portal_start,
                    bodies_start,
                    translucent_start,
                    additive_start,
                    glint_start,
                    mask_start,
                    hand_start,
                    hand_glint_start,
                    glint_strength,
                    outline_start,
                    crack_start,
                    cracks,
                } = horizon_client::spans::time("vita.entities", || {
                    self.vita_entities(glam::DVec3::from_array(camera))
                });
                // The dimension's key: FNV-1a of its id.
                let level = self
                    .dim
                    .id()
                    .bytes()
                    .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
                    });
                let partial = self.frame_world_partial_tick() as f32;
                let (darkness, night_vision) = (
                    self.darkness_lighting(partial),
                    self.night_vision_intensity(partial),
                );
                let view = horizon_client::vita_terrain::TerrainView {
                    far_events: &self.vita_far_events,
                    far_on: self.vita_far.is_some(),
                    chunks: &self.world.chunks,
                    level,
                    // The darkness effect takes its first value off the Brightness option.
                    brightness: (self.settings.gamma as f32 - darkness.0).clamp(0.0, 1.0),
                    effects: [
                        night_vision,
                        darkness.1,
                        atmosphere.as_ref().map_or(0.04, |(.., ambient)| *ambient),
                        0.0,
                    ],
                    smooth_lighting: self.settings.smooth_lighting,
                    remesh: self.vita_biome_tints(),
                    dirty: &dirty,
                    camera,
                    view_projection,
                    radius,
                    sky_darken,
                    fog: atmosphere.as_ref().map_or(SKY, |(fog, ..)| fog.color),
                    // `FogRenderer`'s two fogs, the nearer one: under water or in lava the
                    // environment's, in the open the render distance's unless an effect
                    // (blindness, darkness) or a boss's fog closes in nearer.
                    fog_range: match &atmosphere {
                        Some((fog, _, false, _)) => {
                            [fog.environmental_start, fog.environmental_end.min(distance)]
                        }
                        Some((fog, _, true, _)) if fog.environmental_end < distance => {
                            [fog.environmental_start, fog.environmental_end]
                        }
                        _ => [fog_start, distance],
                    },
                    entities: &entities,
                    portal_start,
                    bodies_start,
                    translucent_start,
                    additive_start,
                    glint_start,
                    mask_start,
                    hand_glint_start,
                    glint_rect: self.sprite_rect("misc/enchanted_glint_item"),
                    glint: [glint_strength, 0.0, 0.0, 0.0],
                    // `GameRenderer`'s GameTime: the day's ticks over 24000.
                    portal: [
                        ((self.world.game_time % 24000) as f32 + partial) / 24000.0,
                        15.0,
                        0.0,
                        0.0,
                    ],
                    portal_rects: [
                        self.sprite_rect("environment/end_sky"),
                        self.sprite_rect("entity/end_portal/end_portal"),
                    ],
                    hand_start,
                    outline_start,
                    crack_start,
                    cracks: &cracks,
                    hand_matrix,
                    sky: atmosphere.and_then(|(_, sky, ..)| sky),
                };
                vita.render_world(&self.gui.atlas, &hud, clear, Some(&view))
            }
            None => vita.render(&self.gui.atlas, &hud, clear),
        };
        // The batch's storage goes back for the next frame, drawn or not.
        self.hud_batch = hud;
        // Uploaded (or dropped with the frame): the meshes go.
        self.vita_far_events.clear();
        if in_world {
            self.vita_net_line();
        }
        result?;
        Ok(true)
    }

    /// LOD Distance as the PS Vita's far terrain takes it, in chunks: 0 when it's off, outside the
    /// Overworld (the Nether's roof and the End's void aren't sampled yet), and away from single
    /// player (only the window's own server thread hands its generator over).
    fn vita_far_distance(&self) -> i32 {
        let distance = self.settings.horizon.lod_distance as i32;
        if distance <= self.terrain_distance()
            || self.dim != Dim::Overworld
            || self.integrated.is_none()
        {
            return 0;
        }
        distance.min(horizon_client::vita_far::MAX_DISTANCE)
    }

    /// Starts, moves or stops the far terrain, and takes what it finished for this frame's
    /// upload: a few tiles a frame, so no frame waits on many. Its distance in chunks, 0 for none.
    fn vita_far_terrain(&mut self, in_world: bool) -> i32 {
        let distance = if in_world {
            self.vita_far_distance()
        } else {
            0
        };
        if distance == 0 {
            if self.vita_far.take().is_some() {
                log::info!("Vita far terrain: off");
            }
            return 0;
        }
        // Far Detail (Reduced samples approximately) and Biome Blend (colours fade between
        // cells): another choice starts far terrain again, its tiles dropped for a frame and
        // sampled again (from the world's `horizon_lod` cache where it has them).
        let choice = (
            self.settings.horizon.far_detail == horizon_client::graphics::FarDetail::Reduced,
            self.settings.biome_blend > 0,
        );
        if let Some((dim, chosen, _)) = &self.vita_far
            && (*dim != self.dim || *chosen != choice)
        {
            self.vita_far = None;
            log::info!(
                "Vita far terrain: starting again (another level, Far Detail or Biome Blend)"
            );
            return 0;
        }
        if self.vita_far.is_none() {
            let dim = self.dim;
            let source = self
                .integrated
                .as_ref()
                .and_then(|server| server.call(move |game| game.lod_source_in(dim)).flatten());
            let Some(source) = source else {
                return 0;
            };
            let map_colors: std::sync::Arc<[u8]> = self
                .res
                .facts()
                .states
                .iter()
                .map(|s| s.map_color)
                .collect();
            // The blocks' own colours once their models and the atlas are in; map colours else.
            let looks = horizon_client::lean_terrain::current()
                .zip(horizon_client::lean_terrain::current_sprite_averages())
                .map(|(models, averages)| models.far_looks(&averages).into());
            let palette = horizon_client::vita_far::FarPalette {
                map_colors,
                looks,
                blend: choice.1,
            };
            match horizon_client::vita_far::FarTerrain::new(source, palette, choice.0) {
                Ok(far) => {
                    log::info!(
                        "Vita far terrain: on, {distance} chunks, {} detail, blend {}",
                        if choice.0 { "reduced" } else { "full" },
                        if choice.1 { "on" } else { "off" }
                    );
                    self.vita_far = Some((dim, choice, far));
                }
                Err(error) => {
                    log::warn!("Vita far terrain: no thread: {error}");
                    return 0;
                }
            }
        }
        let Some(player) = &self.player else {
            return 0;
        };
        let center = super::player_chunk(player.position);
        let near = self.terrain_distance();
        if let Some((_, _, far)) = &self.vita_far {
            far.set_view(horizon_client::vita_far::FarView {
                center,
                near,
                far: distance,
            });
            self.vita_far_events
                .extend(far.take(VITA_FAR_TILES_PER_FRAME));
        }
        distance
    }

    /// Every 5 s in a world: the packets waiting for the frame and the server thread's tick, to
    /// tell a slow server from a client that holds its packets back.
    fn vita_net_line(&self) {
        thread_local! {
            static LAST: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
        }
        let now = Instant::now();
        if LAST
            .get()
            .is_some_and(|last| now.duration_since(last).as_secs() < 5)
        {
            return;
        }
        LAST.set(Some(now));
        log::info!(
            "Vita net: {} packets waiting (oldest {} ms), server tick {:.1} ms",
            self.remote_backlog(),
            self.remote_backlog_age().map_or(0, |age| age.as_millis()),
            self.integrated
                .as_ref()
                .map_or(0.0, |i| i.smoothed_tick_ms()),
        );
        // What the worker pool's jobs (the server's generation and light, the client's) took in
        // these 5 s: how many of each, their average and their total thread CPU time.
        let jobs: Vec<String> = horizon_client::streaming::job_stats::take()
            .into_iter()
            .filter(|(_, _, count)| *count > 0)
            .map(|(kind, nanos, count)| {
                format!(
                    "{kind} {count} x {:.1} ms = {:.1} s",
                    nanos as f64 / count as f64 / 1e6,
                    nanos as f64 / 1e9
                )
            })
            .collect();
        if !jobs.is_empty() {
            log::info!("Vita gen: {}", jobs.join(", "));
        }
        if let Some(stages) = horizon_client::vanillagen::proto_stages::take() {
            log::info!("Vita gen: {stages}");
        }
        // Summed over the pool's workers: near the window's length times the workers means a
        // starved pool, near nothing a busy one.
        log::info!(
            "Vita gen: workers waited for jobs {:.1} s",
            horizon_threads::jobs::take_idle().as_secs_f64()
        );
        // Where the CPU went: the threads that ran most in the window, and their priorities.
        if let Some(cpu) = horizon_threads::vita_threads::cpu_line() {
            log::info!("Vita CPU: {cpu}");
        }
    }

    /// The frame's sky (`Environment.sample` at the camera's biome, without the probe's blend)
    /// and its fog (`FogRenderer.setupFog`): the fog, the sky to draw (the Overworld's, or the
    /// End's sky box; `None` in the Nether and from inside a fluid), whether the camera is in the
    /// open air, and the dimension's ambient light.
    fn vita_atmosphere(
        &self,
        camera: [f64; 3],
        view_projection: [f32; 16],
    ) -> (
        horizon_client::fog::FogData,
        Option<horizon_client::vita_terrain::SkyView>,
        bool,
        f32,
    ) {
        let block = camera.map(|c| c.floor() as i32);
        let biome = self
            .world
            .chunks
            .get(&(block[0] >> 4, block[2] >> 4))
            .map_or(0, |c| c.biome(block[0], block[1], block[2]));
        let info = world_biomes!(self).get(biome);
        let environment = self.view_environment();
        let (rain, thunder) = self.view_weather(self.clock.fraction() as f32);
        let sky = environment.sample(&horizon_client::environment::Sample {
            day_time: self.view_day_time(),
            rain,
            thunder,
            biome: Some(environment.biome(&info.name).unwrap_or(&info.attributes)),
            ..Default::default()
        });
        let water = horizon_client::biome::rgb(info.water_fog);
        let fog = self.frame_fog(glam::DVec3::from_array(camera), &sky, biome, water);
        let open_air = self.camera_submersion(camera) == horizon_client::fog::FogType::Atmospheric;
        // Blindness and darkness fog the sky whole (`FogRenderer`'s sky end of 4 to 15 blocks):
        // the clear colour, their fog's, stands in for it.
        let view = (open_air && self.overworld_skybox() && fog.sky_end >= 32.0).then(|| {
            // `ClientLevel.getSkyColor`'s rain and thunder, as `setup_fog` mixes them.
            let mut colour = sky.sky_color;
            if rain > 0.0 {
                let (m, mb) = (1.0 - rain * 0.5, 1.0 - rain * 0.4);
                colour = [colour[0] * m, colour[1] * m, colour[2] * mb];
            }
            if thunder > 0.0 {
                colour = colour.map(|c| c * (1.0 - thunder * 0.5));
            }
            // The sun turns about Z: up at noon, east (+X) at sunrise.
            let (sin, cos) = sky.sun_angle.to_radians().sin_cos();
            let (star_sin, star_cos) = sky.star_angle.to_radians().sin_cos();
            let clear = 1.0 - rain;
            horizon_client::vita_terrain::SkyView {
                inverse: glam::Mat4::from_cols_array(&view_projection)
                    .inverse()
                    .to_cols_array(),
                sky: [colour[0], colour[1], colour[2], sky.star_brightness * clear],
                fog: fog.color,
                sunrise: sky.sunrise_color,
                sun: [-sin, cos, 0.0, clear],
                stars: [star_cos, star_sin, 0.0, 0.0],
                sun_rect: self.sprite_rect("environment/celestial/sun"),
                moon_rect: self.sprite_rect(MOON_PHASES[sky.moon_phase as usize % 8]),
                clouds: {
                    // `CloudRenderer`: the layer drifts 0.03 blocks a tick along X.
                    let drift = (self.texture_clock() as f64 + self.clock.fraction()) * 0.03;
                    let period = 3072.0;
                    let range = if self.settings.clouds == "false" {
                        0.0
                    } else {
                        (self.settings.cloud_range.max(2) * 16) as f32
                    };
                    [
                        (camera[0] + drift).rem_euclid(period) as f32,
                        (f64::from(sky.cloud_height) - camera[1]) as f32,
                        camera[2].rem_euclid(period) as f32,
                        range,
                    ]
                },
                cloud_color: sky.cloud_color,
                cloud_rect: self.sprite_rect("environment/clouds"),
                end_rect: [0.0; 4],
            }
        });
        // The End's sky box (`SkyRenderer.renderEndSky`): `end_sky.png` on the six faces, nothing
        // of the Overworld's sky.
        let view = view.or_else(|| {
            (self.end_skybox() && fog.sky_end >= 32.0).then(|| {
                horizon_client::vita_terrain::SkyView {
                    inverse: glam::Mat4::from_cols_array(&view_projection)
                        .inverse()
                        .to_cols_array(),
                    sky: [0.0; 4],
                    fog: fog.color,
                    sunrise: [0.0; 4],
                    sun: [0.0; 4],
                    stars: [1.0, 0.0, 0.0, 0.0],
                    sun_rect: [0.0; 4],
                    moon_rect: [0.0; 4],
                    clouds: [0.0; 4],
                    cloud_color: [0.0; 4],
                    cloud_rect: [0.0; 4],
                    end_rect: self.sprite_rect("environment/end_sky"),
                }
            })
        });
        // `lightmap.fsh`'s AmbientColor, as one grey level: the End's lifts what nothing lights.
        let [r, g, b] = sky.ambient_light_color;
        (fog, view, open_air, (r + g + b) / 3.0)
    }

    /// The block entities near the camera (chests, signs, beds, banners, skulls...), drawn by the
    /// PC's `BlockEntityRenderers` code. The PC lists them from its renderer's sections, which the
    /// Vita has none of: here they come from [`Game::vita_block_entity_blocks`].
    fn vita_block_entities(
        &self,
        camera: glam::DVec3,
        alpha: f64,
        out: &mut Vec<horizon_client::mesher::Vertex>,
    ) {
        let render = self.res.block_entity_render();
        let (cx, cz) = (
            (camera.x.floor() as i32) >> 4,
            (camera.z.floor() as i32) >> 4,
        );
        // Each listed block's state as it is now: a chest turned or a bed broken since the list.
        let mut blocks: Vec<([i32; 3], u32)> = self
            .vita_block_entity_blocks(cx, cz)
            .iter()
            .map(|&(p, _)| (p, self.world.block(p[0], p[1], p[2]).0))
            .filter(|&(_, state)| render.renders(state))
            .collect();
        // Entity Limit: those in view, the nearest first, at most VITA_BLOCK_ENTITY_LIMIT. A
        // server lobby's signs and heads took 140 to 290 ms a frame, those behind the camera too.
        if self.settings.horizon.entity_limit {
            let offset = |p: [i32; 3]| {
                (glam::DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2])) - camera)
                    .as_vec3()
            };
            if let Some(view) = &self.view_frustum {
                blocks.retain(|&(p, _)| {
                    let o = offset(p);
                    view.intersects(o - glam::Vec3::ONE, o + glam::Vec3::splat(2.0))
                });
            }
            if blocks.len() > VITA_BLOCK_ENTITY_LIMIT {
                blocks.sort_by(|a, b| {
                    offset(a.0)
                        .length_squared()
                        .total_cmp(&offset(b.0).length_squared())
                });
                blocks.truncate(VITA_BLOCK_ENTITY_LIMIT);
            }
        }
        if blocks.is_empty() {
            return;
        }
        let anim = |p: [i32; 3], kind| self.block_anim_for(p, kind, alpha as f32);
        let lid = |p: [i32; 3]| self.chest_lid(p, alpha as f32);
        let sign = |p: [i32; 3]| match self.world.block_entities.get(&(p[0], p[1], p[2])) {
            Some(BlockEntity::Sign(sign)) => Some(sign),
            _ => None,
        };
        let banner = |p, visit: &mut dyn FnMut(&str, u32)| self.visit_banner_layers_at(p, visit);
        let skull = |p| self.skull_skin_at(p);
        let glyph = |c| self.gui.atlas.glyph_cell(c);
        let scene = BlockEntityScene {
            camera,
            spyglass_outline: false,
            orientation: self.camera_orientation(),
            anim: &anim,
            texts: None,
            partial: alpha as f32,
            game_time: self.world.game_time,
            max_y: self.world.shape.max_y() - 1,
            world: &self.world,
            sprites: &self.gui.atlas.sprites,
            emissive: &self.gui.atlas.emissive,
            translucent_sprites: &self.gui.atlas.translucent,
            atlas_revision: self.gui.atlas.revision,
            nether: self.nether_lighting(),
            lid: &lid,
            sign: &sign,
            sign_revision: Some(self.world.block_entities.sign_revision()),
            banner: &banner,
            skull: &skull,
            glyph: &glyph,
            glyphs: self.gui.atlas.font.epoch(),
            font: Some(&self.gui.atlas.font),
            dynamic_visible: None,
        };
        // End portals' and gateways' faces keep their layers: `entity_quads_and_masks` sends
        // them to the starfield's own pipeline.
        render.render(&scene, blocks.iter(), out);
    }

    /// Gives the terrain's meshers the world's biome colours when the table is a new one (a
    /// world opened, packs changed): `true` then, and the terrain meshes again. Grass takes its
    /// biome's modifier (`Biomes::grass`; a swamp's noise is read at the origin).
    fn vita_biome_tints(&self) -> bool {
        // The level's biome zoom and the Biome Blend option: blended as vanilla's.
        let blend = horizon_client::lean_terrain::set_biome_blend(
            self.streaming.biome_zoom,
            self.settings.biome_blend,
        );
        thread_local! {
            static SEEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        let biomes: &horizon_client::biome::Biomes = world_biomes!(self);
        let key = std::ptr::from_ref(biomes) as usize ^ biomes.list.len();
        if SEEN.replace(key) == key {
            return blend;
        }
        let tints: horizon_client::lean_terrain::BiomeTints = (0..biomes.list.len())
            .map(|i| {
                let b = biomes.get(i as u16);
                [
                    biomes.grass(i as u16, 0.0, 0.0),
                    b.foliage,
                    b.dry_foliage,
                    b.water,
                ]
            })
            .collect();
        horizon_client::lean_terrain::set_biome_tints(std::sync::Arc::new(tints)) | blend
    }

    /// The blocks a block-entity renderer draws in the chunks within
    /// [`VITA_BLOCK_ENTITY_CHUNKS`] of chunk `cx, cz`, with their states: found from the
    /// sections' blocks, as the PC's renderer finds them in what it meshes. The world's block
    /// entities alone would miss those with no data to send (End portals and gateways, beds,
    /// ender chests). A section whose palette holds none is skipped whole; the list is read again
    /// when the centre changes, or after [`VITA_BLOCK_ENTITY_REFRESH`].
    pub(super) fn vita_block_entity_blocks(
        &self,
        cx: i32,
        cz: i32,
    ) -> std::rc::Rc<[([i32; 3], u32)]> {
        thread_local! {
            static LIST: std::cell::RefCell<
                Option<((i32, i32), Instant, std::rc::Rc<[([i32; 3], u32)]>)>,
            > = const { std::cell::RefCell::new(None) };
        }
        if let Some(list) = LIST.with_borrow(|list| {
            list.as_ref()
                .filter(|(at, when, _)| {
                    *at == (cx, cz) && when.elapsed() < VITA_BLOCK_ENTITY_REFRESH
                })
                .map(|(.., list)| list.clone())
        }) {
            return list;
        }
        let render = self.res.block_entity_render();
        let radius = VITA_BLOCK_ENTITY_CHUNKS.min(self.settings.render_distance.max(2) as i32);
        let mut blocks = Vec::new();
        for x in cx - radius..=cx + radius {
            for z in cz - radius..=cz + radius {
                let Some(chunk) = self.world.chunks.get(&(x, z)) else {
                    continue;
                };
                for (i, section) in chunk.sections.iter().enumerate() {
                    if !section.blocks.maybe_has(|state| render.renders(state)) {
                        continue;
                    }
                    let bottom = chunk.min_y() + 16 * i as i32;
                    for at in 0..4096 {
                        let state = section.blocks.get(at);
                        if render.renders(state) {
                            let at = at as i32;
                            let pos = [
                                x * 16 + (at & 15),
                                bottom + (at >> 8),
                                z * 16 + (at >> 4 & 15),
                            ];
                            blocks.push((pos, state));
                        }
                    }
                }
            }
        }
        let list: std::rc::Rc<[([i32; 3], u32)]> = blocks.into();
        LIST.set(Some(((cx, cz), Instant::now(), list.clone())));
        list
    }

    /// Falling blocks and the blocks pistons move (`FallingBlockRenderer`, `PistonHeadRenderer`),
    /// from the lean terrain models: the PC's entity geometry builds them from baked block
    /// models, which the PS Vita doesn't load, so they were never drawn there.
    fn vita_moving_blocks(
        &mut self,
        camera: glam::DVec3,
        alpha: f64,
        quads: &mut Vec<horizon_client::lean_terrain::LeanVertex>,
    ) {
        if self.falling.is_empty() && self.world.moving_pistons.is_empty() {
            return;
        }
        let Some(models) = horizon_client::lean_terrain::current() else {
            return;
        };
        let rects = MOVING_RECTS.with(|cache| {
            let mut cache = cache.borrow_mut();
            let key = (
                std::sync::Arc::as_ptr(&models) as usize,
                self.gui.atlas.revision,
            );
            match &*cache {
                Some((k, rects)) if *k == key => rects.clone(),
                _ => {
                    let rects: std::sync::Arc<[horizon_client::lean_terrain::LayerRect]> =
                        horizon_client::lean_terrain::layer_rects(&models, &self.gui.atlas).into();
                    *cache = Some((key, rects.clone()));
                    rects
                }
            }
        });
        let relative = |p: glam::DVec3| (p - camera).as_vec3().to_array();
        for f in &self.falling {
            let (x, y, z) = (
                f.position.x.floor() as i32,
                f.position.y.floor() as i32,
                f.position.z.floor() as i32,
            );
            if !falling_block_visible(f.state, self.world.block(x, y, z)) {
                continue;
            }
            let at = f.model_origin(alpha, |_, _, _| None);
            horizon_client::lean_terrain::block_quads(
                &models,
                &rects,
                f.state.0,
                relative(at),
                self.world.light(x, y + 1, z),
                quads,
            );
        }
        let partial = alpha as f32;
        for &(p, piston) in &self.world.moving_pistons {
            let Some((block, base)) = self.moving_piston_blocks(piston, partial) else {
                continue;
            };
            let step = piston.movement_direction().normal();
            // Lit from the cell it moves from, as `createMovingBlock` seeds it.
            let light = self
                .world
                .light(p[0] - step[0], p[1] - step[1], p[2] - step[2]);
            let corner = glam::DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
            let moved =
                corner + glam::Vec3::from_array(piston.interpolated_offset(partial)).as_dvec3();
            horizon_client::lean_terrain::block_quads(
                &models,
                &rects,
                block.0,
                relative(moved),
                light,
                quads,
            );
            if let Some(base) = base {
                horizon_client::lean_terrain::block_quads(
                    &models,
                    &rects,
                    base.0,
                    relative(corner),
                    self.world.light(p[0], p[1], p[2]),
                    quads,
                );
            }
        }
    }

    /// Rain and snow (`WeatherEffectRenderer`), light: columns within 5 blocks (vanilla's Fast
    /// graphics; the PC takes up to 15), each cut at every repeat of its texture
    /// (`weather::tile`) and scrolled on the CPU (`Parameters::column`, vanilla's offsets), which
    /// the PC's weather shader does instead. Drawn with the entities: alpha-tested, so the
    /// streaks are solid where the texture is, at most [`VITA_WEATHER_QUADS`].
    fn vita_weather(
        &mut self,
        camera: glam::DVec3,
        alpha: f64,
        quads: &mut Vec<horizon_client::lean_terrain::LeanVertex>,
    ) {
        use horizon_client::weather;
        let (intensity, _) = self.view_weather(alpha as f32);
        if intensity <= 0.0 {
            return;
        }
        let atlas = &self.gui.atlas;
        let (Some(rain), Some(snow)) = (
            atlas.sprites.get("environment/rain").copied(),
            atlas.sprites.get("environment/snow").copied(),
        ) else {
            return;
        };
        let (cx, cy, cz) = (
            camera.x.floor() as i32,
            camera.y.floor() as i32,
            camera.z.floor() as i32,
        );
        let radius = self.settings.weather_radius.clamp(0, 5);
        let eye = camera.to_array();
        let ticks = self.texture_clock() as i64;
        let limit = quads.len() + VITA_WEATHER_QUADS * 4;
        for z in cz.saturating_sub(radius)..=cz.saturating_add(radius) {
            for x in cx.saturating_sub(radius)..=cx.saturating_add(radius) {
                let top = self.rain_height(x, z);
                let y0 = cy.saturating_sub(radius).max(top);
                let y1 = cy.saturating_add(radius).max(top);
                if y1 == y0 {
                    continue;
                }
                let Some(is_snow) = self.precipitation(x, cy, z) else {
                    continue;
                };
                let light = self.world.light(x, top.max(cy), z);
                let coords = i32::from(light & 15) << 4 | i32::from(light >> 4) << 20;
                let column = self.weather_parameters.get(x, z).column(
                    is_snow,
                    ticks,
                    x,
                    y0,
                    y1,
                    z,
                    coords,
                    alpha as f32,
                );
                let quad = weather::column_quad(
                    &column,
                    eye,
                    if is_snow { 0.8 } else { 1.0 },
                    radius,
                    intensity,
                );
                let r = if is_snow { snow } else { rain };
                let lit = ((column.light_coords >> 20 & 15) * 16 + (column.light_coords >> 4 & 15))
                    as i16;
                weather::tile(&quad, |positions, uvs| {
                    if quads.len() >= limit {
                        return;
                    }
                    for (p, uv) in positions.iter().zip(uvs) {
                        let [x, y, z] = p.map(|c| {
                            (c * horizon_client::lean_terrain::POSITION_STEPS)
                                .round()
                                .clamp(-32767.0, 32767.0) as i16
                        });
                        let at = |lo: f32, hi: f32, t: f32| {
                            ((lo + (hi - lo) * t) * 65535.0).round().clamp(0.0, 65535.0) as u16
                        };
                        quads.push(horizon_client::lean_terrain::LeanVertex {
                            position: [x, y, z, lit],
                            uv: [at(r.u0, r.u1, uv[0]), at(r.v0, r.v1, uv[1])],
                            color: [255; 4],
                        });
                    }
                });
            }
        }
    }

    /// A sprite's place in the menu atlas (u0, v0, u1, v1), zero when it isn't there.
    fn sprite_rect(&self, name: &str) -> [f32; 4] {
        self.gui
            .atlas
            .sprites
            .get(name)
            .map_or([0.0; 4], |r| [r.u0, r.v0, r.u1, r.v1])
    }

    /// The entities and the first-person hand as the terrain's quads (`lean_terrain::entity_quads`):
    /// the world's, the End portals' faces, the additive quads, the boats' water patches, the
    /// hand's, then the breaking cracks' (`lean_terrain::crack_quads`, each listed with its
    /// section), each kind's start in [`VitaEntities`]. The geometry is the PC's
    /// (`entity_geometry`, the dragon's and the End's, `hand_geometry`), the block entities added
    /// by [`Game::vita_block_entities`].
    fn vita_entities(&mut self, camera: glam::DVec3) -> VitaEntities {
        let alpha = self.frame_world_partial_tick();
        let camera_alpha = self.clock.camera_fraction();
        let nether = self.dim == Dim::Nether;
        let mut vertices = std::mem::take(&mut self.entity_vertices);
        vertices.clear();
        // The glowing entities' copies (`mark_outline`), which the PC's `render_with` clears.
        self.glowing_vertices.get_mut().clear();
        let (mut vertices, ..) = horizon_client::spans::time("vita.entity_geometry", || {
            self.entity_geometry(camera, alpha, None, vertices)
        });
        // What the PC's frame adds after `entity_geometry`: the dragon (its eyes and death rays
        // additive), its fireballs, the End crystals and their beams, thrown eyes of ender. The
        // additive particles (resource packs' Polytone ones) join the dragon's light.
        let mut additive = self.particles.take_additive();
        horizon_client::spans::time("vita.dragon_end", || {
            self.dragon_geometry(camera, alpha, &mut vertices, &mut additive);
            self.dragon_fireball_geometry(camera, alpha, &mut vertices);
            self.end_geometry(camera, &mut vertices);
        });
        horizon_client::spans::time("vita.beams", || wrapped_beams(&mut vertices));
        let glint_frame = self.glint_frame;
        let world_glint = glint_vertices(&vertices, glint_frame);
        // The particles (ParticleEngine.extract), in the entities' form: at most
        // VITA_PARTICLE_QUADS of them, the first made.
        horizon_client::spans::time("vita.particles", || {
            let first = vertices.len();
            let fov = self.fov_degrees(alpha as f32, camera.to_array());
            self.client_particle_geometry(camera, alpha, fov, &mut vertices);
            // A particle at the eye (the player's own effect swirls spawn in its body) filled the
            // screen with one flat colour: those within reach of the near plane go.
            let mut kept = first;
            for q in (first..vertices.len()).step_by(4) {
                let centre = vertices[q..q + 4]
                    .iter()
                    .fold(glam::Vec3::ZERO, |sum, v| sum + glam::Vec3::from(v.pos))
                    * 0.25;
                if centre.length_squared() >= VITA_PARTICLE_NEAR * VITA_PARTICLE_NEAR {
                    vertices.copy_within(q..q + 4, kept);
                    kept += 4;
                }
            }
            vertices.truncate(kept);
            vertices.truncate(first + (vertices.len() - first).min(VITA_PARTICLE_QUADS * 4));
        });
        horizon_client::spans::time("vita.block_entities", || {
            self.vita_block_entities(camera, alpha, &mut vertices)
        });
        // Entity Limit: the nearest quads, as many as the entity stream has room for beside the
        // hand, glint, weather and cracks. Past it the stream took none, and the frame had spent
        // half a second building and converting what it then threw away.
        if self.settings.horizon.entity_limit {
            horizon_client::spans::time("vita.entity_limit", || {
                keep_nearest_quads(&mut vertices, VITA_ENTITY_VERTEX_BUDGET)
            });
        }
        let mut quads = Vec::with_capacity(vertices.len());
        let (mut masks, mut portals, mut adds, mut bodies, mut translucent) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        horizon_client::spans::time("vita.entity_quads", || {
            horizon_client::lean_terrain::entity_quads_and_masks(
                &vertices,
                nether,
                &mut horizon_client::lean_terrain::EntitySplit {
                    opaque: &mut quads,
                    masks: &mut masks,
                    portals: &mut portals,
                    bodies: Some(&mut bodies),
                    translucent: Some(&mut translucent),
                },
            );
            // The death rays are untextured: the white texel under their colour.
            let white = self.gui.atlas.white_uv();
            for quad in additive.chunks_exact_mut(4) {
                if quad.iter().all(|v| v.uv == [0.0; 2]) {
                    for v in quad {
                        v.uv = white;
                    }
                }
            }
            horizon_client::lean_terrain::entity_quads(&additive, nether, &mut adds);
        });
        horizon_client::spans::time("vita.moving_blocks", || {
            self.vita_moving_blocks(camera, alpha, &mut quads)
        });
        horizon_client::spans::time("vita.weather", || {
            self.vita_weather(camera, alpha, &mut quads)
        });
        // The outline around the block looked at, in vanilla's near-black.
        let (edges, _) = self.block_outline_edges(alpha);
        if !edges.is_empty() {
            let relative: Vec<[f32; 6]> = edges
                .iter()
                .map(|e| std::array::from_fn(|i| (e[i] - camera[i % 3]) as f32))
                .collect();
            let uv = self
                .gui
                .atlas
                .white_uv()
                .map(|v| (v * 65535.0).round().clamp(0.0, 65535.0) as u16);
            horizon_client::lean_terrain::line_quads(&relative, uv, [20, 20, 20, 255], &mut quads);
        }
        // Fishing lines (`FishingHookRenderer`'s `lines` segments): the PC draws them with its line
        // renderer, which the Vita has none of; here as strips, as the outline. The size is the
        // Vita's screen, which places the rod's end in first person.
        let lines = self.fishing_line(alpha, [960, 544]);
        if !lines.is_empty() {
            let uv = self
                .gui
                .atlas
                .white_uv()
                .map(|v| (v * 65535.0).round().clamp(0.0, 65535.0) as u16);
            for line in lines {
                let edge: [f32; 6] = std::array::from_fn(|i| {
                    let p = if i < 3 {
                        line.start[i]
                    } else {
                        line.end[i - 3]
                    };
                    (p - camera[i % 3]) as f32
                });
                let [b, g, r, a] = line.color.to_le_bytes();
                horizon_client::lean_terrain::line_quads(&[edge], uv, [r, g, b, a], &mut quads);
            }
        }
        ENTITY_VERTICES.set(ENTITY_VERTICES.get().max(vertices.len()));
        vertices.clear();
        self.entity_vertices = vertices;
        let portal_start = quads.len();
        quads.extend(portals);
        let bodies_start = quads.len();
        quads.extend(bodies);
        let translucent_start = quads.len();
        quads.extend(translucent);
        let additive_start = quads.len();
        quads.extend(adds);
        let glint_start = quads.len();
        horizon_client::lean_terrain::entity_quads(&world_glint, nether, &mut quads);
        let mask_start = quads.len();
        quads.extend(masks);
        let hand_start = quads.len();
        let mut hand_glint = Vec::new();
        if !self.scoping() {
            let (hand, _) =
                horizon_client::spans::time("vita.hand", || self.hand_geometry(camera_alpha));
            horizon_client::lean_terrain::entity_quads(&hand, nether, &mut quads);
            hand_glint = glint_vertices(&hand, glint_frame);
        }
        let hand_glint_start = quads.len();
        horizon_client::lean_terrain::entity_quads(&hand_glint, nether, &mut quads);
        // The glowing entities' silhouettes in their team colours, for the outline.
        let outline_start = quads.len();
        let glowing = std::mem::take(self.glowing_vertices.get_mut());
        horizon_client::lean_terrain::entity_quads(&glowing, nether, &mut quads);
        let crack_start = quads.len();
        let mut cracks = Vec::new();
        let cracking = self.cracks(camera);
        if !cracking.is_empty()
            && let Some(models) = horizon_client::lean_terrain::current()
        {
            for (pos, sprite) in cracking {
                let state = self.world.block(pos[0], pos[1], pos[2]).0;
                let section = pos.map(|v| v.div_euclid(16) * 16);
                let local = [0, 1, 2].map(|i| pos[i] - section[i]);
                let first = quads.len() / 4;
                horizon_client::lean_terrain::crack_quads(
                    &models,
                    state,
                    local,
                    sprite.solid,
                    &mut quads,
                );
                cracks.push(horizon_client::vita_terrain::CrackDraw {
                    quads: first as u32..(quads.len() / 4) as u32,
                    section,
                });
            }
        }
        VitaEntities {
            quads,
            portal_start,
            bodies_start,
            translucent_start,
            additive_start,
            glint_start,
            mask_start,
            hand_start,
            hand_glint_start,
            glint_strength: glint_frame.alpha,
            outline_start,
            crack_start,
            cracks,
        }
    }

    /// The camera's world position, projection times view (column-major, GL clip space as
    /// `horizon_vita_gxm` sets its viewport), the hand's, the render distance and the sky
    /// darkening: what `render_frame` works out on the PC, kept to what the Vita draws with.
    fn vita_camera(&mut self, size: [u32; 2]) -> Option<VitaCamera> {
        // The camera key (SELECT) asks for the next view; `render_with` applies it on the PC.
        self.apply_requested_camera_type();
        let partial = self.clock.camera_fraction() as f32;
        let (camera, yaw, pitch) = self.camera_view(partial)?;
        // The listener follows the camera, as the PC's frame sets it (`render_with`): without
        // it the world's sounds were heard from the origin, too far to hear any.
        self.audio
            .set_listener([camera.x, camera.y, camera.z], yaw, pitch);
        let fov = self.fov_degrees(partial, camera.to_array());
        let radius = self.terrain_distance();
        // Far terrain's tiles reach past the render distance: the far plane follows them.
        let far = (radius.max(self.vita_far_distance()) * 16 + 32) as f32;
        let aspect = size[0] as f32 / size[1].max(1) as f32;
        let projection = glam::Mat4::perspective_rh_gl(fov.to_radians(), aspect, 0.05, far);
        let effects = fov::camera_effects_enabled(false, self.studio.flying());
        let bob = if effects {
            self.bob_matrix(partial)
        } else {
            glam::Mat4::IDENTITY
        };
        // Nausea's and a nether portal's spin (`GameRenderer.renderLevel`): the world turns and
        // stretches with it, the hand keeps `bob` alone, as on the PC.
        let spin = if effects {
            self.spinning_matrix(partial)
        } else {
            glam::Mat4::IDENTITY
        };
        let view = horizon_client::camera::view_matrix(yaw, pitch);
        // The frustum the entity culling (`sight`), shadows and names cull with, which the PC
        // renderer sets: without it every entity in range was built, those behind the camera
        // too. GL's clip depth (-w to w) moved to 0 to w, as the planes expect.
        let to_unit_depth = glam::Mat4::from_cols(
            glam::Vec4::X,
            glam::Vec4::Y,
            glam::Vec4::new(0.0, 0.0, 0.5, 0.0),
            glam::Vec4::new(0.0, 0.0, 0.5, 1.0),
        );
        self.view_frustum = Some(horizon_client::gfx::JoinedFrusta::from_view_projection(
            to_unit_depth * projection * bob * spin * view,
        ));
        // GameRenderer.renderItemInHand: the hand's own field of view, under `bob` alone, over a
        // cleared depth. One scene can't clear its depth, so the hand's depth is pressed into
        // the front hundredth of the range, which no terrain past the near plane reaches.
        let hud_fov = self.hud_fov_degrees(partial, camera.to_array());
        let hand_projection =
            glam::Mat4::perspective_rh_gl(hud_fov.to_radians(), aspect, 0.05, far);
        let squeeze = 0.01;
        let front = glam::Mat4::from_cols(
            glam::Vec4::X,
            glam::Vec4::Y,
            glam::Vec4::new(0.0, 0.0, squeeze, 0.0),
            glam::Vec4::new(0.0, 0.0, squeeze - 1.0, 1.0),
        );
        Some(VitaCamera {
            camera: camera.to_array(),
            view_projection: (projection * bob * spin * view).to_cols_array(),
            hand_matrix: (front * hand_projection * bob * view).to_cols_array(),
            radius,
            sky_darken: self.sky_darken() as f32,
        })
    }
}

/// Entity Limit: the most world entity vertices a frame converts and draws, out of the entity
/// stream's 32,768 (`vita_hud`'s 512 KiB), the rest left to the particles' share, the hand, its
/// glint, the weather, the block outline and the cracks.
const VITA_ENTITY_VERTEX_BUDGET: usize = 24_576;
/// Entity Limit: the most block entities (signs, heads, banners, chests…) drawn, the nearest.
const VITA_BLOCK_ENTITY_LIMIT: usize = 96;

/// Keeps the `budget / 4` quads of `vertices` (four camera-relative vertices each) nearest the
/// camera, in their order; all of them when they fit.
fn keep_nearest_quads(vertices: &mut Vec<horizon_client::mesher::Vertex>, budget: usize) {
    let quads = vertices.len() / 4;
    let keep = budget / 4;
    if quads <= keep {
        return;
    }
    let distance = |q: usize| {
        vertices[q * 4..q * 4 + 4]
            .iter()
            .fold(glam::Vec3::ZERO, |sum, v| sum + glam::Vec3::from(v.pos))
            .length_squared()
    };
    let mut distances: Vec<f32> = (0..quads).map(distance).collect();
    // The `keep`th nearest distance: quads up to it stay (ties past `keep` go).
    let mut sorted = distances.clone();
    let (_, &mut limit, _) = sorted.select_nth_unstable_by(keep - 1, f32::total_cmp);
    let mut kept = 0;
    for q in 0..quads {
        if kept < keep && distances[q] <= limit {
            vertices.copy_within(q * 4..q * 4 + 4, kept * 4);
            kept += 1;
        }
    }
    vertices.truncate(kept * 4);
    distances.clear();
}

/// Far tiles uploaded a frame at most (each up to tens of kilobytes).
const VITA_FAR_TILES_PER_FRAME: usize = 4;

/// How far from the camera, in blocks, a beam is cut off ([`wrapped_beams`]): within the
/// entity quads' reach (`lean_terrain`'s 127).
const BEAM_REACH: f32 = 120.0;
/// The most pieces a beam quad is cut into: past that, each piece shows the texture once over
/// several of its repeats.
const BEAM_PIECES: f32 = 128.0;

/// Beam quads (layer 6: beacon and End gateway beams, an End crystal's healing beam) in a form
/// the PS Vita's entity shader draws. The PC's shader repeats the sprite along the beam, its
/// rows carried in the light bytes, and the beam runs 2,048 blocks up, past what the Vita's
/// vertices reach: the quads were thrown away. Here each is cut to [`BEAM_REACH`] along its
/// long edges (vertex 0 to 1, 3 to 2) and into pieces at the texture's repeats, each mapped
/// into the sprite's place in the atlas, positions and colours interpolated, lit full.
fn wrapped_beams(vertices: &mut Vec<horizon_client::mesher::Vertex>) {
    if !vertices.chunks_exact(4).any(|q| q[0].layer & 0xffff == 6) {
        return;
    }
    type V = horizon_client::mesher::Vertex;
    let along = |a: &V, b: &V, t: f32| -> V {
        let pos = std::array::from_fn(|i| a.pos[i] + (b.pos[i] - a.pos[i]) * t);
        let [ca, cb] = [a.color, b.color].map(u32::to_le_bytes);
        let color = u32::from_le_bytes(std::array::from_fn(|i| {
            (f32::from(ca[i]) + (f32::from(cb[i]) - f32::from(ca[i])) * t).round() as u8
        }));
        V {
            pos,
            uv: [a.uv[0], a.uv[1] + (b.uv[1] - a.uv[1]) * t],
            color,
            ..*a
        }
    };
    let mut out = Vec::with_capacity(vertices.len());
    for q in vertices.chunks_exact(4) {
        if q[0].layer & 0xffff != 6 {
            out.extend_from_slice(q);
            continue;
        }
        let row = (q[0].light & 0xffff) as f32 / 65535.0;
        let rows = (q[0].light >> 16) as f32 / 65535.0;
        // The part of both long edges inside the reach.
        let (mut t0, mut t1) = (0.0f32, 1.0f32);
        for (a, b) in [(&q[0], &q[1]), (&q[3], &q[2])] {
            for i in 0..3 {
                let (from, d) = (a.pos[i], b.pos[i] - a.pos[i]);
                if d.abs() < 1e-6 {
                    if from.abs() > BEAM_REACH {
                        t1 = -1.0;
                    }
                    continue;
                }
                let (ta, tb) = ((-BEAM_REACH - from) / d, (BEAM_REACH - from) / d);
                t0 = t0.max(ta.min(tb));
                t1 = t1.min(ta.max(tb));
            }
        }
        if t0 >= t1 {
            continue;
        }
        let (va, vb) = (q[0].uv[1], q[1].uv[1]);
        let v_at = |t: f32| va + (vb - va) * t;
        let t_at = |v: f32| {
            if (vb - va).abs() < 1e-6 {
                0.0
            } else {
                (v - va) / (vb - va)
            }
        };
        let (lo, hi) = {
            let (a, b) = (v_at(t0), v_at(t1));
            (a.min(b), a.max(b))
        };
        // Repeats per piece: one, or more when the beam has more than BEAM_PIECES.
        let group = ((hi - lo) / BEAM_PIECES).ceil().max(1.0);
        let mut start = lo;
        loop {
            let cell = (start / group).floor();
            let end = ((cell + 1.0) * group).min(hi);
            let (ts, te) = if (vb - va).abs() < 1e-6 {
                (t0, t1)
            } else {
                let (a, b) = (t_at(start), t_at(end));
                (a.min(b), a.max(b))
            };
            let sprite_v = |v: f32| row + ((v - cell * group) / group).clamp(0.0, 1.0) * rows;
            let piece = [
                along(&q[0], &q[1], ts),
                along(&q[0], &q[1], te),
                along(&q[3], &q[2], te),
                along(&q[3], &q[2], ts),
            ];
            out.extend(piece.into_iter().map(|mut v| {
                v.uv[1] = sprite_v(v.uv[1]);
                v.light = 0xf0 | 0xf0 << 8;
                v.layer &= !0xffff;
                v
            }));
            if end >= hi || (vb - va).abs() < 1e-6 {
                break;
            }
            start = end;
        }
    }
    *vertices = out;
}

/// The glint quads over `vertices`' enchanted items and armour (overlays 7, 8 and 33: their
/// glint coordinates already scrolled; `ARMOR_GLINT`: the model's, scrolled here by
/// `ARMOR_ENTITY_GLINT_TEXTURING`), as `preview_glint_quads` picks them for the GUI. Each copy
/// carries its glint coordinates as its UV, moved to start within the first repeat and a
/// quarter of them, so they fit the Vita's 16-bit UVs (`glint_f` repeats them), lit full.
fn glint_vertices(
    vertices: &[horizon_client::mesher::Vertex],
    frame: horizon_client::item_render::GlintFrame,
) -> Vec<horizon_client::mesher::Vertex> {
    let Some(armor) = frame.glint(0.16) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for q in vertices.chunks_exact(4) {
        let is_armor = match q[0].layer & 0xffff {
            horizon_client::mobs::render::ARMOR_GLINT => true,
            7 | 8 | horizon_client::gfx::TRANSLUCENT_GLINT_ITEM_OVERLAY => false,
            _ => continue,
        };
        let g: [[f32; 2]; 4] = std::array::from_fn(|i| {
            if is_armor {
                armor.uv(q[i].glint_uv)
            } else {
                q[i].glint_uv
            }
        });
        let base = [0, 1].map(|k| g.iter().map(|v| v[k]).fold(f32::INFINITY, f32::min).floor());
        out.extend((0..4).map(|i| horizon_client::mesher::Vertex {
            uv: [0, 1].map(|k| ((g[i][k] - base[k]) / 4.0).clamp(0.0, 1.0)),
            color: 0xFFFF_FFFF,
            light: 0xf0 | 0xf0 << 8,
            layer: 0,
            normal: [0; 4],
            ..q[i]
        }));
    }
    out
}

/// The frame's entity quads (`Game::vita_entities`) and where each kind begins in them.
struct VitaEntities {
    quads: Vec<horizon_client::lean_terrain::LeanVertex>,
    portal_start: usize,
    bodies_start: usize,
    translucent_start: usize,
    additive_start: usize,
    glint_start: usize,
    mask_start: usize,
    hand_start: usize,
    hand_glint_start: usize,
    glint_strength: f32,
    outline_start: usize,
    crack_start: usize,
    cracks: Vec<horizon_client::vita_terrain::CrackDraw>,
}

/// What `vita_camera` works out for a frame.
struct VitaCamera {
    camera: [f64; 3],
    view_projection: [f32; 16],
    hand_matrix: [f32; 16],
    radius: i32,
    sky_darken: f32,
}

thread_local! {
    /// The most entity vertices a frame built since the last "Vita frame" line.
    static ENTITY_VERTICES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The render thread's spans over the last 5 s, by name: total, slowest frame's, depth.
#[derive(Default)]
struct SpanWindow {
    started: Option<Instant>,
    frames: u32,
    spans: Vec<(&'static str, f32, f32, u8)>,
}

thread_local! {
    static SPAN_WINDOW: std::cell::RefCell<SpanWindow> = std::cell::RefCell::default();
}

/// Adds one frame's spans (`spans::take_raw`) to the window, and every 5 s logs "Vita frame":
/// what the frames spent their time in, the slowest names first, each as its average per frame
/// and its slowest frame (`update_world 4.1/38.0`), the spans inside others indented by a `>`.
pub(super) fn add_frame_spans(frame: &[horizon_client::spans::Span]) {
    add_spans("Vita frame", frame);
}

/// [`add_frame_spans`] for any thread's spans (each thread keeps its own window), logged as
/// `label`: the server thread's ticks ("Vita server").
pub(super) fn add_spans(label: &str, frame: &[horizon_client::spans::Span]) {
    SPAN_WINDOW.with(|window| {
        let mut window = window.borrow_mut();
        let now = Instant::now();
        let started = *window.started.get_or_insert(now);
        window.frames += 1;
        let mut this_frame: Vec<(&'static str, f32, u8)> = Vec::new();
        for span in frame {
            match this_frame.iter_mut().find(|s| s.0 == span.name) {
                Some(s) => s.1 += span.ms,
                None => this_frame.push((span.name, span.ms, span.depth)),
            }
        }
        for (name, ms, depth) in this_frame {
            match window.spans.iter_mut().find(|s| s.0 == name) {
                Some(s) => {
                    s.1 += ms;
                    s.2 = s.2.max(ms);
                }
                None => window.spans.push((name, ms, ms, depth)),
            }
        }
        if now.duration_since(started).as_secs() < 5 {
            return;
        }
        let frames = window.frames.max(1) as f32;
        let mut spans = std::mem::take(&mut window.spans);
        spans.sort_by(|a, b| b.1.total_cmp(&a.1));
        let line: Vec<String> = spans
            .iter()
            .filter(|s| s.1 / frames >= 0.2)
            .take(16)
            .map(|(name, total, max, depth)| {
                format!(
                    "{}{name} {:.1}/{:.0}",
                    ">".repeat(usize::from(*depth)),
                    total / frames,
                    max
                )
            })
            .collect();
        let vertices = ENTITY_VERTICES.replace(0);
        log::info!(
            "{label}: {} frames{}, ms per frame/slowest: {}",
            window.frames,
            if vertices > 0 {
                format!(" (up to {vertices} entity vertices)")
            } else {
                String::new()
            },
            line.join(", ")
        );
        if label == "Vita frame" {
            let plays: Vec<String> = horizon_client::sound_engine::PLAY_RESULTS
                .iter()
                .map(|n| n.load(std::sync::atomic::Ordering::Relaxed).to_string())
                .collect();
            log::info!(
                "Vita sound plays (started, not started at 1..9, queued, not live): {}",
                plays.join(" ")
            );
        }
        *window = SpanWindow::default();
    });
}
