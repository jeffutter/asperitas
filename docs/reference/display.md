# Display screens

What the Pod's 128x64 monochrome OLED shows, and the rules for when. The code is the `no_std` crate
`crates/asperitas-ui`. `main` drives the panel when built with the `resonator` and `display` features
(`firmware/src/display.rs`); it has run on a panel, though the
screens have not been checked one by one against the pictures below. The wiring and the build command are
in [daisy-pod.md](daisy-pod.md#display), and the driver choice is in
[the OLED design](../plans/2026-12-25-oled-display-design.md).

The pictures on this page are the goldens the tests compare against, so they are what the code draws.

## How it fits together

`ResonatorSurface` and the audio meters go into a `UiSnapshot`. `Ui::update(&snapshot, now_ms)` returns
the `View` to draw, or `None` when the screen already shows it. `draw(&view, &mut target)` puts it on any
`embedded-graphics` target of `BinaryColor`.

- Every value on screen comes from the controls passed to `UiSnapshot::new`, which must have the host
  overrides merged in. The surface itself does not see overrides.
- A `View` holds only whole pixels, whole digits and text. A change too small to see gives an equal
  `View`, and no redraw.
- The firmware takes a snapshot every 50 ms, so the screen changes at most 20 times a second. When
  `update` returns `None` it neither draws nor sends anything.
- After an SPI error the panel is restarted with a new `Ui`, so the first snapshot draws the whole
  screen again.
- The widgets `bar`, `meter`, `badge` and `note` are plain functions over the same kind of target.

## Home

| Manual root | Tracked root |
|---|---|
| <img src="../../crates/asperitas-ui/goldens/home_manual.png" width="384" alt="Home screen, manual root"> | <img src="../../crates/asperitas-ui/goldens/home_tracked.png" width="384" alt="Home screen, tracked root"> |
| **Fine-tune on** | **After a recall** |
| <img src="../../crates/asperitas-ui/goldens/home_fine.png" width="384" alt="Home screen with the FINE badge"> | <img src="../../crates/asperitas-ui/goldens/home_after_recall.png" width="384" alt="Home screen with knob ticks"> |
| **Longest load line** | **No load figures yet** |
| <img src="../../crates/asperitas-ui/goldens/home_load_full.png" width="384" alt="Home screen with three-digit load figures"> | <img src="../../crates/asperitas-ui/goldens/home_load_unavailable.png" width="384" alt="Home screen with dashes for the load figures"> |
| **Audio ended** | |
| <img src="../../crates/asperitas-ui/goldens/home_audio_stopped.png" width="384" alt="Home screen with AUDIO STOPPED"> | |

### Dimming

The screen dims after 30 s without activity and goes off after 60 s (`DIM_AFTER_MS` and
`OFF_AFTER_MS` in `asperitas-ui`). Dimmed is the panel's lowest contrast with every other pixel lit,
in a checkerboard, because the contrast alone is still bright. Any of these is activity and brings it back at full brightness:

- input audio with a peak of -50 dBFS or more,
- a knob, encoder or button that changes what a control is set to, fine-tune or the preset slot,
- a preset gesture,
- the audio path ending.

The press or turn that wakes the screen also does its usual job. The LEDs are not affected.

A screen that is starved of processor time cannot redraw, so LED 2 turns magenta while the idle share
is under 10 %. The lowest figure stays on screen for a minute once it redraws again.

- **Note and cents**: the root, to the nearest cent (-50 to +49). While tracked it is the effective
  root: the tracker's pitch plus the offset. `--` means there is no root, as before the first audio
  block. A4 is 440 Hz.
- **`MANUAL`, or `TRK`** (tracked root) with its offset: `TRK -12 st`, or `TRK -11st -60c` when it has
  cents.
- **`FINE`**: the encoder moves cents.
- **`STRUCT` and `DAMP`**: the values in use. After a recall, a tick marks where the knob is. It goes
  when the knob has moved 2 % and taken over.
- **`C58/73 I31/12`**: the processor load, under the root status. `C` is the audio callback's time as
  a share of its 667 us block: the last block, then the longest in the last minute (over 100 is a block
  that ran late). `I` is the share of time thread mode, which runs the screen and USB, had nothing to
  do: over the last half second, then the lowest in the last minute. Old extremes are dropped in 5 s
  steps, and the idle figures leave out the first 2 s after boot. `--` is a figure that is not
  available (the callback's, after a debug probe has detached and stopped the cycle counter).
  `AUDIO STOPPED` replaces the figures once the audio path has ended. See
  [processor load in `main`](daisy-pod.md#processor-load-in-main).
- **`EXC`**: the excitation preset that button 1 steps. **`SLOT`**: the storage slot, 1 to 4.
- **`IN`**: input peak, -60 to 0 dBFS. **`FOL`**: follower level, 0 to 1.

## Overlays

An overlay takes the whole screen. When several apply, the first in this list shows.

1. **Result** of a recall or save, for as long as LED 2 blinks it (0.8 s for a recall, 1 s otherwise).
2. **Slot**, while button 2 is held: after 300 ms, or at the first turn or click. A shorter press is a tap, which
   switches the root source and never shows the slot; once the slot shows, letting go does nothing.
3. **Value**, for 1 s after a control last changed.

| Recalled | Saved | Failed |
|---|---|---|
| <img src="../../crates/asperitas-ui/goldens/recalled.png" width="384" alt="RECALLED"> | <img src="../../crates/asperitas-ui/goldens/saved.png" width="384" alt="SAVED"> | <img src="../../crates/asperitas-ui/goldens/failed.png" width="384" alt="FAILED"> |

| Slot | Root | Structure |
|---|---|---|
| <img src="../../crates/asperitas-ui/goldens/slot.png" width="384" alt="Slot selection"> | <img src="../../crates/asperitas-ui/goldens/value_root.png" width="384" alt="Root value"> | <img src="../../crates/asperitas-ui/goldens/value_structure.png" width="384" alt="Structure value"> |

| Damping | Excitation preset | Root source |
|---|---|---|
| <img src="../../crates/asperitas-ui/goldens/value_damping.png" width="384" alt="Damping value"> | <img src="../../crates/asperitas-ui/goldens/value_preset.png" width="384" alt="Excitation preset value"> | <img src="../../crates/asperitas-ui/goldens/value_root_source.png" width="384" alt="Root source value"> |

| Root offset | Follower release (host override) |
|---|---|
| <img src="../../crates/asperitas-ui/goldens/value_offset.png" width="384" alt="Root offset value"> | <img src="../../crates/asperitas-ui/goldens/value_follower_release.png" width="384" alt="Follower release value"> |

Rules for the value overlay:

- Structure and damping must move more than 1 % of their range from where they were last shown, so ADC
  noise does not open it and a slow turn does. Any other control opens it on any change.
- It shows the current value for as long as it is up.
- When several controls change at once, the first in the
  [controls table](resonator.md#controls) shows. Button 1 changes the preset and its modulation, and
  shows the preset.
- The semitone and cent offsets are one control, shown as on the home screen.
- The bar is the control's position in its range, with its taper; the middle is no offset for the root
  offset. The excitation preset and the root source are choices, so they have no bar.
- Changes made while a result or the slot is up open nothing afterwards.
- The first snapshot after boot opens nothing.

All 13 controls have an overlay, including the ones only the host can move.

## Commands

Write every screen, enlarged and captioned, to one PNG (default `target/contact_sheet.png`):

```sh
cargo run -p asperitas-ui --example contact_sheet -- target/contact_sheet.png
```

Check the screens against `crates/asperitas-ui/goldens/`, or write the goldens again after looking at
the contact sheet:

```sh
cargo test -p asperitas-ui
UPDATE_GOLDENS=1 cargo test -p asperitas-ui
```

Keep the `-p`: the audio goldens use the same variable. A new screen is one entry in
`crates/asperitas-ui/tests/screens/mod.rs`, which the test and the contact sheet share.
