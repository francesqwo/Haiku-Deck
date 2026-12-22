# Haiku-Deck — port summary

Note: as with upstream Haiku, **no game files are included** in the
repository or release: players must provide their own legally obtained,
decrypted Fire Emblem Fates Special Edition dump, as described in the
upstream README.

Haiku-Deck is a fork of [tyle-beep/Haiku](https://github.com/tyle-beep/Haiku)
(Fire Emblem Fates Special Edition statically recompiled to native code, Rust +
Vulkan/zakuro renderer) with a native Linux/Steam Deck port and renderer
performance work. User-facing documentation and environment variables are in
[`deck-guide.md`](deck-guide.md); the measurement log is in
[`deck-performance.md`](deck-performance.md).

## Goal and constraints

- **Target: a steady 30 FPS in 3D combat on a stock Steam Deck** (the 3DS
  original is 30 fps and the Deck profile caps at 30).
- Fixes live in the fork's engine code and defaults — no device/system tuning
  (governor/EPP tweaks were rejected).
- Native picture quality is the default: 853×480 (resolution 2), FSR off.
- Deck default profile (`is_steam_deck()`, `HAIKU_DECK=1/0` override):
  resolution 2, `full_draw_distance` off, `fps_cap` 30, `smooth_30fps` true.

## Final state (v12, 2026-12-22)

- Current bundle: `Haiku.bin` is the engine, `launch.sh` (through
  the `Haiku` symlink) is the production entry, `launch-profiling.sh` is the
  profiling launch, `launch-mako.sh` enables optional MAKO 2× frame
  generation from a user-supplied MAKO install. Old v2–v11 test binaries were
  removed; `v12` is the internal name of this build in the measurement log.
- Production defaults: native 853×480, FSR off, FIFO present, per-vertex
  lighting strict (`FATES_GFX_PVL=1`), translated + scalarized vertex programs,
  fast vertex multiply, async shadow readback.
- Measured settled battle: ~33–40 ms/frame (~25–30 real fps) on the heavy 3D
  battle/dialogue map; light scenes hold 30 fps. MAKO 2× costs ~3–4 ms real
  GPU time and presents ~55 fps. Automated replay runs reached the first
  battle and gave these numbers.
- Warm profile: pipeline compiles total ~1.3 s (~38 ms each; cold first run
  ~20 s, causing first-battle hitches), shadow render+blur ~0.07 + 0.22 s over
  1560 frames (~0.14 ms/frame, ~2 ms on update frames), GPU frame wait/compose
  dominates. H2 GPU-resident shadow blur would save <1 ms/frame on average —
  not worth the refactor.

## Optimization history

| Build | Change | Result |
|---|---|---|
| upstream / Proton 10.0 | unmodified Windows v1.4.4 | 0.81–0.99× pace, typically ~0.90× — renderer-bound |
| v5 | async pipeline compile worker + generic fallback | 0.90–0.93× |
| v6 | FSR 1.0 | 0.93–1.00×, visuals rejected |
| v7 | per-vertex lighting (`FATES_GFX_PVL`) | pvl 79–92% of shaded draws; static scenes hold 1.000× |
| v8 | baked-word persistence, parallel bakes, shadow-div knob, profiler | baseline for resolution experiments |
| runs 19–22 | shadow DIV=2, MAKO, SHADOW=0, FSR=2 | all failed on p90 slow frames; shadow wait was the real cost |
| v9 | async shadow readback (`1900e47`) | shadow updates ~49 ms → ~2.7 ms; combat pace 0.92–1.00× |
| v10 | fractional FSR + optional in-app MAKO hook (`7d3f5d7`) | FSR did not move battle GPU time and was dropped from defaults |
| v11 | fast vertex multiply + fetch only used vertex inputs (`a236dbe`) | heavy battle GPU p50 38.9 → 33.3 ms in testing |
| v12 | scalarized translated vertex state (`baa695e`) | max VS 39,413 → 7,206 instr, 256 → 72 VGPR, spills gone, 4 → 14 subgroups/SIMD; visual check clean; 58 gfx tests pass |
| v12 follow-ups | drawdist A/B, PVL translated twin | drawdist run reached 0-grass segment (inconclusive); PVL twin gave clean stats but 18 s compile hitch/black screen — reverted |

## What the fork changes vs upstream

- **Linux port**: builds and runs on x86-64 Linux (`game.so` via `dlopen`,
  bundled glibc runtime loader for SteamOS, headless setup builder, portable
  `HAIKU_HOME` folder layout, SDL3 runtime loading).
- **Renderer performance** (`source/gfx/src/`):
  - `render/pvl.rs`, `render/shaded.rs` — per-vertex lighting (strict/relaxed),
    baked per-config fragment words persisted in `fates-gfx-words.bin`,
    parallel bake pool (`FATES_GFX_BAKE_THREADS`)
  - `shadow.rs`, `render.rs`, `lib.rs`, `cache.rs` — async shadow readback
    (dedicated readback renderer, deferred `Finish::ReadbackDeferred`,
    `PIPE_LOCK` around shared pipeline-cache host access), shadow downscale
    knob
  - `vsprog.rs`, `vendor/zakuro/.../shader/` — translated vertex programs
    (worker thread, own pipeline cache `fates-gfx-vs.bin`, read-mask tracking
    in the translator), scalarized vertex state (v12), fast vertex multiply
    (v11)
  - `render/fsr.rs`, `render.rs` — fractional FSR scale and sharpness
  - `source/src/mako.rs` — optional external MAKO layer wiring (not bundled,
    GPL-3 layer / CC BY-NC 4.0 model)
  - `overrides/drawdist.c`, `drawdist.rs` — Full Draw Distance grass batching
  - `perf.rs`, draw stats/GPU timing/smooth log — profiling
- **Steam Deck defaults** in `vendor/zakuro/crates/zakuro/src/settings.rs`
  (resolution, draw distance, frame cap, `HAIKU_DECK` override).
- **Docs**: `docs/deck-guide.md`, `docs/deck-performance.md`,
  `docs/deck-port-summary.md`, `AGENTS.md` (dev/automation notes).

## Known limits / next steps

- Full-draw-distance grass batching is untested on the prologue field (the
  automated run only reached a 0-grass segment); it remains available through
  the Full Draw Distance setting.
- First-use pipeline compilation causes multi-second hitches on a cold cache;
  caches warm-start afterwards. Pre-baking or shipping warm caches would
  remove this for new users.
- H2 GPU-resident shadow blur was evaluated and left out (negligible gain).
- PVL translated vertex twins were tried on top of scalarization and reverted
  (18 s pipeline-compile hitch / black screen during battle start).
