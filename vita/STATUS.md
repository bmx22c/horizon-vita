# Horizon on the PS Vita: what works, what doesn't, how it's built

The state of the port in December 2026. Setting it up: [SETUP.md](SETUP.md). The day-by-day
development log, with the measurements behind each change: [README.md](README.md).

## In short

- **Runs on the console:** single player on its own server thread, as on the PC. Worlds are
  created, generated, saved and reopened, in the Overworld, the Nether and the End. The gameplay code
  is the PC's: survival and creative, commands, redstone, mobs, villagers, the dragon. Java servers
  work too, online mode included once signed in.
- **30 FPS, locked.** It holds 30 standing still and in built-up areas. It drops while walking
  into terrain that's still generating, and in very busy server lobbies.
- **Memory is the hard limit.** The console has about 240 MiB for the game, where the PC uses
  500 MB or more. Most of the work went there, and most crashes so far were out of memory.
- **Experimental.** Expect crashes, and back up worlds you care about.

## Requirements

| | Why |
|---|---|
| `ur0:data/libshacccg.suprx` (ShaRKF00D) | **Required.** The shaders are compiled on the console on the first start (vitaShaRK), then cached. |
| DMR kernel plugin | **Recommended.** It opens `sceAppMgrGrowMemory` to the game. The allocator asks for 125, 64, 32, 16 then 8 MiB more, and takes the largest it gets (16 on the test console). Untested without it. |
| CapUnlocker kernel plugin | **Recommended.** It opens the 4th core to applications. Without it, threads run on 3 cores. |
| Overclocking plugin | Optional. The game asks for the stock maximum itself (CPU 444 MHz, GPU 222 MHz, bus 222, crossbar 166) and keeps a higher overclock if one is set. |
| Your own Minecraft: Java Edition | The game files are made from it. None ship with Horizon. |
| A computer, once | About 130 MB of the game files come from running Mojang's code in Java (block facts, collision shapes, world generation tables, entity models). The Vita can't run it: no Java 25, and the exporters need 512 to 768 MB of heap each. |

## Missing

### Drawing

- **Shader packs and resource-pack post effects.** They belong to the PC's renderer (wgpu), which
  the Vita doesn't use.
- **Fabulous graphics, HDR and the PC's other render passes.** For example, its transparency
  sorting and upscalers.
- **Mipmaps.** Textures are sampled at full size at every distance, so far blocks shimmer.
- **The title panorama.** Menus outside a world use the old tiled dirt background. The panorama's
  textures alone were 36 MB.
- **In menus, some drawing isn't done yet**, and is named once in the log:
  - pictures with their own texture;
  - the player model and other 3D models in menus;
  - subtractive blending;
  - resource packs' custom item glint (CIT);
  - the End portal's fill inside menus.

  Menu scissoring (clipping to a box) isn't applied yet.
- **Far terrain (LOD) is partial.** It's Overworld and single player only, with no trees, and no
  blend between detail levels. It has about 2.4 MiB of video memory, so the farthest tiles of a
  hilly view may not fit.
- **The charged creeper's swirl and the dragon's death rays** on entities.
- **A PS TV controller's L2, R2, L3 and R3** aren't read: only its L1 and R1, as the shoulders.

### Systems

- **Code mods.** Native mods (they run in child processes) and wasm mods (wasmtime has no 32-bit
  ARM backend) are refused. Content mods (`.hmod`) aren't affected, but they're untested on the
  console.
- **Play with Friends, Discord presence, the heartbeat.** These aren't in the console build.
- **The system clipboard.** The clipboard works inside the game only.
- **The memory card's free space** is reported as unknown.
- **Making the Java-made game files on the console.** A computer is needed once (see Requirements).

## Different from the PC (on purpose)

- **Render and simulation distance at most 4 chunks.** World generation still covers vanilla's
  radius around the player (full chunks to the view distance + 2, proto chunks + 4), so what
  ticks around you is vanilla's.
- **Graphics close to Fast.** Clouds are flat. Rain and snow fall within 5 blocks of you. Block
  entities are drawn within 4 chunks, at most the 96 nearest in view. Particles are capped at 768
  a frame. The glowing outline is a flat ring, not blurred.
- **Entity Limit** (Video Settings, on by default, Vita only): at most the 24,576 entity vertices
  nearest the camera are drawn. Busy server lobbies (holograms, NPCs) otherwise fell to about
  1 FPS.
- **Legacy Gamma** (Video Settings, off by default, Vita only): the console editions' brighter
  gamma over the whole picture, for bright rooms and sunlight.
