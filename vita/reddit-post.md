**Title:** [Release] Horizon: Minecraft Java Edition 26.3 (Rust rewrite) running natively on the PS Vita, single player and servers

---

Hi r/vitahacks!

I've been porting **Horizon** to the Vita. Horizon is a rewrite of Minecraft: Java Edition 26.3 in
Rust. This isn't a streaming client or a Pocket/Bedrock port: the Java game itself runs on the
console. Single player runs on its own server thread like on PC, with real world generation,
saves, the Nether and the End, and you can join Java servers too.

It's **experimental**. It runs, it's playable, and it still crashes sometimes. Details below.

**What it does**

* Single player: create, generate, save and reopen worlds (Java Edition format: copy them to and
  from your PC). Survival and creative, mobs, redstone, commands, the dragon.
* Java servers, including online-mode ones: sign in with your Microsoft account from the app's
  LiveArea.
* **30 FPS, locked**, on a native sceGxm renderer written for the Vita (no vitaGL).
* Smooth lighting, biome blend, animated textures, entities, block entities, particles, rain and
  snow, sky and moon phases, the End portal and beacon beams.
* Simple far terrain (LOD) past the render distance, up to 48 chunks.
* **Legacy Gamma**: an optional brighter look like the console editions, for playing outside.
* The Vita's controls map to the game's controller layer, rebindable. The rear touchpad is the
  hotbar, sprint and sneak, and the front touchscreen is the mouse.

**What you need**

* A hacked Vita or PS TV (HENkaku Ensō / h-encore, VitaShell).
* `ur0:data/libshacccg.suprx` (get it with ShaRKF00D). **Required**: shaders are compiled on the
  first start.
* **DMR** and **CapUnlocker** kernel plugins, recommended: more memory, and the 4th core.
* About 1 GB free on ux0.
* **Your own Minecraft: Java Edition.** No Mojang files are included.
* A PC (Windows or Linux) once, with the Horizon launcher. Part of the game files come from
  running Mojang's Java code, which the Vita can't run.

**Getting the game files** (all explained in the setup guide)

1. **From Mojang:** sign in on the Vita and it downloads the game itself. A small PC app, Horizon
   Vita Sender, sends the rest over Wi-Fi.
2. **From Computer:** everything comes over Wi-Fi from Horizon Vita Sender, with no Mojang
   download on the Vita.
3. **By hand:** copy the prepared folder to `ux0:horizon-mc-data/` (VitaShell's FTP, USB mode or a
   card reader).

**What to expect**

* Render distance is capped at 4 chunks (plus the far terrain).
* Title menu in about 20 s, an existing world in about 1.5 min. The first start is longer, while
  it builds caches.
* World generation is the bottleneck: the Vita makes about 3 to 5 chunks a second. Walking into
  new terrain drops under 30 FPS; already explored areas hold 30.
* Memory is tight: the game has about 240 MiB to work with. Long trips into new terrain and
  switching worlds a lot are the most likely to crash.
* Not there yet: shader packs, mipmaps, the title panorama, the player model in the inventory,
  code mods.

The full list of what's missing, different and broken, plus how it's built (renderer, custom
allocator, NEON world generation, load caches...), is in STATUS.md.

**Downloads and guides**

* VPK: [link]
* Horizon Vita Sender (Windows / Linux): [link]
* Setup guide: [link to SETUP.md]
* Status, known issues and technical notes: [link to STATUS.md]
* Source: [link]

**If it crashes**, please send `ux0:data/horizon/startup.log`, `ux0:data/horizon/logs/latest.log`
and the newest `ux0:data/psp2core-*.psp2dmp`. They say exactly where it ran out.

Thanks to the Horizon project, the VitaSDK team, the authors of vitaShaRK, ShaRKF00D, DMR and
CapUnlocker, and the Vita3K team.

*Minecraft is a trademark of Mojang. This project isn't affiliated with Mojang or Microsoft and
includes none of their files: you need to own the game.*
