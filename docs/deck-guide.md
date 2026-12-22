# Haiku-Deck — Linux / Steam Deck guide

Haiku-Deck is a fork of [tyle-beep/Haiku](https://github.com/tyle-beep/Haiku)
(Fire Emblem Fates Special Edition statically recompiled to native code with a
Rust + Vulkan renderer). This fork adds a **native Linux/Steam Deck build** and
a set of renderer performance features aimed at the Steam Deck's GPU. Fixes
live in the engine code and defaults; no device, governor or system tuning is
required.

This guide documents the fork's features, runtime knobs, profiling and build
steps. For the measured history see
[`deck-performance.md`](deck-performance.md); for the port summary see
[`deck-port-summary.md`](deck-port-summary.md).

## Game files are not included

As with upstream Haiku, **neither this repository nor any release contains any
part of Fire Emblem Fates**. You must provide your own legally obtained,
decrypted Fire Emblem Fates Special Edition dump (US, European or Japanese)
and build the game's files on your own machine, exactly as upstream's
Getting started describes (Haiku Setup, or the headless setup CLI for Linux).
The bundle described below is the result of that local build; the game files
under `games/` come from your dump and must not be shared.

## Running the Linux bundle

The Steam Deck release bundle is a folder laid out like this:

```
HaikuDeck-EUR-144/
  Haiku -> launch.sh        entry point (add this to Steam as a Non-Steam Game)
  Haiku.bin                 engine binary
  launch.sh                 production launch: native graphics, FIFO present, PVL on
  launch-profiling.sh             profiling launch: draw stats, GPU times, MangoHud, perf log
  launch-mako.sh        optional MAKO 2x frame generation (runs setup if missing)
  setup.sh                  Linux/Deck setup wizard (optional MAKO, default on)
  runtime/lib64/            bundled glibc loader/libraries for older SteamOS
  games/<version>/          game files you built from your own dump (not in repo)
  userdata/haiku/           settings.toml, saves, haiku.log
```

- Run `./launch.sh` (or the `Haiku` symlink) from Konsole to see errors.
- The first run of `launch.sh` / `launch-profiling.sh` opens the setup wizard
  (`setup.sh`): its **MAKO frame generation** component is checked by default
  and, if accepted, downloads the latest MAKO Renderer Linux archive from the
  MAKO project on GitHub and installs it into `~/.local` (no game files or
  MAKO files are shipped with Haiku). Unchecking it or pressing **Skip** leaves
  it out; the choice is remembered in `userdata/haiku/.setup-done`. Re-run
  `./setup.sh` any time. `HAIKU_SKIP_SETUP=1` skips the wizard and
  `FATES_MAKO=0` disables MAKO for a launch.
- In Steam: **Add a Non-Steam Game**, browse to `HaikuDeck-EUR-144/Haiku`
  (or `launch.sh`), and launch it.
- `HAIKU_HOME` is set to the bundle folder by `launch.sh`, so settings
  (`userdata/haiku/settings.toml`), saves and mods stay inside the folder.
- Defaults on a Steam Deck (auto-detected via `/sys` product name
  Jupiter/Galileo, or forced with `HAIKU_DECK=1` / `HAIKU_DECK=0`):
  `resolution = 2` (2× the 3DS 400×240), `full_draw_distance = false`,
  `fps_cap = 30`, `smooth_30fps = true`. Existing settings files are never
  overwritten; these only fill in missing values.
- To see performance stats on screen, run `launch-profiling.sh` (MangoHud overlay and
  per-120-frame draw stats/GPU times) or set `MANGOHUD=1` yourself.

## Renderer features added in this fork

All features are in the engine's renderer code (`source/gfx/src/` and
`vendor/zakuro/`), enabled by default where noted, and can be switched off for
A/B testing.

### Per-vertex lighting (`pvl.rs`)

The 3DS computes PICA lighting per vertex; the original Haiku renderer
computes it per pixel, which is heavy on the Deck's GPU. With
`FATES_GFX_PVL=1` (strict) or `=2` (relaxed), eligible shaded draws move the
lighting into a lit `shade.vert` build and pass two extra varyings; the
fragment stage only quantizes and runs the combiners. Shadow-map lookups, bump
mapping and `writes_depth` draws stay per-pixel. Strict allows directional
lights only (no view-dependent terms); relaxed also allows positional lights,
attenuation, spotlights and specular as Gouraud approximations (closer to what
the 3DS did). Mode-3 pipelines are baked per config on the pipeline worker and
their fragment words persist in `fates-gfx-words.bin`.

