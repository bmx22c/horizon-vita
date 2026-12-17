# Horizon on the PS Vita

**Players:** setting it up is in [SETUP.md](SETUP.md); what works and what doesn't is in
[STATUS.md](STATUS.md). This page is the port's development log, oldest first.

Work in progress. [Verified on hardware](#verified-on-hardware) lists the first console checks; later
entries say whether each change was seen on the console.

## Targets

| | Target | How |
|---|---|---|
| Frame rate | **30 FPS, locked** (chosen 2026-11-25) | 33.3 ms per frame; flip every second vertical blank |
| CPU | 500 MHz, 4 cores | The player overclocks the Vita themself; CapUnlocker opens the 4th core |
| GPU | 222 MHz | Overclocked by the player |
| RAM | under 381 MiB | DMR grows the main budget by 125 MiB |
| VMEM | under 112 MiB | CDRAM |
| Audio | under 1 ms per frame | |

Overclocking adds heat and may shorten the console's life.

## Approach

- **Engine crates:** Horizon's *portable crates* (`horizon-core`, `horizon-world`, `horizon-protocol`,
  `horizon-items`, `horizon-command`, `horizon-client-core`, `horizon-assets`, `horizon-threads`,
  `horizon-guest-stack`, `horizon-java-properties`) build for `armv7-sony-vita-newlibeabihf` as they are,
  with the changes listed below.
- **Rendering:** a new native **sceGxm** renderer. vkvita and vitaGL can't run Horizon's WGSL shaders,
  which use array textures, unsigned integers, bit casts and RGBA16F targets.