- **Smaller caches everywhere.** Biomes, density lattices and carvers are cut to 1/8 to 1/16 of the
  PC's, and the decoded sounds to 2 MiB. A cache miss computes the same values again, so terrain
  is the same.
- **Music and records stream** from the card, 0.75 s at a time, instead of being decoded whole.
- **Region files are compressed at zlib level 1** instead of vanilla's 6. The files are somewhat
  larger, and vanilla and the PC read them the same way.
- **A dimension you leave closes at once** (vanilla keeps it a while), and the Overworld closes too
  while nobody is in it. It's reopened from the save when you come back.
- **Leaving a world drops its tables** (worldgen data, loot, synced registries, recipes) instead of
  keeping them for a quick return. Opening another world loads them again.
- **Smooth lighting** follows vanilla's ambient occlusion on the terrain. Entities get vanilla's
  directional shade per face.
- **Sky colour** is the camera's biome, without vanilla's blend over the biomes around it.

## Known problems

- **Generation speed.** The console makes about 3 to 5 new chunks a second. A proto chunk is about
  250 ms of CPU, about 100 times the PC's. Walking into new terrain takes 35 to 115 ms a frame
  (under 30 FPS), and chunks can appear late. Already-generated worlds play much better.
- **Memory near the limit.** In the Nether's generation, the arena comes within a few MiB of the
  ceiling. Long sessions exploring new terrain are the most likely to crash.
- **Entering a second world** in one session crashed several times (memory, then thread stacks).
  The latest fixes (2026-12-15) haven't been confirmed on the console yet. If it happens, restart
  the game between worlds.
- **The Vita can't reach folders more than 10 levels below `ux0:`.** So the game files live at
  the top of the memory card, in `ux0:horizon-mc-data/`: their deepest folder lands exactly at
  level 10. Before 2026-12-15 they sat 4 levels deeper, and the music, village and bastion
  structures and part of the GUI textures were out of reach. The game moves old files there on
  its first start.
- **Busy servers.** Each entity's client tick still runs. In a crowded lobby the client's tick took
  about 190 ms, so packets waited.
- **Load times.** The title menu takes about 20 s, and an existing world about 1.5 minutes. The
  first start after installing or copying files is longer, because it builds caches.
- **Untested:** content mods, LAN between two consoles, a Windows PC running Horizon Vita Sender,
  and a console without DMR.

## The renderer

- **Native sceGxm** (`vita/gxm`, crate `horizon-vita-gxm`). vitaGL and vkvita couldn't run Horizon's
  WGSL shaders (array textures, unsigned integers, bit casts, RGBA16F targets). The PC's wgpu
  renderer (141,000 lines) is still compiled in but never opens a device.
- **Cg shaders** (`vita/gxm/shaders/*.cg`), compiled on the console by vitaShaRK on the first run
  and cached in `ux0:data/horizon/shaders/`.
  - Precision is chosen per value: `float` for positions, full precision for atlas UVs, `half`
    for colour arithmetic.
- **30 FPS locked:** triple-buffered display, a flip every second vertical blank. The overlay tags
  each 5-second window **[CPU-bound]** or **[GPU-bound]**.
- **One scene per frame, depth never stored.** The GPU is tile-based, so anything that splits a
  scene flushes tiles. Legacy Gamma's extra full-screen pass is the one exception.
- **No MSAA.** Fill rate is the scarce resource.
- **Terrain:**
  - Meshed on two worker threads into 16-byte vertices: position and light in four `s16`, atlas
    UV in two `u16`, RGBA colour.
  - Stored in VMEM, nearest sections first.
  - Culled against the frustum on the CPU, back faces culled.
  - Drawn in three passes: opaque, cut-out, then translucent far to near.
- **Blocks without the PC's model tables:** the console keeps a lean form of the baked block
  models, 32 bytes a quad, shared between states. The full tables are about 70 MB (baked models,
  face visibility, sprites).
- **What's drawn:**
  - fluids with sloped surfaces;
  - biome blend;
  - random block variants;
  - animated textures, stepped at 20 Hz;
  - breaking cracks and the block outline;
  - entities, the hand, armour and the enchantment glint;
  - block entities, with the PC's renderers;
  - the End portal's layers, beacon and gateway beams;
  - the sky, sun, moon phases, stars and flat clouds;
  - rain and snow, particles;
  - screen effects (portal, pumpkin, powder snow, nausea, under water, fire);
  - the glowing outline, through an 8-bit stencil;
  - far terrain in 12-byte vertices.
- **The HUD and menus** are the game's own overlay batch and atlas, the same data the PC's
  renderer draws. The menu atlas is cut to 4096 x 4096.
- **The account and game files page** opens from the LiveArea before the game loads. The CPU draws
  it into one framebuffer, without GXM.