- `FATES_GFX_PVL=1` strict — default in `launch.sh` / `launch-profiling.sh`
- `FATES_GFX_PVL=2` relaxed
- `FATES_GFX_PVL=0` or unset — off (per-pixel lighting only)

### Async shadow readback (`shadow.rs`)

The native shadow pass renders a 100×100 shadow map, reads it back, blurs on
the CPU and re-uploads it. On the Deck's RADV the shared graphics queue made
the original synchronous submit wait ~46 ms behind the presented frame (a
~50 ms hitch per shadow update). v9 submits the shadow pass without waiting,
collects the pixels once its fence signals (dedicated readback renderer if a
side queue exists), keeps the previous shadow surface until the new one is
ready, and polls from the frame hook.

- default on; `FATES_GFX_SHADOW_ASYNC=0` restores the synchronous readback
- `FATES_GFX_SHADOW_DIV=n` (1..8) renders the shadow map at 1/n size

### Translated vertex programs (`vsprog.rs`)

The game's PICA vertex programs are normally interpreted per vertex by
`shade.vert` (a loop/switch interpreter). The fork translates each program
once into the `run()` body of a copy of the very `shade.vert` the draw would
use, compiles it on a background worker into a translated pipeline (its own
pipeline cache, `fates-gfx-vs.bin`), and falls back to the interpreter until
it is ready. Dead interpreter helpers are stripped from translated shaders.

- default on; `FATES_VSPROG=0` disables translation
- `FATES_VSPROG_WAIT=1` has a draw wait for its translated pipeline (tests)
- `FATES_VSPROG_ALT=1` alternates translated/interpreted top renders for A/B
  (with `FATES_VSPROG_PROBE=<name>`, dev only)

### Scalarized vertex program state (`vsprog.rs`)

Translated programs originally kept the interpreter's 16-entry `inputs`,
`temps` and `outputs` `vec4` arrays. Constant-index accesses are now rewritten
to scalar locals, only the input registers the program uses are fetched from
the vertex buffer, and the dead interpreter helpers are removed. On the Deck's
RADV this cut the largest translated vertex shader from ~39,000 instructions /
256 VGPRs / hundreds of spills to ~7,200 instructions / 72 VGPRs / 0 spills and
raised occupancy from 4 to 14 subgroups per SIMD.

- default on; `FATES_GFX_VSCALAR=0` restores the old array path

### Fast vertex multiply (v11, `render/shaded.rs`)

The translated `shade.vert` source's `multiply()` guarded every multiply with
an `isnan` check (zero instead of NaN for 0×inf). Removing that guard changes
nothing for finite vertex data and cuts vertex work (~14% on the heavy battle
GPU time in testing); `FATES_GFX_FASTMUL=0` restores the guarded multiply.

### Fractional FSR 1.0 (`render/fsr.rs`)

FSR 1.0 (EASU + RCAS) can render display 0 at a fractional scale and upscale to
the window. It is off by default because the native 853×480 picture was
preferred; the option remains for low-power/high-resolution use.

- `FATES_GFX_FSR=1.5` → 569×320 internal, 853×480 output (also 1.25, 1.33,
  2..4; unset or 0 off)
- `FATES_GFX_FSR_SHARP=0..1` RCAS sharpness (default 0.4)

### Draw-distance grass batching (`overrides/drawdist.c`, `drawdist.rs`)

The **Full Draw Distance** setting draws far grass/objects without pop-in.
`drawdist.c` batches the field's tufts (thousands on the prologue battle field)
into instanced draws, one carrier draw per tuft kind, by moving a palette row's
translation and the wind uniform per instance in `shade.vert`. Off by default
on Deck (the setting is `full_draw_distance` in `settings.toml` / Options).

- `FATES_DRAWDIST=1` / `=0` overrides the setting (tests)
- `FATES_DRAWDIST_LOG=1` logs the grass per field and frame
- `FATES_DRAWDIST_NEAR=r`, `FATES_DRAWDIST_NOWIND=1` (dev comparisons)

### Optional MAKO frame generation (`source/src/mako.rs`)

MAKO Renderer is an external Vulkan implicit layer that generates in-between
frames (2×). **It is not redistributed with Haiku**: the layer is
GPL-3.0-or-later, and the default FG model/runtime is CC BY-NC 4.0 with a
non-commercial research/educational-use restriction. Haiku only wires up a
MAKO installation you obtain and install yourself.

