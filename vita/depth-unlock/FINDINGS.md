# Where the folder depth limit lives (firmware 3.74 console dump)

Analysed from the depth tool's dumps of `SceIofilemgr` and `SceExfatfs`, pulled off the console on
2026-12-15 (`~/vita-tools/depth-dump/`, firmware 3.74 — the test console is newer than the 3.65 we
built for, see below). Addresses are the modules' loaded addresses from `dump.txt`.

## What the limit actually is

The Vita caps a path at **16 canonicalized path components**, counted in `SceIofilemgr`'s path
resolver. It is not an exFAT rule: `SceExfatfs` has exactly one `0x80010016` site, and it is a
codepage check (a 17-entry filename-encoding jump table at `0xcc086c`), not depth. `SceExfatfs`
never parses a path separator at all — `SceIofilemgr` hands it one already-resolved component at a
time.

The counter is built in the canonicalizer at **`SceIofilemgr 0xbe41f4`**:

- `lr` is the depth, starting at 0 (`0xbe41f6`).
- each real component increments it (`0xbe42ae: add lr,lr,#1`) and is written into an array at
  `[r1, lr, lsl #3]` (`0xbe4204`) — 8 bytes per entry;
- `.` is skipped and `..` decrements it (`0xbe425e`, `0xbe4292`) — which is why reaching level 10
  through `/d03/..` still works: the limit is on the *resolved* depth, matching the depth tool's
  report exactly;
- the limit is `cmp lr, #0xf` / `ble` at **`0xbe4262`** and **`0xbe42b6`**: continue while the depth
  is ≤ 15, otherwise return `0x80010016` (`0xbe426a`–`0xbe4272`).

The same 16 shows up in the per-thread current-directory depth, stored by two small setters
(**`0xbf1904`**, **`0xbf1930`**), each bounds-checking `cmp #0xf` → `0x80010016` before writing the
depth into a 20-byte thread-local struct (`0xbe19dc` returns it; it holds a scalar, no array).

`ux0:` resolves through this same 16-slot budget, and its mount/assign prefix eats about 6 of the
slots. That leaves ~10 for everything below `ux0:` — level 10 works, level 11 is the 11th slot past
the prefix and tips the total past 16. That is the limit the port hit.

## Why it can't be removed with a plugin (safely)

The 16 is not a soft number — it is the exact size of a stack buffer with a stack canary right
behind it. In the resolver's caller `SceIofilemgr 0xbe42c0`:

- the frame is `sub sp, #0xac` (`0xbe4284`... `0xbe42d2`);
- the component array is at `sp + 0x24`;
- the stack canary is loaded into `sp + 0xa4` (`0xbe42e0: str r5,[sp,#0xa4]`, r5 from the canary
  global `0xac9f2c`), and checked at `0xbe44a4` (`cmp r2,r3; bne` → fault);
- `0x24 + 16 × 8 = 0xa4`.

So the 17th component (index 16) writes its pointer **onto the canary**. Raising the `cmp #0xf`
compares would immediately overflow this buffer into the canary and panic the kernel the first time
anyone used the extra depth.

Removing the limit therefore means growing that buffer, which means reimplementing
`SceIofilemgr`'s path resolver (`0xbe41f4` and its caller `0xbe42c0`, both reached from every
`sceIoOpen`/`sceIoMkdir`/`sceIoGetstat`) inside a kernel plugin with a larger allocation. That is a
large, high-risk kernel patch on the code path behind every file operation on the system — a bug
there corrupts saves, not just game files. It is not a one-line offset patch, and it is not worth
it for this port: the game already keeps its deepest folder at level 10 (`ux0:horizon-mc-data`,
`horizon_threads::vita_resources_dir`), so nothing is blocked.

**Verdict: no patch plugin.** The relocation to `ux0:horizon-mc-data` was the correct fix, and this
dump explains why: the limit is a fixed kernel buffer, not a toggle.

## If it were ever needed anyway

The only safe way to gain depth is to spend fewer of the 16 slots on the prefix — i.e. keep mounting
game data near the top of `ux0:` (already done). A larger-buffer resolver hook could be written and
tested in Vita3K first, but it rewrites a core kernel path and should not run on a console holding
real saves.

## Build note

The dumper was built with firmware 3.63–3.74 kernel NIDs (`SceModulemgrForKernel_363`), so it loaded
fine on this 3.74 console (`report.txt`: `load: ok`). The 3.65 build target in `CMakeLists.txt`
covers the same NID set.