## How it runs: the port's work

- **The whole game client compiles for the Vita** (`armv7-sony-vita-newlibeabihf`, Rust nightly,
  `build-std`). Rather than rewriting gameplay, the platform libraries under it were ported:
  - a winit backend for the Vita (screen, buttons, touch);
  - the Vita's own sound output (sceAudioOut, 48 kHz);
  - the controls through Horizon's controller layer;
  - stand-ins for cap-std, fs4 and mimalloc (newlib has no `mmap` and no `*at` calls);
  - ring's 32-bit ARM assembly for HTTPS;
  - and a few small `target_os = "vita"` branches next to existing Android ones.
- **Single player runs on a server thread** with the window as its client, exactly as on the PC.
  Vanilla behaviour isn't forked for the console.

## Optimisations made for the console

### Memory

- **An allocator of its own** over one `sceClibMspace` arena of about 241 MiB:
  - a per-thread cache for blocks up to 1 KiB;
  - slab pages without headers for small blocks (the console's mspace adds a header to each
    block: at one spawn it held 239 MiB for 211 MiB in use);
  - sizes rounded to multiples of 8;
  - a spill arena for when the main arena fills, given back to the system at the title.
- **Thread stacks sized per thread:** most take 256 KiB to 1 MiB instead of 2 MiB. A world's stacks went
  from about 46 to 25 MiB. Thread stacks are system memory, outside the arena.
- **The title panorama and the atlas's RAM copy dropped**, and the menu atlas cut from 4096 x 7168.
- **The server and the client share one copy** of items, recipes and their tables (single player,
  no packs or mods). In Vita3K, a world's spawn went from 210 to 180 MiB in use.
- **World generation's mob tables shared with the game's** instead of a second copy (12 MB).
- **Generation gives back its scratch memory after each chunk**, and its caches are capped.
- **One zlib compressor per thread**, reused for every chunk saved.
- **A world you leave releases everything** it held:
  - the worldgen data, live features and loot;
  - the synced registries;
  - its terrain in video memory;
  - its culling threads.

### Loading

- **About 15 minutes to a world at first; about 1.5 minutes now.**
- **Caches of decoded tables on the card:**
  - block facts (the 55.7 MB `gameplay-facts.json` decodes once);
  - the lean block models;
  - block registry and behaviour snapshots.

  They're keyed by file sizes and times, not by hashing 84 MB at every start.
- **Folder listings and folders of small files read from `horizon-data.bin`'s index**, in 1 MiB
  reads. The memory card answers each file lookup in tens of milliseconds, and the recipe folder
  alone is 2,000 files: 63 s down to under a second.
- **Loads that run one after another on the console** where running them side by side only added
  memory peaks.
- **`pthread_create` wrapped** so every new thread may run on every core. VitaSDK's default put
  them all on one.

### Speed while playing

- **Thread priorities:** the frame, the server tick and the client's network ahead of world
  generation, the stronghold search at idle priority.
- **World generation's density functions in NEON lanes** (`horizon_core::lanes`). LLVM never
  vectorises float loops for 32-bit ARM. Terrain stays bit-identical to the PC's and vanilla's for
  every seed.
- **World generation built as one codegen unit:** about 10% faster noise.
- **Entities culled to the view**, and lit once per face instead of per vertex.
- **Explosions near the dragon:** the exposure rays answer empty cells from a grid. A blast in
  the End used to hold the server 2.5 to 5 s.
- **The stronghold search** runs a ring at a time at idle priority, so a closed world is let go
  between rings.

### Network and files

- **A 4 MiB network pool** started by the game. Newlib's default 140 KiB failed downloads, then DNS.
- **Downloads resume** where they stopped (HTTP ranges).
- **The computer transfer** batches files, 512 or 8 MB per request, each checked by SHA-256. It
  reads each folder on the card once and keeps a record of verified files, so a second check
  doesn't hash them again.

## Licences and credits

- **Horizon:** the Rust rewrite this port builds on.
- **VitaSDK:** the toolchain. **Rust's `armv7-sony-vita-newlibeabihf` target.**
- **vitaShaRK** (LGPL-3.0, statically linked): the runtime shader compiler. A release must allow
  relinking, or ship precompiled shaders and leave vitaShaRK out.
- **Vita3K:** for testing without a console.
- **ShaRKF00D, DMR, CapUnlocker:** the system pieces players install.
- **Legacy Gamma:** follows the technique Legacy4J uses (read for the technique only).

Minecraft is a trademark of Mojang Synergies AB. Horizon isn't affiliated with Mojang or
Microsoft, and includes none of their files.