How to set it up:

1. Run `./setup.sh` (or simply the first launch of `launch.sh` /
   `launch-profiling.sh`). The wizard's **MAKO frame generation** component is
   checked by default. Clicking **Continue** downloads the latest official
   MAKO Renderer Linux archive from the MAKO project on GitHub
   (<https://github.com/eugeniosegala/MAKO>) and unpacks it into `~/.local`
   (or `--prefix DIR` / `FATES_MAKO_INSTALL_PREFIX`). Clicking **Skip**
   installs nothing. `setup.sh --install-mako` does the same non-interactively.
   Haiku neither bundles nor ships MAKO files, and the setup step needs an
   internet connection.
2. If you prefer a manual install instead of the wizard, make MAKO
   discoverable in one of these ways:
   - run MAKO's own installer for your user (its usual `~/.local` prefix), or
   - unpack the MAKO Renderer archive and point `FATES_MAKO_DIR` at the
     unpacked folder (it must contain
     `share/mako-render/vulkan/implicit_layer.d/VkLayer_MAKO_render.json`),
     or
   - unpack it as a `mako/` folder beside the Haiku executable.
3. Once installed, MAKO is found and enabled by default on every launch (set
   `FATES_MAKO=0` or `DISABLE_MAKO=1` to turn it off). Launch with
   `./launch-mako.sh` to force the setup step if it is missing and to add
   the fps overlay; `launch-mako.sh` forwards to `launch-profiling.sh`. You can
   also set `FATES_MAKO=1` and `FATES_MAKO_DIR=<prefix>` yourself with
   `launch.sh` or `launch-profiling.sh`.
4. Check the game's stdout or `userdata/haiku/haiku.log` for
   `MAKO Renderer: render layer active; identity=VK_LAYER_MAKO_render`; with
   `FATES_MAKO_OVERLAY=1` MAKO's fps overlay appears while it is active.
5. Turn it off with `FATES_MAKO=0` or `DISABLE_MAKO=1`; `HAIKU_SKIP_SETUP=1`
   skips the first-run wizard.

Options: `FATES_MAKO_MULTIPLIER=2` (frame multiplier), `FATES_MAKO_OVERLAY=1`
(fps overlay). The app sets `VK_IMPLICIT_LAYER_PATH`, `VK_INSTANCE_LAYERS`,
`ENABLE_MAKO=1`, `MAKO_ENV=1`, `MAKO_FRAME_GENERATION_ENABLED=1`,
`MAKO_FRAME_GENERATION_PROVISIONED=1` and `DISABLE_GAMESCOPE_WSI=1` before
Vulkan initialisation; nothing is installed system-wide.

Licensing/credit: because MAKO is not included in Haiku, you are responsible
for obtaining it lawfully and for following its own terms (including keeping
its notices, the "MAKO FG by Eugenio Segala" credit where required, and the
non-commercial/research limitations of the FG model). Do not redistribute
MAKO files as part of a Haiku bundle.

Performance in testing on a Deck: MAKO 2× presented ~55 fps from ~27 real fps
but cost ~3–4 ms of real GPU time; the native build without MAKO had the
higher real frame rate. Use it if you prefer smoother presentation.

## Environment variables

| Variable | Default | Purpose |
|---|---|---|
| `FATES_GFX_PVL` | 1 in bundle launch scripts | Per-vertex lighting: 1 strict, 2 relaxed, 0/unset off |
| `FATES_GFX_VSCALAR` | on | Scalarized translated vertex state; `0` restores arrays |
| `FATES_GFX_FASTMUL` | on | Plain vertex multiply; `0` restores NaN-guarded multiply |
| `FATES_VSPROG` | on | Translated vertex programs; `0` = interpreted |
| `FATES_VSPROG_WAIT` | off | `1` waits for translated pipeline (tests) |
| `FATES_VSPROG_ALT` / `FATES_VSPROG_PROBE` | off | Dev A/B alternation |
| `FATES_GFX_SHADOW_ASYNC` | on | Async shadow readback; `0` synchronous |
| `FATES_GFX_SHADOW_DIV` | 1 | Shadow map downscale 1..8 |
| `FATES_GFX_FSR` | off | Fractional FSR scale 1.25..4 (`1.5` = 569×320) |
| `FATES_GFX_FSR_SHARP` | 0.4 | FSR RCAS sharpness 0..1 |
| `FATES_GFX_SHADOW` | on | `0` = emulated shadows (slower, test only) |
| `FATES_DRAWDIST` | setting | Override Full Draw Distance (`1`/`0`) |
| `FATES_DRAWDIST_LOG` | off | Log grass/batch activity |
| `FATES_MAKO` / `FATES_MAKO_DIR` | off | Enable external MAKO layer from prefix |
| `FATES_MAKO_MULTIPLIER` / `FATES_MAKO_OVERLAY` | 2 / off | MAKO frame multiplier / fps overlay |
| `HAIKU_DECK` | auto | `1`/`0` forces the Steam Deck default profile |
| `HAIKU_SKIP_SETUP` | off | `1` skips the first-run `setup.sh` wizard |
| `HAIKU_HOME` | bundle dir | Portable root for `userdata/` and `cache/` |
| `ZAKURO_PRESENT_MODE` | fifo | Presentation mode (fifo/mailbox/immediate) |

### Profiling and diagnostics

- `FATES_GFX_DRAW_STATS=1` — per-display draw stats every 120 frames (shaded
  draw feature percentages, pvl coverage, indices/frame)
- `FATES_GFX_GPU_TIME=1` — per-display GPU pass timing samples
- `FATES_GFX_PERF=N` — profiler breakdown every N frames (categories: render,
  prepare, shaded, uploads, pipelines, wait, shadow pass/blur, etc.)
- `FATES_SMOOTH_LOG=<path>` — per-frame timing log (`/tmp/haiku-smooth.log`)
- `FATES_GFX_PIPELINE_CACHE=0` — do not read/write pipeline caches
- `FATES_GFX_BAKE_THREADS=n` — naga bake pool size (default 3)
- `MANGOHUD=1` — MangoHud overlay if installed

`launch-profiling.sh` turns on draw stats, GPU timing, the perf profiler, the smooth
log and MangoHud for profiling. The game log is
`<bundle>/userdata/haiku/haiku.log`; the engine's caches are under the bundle's
`cache`/`games/<version>/cache/haiku/pipelines/` (`fates-gfx.bin`,
`fates-gfx-shaded.bin`, `fates-gfx-vs.bin`, `fates-gfx-words.bin`). A cold
cache compiles translated and specialised pipelines on first use (several
seconds of first-battle hitches); subsequent runs warm-start from the caches.

## Building and testing on Linux

Requirements: Rust (stable), gcc, ALSA and libudev development packages; SDL3
and Vulkan are loaded at runtime. A distrobox/container with these is fine
(e.g. `distrobox enter haiku-dev -- ...`).

```bash
cargo build --release --manifest-path source/Cargo.toml     # -> source/target/release/Haiku
cargo test --release -p fates-gfx --manifest-path source/Cargo.toml
```

Copy the binary into the bundle as `Haiku.bin` (or `Haiku.bin.vN` alongside a
launcher). The game files under `games/<version>/` are built from your own
dump with `Haiku Setup` / the headless builder; they are never included in the
repository or a release. Upstream's Windows build notes below
still apply to the upstream code; the Linux port builds `game.so` instead of
`game.dll`.

When testing renderer changes on a Deck: launch via `launch-profiling.sh`, note the
warm-cache numbers, and A/B one knob at a time (`FATES_GFX_VSCALAR=0`,
`FATES_GFX_FASTMUL=0`, `FATES_GFX_PVL=0/2`, `FATES_GFX_SHADOW_ASYNC=0`,
`FATES_VSPROG=0`), checking both `gfx-draw-stats`/`gfx-gpu-time` and a visual
check. `AGENTS.md` records the keyboard route to the first 3D battle used for
automated perf runs (`Enter ×6 → Left Ctrl to skip the movie → Enter → battle`).

## Measured performance and known limits

On a stock Steam Deck at native 853×480 (FSR off):
- light scenes/menus hold the 30 fps cap (GPU p50 ~1–10 ms);
- the heavy 3D battle/dialogue map (~200–270 shaded draws, ~90k indices) runs
  ~33–40 ms per frame (~25–30 real fps) in settled frames, with first-entry
  pipeline compile hitches on a cold cache;
- MAKO 2× on top presents roughly double the frames at the cost of ~3–4 ms
  real GPU time.

Known limits / not done: full-draw-distance grass batching has not been
A/B-tested on the prologue field (test run reached a 0-grass segment);
GPU-resident shadow blur (H2) was evaluated as <1 ms/frame average and left
out; PVL translated vertex twins and other shader tricks were tried and
reverted because they caused long pipeline-compile stalls.
