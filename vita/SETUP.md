# Horizon on the PS Vita: setting it up

Horizon is Minecraft: Java Edition 26.3 rewritten in Rust. This is its PS Vita port: single player
runs on the console itself, and you can join Java servers.

**No Minecraft files come with it.** You need your own copy of Minecraft: Java Edition. The game
files are copied from Mojang with your account, or from your own computer.

What works, what doesn't and how it's built: [STATUS.md](STATUS.md).

## What you need

| | |
|---|---|
| A PS Vita or PS TV with homebrew | HENkaku Ensō or h-encore, with taiHEN and VitaShell |
| `ur0:data/libshacccg.suprx` | **Required.** The console compiles the game's shaders with it on the first start. Get it with ShaRKF00D. |
| The DMR kernel plugin | **Recommended.** It gives the game more memory (on the test console, 16 MiB more). Untested without it: worlds may run out of memory. |
| The CapUnlocker kernel plugin | **Recommended.** It opens the 4th CPU core. Without it the game runs on 3 cores, and world generation is slower. |
| An overclocking plugin | Optional. The game raises the clocks to 444 MHz CPU and 222 MHz GPU itself. A plugin can take the CPU to 500 MHz. Overclocking adds heat. |
| About 1 GB free on `ux0:` | Game files about 700 MB, the game itself about 50 MB, plus saves and caches |
| Minecraft: Java Edition | On a Microsoft account |
| A computer on the same Wi-Fi | Windows or Linux, with the [Horizon launcher](https://playhorizon.dev). Some of the game's files are made by running Mojang's Java code, which the Vita can't run. Every setup below needs a computer once. |

Kernel plugins go under `*KERNEL` in `ur0:tai/config.txt`. Reboot after adding them.

## 1. Install

1. Copy `horizon-game.vpk` to the Vita and install it with VitaShell.
2. If the LiveArea shows a plain background, refresh it in VitaShell: press △ on `ux0:`, then
   **Refresh LiveArea**.

The app is called **Horizon** (title ID `HZNV00002`). Its LiveArea has two buttons:
- **Start** starts the game.
- **Account** (shown as **Sign In** or **Sign Out** once you've opened the game) opens the
  account page. You sign in and get the game files there.

## 2. Prepare the files on your computer

Every setup needs this step once.

1. Install the [Horizon launcher](https://playhorizon.dev) on your computer.
2. Sign in, then play Minecraft **26.3** once in it. The first start prepares the game files from
   your own Minecraft. After that the launcher keeps them in:
   - **Linux:** `~/.local/share/horizon-launcher/versions/<version>/.local/horizon-client/26.3/`
   - **Windows:** `%APPDATA%\horizon-launcher\versions\<version>\.local\horizon-client\26.3\`

   If you moved the launcher's data folder, they're in that folder instead.

This is the **prepared folder**: about 700 MB in about 28,000 files.

## 3. Get the files onto the Vita

Pick one of four ways. A and B run on the console over Wi-Fi. C copies over USB. D is a copy
by hand.

| | Mojang's files from | Your computer's files from | Needs |
|---|---|---|---|
| **A. From Mojang** | Mojang's servers (about 475 MB) | Horizon Vita Sender | A signed-in account on the Vita, a fast connection |
| **B. From Computer** | Horizon Vita Sender | Horizon Vita Sender | A signed-in account on the Vita (no Mojang download) |
| **C. Over USB** | Horizon Vita Sender | Horizon Vita Sender | VitaShell's USB mode or a card reader |
| **D. By hand** | VitaShell FTP | VitaShell FTP | An FTP client on the computer |

A, B and C use **Horizon Vita Sender**, a small program for your computer: `horizon-vita-sender`
on Linux, `horizon-vita-sender.exe` on Windows. It finds the prepared folder by itself and answers
the Vita over your local network. Nothing to type.

- The first time on Windows, allow it through the firewall when asked. It uses UDP port 47731 and
  one TCP port.
- If it says it found no files, play 26.3 once in the launcher (step 2) and press **Look Again**.
  You can also drop the prepared folder onto the program, or give the folder as its first argument.

### First: sign in on the Vita (for A and B)

1. On the LiveArea, tap **Account** / **Sign In**. A page opens before the game loads.
2. Choose **Sign In**. A code appears.
3. On a phone or computer, open `www.microsoft.com/link` and enter the code. Sign in with the
   account that owns Minecraft: Java Edition.
4. The page says **Signed in** and shows **Game Files** beside **Sign Out**.

The sign-in is stored on the memory card (`ux0:data/horizon/account.dat`), encrypted with a key
unique to your console. With it you can join online-mode servers. Single player works signed out
too, under an offline name.

### A. From Mojang

1. On the account page, choose **Game Files**, then **From Mojang**.
2. The Vita downloads the 26.3 client (41.5 MB), unpacks it, then downloads the sounds, languages
   and fonts (about 5,100 files). The page shows the stage, the percentage and the file at hand.
3. When Mojang's part is done, the page says **Waiting for your computer**. Open Horizon Vita
   Sender on your computer. The Vita finds it and takes the rest (about 130 MB in about 1,600
   files).
4. **Done**: the page says everything is on the memory card. Close it and press **Start**.

### B. From Computer

1. Open Horizon Vita Sender on your computer.
2. On the account page, choose **Game Files**, then **From Computer**.
3. The Vita first checks which files it already has (**Checking the files already here**), then
   takes the rest (**Receiving from your computer**): about 700 MB in about 28,000 files.
4. **Done**: close the page and press **Start**.

### C. Over USB

No account and no Wi-Fi: the sender copies the files to the memory card itself.

1. On the Vita, open VitaShell. In its settings (START), set the **SELECT button** to **USB**
   (USB device: Memory Card). Connect the USB cable and press SELECT. A card reader works too.
2. Open Horizon Vita Sender. Under **Or copy over USB**, press **Copy to …** for the memory card
   it found, or **Choose the Memory Card…** and pick the card's top folder (`ux0:`). Picking
   `horizon-mc-data` or another folder on the card works too.
3. It copies the files into `horizon-mc-data/` at the card's top (about 700 MB in about 28,000
   files) and leaves out what the game doesn't use. A second copy writes only what changed.
4. **Copied**: eject the memory card on the computer, leave USB mode, and press **Start**.

### D. By hand, with VitaShell

1. In VitaShell, press SELECT to start its FTP server. It shows an address like
   `ftp://192.168.1.20:1337`.
2. Connect to it with an FTP client on the computer, such as FileZilla.
3. Copy the **contents** of the prepared folder into `ux0:horizon-mc-data/`.
   You can leave out what the game doesn't use:
   - the `classes/` and `client-classes/` folders;
   - `horizon-data.bin` (the game writes its own on the first start);
   - `*.log` files and files whose names start with a dot.
4. Press **Start**. The first start takes longer: the game builds `horizon-data.bin` and its caches.

- **Keep that exact folder.** The Vita can't make or open a folder more than 10 levels below
  `ux0:` (VitaShell shows error 0x80010016), and the game files go 9 levels deep. At the top of
  the card, everything fits. A folder at a deeper place, such as
  `ux0:data/horizon/.local/horizon-client/26.3/`, leaves the music, village structures and part
  of the menus out of reach.
- The files go straight into `horizon-mc-data`, without a `26.3` folder inside it.
- A card reader or VitaShell's USB mode works too, into the same folder. Eject the card properly
  on the computer before taking it out.
- **Don't extract a zip of the folder in VitaShell.** It crashed VitaShell twice on the test
  console. Copy the folder, unzipped.

After a copy by hand, you can still run **From Computer** (way B). It fetches only what's missing
or damaged.

## 4. First start

- The first start compiles the shaders (they're cached in `ux0:data/horizon/shaders/`) and builds
  caches beside the game files. Later starts are quicker.
- The title menu shows after about 20 seconds. An existing world opens about a minute and a half
  after the start. A new world takes longer: the console generates its spawn.
- The render distance is at most 4 chunks. Video Settings has **LOD Distance**: simple far terrain
  beyond that, in the Overworld, up to 48 chunks.
- In bright light, try **Legacy Gamma** (Video Settings, under Brightness). It's the console
  editions' brighter look, and it's off by default.

## Controls

The Vita's controls are the game's controller. Rebind them in Controller Settings.

| Vita | By default |
|---|---|
| Left stick / right stick | Move / look |
| ✕ | Jump |
| ○ | Back |
| □ | Swap offhand |
| △ | Inventory |
| R / L | Attack, break / use, place |
| Rear touchpad, top left / top right | Hotbar left / right |
| Rear touchpad, bottom left / bottom right | Sprint / sneak |
| D-pad | Drop, chat, pick block, radial menu |
| START | Pause |
| SELECT | Change camera |
| Front touchscreen | The mouse: tap buttons, the on-screen keyboard's keys |

On a PS TV, a controller's L1 and R1 are the shoulders. Its L2, R2, L3 and R3 aren't read.

## Where things are on the memory card

| Path | What |
|---|---|
| `ux0:data/horizon/` | The game folder: saves, options, caches |
| `ux0:horizon-mc-data/` | The game files. They come from your own copy of Minecraft: don't share them. Earlier builds kept them in `ux0:data/horizon/.local/horizon-client/26.3/` or `ux0:horizon-mc-data/`: the game moves them on its next start. |
| `ux0:data/horizon/saves/` | Worlds. They're Java Edition worlds: copy them to and from a computer. |
| `ux0:data/horizon/logs/latest.log` | The game's log |
| `ux0:data/horizon/startup.log` | Each start, step by step, with memory and threads |
| `ux0:data/horizon/account.dat` | Your sign-in, encrypted for this console |
| `ux0:data/psp2core-*.psp2dmp` | Crash dumps (Horizon's name `HZNV00002`) |

## When something goes wrong

- **It returns to the home screen.** Keep `ux0:data/horizon/startup.log`,
  `ux0:data/horizon/logs/latest.log` and the newest `psp2core-*` dump in `ux0:data/`, and report
  them. Most crashes so far were the console running out of memory.
- **"The PS Vita can't use this folder" during a transfer** (or error 0x80010016 in VitaShell):
  the folder is more than 10 levels below `ux0:`. The game files belong in `ux0:horizon-mc-data/`
  (see way D).
- **"Could not reach Microsoft" or "Mojang's servers".** Check the Wi-Fi. A download that stalls
  goes on where it stopped, also on the next try.
- **The Vita doesn't find the computer.** Both must be on the same network. Allow the sender
  through the firewall (UDP 47731). Some routers block traffic between Wi-Fi devices ("client
  isolation"); turn that off, or use a copy by hand.
- **No music, or missing villages, after a copy by hand.** The files are in a folder too deep for
  the Vita: move them to `ux0:horizon-mc-data/`, then run From Computer to fill in anything
  missing.
- **Shaders fail to compile.** `ur0:data/libshacccg.suprx` is missing: get it with ShaRKF00D.
