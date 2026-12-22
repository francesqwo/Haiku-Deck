# Haiku-Deck performance plan

Tracking doc for the Steam Deck optimization work on the `Haiku-Deck` branch
(fork of tyle-beep/Haiku, upstream PR #19 = the Linux port).

> **Current user-facing documentation:** [`deck-guide.md`](deck-guide.md)
> (features, environment variables, running/building) and
> [`deck-port-summary.md`](deck-port-summary.md) (final state and history).
> This file is the chronological measurement log and experiment tracker used
> during development; some earlier entries describe ideas that were later
> superseded or reverted.

## Goal and constraints

- **Target: a steady 30 FPS in 3D combat on a stock Steam Deck** (the 3DS
  original runs at 30 fps and `fps_cap = 30` already).
- Fixes live **in the fork's code/defaults** — no device/system tuning
  (governor, EPP, etc. were explicitly rejected).
- **Permanent solutions over workarounds.**
- Static 1x resolution was rejected visually ("too bad") — hence FSR.
- Deck default profile lives in `settings.rs` (`is_steam_deck()`), currently:
  resolution 2, full_draw_distance off, fps_cap 30.

## Baseline verdict (2026-12-21, Proton test)

The **original Windows v1.4.4 build run via Proton 10.0** on this Deck, warm
pipeline cache, same `settings.toml` as our Linux testing:

| Scene | Original via Proton | Our fork |
|---|---|---|
| Menus | pace 1.000x | 1.000x |
| 3D combat | **0.81–0.99x, typically ~0.90x** | v5: 0.90–0.93x · v6+FSR: **0.93–1.00x** |

25+ hitch lines in combat, frames 94–101 ms in the render. First (cold-cache)
run had a ~30 s synchronous pipeline-compile storm at 0.82x — the same problem
we fixed in v5 with the async compile worker.

**Conclusion: the 3D slowness is renderer-bound, not port-bound.** The
original is equally slow or worse; our fork is already ahead. Every further
win here is a win upstream does not have. (Caveats: Proton adds minor
overhead; v6 benefited from FSR half-res — fairest comparison is v5 vs
original.)

## Measurement method

- `pace:` lines in `userdata/haiku/haiku.log` — game sound vs real time;
  the true metric (1.000x = perfect). The original writes these natively.
- `FATES_GFX_GPU_TIME=1` — per-pass GPU times (`gfx-gpu-time:` in stdout).
  With FSR on, times only the low-res draw.
- `FATES_GFX_DRAW_STATS=1` — per-display draws/frame + feature %
  (lighting/procedural/depth_write/blend/depth_build) every 120 frames.
- `FATES_SMOOTH_LOG` — per-frame timing log.
- A/B protocol: same scene (initial 3D fight), same settings, undocked
  internal display, windowed; compare pace windows and hitch lines.
- Launch scripts: `HaikuDeck-EUR-144/launch-vN.sh` (v6 = current best).
- Proton baseline: original Windows build run under Proton 10.0 (see
  scratchpad `haiku-deck-port/proton-baseline.md` for how it was built;
  module built via `Haiku.exe --make-module <data dir> <out>`, no dump needed).

## Measured history (combat, display 0)

| Build | Change | Result |
|---|---|---|
| v2 | prim-path fragment variants (early-Z/discard/fetch fixes) | menus 12 ms → 0.7 ms; combat unchanged ~10–12 ms |
| v3 | + sharp/bilinear prim variants, shaded-path stats | combat ~11 ms, pace 0.92x |
| v4 | shaded TEV specialization (spec constants), sync compile | p50 8.8 ms but compile storm, pace 0.24x |
| v5 | async pipeline compile worker + generic fallback | storm fixed; combat ~9.1 ms, pace 0.90–0.93x |
| v6 | + FSR 1.0 upscale (div 2, EASU+RCAS) | **pace 0.93–1.00x** — best so far; visuals rejected ("still does not look right") |
| v7 | + per-vertex lighting (option A, pvl.rs) | combat entry **storm ~40–50 s**, then **pace 1.000x at full res, FSR off**, pvl 92% of shaded draws |
| original via Proton | Windows v1.4.4 unmodified | combat 0.81–0.99x, typically ~0.90x |

## Resolution-lever experiments on v8 (runs 18–22, 2026-12-21) — ALL FAIL

Every pixel/resolution lever was tested against the same first combat.
The unifying result: **the ~50 ms cost per shadow-map update during
movement is fixed-cost, not pixel-cost** — and the main render's p90
slow frames are resolution-independent too.

| Run | Lever | What changed | p90 slow frames | pace in movement |
|---|---|---|---|---|
| 18 | v8 baseline (shadow ON, full res) | — | 56 ms | 0.68–0.80x |
| 19 | `FATES_GFX_SHADOW_DIV=2` | blur 2.4→1.0 ms; per-update 51→48 ms | ~48 ms | 0.75–0.84x |
| 20 | MAKO frame generation 2× (Vulkan layer via `mako-launch`) | 2 FG contexts (dual displays), MAKO FG V1.34, no artifacts reported | n/a (presentation-only) | 0.695x logged; real FPS ~15 unchanged |
| 21 | `FATES_GFX_SHADOW=0` (emulated shadows) | shadow category → 0; compose 6→30 ms/call | 58 ms | 0.66–0.68x |
| 22 | `FATES_GFX_FSR=2` (426×240 confirmed engaged) | median p50 10→1.3–1.8 ms (**6× faster**) | **59 ms — unchanged** | 0.71x |

Conclusions:

- The **median** frame is fragment-bound (FSR made it 6× faster) and
  already fine at full res (~10 ms = 30 fps-capable).
- The **p90 slow frames** (~58 ms — the 12–15 FPS seen in
  combat) are **not pixel-bound**: no resolution lever moved them.
- Every configuration pays ~50 ms per shadow-map update during movement
  (~7–14 updates/s), whether as native readback stall, emulated compose
  stall, or GPU queue backup. SHADOW=0 and DIV only move the cost
  between profiler categories.
- MAKO (run20): the layer is fully compatible with our dual-swapchain
  renderer (2 FG contexts, no artifacts reported) but frame generation
  cannot change simulation pace — real FPS in combat stayed ~15.
  Optional external MAKO install (`FATES_MAKO_DIR`), active only via
  `mako-launch`; fully reversible, nothing system-wide.
- "blended 100%" in draw stats counts the blend *enable flag*
  (scene.rs:253), not true transparency; overdraw remains unproven and
  the depth prepass (B) is deprioritized unless fragment-bound p90 is
  ever demonstrated.
- pvl strict mode excludes specular/view-dependent and positional/spot
  lights (pvl.rs `eligible`) — that is the 21% still doing per-pixel
  lighting in the battle scene. `FATES_GFX_PVL=2` (relaxed) covers them
  but is deprioritized: the median frame is already fine.

Battle-map scene profile (run21/22 draw stats): **240 shaded draws/frame,
88K indices, lighting 92%, pvl 79% (strict), depth_write 92%, blended
100% (flag)** — much heavier than the intro-cutscene windows (13 draws)
measured earlier; scene variance matters when comparing runs.

## Storm root cause (2026-12-21, runs 15–17) — CORRECTED after profiling

The first theory (generic-fallback draws while the worker re-bakes) was
**wrong**: a naga bake measures **10 ms** (pvl.rs `bake_timing` test) and
the smooth log's pipe events total ~32 ms per run. The smooth log's perf
scopes (≥1 ms, category in field 4) show where the storm time actually
goes — run16, t=80–120 s vs the same scene after t=120 s:

| scope (perf::C) | storm t=80–120s | after t=120s |
|---|---|---|
| Shadow (17) | 481 × **52.8 ms** = 25.4 s | **0 events** |
| ShadowRender (18) | 480 × **50.4 ms** = 24.2 s | **0 events** |
| Wait (15) | 589 × 45.8 ms = 27.0 s | 11.5 ms avg |
| Render (8) | 1060 × 27.2 ms | 11.3 ms avg |

**The storm is the native shadow pass** (shadow.rs `shadow_end`): each
update renders the casters, then does a **GPU→CPU readback**
(`Finish::Readback`), blurs **on the CPU** and re-uploads the map as a
texture for the receivers. It ran ~13×/s while units moved (battle
intro), each update ~50 ms, backing up the whole GPU queue (Wait). When
the scene went static at t≈120 s the pass stopped and pace returned to
1.000x in the same scene. During real combat with movement this caps
the frame rate near 20 fps — it is the main lever for the 30 fps
target, not shader bakes.

### Fix plan

- **G1 (done, v8)**: baked pvl words persist in fates-gfx-words.bin —
  a config is baked once ever, not once per run (hygiene; bakes are only
  10 ms, so this alone does not fix the storm).
- **G2 (done, v8)**: naga bakes run on a pool of FATES_GFX_BAKE_THREADS
  threads (default 3) feeding one pipeline-creation thread.
- **H1 (tested, failed — runs 19/21)**: `FATES_GFX_SHADOW_DIV=2`
  (quarter shadow pixels) and `FATES_GFX_SHADOW=0` (emulated shadows)
  both left the p90 slow frames unchanged; the ~50 ms per-update cost
  is fixed-cost. The DIV knob remains in shadow.rs; SHADOW=0 was
  reverted (compose cost 5× worse).
- **H0 (done, v9 — built, not yet run)**: the smooth logs show 46.1 ms of
  the ~49 ms per-update cost in the `Wait` scope: `submit_and_wait` on the
  shared graphics queue (`render.rs` Finish::Readback), not render (0.2 ms),
  readback (0.07 ms) or blur (2.5 ms); RADV VANGOGH has one queue per
  family so `ensure_readback` never got a side queue and the shadow pass
  shared the main renderer's command buffer/fence with the presented frame.
  v9: a dedicated readback renderer on the same queue, `Finish::ReadbackDeferred`
  (submit without wait) and `take_readback` (fence polled by `shadow_poll`
  in the frame hook); receivers keep the previous surface until pixels are
  collected; a new pass is skipped if the previous readback is still in
  flight. `FATES_GFX_SHADOW_ASYNC=0` restores the sync path. Pipeline-cache
  host access is serialized (`cache.rs` PIPE_LOCK) since two renderers now
  create pipelines on one device cache. `launch-v9.sh` and
  `launch-v9-mailbox.sh` (mailbox present A/B) are in the bundle.
- **H3 (optional now)**: `FATES_GFX_SHADOW_EVERY=N` — skip the native
  pass on some updates so receivers reuse the previous map; only divides
  the number of readbacks, the block is already off the game thread in v9.
- **FSR (tested, run22)**: median 6× faster but p90 unchanged —
  resolution scaling is the wrong medicine for the slow frames. FSR
  stays env-gated (`FATES_GFX_FSR=2..4`), off by default.
- **MAKO (tested, run20)**: optional external Vulkan layer (frame
  generation + spatial scaling, `github.com/eugeniosegala/MAKO`);
  compatible with our renderer, no artifacts, but presentation-only —
  cannot fix simulation pace. Env-only config via `MAKO_ENV=1` +
  `MAKO_FRAME_GENERATION_ENABLED=1` + `MAKO_MULTIPLIER=2`, launched
  through the MAKO launcher. Not bundled: GPL-3
  layer + CC BY-NC 4.0 FG weights are incompatible with the MIT release
  without changing terms.
- **H2 (long-term, permanent)**: keep the shadow map GPU-resident —
  render + blur on the GPU, receivers sample the texture directly: no
  readback, no CPU blur, no re-upload. Bigger refactor of the
  surface/texture plumbing in shadow.rs; after v9 its remaining gain is
  the ~2.5 ms CPU blur and the per-update texture churn.
- settings.toml ships `fps_cap = 30`, `game_60fps = false` — with the
  30 fps target that cap is now correct; leave it.

Combat profile (from draw stats): ~267 shaded draws/frame, 84K indices,
**lighting 70–80% of draws**, depth_build 0%, top-screen 3D pass p50 ~12 ms
at 853×480 before optimizations.

## Optimization tracker

| ID | Option | Status | Result / notes |
|---|---|---|---|
| A | Per-vertex lighting variant — move lighting from `raster.frag` into `shade.vert`; per-pixel only where game flags require it | **done (v7, `49f7629`)** | pvl 79–92% of shaded draws; combat holds 1.000x once warm. Strict mode excludes specular/positional lights — `FATES_GFX_PVL=2` (relaxed) untested, deprioritized (median already fine) |
| B | Depth prepass — depth-only pass before shaded draws so early-Z rejects hidden pixels | **deprioritized** | p90 slow frames proven NOT fragment-bound (run22 FSR test); prepass only pays if overdraw is ever demonstrated. "blended 100%" is the enable flag, not proven transparency |
| C | Fold lighting state into specialized variants (spec constants, like TEV specialization) | proposed | Machinery exists from v4/v5; non-pvl path already uses spec constants |
| D | Tighten `barrier()` in render.rs from ALL_COMMANDS to exact stage masks | proposed | Cheap, modest win; not yet done |
| E | Batch the ~240 draws/frame | proposed | Secondary — see p90 findings first |
| F | FSR quality / upscale | **tested (run22), off by default** | div=2: median 6× faster, p90 unchanged; visuals previously rejected; resolution levers dead for the slow frames |

## Log

- 2026-12-21: Proton baseline done (above). User confirmed original "still
  does not feel right" in combat → renderer-bound confirmed. Doc created;
  A + B approved to proceed.
- 2026-12-21 (later): v7 per-vertex lighting committed (`49f7629`); v8
  committed (`ad6e3ea`: G1 words persistence, G2 bake pool, SHADOW_DIV
  knob) + summary doc (`91f1fe1`). Runs 18–22 executed (table above):
  all resolution levers fail on the p90 slow frames; ~50 ms fixed cost
  per shadow-map update during movement is the whole game. Target set to
  steady 30 FPS. MAKO frame-gen layer tested (compatible, presentation-
  only). Next: H3 every-Nth shadow update knob, then H2 GPU-resident
  shadow map. Run22 (FSR=2) was left running when docs were updated.
- 2026-12-21 (v9): smooth-log forensics corrected the storm cost — 46.1 ms
  of the ~49 ms per shadow update is the `Wait` in `submit_and_wait`
  (shared queue / one queue per family on RADV, so the shadow pass sat
  behind the presented frame), with the 100×100 pass + readback + blur
  ~3 ms total. Implemented async shadow readback (deferred readback on a
  dedicated readback renderer, fence polled in the frame hook, default on,
  `FATES_GFX_SHADOW_ASYNC=0` to disable), PIPE_LOCK for the shared device
  pipeline cache, fixed the flaky shared-path wording tests; built as
  Haiku.bin.v9 with launch-v9.sh / launch-v9-mailbox.sh. Not yet run on
  the Deck.
- 2026-12-21 (run23, v9): best run so far. Shadow updates 0.45 ms render +
  2.26 ms CPU blur (347 deferred, 16 skipped of 363 passes) vs ~49 ms.
  Pace: 1.001x menu, 0.990x, 0.974x, 0.920x, 0.958x, 0.999–1.000x; the one
  bad window is the heavy battle-map scene (250 shaded draws/frame, 95K
  indices at 853x480): GPU p90 ~37–40 ms > 33 ms budget -> ~20 fps. Light 3D
  scenes hold 1.000x. (v8 full-res runs had GPU p90 ~56 ms; the 46 ms shadow
  wait had masked the GPU cost.)
- 2026-12-21 (v10): FSR scale made fractional (`FATES_GFX_FSR=1.5` =
  569x320, 1.33 = 640x360; `launch-v10.sh` defaults to 1.5) and optional
  MAKO frame generation wired into the app (`source/src/mako.rs`,
  `FATES_MAKO=1` + `FATES_MAKO_DIR`, 2×, `launch-v10-mako.sh`). Smoke test
  run24: mako layer active (VK_LAYER_MAKO_render, FG V1.34, both swapchains,
  overlay), disp 0 drawing at 569x320. Not yet measured in combat.
- 2026-12-22 (runs 25–30): fractional FSR measured — battle GPU p50 is the
  same at 853x480 native (run23: 41.2 ms) and 569x320 FSR 1.5 (run26: 40.1
  ms); FSR only softens the picture (median 10.1→1.5 ms in light scenes), so
  native became the v10/v11 default (`launch-v10-native*.sh`,
  `launch-v11*.sh`, `FATES_GFX_FSR=0`). Run29 (v10 native + MAKO 2x): layer
  active, display 0 at 853x480. `FATES_GFX_PVL=0` (run27/37) did not move
  the battle either (38.7 / 36.3 ms) — lighting path is not the cost.
- 2026-12-22 (v11, runs 31–39): translated vertex programs extended to PVL
  pipelines (lit template + baked fragment), then reverted — no speed win
  and each new translated PVL pipeline took 1.7–9.7 s to compile. RADV
  shader stats (run34) show why: translated `shade.vert` compiles to
  ~26–39k instructions, 256 VGPR (hardware max), 4 subgroups/SIMD, hundreds
  of spilled SGPRs. Removing the NaN-guarded multiply in the vertex source
  (`FATES_GFX_FASTMUL`, default on; =0 restores the guard) cut heavy battle
  GPU p50 from 38.9 to 33.3 ms (run36; tail 32–34 ms in run39); translated
  main also now fetches only the input registers the program reads
  (`glsl.rs` tracks the read mask; `vsprog::fetch_inputs`). Still ~20–21
  real fps; the remaining lever is scalarizing the per-vertex
  temps/inputs/outputs arrays to cut VGPR pressure.
- 2026-12-22 (v11 vs MAKO, autonomous replay): with the recorded-key route the
  replay harness reached the first battle automatically. Native v11 settled
  battle tail ~32.5-34 ms (~30 real fps); `launch-v11-mako.sh` (MAKO 2x)
  settled at ~36.5-37 ms (~27 real fps) — the frame-generation layer costs
  ~3 ms (10%) of real GPU time, so presented ~55 fps but real frames drop.
- 2026-12-22 (v12): translated vertex programs scalarized — constant-index
  `inputs`/`temps`/`outputs[N]` become scalar locals, main fetches only the
  used input registers, dead interpreter helpers are stripped
  (`FATES_GFX_VSCALAR=0` restores the old array path). RADV shader stats
  (run46) now show max VS 7,206 instructions (was 39,413), 72 VGPRs (was
  256), 0 spills (was 238 SGPR/114 VGPR), 14 subgroups/SIMD (was 4), 19 VS
  programs compiled vs 47. Battle/dialogue replay frames stayed ~38-41 ms
  (noise-limited, visual check clean); key benefit is occupancy/compile
  size headroom. v12 bundle (now `Haiku.bin`, launch-profiling.sh / launch-mako.sh). Next: H2
  shadow blur + `FATES_DRAWDIST=1` A/B.
- 2026-12-22 (v12 follow-ups): `FATES_DRAWDIST=1` + `FATES_DRAWDIST_LOG=1`
  replay reached a lighter battle/dialogue segment (155 shaded draws, grass
  0 models in view) at 23.1 ms p50 — not comparable to the 250-draw battle
  map, so full-draw-distance batching stays untested on the prologue field.
  Re-applying the PVL translated-shader twin on top of scalarization gave
  clean shader stats (max VS 5,900 instr, 56 VGPR, 0 spills) and ~26 ms
  frames, but triggered an 18 s game hitch/black screen during battle
  pipeline compiles (pipeline creation stalls), so it was reverted: v12
  (`baa695e`) stays the best build. Remaining: H2 GPU-resident shadow blur
  (small, ~2 ms CPU-only gain) — probably not worth the risk vs v12.
- 2026-12-22 (final profile + packaging): warm v12 run47 profile — pipeline
  creation is 1.29 s total over 34 calls (~38 ms each; cold first run 20 s),
  shadow render+blur 0.07 + 0.22 s over 1560 frames (~0.14 ms/frame;
  ~2 ms per update only), GPU frame cost dominates as `wait`/`compose`.
  H2 GPU-resident shadow blur would save <1 ms per frame on average — not
  worth the refactor. v12 packaged as the bundle default: `Haiku.bin` is
  now the v12 binary, `launch.sh` is the production entry (native, FIFO),
  `launch-profiling.sh` profiling, `launch-mako.sh` optional MAKO; old
  v2–v11 test binaries and launchers removed (v12 is the only build now).
