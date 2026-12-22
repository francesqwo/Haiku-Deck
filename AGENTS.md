# AGENTS — notes for automated testing

## Reaching the first 3D battle autonomously (verified keystrokes)

Default keyboard mapping (`userdata/haiku/settings.toml` `[keys]`):
`a` = Enter / Space / Z (confirm), `b` = Backspace / X (cancel),
`select` = Left Ctrl / Right Shift, `start` = Tab, directions = arrows / WASD,
`x` = F / C, `y` = Left Shift / V, `l` = Q, `r` = E.

From launch, the recorded route to the first 3D battle is:

1. Press **Enter** about six times, 1–2 s apart, while the title and menus
   load and advance (the first press leaves the title screen; later presses
   pass New Game / save-slot screens).
2. When the opening movie starts, press **Left Ctrl** once (`select`) to skip
   it. If the movie has not started yet, the Ctrl is harmless; retry it a few
   times with Enter between attempts until the battle appears.
3. Press **Enter** once to enter the first battle. The heavy 3D battle/dialogue
   scene shows up in the draw stats as `gfx-draw-stats: disp 0 shaded
   ~150–270/frame, indices/frame ~60–95k, pvl ~80%`.
4. **Enter** advances battle dialogue. Closing the game window ends the run.

Timings depend on cache warmth and load speed; prefer polling the game log for
`Main Menu has its Mods` and `gfx-draw-stats` over fixed sleeps.

## Driving input from an agent

- Keyboard: create a temporary virtual keyboard through `/dev/uinput` and send
  keycodes (Linux keycodes: Enter = 28, Left Ctrl = 29). The game window must
  have focus; `xdotool` does not see the game's Wayland window.
- Gamepad: a virtual Xbox 360 pad through `/dev/uinput` works for buttons and
  axes (3DS A is pad east, B is pad south). Note that the pad's Select button
  opens Haiku's Options overlay; keyboard Left Ctrl is what skips the movie.
- When recording real input from `/dev/input/event*`, exclude the names of any
  virtual devices you created.

## Performance testing notes

- Profiling launch: `launch-profiling.sh` (native 853×480, FSR off, `FATES_GFX_PVL=1`,
  translated + scalarized vertex programs, `FATES_GFX_FASTMUL` on, async shadow
  readback; draw stats, GPU timing, perf summary, smooth log and MangoHud).
  `launch-mako.sh` adds optional external MAKO 2× frame generation.
- Logs: game log `userdata/haiku/haiku.log`; run stdout carries
  `gfx-draw-stats:`, `gfx-gpu-time:`, `gfx-perf:`; per-frame timing is written
  to `FATES_SMOOTH_LOG` (default `/tmp/haiku-smooth.log`).
- A/B knobs: `FATES_GFX_VSCALAR=0`, `FATES_GFX_FASTMUL=0`, `FATES_GFX_PVL=0/2`,
  `FATES_VSPROG=0`, `FATES_GFX_SHADOW_ASYNC=0`, `FATES_GFX_FSR=1.5`.
- Battle GPU time is dominated by the GPU frame itself; translated vertex
  shaders are compiled in the background (interpreter fallback while ready).
  A cold pipeline cache causes multi-second first-battle hitches; warm caches
  behave normally. See `docs/deck-guide.md` and `docs/deck-performance.md`.