- **Route: full single player on the console** (chosen 2026-11-25). The gameplay code still lives in
  the desktop client (`horizon-client`). Rather than rewrite it, the Vita build compiles the whole client and
  ports the *platform libraries* under it:
  - **winit:** a Vita backend (`third_party/winit/src/platform_impl/vita/`, patched in the root `Cargo.toml`).
    The window is the 960 x 544 screen.
  - **wgpu:** compiles with no backend active on the Vita. The desktop renderer stays in the build but never
    opens a device; the Vita draws through its own sceGxm renderer.
  - **horizon-hdr:** reports "no Vulkan" on the Vita, as macOS does.
  - **xxhash-rust:** vendored (`third_party/xxhash-rust`). Its NEON path named AArch64 types, so 32-bit ARM
    now takes the portable path.
  - **cap-std / cap-fs-ext:** stand-ins in `vita/shims/`. cap-std confines files to their folder with the
    `*at` calls, which the Vita's newlib lacks. On the Vita a folder is its path, and every path given to it
    is resolved inside that folder: `..` may not climb above it, and absolute paths and drive names
    (`ux0:`) are refused. That is as tight as cap-std on the Vita, whose exFAT storage has no symlinks.
    Tested on the PC (`cargo test -p horizon-vita-cap-std`).
  - **rustix:** vendored (`third_party/rustix`). It declares `dirfd`, which the Vita's newlib has but
    libc's bindings don't.
  - **fs4:** a stand-in. Disk space reads as "unsupported" (callers treat that as unknown). The memory card's
    real free space, through `sceIoDevctl`, is still to do.
  - **Native code mods** (`horizon-mod-package`'s `runtime-process`) are off on the Vita. They run in
    child processes, which the Vita can't start. Content mods (`.hmod`) are unaffected.
  - **Horizon's own code:** six small `target_os = "vita"` branches, each next to an existing Android or
    non-Unix path:
    - the clipboard is in-game only, as on Android;
    - the thread CPU clock;
    - the open-file limit;
    - the mod output capture;
    - the export encoder process;
    - publishing an export (check, then rename).
  - **Next, to replace platform services:** gilrs (SceCtrl buttons and sticks into Horizon's controller layer),
    cpal (SceAudio) and the clipboard.

### Engine changes for the Vita

- `horizon-threads`: mimalloc needs `mmap`, which newlib lacks. On the Vita, the stand-ins in `vita/shims/`
  send allocations to the system heap, which takes one lock per call; measure allocation-heavy work on the
  console.
- `horizon-threads/src/work.rs`: the Fibonacci-hash constant now fits a 32-bit `usize`.
- `horizon-world`: the descriptor-relative mod settings snapshot (rustix) is skipped on the Vita and falls back
  to the "unsupported" path that other systems without it already use.
- `horizon-protocol`: the Vita's sockets have no keepalive interval or retry count.
- `horizon-mod-surface`: child-process resource limits are skipped (the Vita runs no child processes).
- `horizon-guest-stack`: on the Vita a thread's stack is committed memory, not a reservation, and no
  wasm guests run there. So the guest room is 0 and each thread gets 2 MiB of host headroom (Rust's
  default). The main thread gets 8 MiB through `sceUserMainThreadStackSize`. Before this change, every
  worker, network and loading thread would have asked for 136 MiB. Whether 2 MiB is enough for Horizon's
  deepest code paths is still to confirm on the console.
- `horizon-mod-wasm`: **wasm mods are refused by name on the Vita** ("it has no wasm runtime"). wasmtime has
  no code generator for 32-bit ARM, and its runtime needs `mmap`, `mprotect` and signal traps.
- `horizon-mod-host`: the Vita's std can't name the running executable (`current_exe` always fails, which
  ended start-up). A Vita app's executable is always `app0:eboot.bin`.
- `horizon-threads/src/vita_posix.rs`: `symlink`, `readlink` and `fchown`, which the Vita's std calls but
  its newlib lacks, fail with `ENOSYS`, as on a system without them.
- `third_party/ring`: ring's 32-bit ARM assembly is now built for the Vita, as it is for the 3DS. It is the
  cryptography behind HTTPS.

## Renderer (`vita/gxm`, `horizon-vita-gxm`)

Native sceGxm, built in stages. The PC renderer (wgpu, 141,000 lines) stays in the build but never
opens a device on the Vita.

| Stage | What | State |
|---|---|---|
| R1 | Foundation: GXM start-up, triple-buffered display locked to 30 FPS (2 vertical blanks), VMEM heap with peak reporting, Cg shaders compiled on the console and cached, pipelines, textures, frame stats tagged [CPU-bound]/[GPU-bound] | **runs on hardware**: 30 FPS held, 10.8 MiB VMEM |
| R2 | Into the game: the overlay (`horizon-client-render/src/vita_hud.rs`) draws the same `HudBatch` and `HudAtlas` the wgpu renderer does. Screens wired: "no resources" (`game/runtime/no_resources.rs`), the loading screen and the title menu (`game/runtime/loading_screen.rs`, `Loading::vita`). The game is loaded but not handed over (`ready_for_handoff` is false on the Vita) until the world renderer exists | **started**: builds and links; not run on hardware. The title screen and the in-game HUD still need the same wiring where the game creates its renderer |
| R3 | Terrain: Horizon's chunk meshes in a compact Vita vertex format (16-bit positions and UVs, 8-bit light), section buffers in VMEM, CPU frustum culling, opaque / cut-out / translucent passes | **first version written** (2026-12-01), not run on hardware. The full model tables don't fit (34 MB baked models, 16 MB face visibility, 20 MB sprites against 40 MiB left in a world), so the load bakes the models as the PC does and keeps a lean form (`horizon-client-render/src/lean_terrain.rs`: each state's quads, shared between states, 32 bytes a quad) and drops the rest. Sections are meshed on two worker threads into 16-byte vertices (position and light in four `s16`, atlas UV in two `u16`, RGBA), uploaded to VMEM nearest first while 4 MiB stays free, culled against the frustum on the CPU, drawn opaque, cut-out, then translucent far to near (`vita_terrain.rs`). Block textures come from the HUD atlas already in VMEM (no mipmaps yet). Flat lighting with vanilla's lightmap curve and the sky darkening; linear fog to the sky colour. Not yet: smooth lighting, biome colours (the plains' stand in), random model variants, animated textures, sloped flowing fluids, back-face culling |
| R4 | Entities, particles, sky, clouds, fog | **entities and the hand started** (2026-12-01): see below |

### Debugging in Vita3K

Vita3K runs the game as the console does, with two differences that matter: its CPU is far faster (a
world opens in about 3 minutes against 10), and DMR grants the whole 125 MiB, so the arena is 309 MiB
against the console's 243. A run that fits in Vita3K may not fit on the console.

- **Arguments:** the Vita starts applications without a command line, and Rust's std reads none
  there. The lines of `ux0:data/horizon/args.txt`, one argument each, are the game's arguments
  (`entry::prepare`): `--world`, `Claude Test`, `--creative` opens that world at once (the Vita's
  loading screen hands over to it, `ready_for_handoff`).
- **Control commands:** with the folder `ux0:data/horizon/ctl` present, each line appended to
  `ctl/commands.txt` runs as a `horizon-ctl` line and its answer goes to `ctl/answers.txt`
  (`game/runtime/vita_control.rs`): `state`, `pad stick left 0 1`, `memory` (with `--features
  alloc-census`, the heap by tag). Vita3K keeps `ux0:` in `~/.local/share/Vita3K/Vita3K/ux0`.
- **Running it:** `binfmt-bypass Vita3K-x86_64.AppImage --frontend sdl -r HZNV00002` (AppImageLauncher
  otherwise stops at its integration dialog) with `SDL_VIDEODRIVER=x11`, so `import -window` can take
  screenshots. Installing a build is copying its `eboot.bin` into `ux0/app/HZNV00002/`.

**Findings (2026-12-01):** terrain draws (196 sections, 9 MiB of VMEM), 30 FPS held with 3 to 4 ms of
work; the virtual pad walks the player. A new creative world settles its spawn at 239 MiB of arena
at render distance 4. The census at spawn (226 MB tagged): `server.open_world` 31.8, `rest.recipes`
13.8, `rest.items` 13.1, `world.preload` 12.2, `Structure mobs` 12.1, `Worldgen loader` 11.5. Chunk
data is small (client 5.3, server 10.5, generating 3.0 MB). `Structure mobs` is a second copy of the
mob types, enchantments, item tags, biome tags and spawn registries the game already holds
(`vanillagen/structure_mobs.rs`): sharing them would save 12 MB everywhere (17 on the PC). The census
build itself runs out at 276 MiB a minute after spawn: its own bookkeeping, not the game's.

**Second session (2026-12-01, Vita3K):**

- **Structure mobs share the game's tables:** world generation's mob finalizer takes the game's mob
  types and items (and their enchantments) once the rest load is in, instead of reading copies
  (`StructureMobFinalizer::share_tables`, `game/world/world_loading.rs`). A reused world now settles
  its spawn at 205 MiB of arena.
- **Block changes redraw:** `World::set` and the light updates record the sections they touch in
  `World::changed_sections` on the Vita, which the frame hands to the terrain (`TerrainView::dirty`).
  `World::dirty_sections` could not serve: the streaming mesher clears it every update when it meshes
  nothing, as on the Vita. A section drawn already is meshed again even with VMEM full (it may take
  half the reserve while its old buffers wait to be freed), and a new atlas revision whose block
  sprites didn't move keeps the meshes (the creative screen's item pictures used to drop them all).
  Verified: breaking blocks with the trigger digs a hole the terrain draws as it goes.
- **Glass-like blocks** (`HalfTransparentBlock`) hide their faces against the same block.
- **Menus in a world** laid out, hit-tested and focused at the PC renderer's size, which the Vita
  doesn't have: a touch never moved the GUI pointer (`CursorMoved` needed a renderer) and clicks were
  worked out at 1280 x 720 while the screen drew 960 x 544. `Game::surface_size` is the drawable size
  on both (the Vita's from `vita_hud`), used wherever the game read `renderer.config`'s size for the
  GUI. Verified with the pad in Vita3K: the pause menu's focus walks every button, icons included,
  and ✕ and ○ act on the focused one. Touch is untested (Vita3K needs a real pointer for it).
- **Item icons** draw from the item model library, which the Vita kept empty (items loaded the
  server's way). The lean terrain's model parse now hands its item library on, and the client loads
  the drawn item tables with it: 0.7 s and about 6 MiB more. Block items show as 3D blocks in the
  hotbar and the inventories; items drawn by entity models (chests, beds) still lack their textures.
- **Placing and breaking** work in Vita3K with the pad (L2/R2, held: repeated) and the mouse path,
  and draw at once. Vita3K's L1/R1 keys (`Q`, `E`) come as `SCE_CTRL_L1`/`R1`, which were mapped to
  the bumpers (hotbar); they are use and attack now. The first press of each button logs its bit
  ("Vita pad: first press").
- **Entities and the hand** (R4's first part): mobs, players (the own one in third person: SELECT
  changes the camera), dropped items, orbs, falling blocks, TNT, paintings, frames, armour stands,
  boats, minecarts, projectiles, name tags, and the first-person arm and held items. The geometry is
  the PC's (`entity_geometry`, `hand_geometry`), turned into the terrain's 16-byte vertices on the CPU (`lean_terrain::entity_quads`:
  camera-relative positions, the light levels, vanilla's directional shade baked into the colour)
  and streamed into VMEM each frame (512 KiB a slot). They draw with the terrain's cut-out pipeline
  after its cut-out pass; the hand last, under its own field of view, its depth pressed into the
  front hundredth of the range in place of the depth clear vanilla does. The client parses
  `entity-models.json` once for the mob, player and item models (about 3 MB kept). The atlas takes
  `textures/entity` whole since 2026-12-07 (`hud::VITA_LEFT_OUT` is empty: armour layers, banner
  and shield patterns, the conduit, the End portal and the dragon are in). Since then also carried:
  armour, shadows and other translucent parts (their own alpha-blended range), the enchantment
  glint in the world, on the hand and on items in menus. The hurt and white flash tints ride in
  each vertex (`lean_terrain::overlay_bits`).
- **Loading (2026-12-01).** The console's last world opening from the menu took 622 s to spawn
  (`~/vita-tools/game-vpk/startup.log`): the loads 193 s, then two chains side by side, the world's
  worldgen data (about 300 s of JSON parsing) and the server's data sync (`sync.recipe_folder` 63 s,
  `registries` 32 s, `tags` 46 s, `network_recipes` 181 s, `advancements` 33 s).
  - **Folders from `horizon-data.bin` in a few reads:** `json_folder` read each file of a folder
    with its own read of the data file. The card answers each in tens of milliseconds, and the
    recipe folder is 2,000 files (`sync.recipe_folder` took 63 s on the console and 0.5 s in
    Vita3K). `PreparedFiles::read_folder` reads a folder's files, which lie together in name order,
    1 MiB of whole files at a time. Recipes, tags, advancements and loot tables go through it.
    Not yet measured on the console.
  - **Work beside the startup is slower, not faster.** In Vita3K a world named at launch
    (`--world`) preloads its worldgen data while the startup loads: the core load then ends at 55 s
    instead of 19 s, `core.collision` takes 38 s instead of 1.6, and the rest load 39 s instead of
    11. Starting the server's data sync early as well left the spawn time where it was (163 s)
    and raised the peak from 215 to 225 MiB. Neither is kept: a world picked in the menu starts
    loading once the startup is done.
- **Out of memory on the console after spawn (2026-12-01, 19:58 build):** the spawn settled at
  219 MiB of arena (627 s), then the arena refused small requests with 23 MiB nominally free, and
  the C heap filled with what spilled over: the arena's real ceiling is about 220 MiB. The item
  models, entity models and textures added that day cost about 14 MiB (205 MiB at spawn before).
  The atlas's compressed RAM copy is gone on the Vita (`HudAtlas::pack_pixels`): 4.4 MiB less to
  keep and a 15 MiB lower peak while loading. In Vita3K the spawn now settles at 209 MiB (214
  before), and a `--world` launch, which ran out at 273 MiB beside the world preload, gets through
  again. The margin to 220 is still thin; a census at spawn is the next step.
- **The allocator's lock was most of the loading time (2026-12-01).** Every allocation of every
  thread went through one `sceClibMspace` under one kernel mutex (`vita/shims/mimalloc`). Counted
  in the startup trace ("lock waits"): by a world's spawn in Vita3K, 30 million allocations had
  found the lock held and waited 413 s in all, in a load of 176 s. Each thread now keeps freed
  blocks of up to 1 KiB in a cache of its own (64 classes of 16 bytes, 4 KiB a class, filled and
  emptied 16 blocks under one lock; a pthread key's destructor returns it when the thread ends).
  The same world now spawns at 38.8 s in Vita3K (core load 15.6 s instead of 55, world preload
  17.5 s instead of 128, rest 6.2 s instead of 41), with 0.6 s of lock waits. Everything running
  side by side then made a new peak, 224 MiB, while the world opened beside the recipe sync; the
  Vita now opens the world once the server's data is read (`server.wait_sync`, 2.8 s there), and
  the peak is the spawn's 209 MiB. A port of mimalloc itself (its own arena in the DMR block)
  failed three ways on the Vita (page abandonment, a hang, newlib heap corruption from emulated
  thread-locals) and was dropped.
- **First console run with the caches (2026-12-01):** lock waits were only 4.7 s by then (Vita3K
  exaggerates the lock), but worldgen data took 19.6 s instead of 283 and `world.prepare` 83 s
  instead of 387. It then ran out at "200 of 242 MiB in use": the caches' 16-byte classes added
  8 bytes to half the small blocks. 8k + 4 bytes (tried next) ran out at the same 200 MiB: the
  console's mspace puts an 8-byte header on 8-byte chunks, so only multiples of 8 cost nothing
  (Vita3K's mspace is its own and showed neither). Small blocks are now asked for in multiples
  of 8, filled and drained 16 at a time; the trace's "heap" figure is the mspace's own count
  (`MallocStatsFast`, 0 in Vita3K) to check that on the console. Vita3K: spawn 43.8 s, 4 s of lock
  waits, peak 209 MiB.
- **Console, 2026-12-02 (00:47 build): spawn at 161 s** (627 before), `rest.items` 5.9 s,
  `network_recipes` 24 s. Then out of memory right after: the trace's "heap" (the mspace's own
  count, `MallocStatsFast`) was 239 MiB at spawn for 211 in use, the gap growing all through the
  load: the mspace's 8-byte header on every one of millions of small blocks. Small blocks
  (up to 1 KiB) now live on slab pages without headers: 16 KiB pages of one size each, carved
  from 272 KiB mspace blocks 16 at a time (one aligned block per page cost Vita3K the alignment
  again each time), a page's empty blocks reused by its size, an empty page back to its chunk
  and a free chunk back to the mspace. Vita3K: spawn 42.3 s, no invalid access; the saving
  itself only shows on the console's "heap".
- **`rest.items` 73 s on the console (2.8 s in Vita3K):** not the loot tables' cache key, which
  `stat`ed all 1,447 files on the card (now from the data file's index,
  `loot::load_resources::hash_files`): the next run took as long. The item load and the recipe
  sync now log their parts ("item load parts", "network recipes") to find it.
- **A launch's world loads as a menu pick on the Vita:** the `--world` preload parsed the worldgen
  data (about 120 MiB held for a while) beside the rest of the startup and ran the arena out
  whenever the two overlapped (272 MiB, at random points); it no longer runs there. Vita3K, same
  world: spawn at 47.7 s, peak 206 MiB (the spawn's), a teleport of 200 blocks fine.
- **Console, 2026-12-02 (01:04 build): spawn at 141 s,** then out of memory shortly after: 214.5
  MiB in use at spawn for 234.6 MiB of mspace (the slab saved 8 MiB of overhead), a 472 KiB
  request refused at 222 in use. Where the 141 s went: atlas 13.6 s, `core.block_facts` 18.2 s
  (parsing the 55.7 MB `gameplay-facts.json`), `rest.behaviours` 12.6 s, worldgen data 17 s,
  `network_recipes` 22.2 s, `server.open_world` 10 s. Changed after it:
  - **Snapshot keys by file stamps:** the behaviour and registry snapshots' key read and SHA-256'd
    84 MB of sources on every start (`level/data/cache.rs`, `paths_digest`); the Vita keys them by
    the files' names, lengths and modification times instead.
  - **No third read of `gameplay-facts.json`:** `network_recipes`' item catalog spent 21 s of its
    22 reading `facts.json` and `gameplay-facts.json` again for each block's item
    (`ingredient_defaults::block_items`); it now takes the map the rest load built from the block
    facts of the same folder.
  - **Slab chunks of 64 pages:** the alignment now costs one page in 65 instead of one in 17.
  - **The server shares the rest load's items and recipes** (Vita only, a world without pack
    files, mod conditions or mod registries; `stage_world_tables`): the second copy was most of
    `server.open_world`'s 31.8 MB in the census. The rest load applies the server's extra steps
    to its items (class tags, the enchantments' damage catalog).

  Vita3K, same world (01:28 build): spawn at 44 s with **180 MiB in use (210 before)**,
  `server.open_world` 1.3 s, the recipe sync's item catalog 5.2 s. `/give` with enchantments,
  `/recipe give @s *` (1,689 recipes), a block tag test and `/clear` of an item tag work; a
  teleport of 300 blocks loads fine.
- **Console, 2026-12-02 (01:28 build): no crash in a world.** Two left: Create New World from the
  title stayed on "Preparing for world creation..." for good, and creating a world after playing
  one ran out of memory. Changed after it:
  - **Create New World hands over to the game:** the Vita's title is the startup menu's until a
    world is picked, and only the game polls the preparing read (`poll_world_creation`). The
    preparing screen is now that pick (`Loading::ready_for_handoff`).
  - **"Vita memory" every 5 s** beside "Vita overlay": what the arena holds, the mspace's own count
    (0 in Vita3K), and the most it held since the line before, which the startup trace's steps
    miss.
  - **Generation gives its caches back after each chunk** (`streaming.rs`, `Jobs::run`), and the
    light scratch pool keeps one (`light.rs`, `kept_scratch`): a census at a new world's peak
    found 14.5 MiB of generator scratch and 6.1 of light scratch held across the workers, freed
    5 s after the burst. Vita3K, fresh launch, new world: **peak 224 MiB (232 before)**, then 217.
  - **Spill arena:** when the arena is full, a second one takes what main memory has free but 10
    MiB (`SPILL_KEEP_BYTES`). The console had 24 MiB free at spawn while the arena refused 472
    KiB.
  - Leaving a world leaks nothing: a census of a second world (after quitting another) totals
    219.5 MB against the first's 219.2; what the title keeps (worldgen data, live features, loot)
    the next world reuses.
- **Crosshair, cracks, hurt red, leaf litter (2026-12-02, Vita3K):**
  - **Crosshair:** the overlay's `Blend::Invert` runs draw through their own pipeline
    (`horizon_vita_gxm::Blend::Invert`, `hud_invert_f.cg`: alpha premultiplied instead of vanilla's
    discard).
  - **Breaking cracks:** `lean_terrain::crack_quads` lays the stage sprite over the block's lean
    model, at the terrain's own section-relative positions through `terrain_v.cg`, so the depths
    match with no bias; drawn after the cut-out pass with `Blend::Multiply` (`crack_f.cg`).
  - **Hurt red and white flash:** `entity_quads` puts the overlay's share and colour above the
    light in `w`; entities and the hand have their own pipeline (`entity_v.cg`, `entity_f.cg`).
  - **Leaf litter:** its up and down faces share a plane and fought with nothing culled. Opaque
    and cut-out terrain now cull back faces, as vanilla's does (translucent stays two-sided for
    water seen from below). Its tint is the plains' dry foliage (`0xA37546`), white before.
- **Console, 2026-12-02 (09:27 build): a second world froze.** The server thread panicked in
  `spawn region writer` ("No more processes", system free −1 MiB), then hung: the write count
  raised before the spawn never came down, so the shutdown save's flush waited for ever and the
  window never heard the server stop. Each thread's whole stack is main memory outside the arena,
  2 MiB by default; the console had 48 MiB of it after the arena, a world ran 23 threads, and the
  spill arena took most of what was left once the arena filled. Changed after it:
  - **Thread census:** `horizon_threads::vita_threads` (a spawn hook and a thread-local guard)
    logs "Vita threads" with every live thread by name when the set changes, and the startup
    trace counts them. Vita3K: 22 to 23 in a world, 14 back at the title; the 8 left over
    (network, chunk encoding and save compression pools, the two culling workers) are kept and
    reused by the next world, not leaked.
  - **Smaller stacks for light threads on the Vita** (`horizon_guest_stack::vita_stack`,
    `spawn_vita_sized`): 512 KiB for the log writer, perf gauges and the two culling workers;
    1 MiB for the network threads, chunk decoders and encoders, save compression, the region
    writer, ring search and the Vita meshers. A world's stacks go from about 46 to 25 MiB.
    Vita3K: a new world, a 3,000-block teleport, saves, leaving and a second new world all ran.
  - **A region writer that can't start** fails that save with an error and lowers the count
    again, so the server can shut down.
- **Console, 2026-12-02 (13:49 build): two worlds, two server visits, then a third world crashed**
  in `resource loader thread` (24 threads, system free −2 MiB). The spill had taken 7 MiB at
  13:02 and keeps it; the title ran 14 threads at 6 to 14 MiB free, and a world's start adds its
  server, loaders and network threads on top. Changed after it:
  - **Refused loader threads** (`resource_load::named_scope`) are tried again for 3 s as the
    burst's other loaders end, then the step runs where it is joined (`NamedJoin::Inline`).
  - **The power sampler** (`horizon-power`) runs on 256 KiB.
- **Gameplay performance (2026-12-02).** The console held 30 FPS standing still (10 to 27 ms of
  work), but walking into new terrain took 35 to 115 ms a frame and 30 to 53 ms a server tick.
  - **"Vita frame" and "Vita server"** every 5 s: the render thread's spans and the server
    tick's, by name, as average per frame/slowest (`vita_frame::add_spans`). Vita3K, about 3x
    the console's speed: a frame's work 7.5 ms, half of it entities (`vita.entities` 4 ms);
    a server tick 11 ms (mobs 4 to 7, natural spawning 1 to 2, block ticks 1.5 to 2.7).
  - **Thread priorities** (`horizon_threads::vita_priority`): every thread ran at the main
    thread's priority on the four cores, so a frame or a tick waited behind generation. Now
    `favour_current` (render, server, client network) takes 16 steps ahead of it, the job
    workers (`behind_server`) 16 behind, idle work (ring search) 32. The startup trace logs the
    first change of each kind: Vita3K took them (160 to 144, 176, 191).
  - **Entities culled to the view:** the PC renderer sets `view_frustum`; the Vita didn't, so
    every entity in range was built, those behind the camera too. `vita_camera` sets it
    (`JoinedFrusta::from_view_projection`).
  - **Entity lighting once per normal** in `lean_terrain::entity_quads`, not per vertex.
    Vita3K: `vita.entities` 0.6 to 1.6 ms, from 2.0 to 4.1.
- **Chunk generation (2026-12-02).** "Vita gen" every 5 s: the worker pool's jobs by kind (count,
  average and total thread CPU time, `job_stats`; the wall clock in Vita3K, which keeps no run
  clock) and the proto chunk's stages (`vanillagen::proto_stages`). `horizon_threads::thread_cpu`
  reads `SceKernelThreadInfo::runClocks` on the Vita. Vita3K, per proto chunk before: biomes 2 to
  4 ms, structures 1 to 2, noise 13 to 15, surface 12.5, carvers 4; decoration 8 to 15, light 4.
  - **The per-chunk release keeps the compiled surface rule** (`GeneratorWorker::release`):
    compiling it again cost every chunk about 3 ms of surface (12.5 with the release, 9.5
    without). The release's own cost is 0.1 ms; `horizon-ctl gen-release off|on` switches it.
  - **World generation built as one codegen unit** (the build command's `--config` lines):
    noise 12.4 to 13.5 ms. A proto chunk: about 33 ms, from 37.
  - What stays: the server finishes chunks to its radius + 1 (13 x 13 at render distance 4)
    and makes proto chunks to + 3 (17 x 17), as vanilla's chunk dependencies need.
- **Terrain that never drew, fluids, sound (2026-12-02, Vita3K):**
  - **VMEM 110 MiB** (`GpuConfig`, 96 if refused): the 4096 x 4096 menu atlas takes 64, and the
    terrain had under 10 left, so it stopped at about 300 sections. Now about 650.
  - **Nearest sections first:** with VMEM full, a new section nearer than the farthest drawn
    evicts it (`VitaTerrain::evict_beyond`) instead of waiting until the player moves away.
  - **Missing neighbours:** a column waits at most 3 s for a neighbour inside the render
    distance (the server sends a rounded area, so the square's corners never came), a missing
    column counts as solid (`lean_terrain::UNKNOWN`: no walls toward it), and a column is meshed
    again when a neighbour arrives.
  - **Fluids** as `LiquidBlockRenderer`: corner heights averaged with the neighbours, the
    flowing texture turned along `getFlow`, sides up to the corners. Seen working.
  - **Sound:** `horizon_threads::vita_audio::Port` (sceAudioOut, 48 kHz stereo) fed by a
    `horizon-audio` thread mixing with `audio::mix`; decoded cache 6 MiB, streamed sounds
    (music) skipped. The port opens, but no sound reaches the mixer yet: the engine counts
    sounds as heard while the mixer has no channel and the decoder thread never starts. Next:
    follow `Audio::play` to `MixerBackend::start`.
- **Load caches (2026-12-02).** The console's slowest load steps were decoding the 55.7 MB
  `gameplay-facts.json` (18.2 s, about 100 MiB held while it ran) and baking the lean terrain
  models (7 s), both the same at every start.
  - **Block facts** (`BlockFacts::load_with_projection_cached`, `blocks/fact_cache.rs`): the
    decoded facts kept in `block-facts.vita-cache` beside the prepared data (5.9 MB), valid while
    `gameplay-facts.json` and `block-behaviours.json` keep their size and time and the registry
    its length. Vita3K: 2.8 s to 0.3 s.
  - **Lean terrain models** (`LeanModels::to_cache`/`from_cache`): `lean-models.cache` in the
    resource cache folder (4.6 MB), keyed by the fingerprint of the models, block states and
    textures and the registry length. Vita3K: the 2.1 s bake skipped.
  - Vita3K, second start against first: core tables 6.0 s from 11.0, handed over at 15.1 s
    from 20.1. The first start after installing or copying new prepared data writes them.
  - Left: world entry is the worldgen data (14.5 s on the console) beside the server's data
    sync (tags, registries, network recipes, about 14 s).
- **Sound, menus, sky, lighting (2026-12-03, console report: no sound, slow generation).**
  - **Sound:** every sound stopped at the missing-file check. `SoundRegistry::load` lists each
    namespace's `sounds/` folder to drop sounds whose file is missing, and on the Vita a listing
    comes from `horizon-data.bin`'s index, which holds no `.ogg`: every sound counted as missing.
    The Vita now takes every sound in `sounds.json` as present (a missing one stays silent when
    its decode fails), and the decoder thread has the 1 MiB data stack. "Vita sound plays" every
    5 s counts the plays by where they stopped (`sound_engine::PLAY_RESULTS`: started, then
    `play_inner`'s `NotStarted` returns 1 to 9, queued for decoding, not live); a silent server's
    plays count as "not loaded".
  - **Final density in slabs (tried, removed):** the console's noise looked far slower than its
    other stages next to the PC, so the final density was sampled in cache-sized slabs (terrain
    byte-identical). The console, taking turns chunk by chunk, timed whole columns, 64- and
    128-block slabs the same (115 to 230 ms each, moving together): the gap was the workers'
    wall-clock time while preempted, not memory. Its CPU time is about 100 times the PC's, as
    the other stages'.
  - **Dirt background:** menus outside a world draw the old tiled dirt (`ui::dirt_background`:
    `block/dirt`, 32 GUI pixels a tile, at 25% brightness) instead of the see-through panorama
    overlay the Vita has no panorama behind; the title too.
  - **Sky** (`sky_v`/`sky_f`, `VitaTerrain`'s first draw): one screen quad, each pixel's view
    ray from the inverse view-projection: the fog colour at the horizon to the sky colour
    overhead, the sunrise fan on the sun's side, the square sun (30 at 100) and moon (20, no
    phases), stars from a hashed grid turning with the star angle, all hidden by rain. Colours
    from `Environment::sample` at the camera's biome (no Gaussian blend) and
    `FogRenderer.setupFog` (`frame_fog`), which also gives the terrain fog and the clear colour.
    The Nether and the End draw no sky, their fog colour only.
  - **Under water, lava, powder snow:** the same `frame_fog` gives their fog: water's biome blue
    (`water_fog_color`), its range from -8 to 96 blocks times the water vision, lava's orange.
  - **Smooth lighting** (`lean_terrain::Around`): each corner of a face toward a neighbour
    averages the light of the four blocks at it (`AmbientOcclusionRenderStorage`: the block it
    faces, the two beside the corner and the diagonal, a 0 taken as the centre's), and full
    blocks among them shade 0.2. The vertex's w now carries the four levels' sums (sky times
    64 plus block), quarter levels the terrain shader reads; glowing faces and faces inside
    the block stay flat. Always on (the Smooth Lighting option isn't read here yet).
  - **Preparing for world creation** names its step under the box
    (`generator::data::loading_step`: tags, biomes, carvers, features, structures, behaviours,
    terrain; `horizon.createWorld.preparing.*`).
- **Out of memory while exploring (2026-12-03, console).** The arena climbed from 216 to 238 of
  242 MiB over seven minutes of walking, then a chunk's 384 KB density buffer was refused. The
  generator's caches grow with every chunk generated and empty only when every worker is idle,
  which never happens while the player keeps moving: biomes (4,096 chunks, about 6 KB each, two
  generations), density lattices (1,024 chunks at up to 33 KB) and carver biomes (65,536). The
  Vita keeps 1,024, 128 and 8,192 (`biome_chunks::CACHE_LIMIT`, `LATTICE_CACHE_LIMIT`,
  `CARVER_CACHE_LIMIT`); a miss only computes the same values again. The decoded-sound cache,
  full for the first time once sound played, goes from 6 to 3 MiB.
- **World sounds and music (2026-12-03, console: only menu clicks heard).**
  - **Listener:** the mixer hears from `Audio::set_listener`, which the PC's frame sets
    (`render_with`) and the Vita's never did: the world's sounds played from the origin, too far
    to hear. `vita_camera` sets it from the camera. Vita3K had shown them starting (nine during a
    17-block walk) but can't tell what is heard.
  - **Music and records stream** (`stream_pieces`, `Channel::stream`): decoded on a "sound
    stream" thread 1.5 s at a time from the file on the card (`Resource::file_path`), at most
    three pieces alive (about 1.6 MB stereo). Each piece begins with the last frame of the one
    before, so the mixer's interpolation crosses the seam; the mixer swaps the next in as the
    current runs out, and waits in silence if the decoder is behind.
- **Black lines between blocks (2026-12-03, console).** Two causes, both fixed:
  - **Seams between sections:** each section was placed from the camera by its own f32 offset
    (`origin - camera`, rounded alone), so two sections disagreed on their shared edge by a
    fraction of a pixel and the sky behind showed through in dots (black at night; seen in
    Vita3K every 16 blocks). Sections and cracks are now placed from the camera's block, whole
    numbers f32 holds exactly, and the matrix carries the rest of the camera's position.
  - **Atlas edges:** a face's UVs ran exactly to its sprite's border (rounded to 1/65535 of the
    atlas, up to half a step outside it), so the console's GPU could sample the neighbouring
    sprite along every block edge. `atlas_uv` keeps one step inside, as vanilla shrinks block
    UVs (`uvShrinkRatio`).
- **Second world out of memory (2026-12-03, console):** after leaving a world the title held
  170 MiB (122 before the first; Vita3K: 219 in the world, 165 after), and the next world's spawn
  ran out. The world's shared tables are kept for a quick return (worldgen data, loot, the
  synced registries, tags and recipes, server sources) and the next world built its own synced
  data beside them. The Vita drops them when a world finishes closing (`poll_closing_save`), as
  an unused preload does; returning to a world loads them again.
- **Seagrass and kelp hold water:** `lean_terrain::fluid` gave water to `waterlogged=true` states
  and bubble columns only; seagrass, tall seagrass and kelp, always in water without the
  property, left dry holes in the sea. The lean model cache goes to version 2 for it.
- **Sun and moon textures:** the sky shader samples `environment/celestial/sun` and the moon's
  phase (`environment/celestial/moon/*`, by `Sky::moon_phase`) from the menu atlas across their
  squares, added on top as vanilla blends them, instead of flat squares.
- **CPU by thread (console, 5 s windows while generating):** the server thread 3.8 to 5.0 s
  (priority 144, the main thread's), each generation worker 2.3 to 3.1, main 1.7 to 2.4, the
  stronghold ring search 1.3 to 3.7 (191, idle priority), save compression and chunk encoding
  about 0.4 each: about 3.1 cores in all. The server thread takes the most.
- **Animated textures:** the menu atlas carries every animated sprite (`sprite_animations`:
  water, lava, fire, portals, sea lanterns...), but only the PC's renderer stepped them. The
  Vita's overlay (`VitaHud::render_world`) steps them at 20 Hz on its own clock and writes a
  sprite's frame into the atlas texture when it changes, without blending frames. Vita3K: the
  water's pixels change between frames 0.4 s apart.
- **Falling blocks and moved blocks:** the PC builds them from baked block models in the entity
  geometry (`FallingBlockRenderer`, `PistonHeadRenderer`), which the Vita doesn't load, so they
  were invisible. `vita_moving_blocks` builds them from the lean terrain models
  (`lean_terrain::block_quads`, every face, flat light, face shade) at their in-between
  positions: falling sand, gravel and anvils, and the blocks, heads and bases of moving
  pistons.
- **Out of memory after the Nether (2026-12-03, console):** a level with no player stayed
  loaded 300 ticks before it closed, and the Overworld never did (no ticket unloads a parked
  level's chunks here, unlike vanilla), so the Overworld sat beside the Nether, and the Nether
  beside the Overworld once back. The Vita closes any level 2 ticks after its last player left,
  the Overworld too (`close_idle_levels`); coming back reopens it from the save, as the Nether
  already was. Vita3K, Overworld to Nether and back: 212 MiB before; 224 to 243 while the
  Nether generated (245 before); 222 after. The Nether's own generation still comes within a
  few MiB of the console's 242: the game's memory as a whole needs bringing down.
- **Streamed sounds on the card:** the console logs "streamed sound ... not found in the
  resources" for music and the ambience loops (`sounds/music`, `sounds/records`,
  `sounds/ambient`), which the PC's prepared copy and Vita3K's have: the card's copy lacks them.
- **Memory census (2026-12-03, Vita3K, `--features alloc-census`):** 212 MiB live in a world,
  by what allocated it: the core resource load 16, recipes 13.8 (plus 6.5 in their network form
  and 3.0 of sources), items 12.4, generation in progress 11.5, the generator (compiled density
  functions, biome tree, structure placement) 11.5, the worldgen data 11.5, world preparation
  7.9, assets 7.3, block behaviours 7.1, the server's game 6.2, block facts 5.8 (28 MiB while
  they load), creative tabs 4.3, the music stream 3.7. The world itself (both sides' chunks,
  entities) is about 13. Most of it is tables the game reads while playing; the synced data
  the server keeps is read by mob states, crafting and villagers, so it stays.
  - Cut: biome cache 512 chunks, lattice cache 64, carver cache 4,096 (misses recompute),
    music pieces 0.75 s, decoded sounds 2 MiB. Vita3K: 209 MiB in the Overworld (212 before),
    218 to 231 in the Nether (224 to 243), a 241 peak while switching back, 219 after.
- **Block outline:** the PC draws the outline around the targeted block as lines, which the
  Vita's renderer has no pass for. `Game::block_outline_edges` (moved out of `render_with`, the
  PC's frame, which calls it too) gives the edges; `lean_terrain::line_quads` makes each a
  near-black strip facing the camera, about 1.5 pixels wide at any distance, pulled 0.2%
  towards the camera, drawn with the entities.
- **Another dimension's terrain left on screen (2026-12-03, console):** `VitaTerrain` dropped a
  section's mesh only by distance or for VMEM, and knew nothing of a dimension change: back in
  the Overworld, the Nether's sections stayed where no Overworld section had been meshed yet,
  far ones until the player came near. `TerrainView::level` (the dimension's key) now resets
  every mesh when it changes (meshes in flight are discarded too), and every 15 frames the
  meshes of columns the game no longer holds go (`release_unloaded`).
- **Screen effects (the portal's swirl and the rest):** the PC draws them in its screen pass
  (`screen_quads`: `Hud.extractCameraOverlays` and `ScreenEffectRenderer`), which the Vita has
  none of. The Vita paints the same quads into its HUD batch first, under the hotbar
  (`screen_effects::paint_into`): the portal swirl, the vignette, a carved pumpkin, powder snow
  frost, nausea, inside a block, under water, on fire. Two blends the overlay lacked are new
  pipelines (`horizon_vita_gxm::Blend::Add` for additive runs, `Darken` for the vignette's
  `ZERO, ONE_MINUS_SRC_COLOR`). A repeating texture (under water) is stretched over its quad
  once. Vita3K: the portal swirl (before the move to `screen_quads`).
- **Particles and rain/snow:** the particle engine's quads (`client_particle_geometry`, the same
  atlas) join the entities' geometry, at most 768 a frame. Rain and snow
  (`vita_weather`): columns within 5 blocks (vanilla's Fast graphics), each cut at every
  texture repeat (`weather::tile`) and scrolled on the CPU (`Parameters::column`), at most 1024
  quads, alpha-tested with the entities. Vita3K: rain streaks around the player, portal and
  lava particles.
- **Generation speed (2026-12-03, console):** about 3 chunks a second: a proto chunk is about
  260 ms of CPU (noise 60%, surface 30%), decoration 55, light 35. The two pool workers ran
  about 6 s of jobs every 5 s while each job's wall time was about 1.5 times its CPU time: the
  main thread (144) and the server thread (160), both ahead of the workers (176), take the rest. "Vita gen: workers
  waited for jobs" (`horizon_threads::jobs::take_idle`) now shows the time they had nothing to
  do. The radius generated is vanilla's (full chunks to the view distance + 2, proto chunks +
  4); cutting it would shrink what ticks around the player, which the user declined: it stays.
  - Console, next session: the workers waited 0.0 s in every window with chunks to make, so
    they are short of CPU, not of work. "Vita CPU" every 5 s (`vita_threads::cpu_line`) now
    lists the threads that ran most in the window (run clocks, summed by name) with their
    priorities. The allocator's lock is not it: 9 s of waiting in 16 minutes of play.
  - Music on the console: the one stream started (the menu's, during a world's load) ended
    before decoding a packet; the stream now logs why it can't read a track. In a world,
    vanilla's music waits minutes between tracks.
- **Block entities** (2026-12-03): chests, signs, beds, banners, skulls... The PC lists them from
  its renderer's sections, which the Vita has none of; `vita_block_entities` takes those of the
  world's chunks within 4 of the camera's (64 blocks, vanilla's view distance for most) and draws
  them with the PC's `BlockEntityRenderers` code, into the entity quads. Their client tickers
  (chest lids opening) list them from the same chunks (`tick_block_entity_anims`). `entity_quads`
  leaves out the charged creeper's swirl and the dragon's death rays; a boat's water patch goes to
  its own range, drawn after the cut-out pass into the depth alone (`Blend::DepthOnly`, colour
  mask none) so the water drawn after stays out of the hull.
- **Which block entities** (2026-12-04): `vita_block_entity_blocks` finds them from the sections'
  states within 4 chunks (a section whose palette has none is skipped), kept 300 ms: the world's
  block entities alone missed those with no data (End portals and gateways, beds, ender chests).
  End portals and gateways have their own pipeline (`portal_v`/`portal_f`), vanilla's
  `end_portal.fsh`: `end_sky.png` and fifteen layers of `end_portal.png` projected on the screen,
  turned, scaled and drifting with the game time, tinted by its colour table. The atlas carries
  the End portal's and the dragon's textures again (0.26 megapixels).
- **The dragon and the End** (2026-12-05): `vita_entities` adds what the PC's frame adds after
  `entity_geometry`: the dragon, its fireballs, the End crystals and their beams, thrown eyes of
  ender. Additive quads (the dragon's eyes and death rays, additive particles) draw after the
  translucent terrain (`entity_add_f`, `Blend::Add`); the translucent render types (`OIT_ENTITY`:
  wind charges, orbs, slimes' shells) blended (`entity_translucent_f`): a wind charge's texels
  are all under the cut-out's 0.5. The End draws its sky box (`end_sky.png` in `sky_f`), against
  which the dark dragon shows.
- **Explosions near the dragon** (2026-12-05): on the console a blast within reach of the dragon
  held the server 2.5 to 5 s (`explode_entities`, spans `explode_rays`, `explode_entities`,
  `explode_blocks`): `getSeenPercent` casts one ray per half block of the dragon's 16 x 8 x 16
  box, about 18,500, each walking ~20 cells. `seen_percent` now marks the cells the rays can
  reach once (`ShapeGrid`: whether each cell's collision shape, from the rays' own lookup and
  context, has anything in it) and answers the empty ones from there (`GridRays`), so only solid
  cells are asked of the world. Vita3K, both ways side by side: 20,968 rays, none differ.
  That alone didn't help on the console: the cost was `explosion_hits_special` working out the
  exposure of the dragon's whole box for every blast in the End, however far the dragon was,
  for a push that only a dragon in reach gets. It is now worked out only then.
- **Beams** (2026-12-08): beacon and End gateway beams and the End crystals' healing beam
  (layer 6) came out of `entity_geometry` but were thrown away: the last beacon section is
  2,048 blocks tall, past the 127 blocks the Vita's entity vertices reach, and the PC's shader
  repeats the sprite along the beam from rows carried in the light bytes. `wrapped_beams` cuts
  each quad to 120 blocks around the camera and into pieces at the texture's repeats (at most
  128 a quad), maps each into the sprite's place in the atlas and lights it full.
- **Light order:** the dimension's ambient light (`ambient_light_color`, the End's `#3f473f`)
  comes first, then night vision, the darkness pulse, Brightness and the final mix towards 0.75,
  as `lightmap.fsh`. Brightness applied before the ambient light, as it was, changed nothing
  where the light is 0 (caves, night).
- **Effects:** night vision and the darkness effect's pulse reach the light shaders (`uEffects`);
  darkness takes its share off Brightness. Blindness and darkness fog apply in the open too (the
  nearer of the environment's fog and the render distance's), and hide the sky. Nausea and a
  nether portal spin the world as on the PC (`spinning_matrix`). Particles within 0.4 blocks of
  the camera aren't drawn: the player's own effect swirls spawn in its body and covered the
  screen. Glowing's outline is drawn since 2026-12-08 (below).
- **Touch on the on-screen keyboard:** the front touchscreen arrives as the mouse (winit's Vita
  input); a press over a key focuses and types it (`osk::Keyboard::tap`).
- **Entering the End crashed on the console** (out of memory in the region writer's deflate):
  the Overworld was at 226 of 242 MiB, and its queued close kept it (chunks, generation in
  flight, the save's buffers) beside the End's first chunks. A census in Vita3K: generation in
  flight is about 11 MB, its finishing and the region writer 4 each. The Vita now closes a level
  it leaves at once, its save on disk in the same tick (`close_parked_level`).
- **Primed TNT** takes `tnt.json`'s sprites by name when there is no PC model catalogue.
- **Boot screen:** the wordmark and a spinner; the console's lines stay on the PC.
- **Version:** the title screen reads "Horizon 26.3 (Rust), PS Vita 1.0".
- **LiveArea:** a console that installed the game before it had LiveArea images keeps the default
  background; VitaShell's "Refresh LiveArea" (triangle on `ux0:`) reads them again.
- **Clouds** (2026-12-03): flat, as Fast draws them, in the sky pass (`sky_f`). Without a branch:
  with the texture read inside an `if`, Vita3K covered the whole sky with the cloud colour.
- **Server timing:** "Vita net" every 5 s: packets waiting for the frame and the server's tick. In
  Vita3K the tick is 11 ms and nothing waits; the 8 to 15 s late `/fill` seen once is not reproduced.

### Controls

The Vita's own controls are the game's controller (`game/interface/pad/vita.rs`), so play and menus
go through the same pad code as a controller on the PC (docs/controllers.md), rebindable in Controller
Settings. Before the game starts (the loading screen's title menu) the buttons are keys instead (winit's
`platform_impl/vita/input.rs`: ✕ Enter, ○ and START Escape, D-pad arrows, △ Tab, □ Backspace); the
game's first pad read turns that off (`winit::platform::vita::set_buttons_as_keys`). The front
touchscreen stays the mouse.

| Vita | Pad button | By default |
|---|---|---|
| Left / right stick | sticks | move / look |
| ✕ ○ □ △ | south, east, west, north | jump, back, swap offhand, inventory |
| L / R | left / right trigger | use / attack (the Vita reports its shoulders as L2 and R2) |
| Rear touchpad, top left / top right | left / right bumper | hotbar left / right |
| Rear touchpad, bottom left / bottom right | left / right stick click | sprint / sneak |
| D-pad, START, SELECT | D-pad, start, select | drop, chat, pick block, radial menu; pause; change camera |

The pad is read with `sceCtrlPeekBufferPositive`, which reports a PS TV controller's L1 and R1 as the
shoulders; its L2, R2, L3 and R3 would need the `Ext2` read. Vita3K's L1/R1 keys are the shoulders too.

Design choices:

- **One scene per frame, depth never stored.** The GPU is tile-based, so anything that splits a
  scene or reads the frame back flushes tiles. The depth buffer stays on chip during the scene.
- **No MSAA.** Fill rate is the scarce resource.
- **Shader precision is chosen per value, and each shader says why** (`vita/gxm/shaders/*.cg`):
  - positions and matrices: `float`;
  - atlas UVs: full precision, because `half` can't address a 2048-texel atlas;
  - colour arithmetic: `half`, because the target is 8-bit.
- **Shaders:** `app0:shaders/` first (shipped), then `ux0:data/horizon/shaders/` (compiled on this console),
  then compile with vitaShaRK, which needs `ur0:data/libshacccg.suprx`. For a release, copy the cached
  `.gxp` files into the VPK: players then need neither the compiler nor that file.
- **Licence:** vitaShaRK is LGPL-3.0 and statically linked. That's fine while developing. A closed-source
  release would have to allow relinking, or ship only precompiled shaders and drop vitaShaRK from the build.
- **Alpha-tested foliage (`discard`) is costly on this GPU,** because it defeats hidden-surface removal.
  Stage R3 measures it against alternatives.
- **The "Togsvik" shader-aliasing filter isn't built.** I couldn't find a source describing it.

### Bring-up (`vita/app`, `gxm-bringup`, `horizon-gxm-bringup.vpk`)

- **What it does:** draws a spinning textured cube at a locked 30 FPS and logs one line per second to
  `ux0:data/horizon-vita/gxm.log`: FPS, CPU time and VMEM, each tagged with what bounds it.
- **On failure:** if sceGxm can't start, it shows the reason on screen.
- **Exit:** START.
- **First run:** compiles its four shaders with the console's compiler, so `libshacccg.suprx` must be
  present. Later runs load them from `ux0:data/horizon/shaders/`.

### The overlay on the Vita (`vita_hud`)

- **Vertices:** `HudVertex` goes to the GPU as is: position, atlas UV and RGBA colour, read straight from the
  game's batch. Each frame streams them into one 2 MiB VMEM region per frame slot (`FrameStream`).
- **Atlas:** uploaded once per atlas revision. New glyphs (`batch.patches`) are copied in as the game
  rasterizes them.
- **Blends:** alpha, GUI fills, scissored runs (scissor not applied yet) and additive runs are drawn with
  alpha blending. These aren't drawn yet, and each is named once in the log:
  - pictures;
  - the inverted crosshair;
  - subtractive blending;
  - resource packs' custom glint (CIT); vanilla's item glint is drawn since 2026-12-08
    (`hud_glint_f.cg`: added over the item, masked by its alpha, Glint Strength);
  - 3D items in menus;
  - the vignette;
  - the End portal fill.

### Files on the Vita

| Path | What |
|---|---|
| `ux0:/data/horizon/` | The game folder (the slash after `ux0:` avoids undefined behaviour in newlib's `chdir`): the working directory (`horizon_threads::enter_platform_game_dir`) for saves, options, logs and caches |
| `ux0:data/horizon/.local/horizon-client/26.3/` | Vanilla resources prepared on the PC from your own Minecraft: Java Edition. Copy them here; never share them |
| `ux0:data/horizon/logs/latest.log` | The game's log (its home is `ux0:data/horizon`: the Vita has no HOME, XDG folders or /tmp) |
| `ux0:data/horizon/shaders/` | Shaders compiled on this console |
| `ux0:data/horizon-vita/` | The probe's and the bring-up's reports |
| `app0:/eboot.bin` | The executable (`horizon_threads::current_exe`; the Vita's std can't name it) |

### Reading a crash dump

`.psp2dmp` files in `ux0:data/` name the executable: Horizon's say `HZNV00002`. A partial (`.tmp`) dump
has threads and registers but no memory and no module list.

- **Finding the code's load address:** a waiting thread's PC sits in an import stub
  (`.vitalink.fstubs.*`, just before `.fini`). Segments load at 4 KiB-aligned addresses, so exactly one
  stub fits the waiting PC.
- **First Horizon dump:** the code loaded at `0x8105a000`, which is ELF + `0x5a000`.
- **No line info in `fast` builds:** resolve PCs with `arm-vita-eabi-nm -n` instead of addr2line.

**Copying game files:** extracting the 447 MB zip in VitaShell crashed it twice (`copy_thread` in
SceLibFios2). Extract on the PC and copy the folder over FTP instead.

### Memory census (2026-11-29, PC, `--features alloc-census`, headless, seed 42, render distance 12)

The live heap by what allocated it (`horizon-ctl memory`, `heap_by_tag_mb`; top 60 tags). The Vita has 243 MiB
plus 24 MiB of C heap.

| Group | Title | World after 10 s | Main tags |
|---|---:|---:|---|
| UI | 150.9 | 150.9 | `ui.atlas` 115.0, `ui.panorama` 35.9 (never drawn on the Vita) |
| Chunks and generation | 0 | 183.2 | `server.open_world` 50.0, `stream.*` 43, `horizon-region-` 18.1, `Structure mobs` 16.8, `world.preload` 12.7; at spawn `stream.generate` alone was 93.8 |
| Block render tables | 73.4 | 73.4 | `core.bake_states` 33.9, `core.block_models_sprites` 20.5, `core.visibility` 15.8 |
| Recipes and items | 47.2 | 57.1 | `rest.recipes` 22.9, `rest.items` 19.9, `sync.network_recipes` 9.9 |
| Total (top 60) | 394.1 | 611.9 | |

Raw replies in `~/vita-tools/census-run/*.json` (not in the repository).

What the Vita cuts (2026-11-29):

- **Title panorama** (`ui.panorama`, 35.9 MB): a one-pixel one, as a dedicated server's (`UiResources::load`).
- **Menu atlas** (`ui.atlas`, 115 MB): 112.5 MB of it was the canvas, 4096 x 7168 on the PC. Textures fill
  15.7 megapixels of it; reserved slots fill most of the rest (maps 4.2, keyboard text 2.1, glyph rows 2.1,
  pack icons 1.0, skins 0.5). The Vita leaves out the panorama faces (6.3 Mpx) and `textures/entity`
  (3.6 Mpx), and keeps 16 map, 16 skin and 8 pack-icon slots. That should bring it to 4096 x 4096 (64 MiB),
  inside the GPU's texture limit. Its pixels in RAM are compressed once uploaded.
- **Render and simulation distance**: capped at 6 (`settings::platform_distance`), about a quarter of 12's
  columns.
- **Not cut**: the block sprites' pixels (`core.block_models_sprites`). The server's way of skipping them
  also drops the models that chunk meshing reads; the pixels are compressed instead.


## Build

Needs Rust nightly with `rust-src` (`rustup toolchain install nightly --component rust-src`) and VitaSDK in
`~/vitasdk` (or `$VITASDK`).

```sh
vita/app/build-vpk.sh                  # vita/app/horizon-vita-probe.vpk
(cd vita/app && cargo run --release)   # the same benchmark on the PC, for the ratio
```

Type-check an engine crate for the Vita:

```sh
CC_armv7_sony_vita_newlibeabihf=arm-vita-eabi-gcc PATH=~/vitasdk/bin:$PATH \
  cargo +nightly check -Z build-std=std,panic_abort --target armv7-sony-vita-newlibeabihf -p horizon-world
```

## The probe (`vita/app`)

The probe draws straight to the framebuffer (no GPU yet) and writes `ux0:data/horizon-vita/probe.txt`.
It checks:

- the clocks against 500/222;
- the DMR memory grow and the resulting RAM and VMEM budgets;
- whether the 4th core takes a thread (CapUnlocker).

It then runs Horizon's terrain noise (the code world generation uses) on one core, then on every core.

PC baseline (this machine, 2026-11-25):

- 0.39 ms per chunk noise grid (1,225 samples) on one core, 3.1 M samples/s;
- 3.95× that on 4 cores.

The Vita's figure divided into this one is the measured slowdown.

**First console run (2026-11-26, stock clocks, no DMR grow):**

| Measurement | Vita | PC | Ratio |
|---|---|---|---|
| Clocks read | CPU 333 MHz, GPU 41 MHz (overclock not active) | | |
| Noise, one core | 27.27 ms per chunk grid, 44,919 samples/s | 0.39 ms, 3.1 M/s | **about 70× slower** |
| Noise, four cores | 186,000 samples/s (4.14× one core; core 3 about 25% slower than 0-2) | 12.3 M/s | about 66× |
| Free main RAM | 230 MiB (DMR grow refused: `0x8080201F`) | | |
| Free VMEM | 110 MiB | | |
| 4th core | available (CapUnlocker active) | | |

[CPU-bound] At 500 MHz this projects to about 18 ms per grid on one core, if the time scales with the clock.
That is unmeasured. A chunk's terrain shape samples many such noises (continentalness, erosion, ridges,
the 3D base and the caves), so the noise alone will cost a few hundred milliseconds per chunk per core.
Surface rules, features, carvers and light come on top. Walking needs a few new chunks a second, so world
generation on the console needs measuring at the target clocks before the render distance is decided. Worlds
pre-generated on the PC (`/pregen`) avoid generation entirely.

## Verified on hardware

| What | State |
|---|---|
| Probe VPK installs and runs | **yes** (2026-11-26) |
| Clocks at 500/222 | no: 333/41 read; overclock not active on that run |
| DMR grow to 381 MiB | no: refused (`0x8080201F`) |
| 4th core (CapUnlocker) | **yes** |
| Noise benchmark ratio | **measured at 333 MHz: about 70× slower per core than this PC** |
| vita-agent-use bridge | built on the PC, not yet installed |
| winit Vita backend runs | not yet (compiles only) |
| GPU bring-up draws at 30 FPS | **yes, from the log** (2026-11-26): 30.0 FPS for 17 s, frames 33.4 ms (worst 34.5 ms), VMEM 10.8 of 96 MiB. The picture itself isn't confirmed yet. The first run had failed in the shader compiler: my bug, vitaShaRK given a source length of 0 |
| Game VPK shows the "no resources" screen through sceGxm | **yes** (2026-11-29): startup reached the screen in 0.67 s |
| Title menu drawn | **yes** (2026-11-29, 4.3 s after start). Every glyph was a missing-glyph box and the sprites were missing: `horizon-data.bin` (the prepared folder's textures, fonts and data in one file) records the PC folder it was written for, so the Vita refused it. Fixed: on the Vita, the copy of `horizon-resources.json` inside it is the match. To be retested |
| Game log (`ux0:/data/horizon/logs/latest.log`) | fixed, to be retested. The home folder was joined as `ux0:/data/horizon/ux0:/data/horizon`, which can't be created. Joins and `absolute` now go through `horizon_core::platform_path` |
| Memory at the title menu | **out of memory** (2026-11-29): the main thread aborted while drawing the title's text. newlib's heap is one 128 MiB block (`_newlib_heap_size_user`, now set in `horizon_threads::vita_memory`), and without DMR the game's 72 MB of code leaves little room to make it bigger. The startup trace now prints heap use and free system memory on every line. The game log was blocked because the Vita has no file locks; fixed |
| Loading a world | **reached** (2026-11-29). Then out of memory at 217 of 227 MiB (DMR granted 16 MiB) while reading `occlusion.nbt` (6.2 MB). Now: the menu atlas's pixels (about 48 MB) and the block textures' pixels are compressed once uploaded, as on the PC, and the allocator's reserve is 32 MiB. To be retested |
| World load, second try | further (2026-11-29): core tables loaded after 82 s, items after 117 s, then out of memory while loading recipes. The arena (243 MiB) and the C heap (24 MiB) were both full: world load needs more than 267 MiB as the game is now. Recipes also couldn't resolve item tags: `load_tag_lists` reads a namespace's tags only `if dir.exists()` on disk, and the Vita's `data/` folder was empty. The game expects the whole prepared folder loose beside `horizon-data.bin`, as the launcher keeps it |
| World load, third try | further (2026-11-29): atlas 4096 x 2048 (53 of 96 MiB VMEM), fonts found, peak memory 217.7 of 243 MiB, all resources loaded in 136 s. Then "Not a directory (os error 20)" opening the world: the folder syncs after a rename (`fs_sync::sync_dir`, `durable::sync_dir`, `save::sync_folder`, `graphics_tuning`) open the folder as a file, which the Vita refuses. Fixed: skipped on the Vita as on Windows. To be retested |
| World tables without a world renderer | written (2026-11-30). The rest load still ran out (a 408-byte request at 225 of 243 MiB, the 8 MiB C heap full). `horizon_threads::draws_world()` is false on the Vita: the core tables and the rest load as a server's do (no block models' sprites, face visibility, block-entity renderer, animate tables or mob models) and no chunk is meshed. Tested on the PC with `HORIZON_NO_WORLD_RENDER=1 --headless`: a world opened, no panic, and the baked models, visibility and sprites (70 MB there) left the census. **Passed on the Vita** (2026-11-30): every load finished (arena peak 181 of 243 MiB) and the integrated server started |
| World lock (`session.lock`) | **failed** (2026-11-30): the Vita has no file locks, so `try_lock` reports Unsupported and the world read as "already open in another instance" after `world.prepare` (256 s). On the Vita an open `session.lock` is held (one game runs at a time). To be retested |
| Trial spawner configs | **failed** (2026-11-30): 15 "bad trial spawner config" warnings: below `trial_spawner/trial_chamber/<kind>/`, `is_dir` and opening files failed. The configs are now listed and read through `horizon-data.bin`'s index, the folder walked only without it. To be retested |
| Load times to a world | 2026-11-30: core tables 160 s (block models and sprites 91 s, block facts 24 s), rest 131 s (items 93 s), `world.prepare` 256 s (`sync.recipe_folder` 66 s for 2,042 files already read from `horizon-data.bin`, `sync.registries` 50 s, `sync.tags` 63 s). About 9.5 minutes from start to the world; next target once a world opens |
| **In a world** | **yes** (2026-11-30): spawn settled 925 s (15.5 min) after start, arena peak 215 of 243 MiB, HUD at 30 FPS. The slowest steps: worldgen data 372 s, `sync.network_recipes` 263 s, `server.open_world` 93 s, `rest.items` 93 s, `core.block_models_sprites` 91 s, `world.make_streaming` 76 s |
| Clocks and cores | **found** (2026-11-30): the game ran at the clocks an application starts with (CPU 333 MHz) and on **one worker thread**: std's `available_parallelism` has no Vita branch and answers an error, so every pool fell back to one. Now the game asks for the stock maximum (CPU 444, bus 222, GPU 222, crossbar 166 MHz) where the clock is lower, keeping a player's overclock, and `horizon_threads::available_parallelism` answers 3 on the Vita (not 4: each thread's 2 MiB stack is system memory, 13 MiB free at the lowest). The startup trace's first lines show the clocks and the cores a new thread may run on. **Retested** (2026-11-30): clocks 333 -> 444 MHz and GPU 41 -> 222 MHz took; 3 workers. But a new thread's core mask read `0x0` (the main thread's `0x70000`), and the loads now run beside each other took as long as all of them one after another: the threads shared one core. And loaded together they held 225 MiB at once (158 before): the menu came after 121 s (22 s before) and a 73.8 MB request (a buffer doubling past 36.9 MB) found no room in a fragmented arena, 97 MiB free |
| Threads on every core | written (2026-11-30): `pthread_create` is wrapped at link time (`-Wl,--wrap=pthread_create`, horizon-game's build script; `horizon_threads::vita_posix`): each new thread first sets its mask to every user core (`0xF0000` with CapUnlocker, else `0x70000`), as the probe's pinned threads did when it measured 4.14x on four cores. The resource tables load one after another again on the Vita (`horizon_threads::loads_in_parallel`); the workers serve world generation and chunks. An out-of-memory line now names the startup step its thread ran. **Passed** (2026-11-30): masks `0xf0000` for the main and new threads, no crash, menu after 18 s, peak 204 MiB, spawn settled 708 s after start (925 s before) |
| Load snapshots, second look | **written** (2026-11-30): `.horizon-cache` now holds `registry-v1.bin` and `behaviours-v3.bin`; the next start reads them instead of rebuilding |
| Sprite cache check | **fixed** (2026-11-30), to be retested: `core.block_models_sprites` took 89 s on the server path, which reads no models. `SpriteCache::open` fingerprinted the textures with one `stat` per file on the memory card. A file `horizon-data.bin` holds is now fingerprinted from the data file's stamp (size, modification time) and its place there (`prepared_files::fingerprint`), without asking the disk |
| Critical path to the world (2026-11-30) | resources 283 s (block models 89 s, items 81 s, behaviours 23 s, block facts 20 s); `world.prepare` 324 s, waiting on worldgen data (246 s) then live features (+61 s); `server.open_world` 97 s. Recipe sync (182 s) runs beside them |
| Load snapshots | **not written** (2026-11-30): `.horizon-cache` on the card holds no block registry or behaviour snapshot after a world opened, so every start rebuilds them. The write errors were dropped; they are now logged (`latest.log`, "snapshot not saved"). To be retested |
| World start | **reached** (2026-11-30): handed over to the game, "Starting integrated minecraft server". Then two memory walls. (1) `gameplay-facts.json` (55.7 MB) read whole, twice (the behaviour cache's fingerprint hashes it); the Vita now hashes it 4 MB at a time (`hash_file_streamed`, same digest). (2) "No more processes": the system memory outside the arena (32 MiB) ran out of room for thread stacks (2 MiB each) at the server's start. Now the C heap is 8 MiB (0.3 MiB was the most it held) and the reserve 48 MiB. The behaviour cache can't come from the PC: its key includes the build target. To be retested |
| Title menu, fully textured | **yes** (2026-11-30): menu after 22 s, atlas 4096 x 4096 with 3,400 sprites (85 of 96 MiB VMEM), all resources loaded (peak 225.8 of 243 MiB) in about 5 minutes. World open then failed with "Not a directory": the card's copy had 111 of 9,884 `data/` files and 1 of 1,540 `worldgen/` files, and the block-behaviour cache lists `data/minecraft/tags/fluid` on disk (`level/data/cache.rs`). Slowest load steps: `core.block_models_sprites` 120 s (100 s before `models_parse` starts), `core.block_facts` 25 s, `rest.items` 49 s |
| Folder listings on the memory card | **found slow** (2026-11-29): the atlas walk took 138 s and its sprite step 140 s; the steps after it ran past 5 minutes. Decoding 2,668 PNGs took only 8 s. Listing a folder on the Vita asks the memory card about each entry (std has no entry types there). On the Vita, `ResourceSource::list`, `list_under` and `namespaces` now list from `horizon-data.bin`'s index (`indexed_list`). To be retested |
| Startup with every file copied | stuck (2026-11-29): no "UI bundle ready" after 9 minutes (it took 4.5 s with the partial copy), and the main thread's work grew to 53 ms a frame. Every startup step (`spans::startup::step`) now writes its start and end, thread and memory to `startup.log` on the Vita, to find the stuck step |
| Fonts and GUI sprites | found missing (2026-11-29): the atlas had 582 sprites, no button sprite and no glyphs. The copy on the Vita lacked the loose `assets/minecraft` files (fonts, GUI textures, models, languages: 11,754 files, 143 MB without the sounds), which some loaders read from disk rather than from `horizon-data.bin`. Copy them from the PC's prepared folder |
| Controls and entering a world | written, to be tested. Input in the winit Vita backend (`third_party/winit/src/platform_impl/vita/input.rs`): the front touchscreen is the mouse, ✕ Enter, ○ and START Escape, the D-pad the arrow keys, △ Tab, □ Backspace. Picking a world hands over to the game without a world renderer (`Loading::finish`). The game then draws only its 2D overlay over a sky-blue clear (`game/runtime/vita_frame.rs`). The world renderer's textures aren't prepared on the Vita (memory) |
| Memory through DMR | **runs** (2026-11-29): a 209 MiB arena, peak 110 MiB at the title menu, 30 FPS. The 125 MiB grow was refused (`0x80802013`): a game's budget is already about 360 MiB and DMR's ceiling is 381, so the allocator now steps down (125, 64, 32, 16, 8 MiB). A background thread then aborted 3 s after the title; that looks like a failed allocation, which `startup.log` now records with its size |
| Quitting without a crash dump | fixed, to be retested. VitaSDK's `_exit` freed the heap before ending the process, and a live thread then faulted in `free` (dump: `_free_r`, main thread dormant). Fix: an `atexit` handler ends the process first (`horizon_threads::vita_exit`) |
| Game files found, loading reaches wgpu | **yes** (2026-11-29). Then a panic: "No wgpu backend" from the loading screen's renderer. Fixed: the loading screen and the title menu draw through `vita_hud`, and the handoff to the world renderer is held on the Vita. To be retested |
| Game files found at `ux0:/data/horizon/.local/...` | fixed, to be retested. `std::path::absolute` read `ux0:/...` as relative and doubled it, which also broke mod content's read of `horizon-resources.json`. The game now uses `horizon_threads::absolute` |

## Build status for the Vita target

| Crate | `cargo check` for Vita |
|---|---|
| The ten portable crates | passes |
| winit (vendored, Vita backend) | passes |
| horizon-client `--no-default-features` (the whole game library) | **passes** (2026-11-25) |
| Linking the game (`horizon-game`, `--profile fast`) | **passes** (2026-11-26), no undefined symbols |

Build and package the game:

```sh
HORIZON_GAME_BUILD_ID=vita-dev CARGO_TARGET_DIR=~/vita-tools/target-vita \
CC_armv7_sony_vita_newlibeabihf=arm-vita-eabi-gcc AR_armv7_sony_vita_newlibeabihf=arm-vita-eabi-ar PATH=~/vitasdk/bin:$PATH \
  cargo +nightly build --profile fast -Z build-std=std,panic_abort --target armv7-sony-vita-newlibeabihf \
  -p horizon-game --bin horizon-client --no-default-features \
  --config 'profile.fast.package.horizon-world.codegen-units=1' --config 'profile.fast.package.horizon-world.incremental=false' \
  --config 'profile.fast.package.horizon-core.codegen-units=1' --config 'profile.fast.package.horizon-core.incremental=false'
```

`HORIZON_GAME_BUILD_ID` stands in for the git commit when the folder isn't a git checkout. The
`--config` lines build world generation (`horizon-world`, `horizon-core`) as one codegen unit
each, without incremental compilation: its noise ran about 10% faster in Vita3K (2026-12-02).
They change only the Vita build; the `fast` profile stays as it is for everyone else.

### The game executable's size (`fast` profile, 2026-11-26)

| Part | Size |
|---|---|
| Code (`.text`) | 52.7 MB |
| Read-only data (`.rodata`) | 13.9 MB |
| Unwind tables (`.ARM.extab`, `.ARM.exidx`) | 4.8 MB |
| Data and zeroed data | 0.9 MB |
| **Loaded image, all in RAM on the Vita** | **72.3 MB (19% of 381 MiB)** |
| VPK (compressed) | 46.6 MB |

[RAM-bound] The image alone takes a fifth of the budget before the game allocates anything. A
size-optimized build (fat LTO, `opt-level = "s"`) is the next measurement. Leaving the desktop renderer
(wgpu, naga) out of the Vita build would also help.

### Why the linked game can't run yet

- **Rendering:** the desktop renderer finds no GPU device on the Vita. The sceGxm renderer is still to write.
- **Game data:** the game needs the vanilla data prepared from your own Minecraft: Java Edition
  (`.local/horizon-client/26.3`), and this PC has none yet.
- **Input and sound:** a gilrs backend (SceCtrl) and a cpal backend (SceAudio) are still to write.

## Changes of 2026-12-08

- **Saves: one handle per region file.** An old test world hung at "Loading terrain": three slots
  of its Overworld region `r.-1.0.mca` held their neighbours' chunks (slot -6, 1 held -5, 1), and
  the chunk loaded under the wrong key never finished its column. Cause: each level opening made a
  new `SaveDir` with its own region cache, so a level reopened while its last instance was still
  open (the Vita closes and reopens the Overworld, `close_idle_levels`) wrote the same files with
  two maps of free sectors. `SaveDir`s of one folder now share their region caches
  (`save::folder_region_caches`), and a chunk found in another column's slot loads as the column it
  was read for, as vanilla relocates it (`save::relocate_chunk`). Test:
  `save::tests::two_saves_of_one_folder_keep_each_chunk_in_its_slot`.
- **Random block variants by position:** the lean terrain keeps each weighted state's alternatives
  and draws them with vanilla's seed (`LeanModels::models_at`): grass, sand, stone and the other
  rotated or mirrored blocks no longer tile. The cache file's magic is `HZL\x04`.
- **Menu glint** (above).

- **Chunk generation in NEON lanes.** LLVM never vectorizes a floating-point loop for 32-bit ARM
  (NEON flushes subnormals to zero, `isFPVectorizationPotentiallyUnsafe`), so every density loop the
  PC runs four lanes wide ran one value at a time on the Vita: the Perlin kernel had 834 scalar float
  instructions and no vector one. `horizon_core::lanes::F4` is a NEON register there (`core::simd`,
  `portable_simd` on the Vita's nightly only) and a plain array elsewhere, where the PC's code is
  unchanged. On it: the Perlin octave kernels (`add_four_same`, `add_four_mixed`: now 227 scalar and
  144 vector instructions), the density graph's bulk add, subtract, multiply, min and max between
  buffers and with a constant, square and cube (`lanes::zip_apply`, `lanes::map`), the lerp sampler
  (`interpolate_by_lanes`) and the cell interpolation's four-column fills. Each lane runs the scalar
  code's operations in the same order. NEON differs from it only below 2^-126 (about 1.2e-38), which
  it counts as zero, and in a NaN's payload; neither moves a block, so seeds give the PC's and
  vanilla's terrain.
  - Checked on the PC: `chunkgen_bench --snapshot` hashes, proto and decorated chunks, are
    identical before and after, and with `--features horizon-core/force-lanes` (the Vita's lane
    paths over arrays) for the Overworld (two seeds, far from spawn too), the Nether and the End.
  - Vita3K shows no change (noise 16.2 ms per proto chunk before, 16.8 after): it turns scalar ARM
    float code into fast x86 code, so the gain is the console's to measure in "Vita gen" (noise
    was about 156 ms of a 260 ms proto chunk on 2026-12-03).
- **Console result of the NEON build (2026-12-08, user's log):** a proto chunk still takes about
  250 ms of CPU (`generate 19 x 254 ms`), as on 2026-12-03 (260): no gain to see. The stage times
  (noise 200 to 230, surface 110, carvers 25 to 40, biomes 20) add up to about 1.5 times that: they
  are wall time, the workers preempted. "Vita CPU" per 5 s: each worker 2.8 to 3.4 s, the server
  thread 2.8 to 3.7, main 1.5 to 2.0, the stronghold ring search 1.6 to 1.7 (idle priority), the
  save threads (region writer, two compressors) 1.2 to 1.6 and chunk encoding 0.8, both ahead of
  the workers (159 against 176): about 3.4 cores of 4 in all.
- **A spare third worker** (`jobs::Pool::with_spare`, one on the Vita): it takes a job only while
  the arena has 28 MiB free and hasn't spilled (`horizon_threads::spare_worker_may_run`), and passes
  a wake it can't use on to another worker; far work's cap counts the two others only. It uses
  the core the two leave partly idle (and the ring search's time) while memory allows; while
  exploring at 214 MiB or more of 242 it waits. Vita3K, spawn of seed 12345: 284 proto chunks in
  the first 10 s against 229, the spawn done one 5 s window sooner, arena peak 234.4 against
  233.1 MiB. A player's own Graphics > Worker threads count gets the spare too.
  - Console (2026-12-08, user's log): the spare ran beside the two others (each 2.6 to 3.1 s per
    5 s); proto chunks per 5 s went from 15 to 22 to 25 to 32 (about 5.5 a second), each still
    about 250 ms of CPU, and four cores now about 17 to 18 s busy of 20. The arena held 216 MiB at
    most (214 before), but the mspace's own count reached 233 of 242 (227 before): 9 MiB left for
    fragmentation. The spare now also waits while that count is within 12 MiB of the arena
    (`SPARE_HEAP_HEADROOM_BYTES`), for stability over speed.
- **Region chunks at zlib level 1 on the Vita** (`compression::ZLIB_LEVEL`; vanilla's 6 elsewhere):
  the save threads run ahead of generation. Level 1 is several times faster and writes somewhat
  larger files, which vanilla and the PC read the same way. Terrain is unchanged.
- **Profiling on the PC:** `perf` is locked here (`perf_event_paranoid` 4). A gdb sampler (the
  bench run under gdb with `handle SIGUSR1 stop print nopass`, `thread apply all bt` on each
  `SIGUSR1` sent every 10 ms) gave the split of a proto chunk: final density 22%, aquifer 14%,
  surface rules 34% (ore veins and conditions), carvers 8%, biomes 5%.
- **Glowing outline** (`LevelRenderer.entityOutlineTarget`, `blitEntityOutline`): the depth
  surface carries an 8-bit stencil now (`DF32M_S8`, 0.5 MB of VMEM; `pipeline::Stencil`). The
  glowing entities' silhouettes (`Game::mark_outline`, in their team colours, cleared each frame
  on the Vita) go to their own range of the entity quads (`TerrainView::outline_start`); after the
  hand, `outline_f.cg` marks them in the stencil alone, then draws them shifted 1.5 pixels in
  eight directions (`outline_v.cg`'s `uShift`) where the stencil is clear: a ring in the team
  colour, through walls, as vanilla's. Vanilla blurs its ring (Sobel, then a box blur); this one
  is flat.
- **Music on the console: logged step by step.** The console's music stopped at "not found in the
  resources: Invalid argument (os error 22)", though all 70 tracks are on the card and Vita3K
  plays them. `audio::open_stream` now logs, the first time each track plays: its paths (checked
  and on disk, `Resource::disk_path`), what `stat` says about the file, the open, the whole-file
  read's size, the probe (rate, channels), the first decoded packet, decode errors and how the
  track ended, each error with its OS code. A file the `stat` check refused is opened anyway.
- **Console crash, out of memory (2026-12-08, 21:23).** Exploring "New World (4)", the arena's
  count rose from 208 to 219.6 MiB in a minute while the mspace's reached 241 of 242: 21 to 29
  MiB of gaps it couldn't reuse. The spill arena took 4 MiB, the C heap's 8 MiB filled (6097
  overflows), and the region writer's zlib deflater, a new one for each chunk, couldn't get its
  380 KB: zlib-rs asserts on that (`deflate.rs:137`, `MemError`) and the panic ended the game.
  The spare worker was held the whole time, but the builds that had it showed far more gaps from
  the world's load on (26 to 29 MiB, against 14 to 15 with two workers): it ran while the world
  loaded, three threads allocating at once. Changed:
  - **The spare worker is off** (`jobs::SPARE_WORKERS` 0): two workers, as before. Its code
    stays.
  - **One zlib deflater per thread** (`compression::DEFLATE`), reset for each chunk instead of a
    new one each time: no 450 KB request per chunk saved. Its streams decode the same (test
    `reused_deflater_keeps_each_chunk_whole`); they aren't byte for byte a new encoder's (block
    boundaries differ on large chunks), which no reader depends on.
  - Music: the console refused even `stat` on the track (`Invalid argument`, 21:22:04), which
    Vita3K accepts. `audio::trace_refused_path` now logs, after such a refusal, which of the
    track's folders it accepts, the path written `ux0:data/...`, and `sounds/random/click.ogg`
    stat and read from the same thread.

- **Music on the console, found (2026-12-08, 21:53):** the traces show the console accepts the
  track's folder (`sounds/music/game`: ok, folder) and stats and reads `sounds/random/click.ogg`
  from the same thread, but refuses `stat` and `open` on every track, with either path form
  (`Invalid argument`, 0x16). The card's sound files were made on two days: 4,673 on 2026-11-26
  and 288 on 2026-12-04, the folders copied in later (`music`, `records`, `ambient`); every file
  refused is one of the 288. The game's code and paths are not it: those files' exFAT entries, as
  that copy wrote them, are what the console's file system rejects. Copying them again in a way
  the Vita writes them itself (VitaShell's FTP) is the fix to try.

## Changes of 2026-12-09

- **Far terrain (LOD), first version** (`horizon-client-render/src/vita_far.rs`; drawn by
  `vita_terrain.rs`, started from `vita_frame.rs`). The PC's far terrain (`lod`) needs the full
  block models and sprites, which the Vita drops, and threads and caches sized for a desktop, so
  the Vita has its own small form on the same sampling:
  - **Same ground as the PC and the seed:** tiles come from `LodSampler::grid` on the server
    thread's generator (`lod_source_in`), approximate (Reduced far detail), and through the save's
    sampler: what it sampled is kept in the world's `horizon_lod/` folder, so a world's second
    visit draws its far terrain within a second.
  - **Tiles:** 16 x 16 cells, each one height and the top block's colour, with sides toward
    lower ground in vanilla's directional shade: the top block's side for its first block (a
    grass block's grass edge), then the material under it, a little darker. The colours are the
    average of each block's own top and side textures (`lean_terrain::sprite_averages`, taken as
    the atlas uploads, since the Vita keeps no copy of its pixels), tinted by the biome as the
    near terrain is (`far_looks`, `biome_tint`): grass, leaves and water take their biome's
    colours. A state without them (before the models are in) falls back to its map colour.
    First version (2026-12-09) used map colours only: flat, saturated greens that looked out of
    place. Each cell's colours are then the mean of the cells around it (3 x 3) of the same
    block (`blend_cells`), so a biome border fades over a few cells.
    Level 0 cells are 4 blocks out to 16 chunks, level 1 cells a chunk out to the far distance
    (at most 48 chunks). Cells inside the render distance are left to the near terrain; a coarse
    tile keeps a fine tile's chunks until that fine tile is in, so no hole opens meanwhile.
  - **One thread** ("Far terrain", 2 MiB stack), at the far terrain's priority, samples nearest
    first and only while the arena has a spare chunk worker's room (`spare_worker_may_run`).
    The vanilla sampler's decoration thread isn't started on the Vita, and the saved-chunk caches
    it reads through are cut to 48 and 32 chunks (`save.rs`).
  - **Vertices** are 12 bytes (`FarVertex`: no atlas UV), and side faces that meet along an edge
    at the same heights and colour merge: 127 tiles took 2.7 MiB with the two-part sides, 3.9
    before those two changes.
  - **VMEM:** far tiles take a quarter of the terrain's room (what the overlay and the atlas
    leave, less the 4 MiB reserve), at most 4 MiB; the near sections count what far tiles don't
    use yet as reserved. On the console's 96 MiB that is about 2.4 MiB. Tiles past it aren't
    drawn; tiles short of free VMEM wait and are tried again.
  - **Fog and the far plane** move out to the far distance while it's on.
  - **On with LOD Distance** (Video Settings, Horizon's Distance group, or `lodDistance` in
    `horizon-graphics.txt`) above the render distance; Overworld and single player only. Off,
    nothing of it runs.
  - **Vita3K, seed 12345, render distance 4, LOD Distance 128 (48 used):** 127 tiles in 2.5 MiB
    of VMEM, about 86 ms a tile sampled the first time (a third of the console's speed is
    expected: about 250 ms), from the `horizon_lod` cache the next time; 30 FPS held, about 6 ms
    of work a frame. The arena with far terrain on (228 to 236 MiB) against off (226 to 230):
    a few MiB at most, within the run's spread.
  - Not yet: the Nether and the End, trees as the PC's decorated far tiles draw them, smooth
    transitions between levels. On the console's budget (about 2.4 MiB) the farthest tiles of a
    hilly view may not fit (they're uploaded nearest first).
  - Seen while testing, not from far terrain: in hilly terrain at render distance 4 the near
    sections fill VMEM in Vita3K and are meshed again and again while they wait (the "meshed so
    far" count keeps climbing with far terrain off too).

- **Biome Blend on the Vita's near terrain** (`lean_terrain::Blend`): the lean mesher took each
  4 x 4 x 4 biome cell's colour as it was, so grass, leaves and water changed colour in 4-block
  steps at every biome border. It now does what `ClientLevel.calculateBlockTint` does, as the
  PC's mesher (`Tints`) does: each block's biome from `BiomeManager.getBiome` (the eight jittered
  quart corners, the level's zoom seed), the mean over the Biome Blend option's `(2r+1)^2` square
  at the block's height; a height where every column holds one biome takes its colour directly.
  Water's surface too (`fluid_quads` had its own lookup). The level's zoom and the option reach
  the meshers through `set_biome_blend`; a change meshes the terrain again. Vita3K: the ocean and
  lukewarm ocean border fades over 7 blocks (Biome Blend 3), 30 FPS. Test
  `biome_colours_blend_across_a_border`.

- **The settings drive them, in game** (2026-12-09):
  - **LOD Distance** (Video Settings, Distance): on the PS Vita its slider stops at the
    distances far terrain draws (Off, 16, 24, 32, 48: `graphics_ui::lod_steps`), one a step, and
    the row shows the distance drawn (a saved 128 reads "48 chunks"). Off, or no farther than
    Full Detail Distance, stops far terrain and gives its VMEM back.
  - **Far Detail:** Reduced samples approximately (one biome per 4 x 4 columns, density near the
    surface), Full exactly. Vita3K: 99 ms a tile Full, 86 Reduced, first time. It used to be
    Reduced whatever the setting.
  - **Biome Blend:** the near terrain's radius, and on or off for far terrain's cell blend.
  - Changing Far Detail or Biome Blend starts far terrain again (a frame without its tiles, then
    sampled again, from the world's `horizon_lod` cache where it has them); Biome Blend meshes
    the near terrain again. Checked in Vita3K from the pause menu's Video Settings and
    `options-set`.

- **Microsoft account from the LiveArea** (`horizon-client-render/src/msa.rs`, the LiveArea's
  `template.xml`): the LiveArea (now the `psmobile` style, the same background) has a "Microsoft
  account" button ("Compte Microsoft" in French) beside Start. It starts Horizon with
  `param=account` (`psgm:play?titleid=HZNV00002&param=account`, read with
  `sceAppMgrGetAppParam`), which signs in the launcher's way (`launcher/src/account.rs`): a
  device code shown over the boot, loading and title screens ("open www.microsoft.com/link and
  enter this code"), then Xbox Live, XSTS, the Minecraft services, the ownership check and the
  profile. The account (name, UUID, refresh token) is kept in `ux0:data/horizon/account.dat`,
  sealed with AES-256-GCM under a key from the console's OpenPsId, so the card read elsewhere
  gives nothing away. Each later start names the player from it at once and renews the session
  on a thread (offline, the game plays under the kept name); online-mode servers then work as
  with the launcher's session file. Single player plays as the account's UUID, as vanilla does:
  worlds played before under the offline name start that account with a new player there (the
  old player file stays).
  - Started while Horizon already runs, the button only brings it back: close Horizon first.
  - The build needs `HORIZON_MSA_CLIENT_ID` (Horizon's Azure app, a public value release builds
    get from the repository variable); without it the panel says sign-in isn't configured.
  - `--sign-in` (in `args.txt`) starts the same sign-in, for Vita3K, which passes no LiveArea
    parameter. Vita3K, 2026-12-09: the panel showed a real code from Microsoft over the title
    menu (HTTPS through ureq, rustls and the Vita's ring). Not signed in with an account yet, not
    run on the console.
  - Packing adds `account.png` and `account_fr.png` beside the other LiveArea files.

- **The LiveArea button, second version (2026-12-09):** the first did nothing on the console. A
  LiveArea link's `param` isn't in `sceAppMgrGetAppParam`: the shell sends it as an application
  event (`sceAppUtilReceiveAppEvent`, read with `sceAppUtilAppEventParseLiveArea`:
  `horizon_threads::vita_take_livearea_param`), at start or while the game runs. The game asks
  every 15th frame, on the loading screens and in game (`vita_account::poll`). The button now
  toggles: signed out it signs in, signed in it signs out (removes `account.dat`; this run keeps
  its session, the next plays offline). Its label is "Account" as installed; the game relabels
  it "Sign In" or "Sign Out" (`signin.png`, `signout.png`) with `sceLiveAreaUpdateFrameSync`,
  which vitasdk-sys links but doesn't declare (declared in `horizon-threads`), its result logged
  ("LiveArea button set to ..."). Vita3K answers both calls without doing anything (empty
  events, result 0), so both wait for the console. French label dropped: English only.

- **The LiveArea button, third version (2026-12-09):** the second did nothing either: on the
  console the game didn't even start (no new log), so the shell ignored the link itself. Homebrew
  whose LiveArea buttons work (ONEMenu `psla:-config`, EasyVPK `psla:-lite`, StepMania
  `psla:packs`) use a `psla:` target, not `psgm:play?titleid=...&param=...`: the button is now
  `<target>psla:-account</target>`, read as EasyVPK reads its own (event type 5, a 2048-byte
  parse buffer). `sceAppMgrGetAppParam` is no longer used.

- **The account page (2026-12-09):** opened from the LiveArea button, the sign-in waited for the
  game's start (minutes), and its text came out as boxes over the boot screen (the boot atlas has
  no font). The button now opens a page of its own (`horizon-client-render/src/vita_account_page.rs`):
  `entry::prepare` takes the LiveArea event (or `--sign-in` in `args.txt`) first thing, shows the
  page and ends the application when it closes, before anything of the game loads. It is drawn by
  the CPU into one framebuffer handed to the display (`horizon_vita_gxm::page`: 2 MiB of CDRAM,
  `sceDisplaySetFrameBuf`, no GXM), in Horizon's typefaces (Pixelify Sans, Bricolage Grotesque,
  Geist Mono for the code, through `ab_glyph`), redrawn only when what it shows changes. One
  button, Sign In or Sign Out by the kept account, and Close; ✕ or a tap, ○ closes. Vita3K: up
  0.19 s after start. A tap counts when the finger lifts within 24 pixels of where it went down,
  and buttons held as it opens don't count (the first version closed itself after 7 s in Vita3K).
  A press while the game runs still signs in inside the game, its panel now shown only once the
  game's font is in.

- **"Could not reach Microsoft" on the console (2026-12-09):** the page reported its HTTP
  failures as that sentence alone, and the account page writes no game log (the logger isn't up
  before `entry::prepare`), so the cause wasn't kept. Now the page shows, and the startup trace
  (`ux0:data/horizon/startup.log`) records, the failure's kind and causes ("Dns Failed …",
  "Connection Failed …", TLS…), never the request; and Sign In first checks the connection
  (`sceNetCtlInetGetState`, `horizon_threads::vita_internet_connected`), saying so when the Vita
  has none. Cause still to read from the next try's trace. The wait before the page is the system
  loading the 47 MB program: the page itself is up 0.65 s after the program starts.
  Build note: the target folder's `incremental/` had grown to 43 GB over the day's builds and
  filled the disk; deleted (it is only a cache).

- **Disconnects in a server lobby, and Entity Limit (2026-12-09):** on icminecraft.net the
  console fell to about 1 FPS (750 to 1,150 ms of work a frame) in the lobby: up to 162,000
  entity vertices a frame (holograms, NPCs), 300 ms of it converting them (`entity_quads`), 140
  to 290 ms the signs and heads (`vita_block_entities`, every one within 4 chunks, those behind
  the camera too), 190 ms the tick. Packets waited up to 2.1 s and the server reset the
  connection ("Connection reset by peer", os error 104). And the entity stream holds 32,768
  vertices: past it the frame drew no entity at all ("entity stream full"), after building them
  all. **Entity Limit** (Video Settings, Performance, Culling; `entityLimit` in
  `horizon-graphics.txt`; on by default, shown on the Vita only): the world's entity quads are
  cut to the 24,576 vertices nearest the camera before they're converted
  (`keep_nearest_quads`, a linear selection, the rest of the stream left to particles, the hand,
  glint, weather and cracks), and block entities to those in view, the 96 nearest. Vita3K, 600
  text displays (about 60,000 vertices): 24,576 drawn, the nearest, 30 FPS held, the limit 1.1
  ms a frame, no "entity stream full". The tick's 190 ms (each entity's client tick) isn't
  touched by it. Tests: `graphics_ui` (the row, its text in `en_us.json`), `graphics` (saved and
  read back).
- **The account on the title screen:** "Signed in as NAME" above the version line on the
  Vita, once the session is in (`auth::current`).

## Changes of 2026-12-10

- **Game files from Mojang on the console:** signed in, the account page shows **Game Files**
  beside Sign Out (D-pad ←→ or a tap; the button reads its percentage while a download runs).
  Its view downloads the pinned version as the launcher does (`launcher/src/mojang.rs`), in
  `horizon-client-render/src/game_files.rs`: the version file (sha1 against `research-lock.json`,
  built in), the client jar (`ux0:data/horizon/.local/minecraft/versions/26.3/`, kept so the next
  check doesn't fetch it again, sha1 against the pin), the asset index, then unpacks the jar's
  `assets/`, `data/` and `pack.png` and fetches the assets the game plays (sounds, the full
  panorama, fonts, built-in packs, languages: horizon-prepare's `sounds::KINDS`, 5,119 files,
  about 475 MB), 4 at a time, into `.local/horizon-client/26.3/` in horizon-prepare's layout.
  One progress bar over the whole download (version 1 %, jar 19 %, unpack 29 %, check 2 %,
  assets 48 %), the stage, its count (MB or files) and the file at hand; Cancel; ○ goes back
  while it runs on; Close quits and stops it. Everything finished stays: a jar member is kept
  when its size and CRC match, an asset when its size does (each is written whole, through
  `.partial`), so Check Files fetches only what's missing. The console is kept awake meanwhile
  (`horizon_threads::vita_keep_awake`, `sceKernelPowerTick`).
  **Not covered:** the files horizon-prepare makes by running Mojang's code in Java (block
  facts, gameplay facts, collision and occlusion, world generation's block and structure files
  and biome parameters, entity models, datafix tables, the data generator's reports, about
  130 MB; `horizon-data.bin` isn't one, the game packs it from the JSON files itself) can't be
  made on the console (no Java 25 there, and the exporters take 512 to 768 MB of
  heap each). The view says so when they're missing; they still come from a computer.
  Tests: `game_files` (a jar unpacked into the layout with the index's files in place of its
  placeholders and nothing fetched a second time; a damaged download leaves no file),
  `vita_account_page` (every view's text fits its card; `HORIZON_PAGE_SNAPSHOTS=<dir>` writes
  each view as a PNG).

- **A stalled download goes on where it stopped.** On the console the jar (41.5 MB from
  piston-data.mojang.com) failed twice with "Could not reach Mojang's servers. (timed out reading
  response)": 30 s without a byte mid-download, while the 45 KB version file from the same server
  had arrived. A failed download used to delete its `.partial` and start over. Now
  `download_checked` opens a stalled or dropped connection again from the byte it reached
  (`Range: bytes=N-`; Mojang's CDN answers 206), up to 4 tries in a row without a new byte (2 s
  apart), keeps the partial file when it gives up, and continues it on the next run. A source
  that can't start mid-file (200 instead of 206, like the sender) starts over once. The read limit
  is 20 s (was 30). Each stall goes to `startup.log` ("game files: 26.3.jar stopped at 12.3 MB
  (...); try 1 of 4"), so the console's log shows where and how often it stalls. Test:
  `a_stalling_download_goes_on_from_where_it_stopped`. The cause of the stalls is not known yet.

- **Re-entering a world ran out of memory** (2026-12-13, console): after Save and Quit the arena
  still held 180 MiB (120 at the title before), the old world's "Ring search" thread still ran
  beside the new world's, and the second world's `server.game_new` was refused 1.5 MiB. The
  background stronghold search (`VanillaTerrain::search_rings_behind`) upgraded its weak handle
  to the terrain and held it for the whole search, minutes on the console, so a closed world's
  generator stayed in memory until it ended. It now takes the searches one at a time
  (`RingWork::help_once`, `GeneratorWorker::ring_search_step`), the terrain upgraded for each and
  let go after it: a closed world's generator goes after the search under way. Threads that need
  the rings still share and wait for them as before. Test:
  `ring_searches_taken_one_at_a_time_find_the_same_rings` (the 128 strongholds stepwise equal a
  whole search; needs the prepared data, `HORIZON_RESOURCES`). It was not all of it: the console
  crashed again the same way (2026-12-14: 175 MiB at the second world's start, 117 at the
  first's, `sync.network_recipes` refused 1.6 MiB). What else kept the closed world, found with a
  PC census (`alloc-census`, `horizon-ctl open`, `disconnect`, `open` again, `memory` at each):
  - **The title's cleanup never ran in single player.** The Vita's `forget_*` calls (worldgen
    data, loot, synced registries, server recipes) sat behind `finish_close_world`, which runs
    only when no title shows; leaving through the server thread shows the title first
    (`leave_server`). They now run once the closing save is done, whatever showed the title
    (`game/world/saving.rs`, `poll_closing_save`): 15 MB freed on the PC.
  - **The worldgen data stayed held** after its cache let go, by the live features (sapling growth,
    bone meal: `LiveFeatures` keeps it), their last-built cache, and the command parser's inline
    feature check (`ui.registries.inline_feature`, made by `sync_registries`). The next world
    loaded a second copy beside it. All three go at the title now (`Game::forget_live_features`,
    `game/blocks/growth.rs`): no reference to the old data is left there (checked with a weak
    handle), and 16 MB more are freed on the PC.

  On the PC the heap at the title after leaving is now 384 MB (400 before the first world), and
  the second world holds what the first did (541 against 538); before, 441 and 25 MB more of
  generation. What stays at the title is kept for the next world and reused by it (save
  compression buffers, a chunk send pool). The window's terrain also stayed in VMEM at the title
  (a re-entered Overworld kept the old world's sections until they were meshed again, and Legacy
  Gamma, turned on there, found no room): it goes as soon as no player is left
  (`VitaTerrain::forget_world`). Legacy Gamma short of VMEM tries again each frame, and meanwhile
  the terrain leaves its room free and, when it holds the VMEM, lets go of its meshes once to
  make a whole free 2 MiB (`Gpu::gamma_waiting`). Not yet seen on the console.

- **Legacy Gamma** (2026-12-13), for playing in bright rooms and sunlight: Video Settings,
  under Brightness, **Legacy Gamma** (on/off, off by default: off is vanilla's look) and
  **Gamma** (0 to 100%, 50% by default, shown while it is on). As Legacy4J (LGPL-3.0, read for
  the technique only) applies the console editions' gamma: after the GUI, the whole picture
  (world, sky, HUD, menus, loading screens) has each channel raised to `1 / g`,
  `g = 0.5 + 1.5 * level`: 50% is `c^0.8`, 100% `c^0.5`, 0% `c^2` (darker). Saved in
  `horizon-graphics.txt` as `legacyGamma` and `legacyGammaLevel`; shown on the Vita only (the
  PC's renderer has no such pass). On the console it is `vita/gxm/src/gamma.rs`: while on, the
  frame draws into an off-screen 960 x 544 surface (3 MiB of VMEM, made the first time and kept)
  and a second scene draws it into the display buffer through `gamma_f.cg`, so it costs one
  extra full-screen pass a frame; the render target now allows two scenes a frame. If the pass
  can't be made, frames go on without it ("Legacy Gamma unavailable" in `startup.log`).
  Tests: the power at 0, 50 and 100% and off by default; the settings screen's tests (every
  description short, every text in the language table, Vita rows hidden on the PC). Not yet seen
  on the console or in Vita3K (this PC's Vulkan only found llvmpipe on 2026-12-13, and Vita3K
  stopped before the game started).

- **The console asks; the computer answers** (2026-12-10). On the console, waiting for the
  computer failed at once: "UDP 47731: Permission denied (os error 13)". Binding a fixed port
  to listen on goes straight to `sceNetBind` (newlib's `bind` adds nothing, and Rust's
  `sockaddr_in` matches `SceNetSockaddrIn`), which refused it; why is not known. Discovery is now
  the other way round, the way DNS works on the console: the Vita broadcasts
  `HORIZON-FIND 1 <version>` once a second from a port of the moment
  (`find_sender(version, 255.255.255.255:47731)`), and Horizon Vita Sender, listening on UDP
  47731, answers that console alone with `HORIZON-SEND 1 <http port> <version>` (what it used to
  broadcast; it no longer broadcasts). A second sender on the same computer can't take the port
  and says so. Checked on the PC: the Vita's code found the built sender over a real broadcast
  at once and read its list of 28,167 files. Tests: the console asks and the sender answers it
  alone (both sides). A computer with a firewall must let the sender take UDP 47731 and its
  TCP port in (Windows asks the first time).

- **The network pool, and everything from the computer** (2026-12-10, after the console's log).
  The resumed jar download crawled (0.8 MB in about 50 s), then every try failed with
  `Dns Failed`. VitaSDK's newlib starts the network library on the first socket with a pool of
  140 KiB (`_vita_net_init`: `malloc(0x23114)` for `sceNetInit`): too small for a download's TCP
  buffers, and a few stalled connections leave nothing for DNS. The account page now starts it
  itself with 4 MiB (`horizon_threads::vita_net_start`, a USER_RW block; newlib takes a library
  already started as it is), logged as "network pool: 4 MiB (started here)". The game itself still
  gets newlib's pool. Game Files now offers **From Computer** and **From Mojang** side by side
  (Find My Computer stays where Mojang's part is already here). From Computer
  (`Job::AllFromComputer`) takes everything from Horizon Vita Sender, Mojang's own files included
  (the player's copy horizon-prepare made on their computer, over their own network): about
  684 MB in 28,167 files, with no Mojang download. The sender now lists the whole prepared folder
  but its own classes, logs, locks and `horizon-data.bin`; a console taking only the computer's
  part leaves Mojang's files out of the list. Files come in batches (`POST /horizon-vita/1/batch`,
  the paths a line each; the answer is their bytes one after the other; at most 512 files or
  8 MB per batch), each checked against its SHA-256 as it is written in place (a wrong one is
  deleted); a cut batch is asked again from its first unfinished file (4 tries without a new file,
  logged). Mojang's files already here count by their size, the computer's by size and SHA-256.
  Checked on the PC: the Vita's receiving code against the built sender over its real broadcast
  took all 28,167 files in 1.5 s, identical to the prepared folder. Tests: `game_files`
  (everything in batches, a batch cut half way into a file, an empty file), the sender's (the
  whole folder listed but this computer's own files; a batch answers listed files only),
  `vita_account_page` (every button's label fits). Not yet run on the console.

- **Horizon Vita Sender: the rest from the computer over Wi-Fi** (`vita/sender`, its own
  workspace; the Horizon launcher is unchanged). What the console can't make (the Java
  exporters' files above, about 130 MB in 1,568 files) comes from the player's own computer with
  no cable, folder or FTP. A small window program for Linux and Windows (egui, drawn with wgpu:
  Vulkan, DirectX 12, else OpenGL): the player opens it and, on the console, Game Files; nothing
  to type or choose. It finds the prepared files where the launcher keeps them
  (`<launcher data>/versions/<tag>/.local/horizon-client/<version>`, the newest; the launcher's
  `location.json` is followed when its data was moved), or in a folder given on the command line
  or dropped on the program (a prepared folder, a game folder or a launcher data folder). While
  the window is open it announces itself once a second by UDP broadcast to port 47731
  (`HORIZON-SEND 1 <http port> <version>`; to 255.255.255.255 and to each network's own
  broadcast address, so a VPN or virtual adapter doesn't take it) and answers HTTP on that port:
  `/horizon-vita/1/files` (path, size, SHA-256 of each), `/horizon-vita/1/file/<path>` (listed
  files only), `/horizon-vita/1/done`. It never sends `assets/`, `data/`, `pack.png`, the asset
  index (the console gets those from Mojang; see From Computer above for the change),
  `horizon-data.bin` (written for one folder path; the game writes its own), the exporters'
  classes, logs, locks or caches. No files found: the
  window says to play the version once in the launcher, with Look Again. On the console, Game
  Files does Mojang's part, then (when `horizon-resources.json` or `facts.json` is missing) waits
  for the sender ("Waiting for your computer": "open Horizon Vita Sender") and takes each file
  it lacks (by size and SHA-256), `horizon-resources.json` last, checked whole; opening Game Files
  with Mojang's files already here starts listening at once ("Find My Computer" after a cancel).
  A sender for another Minecraft version is named on the page and passed over. On Windows the
  first run may ask to let the program through the firewall (the window says to allow it).
  Build: `cd vita/sender && cargo build --release` (13 MB on Linux); for Windows from Linux,
  with `gcc-mingw-w64-x86-64-win32`, `--target x86_64-pc-windows-gnu` (an 11 MB `.exe` that
  needs only Windows' own DLLs, no console window).
  Checked on the PC (2026-12-10): the built window found the launcher's folder by itself; a
  stand-in console in another process heard its real broadcast and took all 1,568 files (133 MB)
  in 0.6 s, each identical to the prepared folder, `assets/` refused, the window ending "Sent".
  Tests: `send` (what is sent; a client gets listed files only, `..` refused; open for the next
  console after one is done), `find` (the launcher's newest prepared version, half-prepared ones
  skipped, a game or prepared folder given), `game_files` (files arrive checked and once, a
  damaged one is refused whole, nothing written under `assets/`; the announcement's parse). Not
  yet run on the console (its UDP broadcast reception is untested). The Windows build's tests
  pass under Wine; its window wasn't seen there (Wine's graphics fail on this PC's XWayland
  before the program draws), so it is untried on a real Windows PC.

## Changes of 2026-12-15

- **From Computer: the check of what's on the card, and folders the console refuses.** On the
  console the transfer stopped after 17 minutes with `.../sounds/ambient/nether/basalt_deltas:
  Invalid argument (os error 22)`: the folder is one of the 20 a computer copied onto the card
  on 2026-12-08 (`sounds/music`, `records`, `ambient`; the same refused ones as the music's,
  2026-12-08), and making it, though it exists, was refused. Those 17 minutes were the check of
  which files were already there, shown as "Receiving": nothing had been sent yet. Changed
  (`horizon-client-render/src/game_files.rs`):
  - **The check reads each folder once** (`read_folder`; on the console `readdir`, whose entries
    carry their `SceIoStat`, in `horizon-threads/src/vita_folder.rs`, since the render crate
    forbids unsafe code), instead of looking up each of the 27,000 files by its path, plus
    one lookup by path per folder, since the console lists folders whose files it refuses.
  - **A record of the computer's files** (`.horizon-received` in the prepared folder: SHA-256,
    size and last change): a file unchanged since it was checked isn't read and hashed again.
    It is written after the check and after the transfer, also when one stops half way.
  - **Its own stage on screen**, "Checking the files already here" (`Stage::Compare`), then
    "Receiving from your computer" counting only what is sent. `startup.log` gets
    `game files: checked N files in F folders in S s (H read whole, M MB); W to take`.
  - **A refused folder or file is deleted and made again** (`make_folder`, `create_file`);
    when the console can't delete it either, the error says to delete it from the card on a
    computer. Not yet seen on the console.
- **Second world: out of thread stacks (console, 06:31).** With the 2026-12-14 memory fix the
  arena held 137 MiB at the second world's start (first: 118), but the system's own memory, where
  thread stacks live, was down to 15 MiB at the title against 41 before the first world: the
  spill arena kept its 9 MiB (made when the first world filled the arena, never given back), and
  12 threads of the first world were still there (the culling workers, and pools that are kept
  and reused: network, chunk encoding, save compression, the meshers, the sound decoder). The
  second world's loaders then got "No more processes", and `BlockBehavior::load`'s
  `scope.spawn` panicked, ending the game. Changed:
  - **The spill arena is given back** at the title once none of its blocks is live
    (`horizon_vita_mimalloc::release_spill`, called each title frame through
    `horizon_threads::release_spill_arena`; logged "spill arena given back"). It is made again
    when a world next fills the arena. The memory line shows its live blocks.
  - **The entity and particle culling workers end** at the title (their 3 threads), started again
    in the next world.
  - **The block tables' support read runs on the loader's own thread** when its thread is
    refused, instead of panicking.
  Not yet seen on the console.
- **From Computer after deleting the refused folders: still `os error 22` (console, 17:55).**
  The user deleted the refused folders on a computer. The transfer then made
  `sounds/ambient/cave` and stopped on `sounds/ambient/nether/basalt_deltas`, with `nether`
  gone. The console answers `Invalid argument`, not `NotFound`, when asked to make a folder
  whose parent is missing (the stat traces of 06:29 show the same: `Invalid argument` under a
  missing folder). `fs::create_dir_all` makes the parents only on `NotFound`, so it gave up.
  `make_folder` (`game_files.rs`) now walks up to the first folder that exists and makes each one
  below it in turn. The Mojang download and the client jar's unpacking use it too. Not yet seen
  on the console.
- **The real cause of `os error 22`: folder depth (console, 18:46 and VitaShell tests).** With
  the parents fixed, the console still refused `basalt_deltas` inside a `nether` it had just
  made. VitaShell gets the same 0x80010016 there. Tests in VitaShell: a folder 10 levels below
  `ux0:` is made, one 11 levels down is refused, whatever its name, and an existing folder
  11 levels down can't be entered. The prepared files hold folders 8 levels deep, and
  `ux0:data/horizon/.local/horizon-client/26.3` already took 5. So every folder past level 10
  was out of reach from the first day: the music (`sounds/music/game/...`), `ambient/nether/*`,
  village and bastion structures, part of `textures/gui`. The "folders refused because a card
  reader wrote them" of 12-08 were this too; the card reader wasn't at fault.
  - The Vita keeps the game files in **`ux0:data/horizon-mc-data`**
    (`horizon_threads::vita_resources_dir`, used by `game_files::resources_dir` and the
    `--resources` default). That folder sits 2 levels down, so the deepest folder the game uses
    (8 below it) lands at level 10. Only vanilla's experimental trade-rebalance data pack goes
    deeper (9), so it stays incomplete. The name has no version in it, so it stays the same
    folder across versions.
  - `enter_platform_game_dir` moves the old folder there once (one `rename`, nothing copied;
    logged "game files moved from ... to ...").
  - SETUP.md and STATUS.md are corrected: card readers and USB mode are fine.
  Not yet seen on the console.
- **Trade rebalance left out (console, 19:2x).** In `horizon-mc-data` the transfer got through the
  music and `basalt_deltas`, then stopped on
  `data/minecraft/datapacks/trade_rebalance/data/minecraft/tags/enchantment/trades`. That's level
  11, the one place the game files still go too deep. The transfer and the jar's unpacking now
  skip each file whose folder is deeper than level 10 (`out_of_reach` in `game_files.rs`, Vita
  only), and log how many they left out. Not yet seen on the console.
- **The game files go to the top of the card: `ux0:horizon-mc-data`.** With them 1 level down,
  the deepest folder (trade rebalance, 9 below) lands at level 10, so nothing is left out. The
  bastion pools' folder (`template_pool/bastion/units/stages/rot`) moves from level 10 to level 9.
  That matters because a file inside a level-10 folder was never tested. `move_vita_resources`
  moves `.local/horizon-client/26.3` or `ux0:data/horizon-mc-data`, whichever is there.
  `out_of_reach` stays as a guard for later versions. Not yet seen on the console.
- **The screen stays on during a transfer.** The account page already called
  `sceKernelPowerTick` every 4 s while game files come in. It used
  `DISABLE_AUTO_SUSPEND`, which stops the console from suspending but still lets the screen dim and
  go dark, which looks like sleep. `vita_keep_awake` now ticks `SCE_KERNEL_POWER_TICK_DEFAULT`,
  which resets every timer as a button press would. The screen and the progress stay on until the
  transfer ends, then the usual auto-sleep comes back. Pressing the power button still sleeps
  the console and cuts the transfer. Not yet seen on the console.
- **Crackling music and sounds (reported 2026-12-15).** The sound thread mixes 1024 frames
  (21 ms) at a time into one sceAudioOut port, with nothing queued behind them. It ran at the
  same priority as the render, server and network threads (`favour_current`, base -16). Any
  wait behind one of them longer than 21 ms left the console without sound: a click. Music had
  a second gap: when its decoder (`sound stream`, base priority) hadn't finished the next 0.75 s
  piece, the mixer skipped the track for that buffer. Now:
  - the sound thread runs at base -24, ahead of every other thread (`audio_current`);
  - the music decoder runs at base -16, with the render thread, ahead of generation;
  - `latest.log` says "sound ran late: N buffers (worst X ms …), M music pieces" every 10 s
    while it happens, so a remaining crackle can be told apart.
  Not yet heard on the console.
- **The real crackle: one buffer overwritten while it played (console, 22:33).** With the raised
  priority, the player heard more crackling. `latest.log` had no "sound ran late" line in
  6 minutes: no buffer late and no music piece missing. `sceAudioOutOutput` returns as soon as
  the buffer *before* has finished, and the console then plays the new one from where it lies.
  The thread refilled that same buffer at once, overwriting the sound still playing. The raised
  priority made the refill come sooner, so the crackle got worse. `vita_audio::Port` now owns
  two buffers and fills them in turn, as SDL's Vita driver does. Its drop waits for the last one
  (`sceAudioOutOutput(port, NULL)`) before releasing. The raised priorities and the late count
  stay. Not yet heard on the console.
- **Inventory player: a log line first (2026-12-15).** The player asked for the 3D player in the
  inventory. By the code, the Vita should already draw it. The preview's faces are culled and
  sorted far to near (`player_preview_quads_no_cull`), and the overlay draws `Blend::Depth` runs
  as plain alpha, which is right for faces in that order. No console log since Dec 13 names a
  skipped menu run, and Vita3K doesn't start on this PC (llvmpipe only). `draw_player_preview`
  now logs "Vita inventory player: …" at most every 10 s: no model, or the vertex and face
  counts, the box, the texture and whether the atlas holds it, and the first face. That shows
  where the model is lost.
- **The inventory player shows (console, 2026-12-16).** The player confirmed it; the log line is
  gone again.
- **Music ticked every 0.75 s (console, 2026-12-16).** With two buffers the general crackle went,
  but the music still ticked a little faster than once a second. That is the length of a
  streamed piece (`STREAM_PIECE_FRAMES`). The handover itself is sample-exact. But the mixer
  dropped the piece it had finished (0.26 MB) on the sound thread, inside the mix. Freeing it
  takes the allocator's lock, which the console's other threads hold often (the startup trace
  counts 95,000 waits). A wait past 21 ms left the output dry. Played pieces now go back to their
  decoder through a bounded queue (`Pieces::spent`, no allocation), and it fills them again. The
  sound thread no longer frees or allocates anything while music plays. Not yet heard on the
  console; the card wasn't in the PC to read the "sound ran late" lines.
- **The player inside out in third person (console photos, 2026-12-16).** The near faces of the
  head and arms were missing, and the far insides showed through. Vanilla draws the player's body
  (and piglins', allays', vexes', the breeze's) as `entityTranslucent`, so `mobs::render` tags
  those quads `OIT_ENTITY`. The Vita put every such quad in its translucent entity pass, which
  tests depth but never writes it: right for shadows, wrong for a body. Its faces then landed in
  model order, back over front. `EntitySplit::bodies` now takes the `OIT_ENTITY` quads to their
  own pipeline: blended and depth-writing (vanilla's `ENTITY_TRANSLUCENT`), drawn just before the
  shadows, particles and translucent items, which still don't write depth.
  `entity_translucent_f` already discards empty texels, so the skin's bare outer layer writes no
  depth. Not yet seen on the console.
- **The real 0.75 s pop: the piece switch read before the piece (console, 2026-12-16).** After the
  return queue the pop stayed. `latest.log` had no "sound ran late" line, so the sound thread was
  on time and the decoder never behind: the pop was in the samples. The mixer moves to the next
  piece as soon as the coming buffer would run past the current one's end, up to a buffer (about
  940 source frames at 44.1 kHz) before it does. The next piece repeated only the last frame, so
  the position landed up to 940 frames before its start. `mix_channel` read those negative
  positions as frame 0 and extrapolated: garbage at every piece. Pieces now begin with the last
  `STREAM_OVERLAP_FRAMES` (4096) of the one before, and the switch moves the position back by
  `frames - 4096`. `a_streamed_track_mixes_as_the_whole_track` streams a track through
  `hand_over` and compares every sample with the same track mixed whole.
- **The player model and the music are right (console, 2026-12-16).** The player confirmed both.
- **Second world: no 10 MB in one piece (console, 2026-12-16).** Switching worlds ended the game
  with "invalid generator resources: block-properties.nbt: out of memory". The arena held
  128 MiB at the second world's start (first: 120), so the earlier fixes hold. But its heap
  footprint was 183 MiB against 147, the first world's churn left behind as scattered free space.
  `BlockTableFile::open` read each block table whole (`fs::read`: 10.4 MB for
  `block-properties.nbt`, 5.7 MB for `cached-collision.nbt`), and no free run was that long. The
  NBT reader now also reads a file through a window that moves forward with it
  (`nbt::read_named_streaming_file`, `Input::File`): 64 KB at a time, more only for an element
  larger than that. The block tables open that way, so none of them needs more than its largest
  element in one piece. `Cursor` keys still borrow from bytes in memory (`take_borrowed`). Test:
  `a_file_streamed_through_a_window_reads_as_its_bytes`. Not yet seen on the console.
- **The window was quadratic: "Loading block facts" for minutes (console, 2026-12-16).**
  `core.motion` took 189.6 s (3.4 s before), `core.light` as long. `Window::get` dropped what was
  read on every call, moving the rest of its 64 KB buffer each time: for 1- to 8-byte reads, up
  to half a gigabyte of moves per 64 KB of file. It now drops only when it reads more, once per
  refill. The NBT tests went from 0.23 s to 0.09 s on the PC. Not yet seen on the console.
- **Loading and the second world work (console, 2026-12-16).** The player confirmed both.
- **Far terrain never sampled on the console (log, 2026-12-16).** With LOD Distance 16, Full far
  detail and render distance 4, the overlay said "0 far tiles" for the whole session and the
  thread never logged a sampled tile. It waited for `spare_worker_may_run`: 12 MiB free in the
  mspace and no spill arena. While playing, the mspace stayed at 233 to 238 MiB of 241, and the
  spill arena, made once the arena first filled, stays made (empty) until the world closes, so
  the gate never opened. That headroom is a third chunk worker's; far terrain holds a few hundred
  KiB (256 cells of 20 bytes a tile; meshes go to the game). It now has its own gate,
  `far_terrain_may_run`: 4 MiB free in the mspace, 12 MiB by the game's count, and no block live
  in the spill arena. Not yet seen on the console.
- **Horizon Vita Sender copies over USB (2026-12-16).** The player asked for a way to point the
  sender at `ux0:` and let it copy. `vita/sender/src/usb.rs`: the window's "Or copy over USB"
  lists the memory cards it finds open (a folder with `app/` and `id.dat`, `license/` or
  `sce_sys/`, under `/run/media/$USER`, `/media`, `/mnt`, `/Volumes`, or drives D: to Z:) and
  has a folder dialog (`rfd`); a folder inside the card leads to its top, and a folder that isn't
  a card asks first. It copies what the Wi-Fi path sends (`send::paths`) into
  `horizon-mc-data/`: through `<name>.partial` then a rename, `horizon-resources.json` removed
  first and copied last, files deeper than 10 folders below `ux0:` left out. A file with the same
  size and time is kept; the same size and another time is compared byte for byte (a copy made
  by FTP or Wi-Fi) and kept with its time set, so the next copy writes only what changed. Copied
  files take the source's time. Tests: two (the copy, then again, then one change; finding the
  card's top). Not yet tried with a real card.
- **Every controller binding can be cleared (2026-12-16).** The player couldn't free D-pad Left
  (pick block) or D-pad Right (the radial menu): in Controller Settings' binds list a pressed row
  waits for a button, Start cancels, and only a keyboard's Escape unbound, which the console has
  none of. Now the action's own button, pressed while its row waits, unbinds it
  (`PadSettings::bind_pressed`, from `pad_menu.rs`); any other button binds as before. This
  applies to every action, the radial menu's opener included, and the PC's controllers too. The
  strip says so: "Press a button for this, or its own button to unbind it. %s cancels." The old
  text's translations (85 languages) were removed with it; the new line shows in English there
  until it's translated. Test: `an_actions_own_button_pressed_while_waiting_unbinds_it`. Not yet
  seen on the console.
- **The title menu's binds list couldn't take a button (console, 2026-12-16).** Asked what a
  D-pad press did while a binding waited, the player answered: the highlight moved. Controller
  Settings opened from the title menu before a world is the loading screen's menu
  (`startup_menu.rs`): the Vita's buttons reach it as keys (`set_buttons_as_keys` is turned off
  only by the game's first pad read) and nothing reads the pad, so the D-pad's arrow ended the
  wait and moved the focus, ✕'s Enter ended it too, and ○'s Escape unbound the action. In a world
  (Pause, Options) it worked: Vita3K bound Jump to D-pad Left through both the virtual pad and
  Vita3K's own arrow key. Now, on the Vita, while a binding waits in that menu the keys don't
  reach the list and the next button comes from the pad itself (`menu_vita_binding`, through
  `pad::vita::held_buttons`, the shoulders as the triggers): Start cancels, the action's own
  button unbinds it, as in the game's menus. Not yet seen on the console.
- **Pausing a world ran out of memory (console, 2026-12-17).** The player pressed START to leave a
  world after about three minutes; the game stopped with "out of memory: 249184 bytes refused; arena
  231 of 241 MiB used (heap 240), spill 4 MiB" right after "Saving and pausing game...". Memory had
  climbed to the ceiling for the whole session (227 MiB three minutes in, the spill arena in use,
  75,000 blocks overflowed to the C heap). The pause's save (`save_level_pass`) copied every changed
  chunk with its block entities at once (`with_entities`), and each copy stays in memory until the
  writer has written it. On the Vita a level's save now copies 8 chunks at a time
  (`save::SAVE_GROUP_CHUNKS`), and each group waits until fewer than 16 chunk writes are queued
  (`MAX_ASYNC_CHUNK_WRITES`, 512 elsewhere). The eager save stops at 16 queued writes (`EAGER_CHUNK_WRITES`,
  128 elsewhere). The quit save already copied one chunk at a time and gets the same 16-write limit.
  Other platforms keep one group per save. The dump (`psp2core-1797466073`, partial) only showed
  the thread stopped in `abort`. Not yet seen on the console.
- **Old worlds closed the game on opening (Vita3K, 2026-12-17).** "The Temple of Notch" (saved by
  1.7, with 1.2's `.mcr` files beside its `.mca` ones) ended the game with "upgrading …: Function not
  implemented (os error 88)". The upgrade writes each region file to a temporary file and publishes
  it with `fs::hard_link` (`RegionWriter::finish`), which fails rather than replace a file another
  writer published. The Vita's std calls `link` for it, and VitaSDK's newlib has no `link`
  (`_link_r` sets ENOSYS). On the Vita, `finish` now checks that the name is free and renames
  the temporary file into place (the Vita's `rename` replaces a file that has the name). The failed run left the world as it was: no
  `.datafix` folder, and the original region files untouched. Not yet seen in Vita3K or on the console.
