# Folder depth limit: investigated, no patch

The Vita refuses folders more than 10 levels below `ux0:` (0x80010016, `EINVAL`), whatever their
names. The depth tool here dumped the kernel code that enforces it; **[FINDINGS.md](FINDINGS.md)**
has the result.

Short version: the limit is **16 canonicalized path components** in `SceIofilemgr`'s path resolver,
and it is the exact size of a stack buffer fenced by a stack canary (`0x24 + 16×8 = 0xa4`, the
canary slot). The `ux0:` prefix eats ~6 slots, leaving ~10. It **cannot** be lifted by patching the
limit compare — the 17th component writes onto the canary and panics the kernel. Removing it means
reimplementing the resolver (on the path behind every file operation) with a bigger buffer: a large,
risky kernel patch that isn't worth it, because the game already keeps its files shallow
(`ux0:horizon-mc-data`). So there is no patch plugin — only the dumper that produced the finding.

The dumper is C (VitaSDK, taiHEN); a kernel module can't be written in Rust with the Vita's
toolchain. It is not part of the game.

## What the depth tool does

- Makes `ux0:data/hzdepth/d03/d04/...` one level at a time until the Vita refuses. At each level
  it also writes a file and opens and stats the folder. It does the same under `ur0:data/hzdepth`
  (ux0 and ur0 are both exFAT). Then it reaches the deepest folder through longer paths
  (`/.`, `/d03/..`, `//`). This shows whether the limit counts parts of the path string or real
  folders. Every test folder is removed again.
- Loads `depth_dump.skprx` with taiHEN at run time. It is not added to `config.txt`, so no reboot
  is needed. The module copies the memory segments of `SceIofilemgr` and `SceExfatfs` to files,
  lists every kernel module's address, and unloads. It only reads memory.
- Writes everything to `ux0:data/horizon-depth/`: `report.txt`, `dump.txt` and
  `Sce*_seg*_*.bin`.

The kernel module uses firmware 3.63 to 3.74 NIDs (`SceModulemgrForKernel_363`). On 3.60 it
won't load (the tool reports the error), and nothing else happens.

The dumps are Sony's code: keep them off the repository and out of anything shared.

## Build

```sh
export VITASDK=$HOME/vitasdk PATH=$HOME/vitasdk/bin:$PATH
cmake -S vita/depth-unlock -B /tmp/depth-build && cmake --build /tmp/depth-build
```

`DEBUGSCREEN_DIR` points to the VitaSDK samples' `common/` folder (default
`~/vita-tools/samples/common`).
