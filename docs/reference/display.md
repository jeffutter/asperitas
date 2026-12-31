# Display screens

What the Pod's 128x64 monochrome OLED shows, and the rules for when. The code is the `no_std` crate
`crates/asperitas-ui`. `main` drives the panel when built with `display` and either `resonator` or `drone`
(`firmware/src/display.rs`). The resonator's screens have run on a panel, though they
have not been checked one by one against the pictures below. The drone's have not been seen on a panel. The wiring and the build command are
in [daisy-pod.md](daisy-pod.md#display), and the driver choice is in
[the OLED design](../plans/2026-12-25-oled-display-design.md).

The sections [Home](#home) and [Overlays](#overlays) are the resonator's; the drone's screens are under
[Pedal drone](#pedal-drone).

The pictures on this page are the goldens the tests compare against, so they are what the code draws.

## How it fits together

`ResonatorSurface` and the audio meters go into a `UiSnapshot`, or `DroneSurface` and its meters into a
`DroneSnapshot`. `Ui::update(&snapshot, now_ms)` returns
the `View` to draw, or `None` when the screen already shows it. `draw(&view, &mut target)` puts it on any
`embedded-graphics` target of `BinaryColor`.

- Every value on screen comes from the controls passed to the snapshot's `new`, which must have the host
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
`OFF_AFTER_MS` in `asperitas-ui`). Any of these is activity and brings it back at full brightness:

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

## Pedal drone

The screens of the [drone build](daisy-pod.md#drone-mapping-as-built).

| Pedal up | Pad sounding |
|---|---|
| <img src="../../crates/asperitas-ui/goldens/drone_home.png" width="384" alt="Drone home screen, pedal up"> | <img src="../../crates/asperitas-ui/goldens/drone_sounding.png" width="384" alt="Drone home screen, SOUNDING"> |
| **Waiting for the root** | **Nothing recent to take a root from** |
| <img src="../../crates/asperitas-ui/goldens/drone_waiting.png" width="384" alt="Drone home screen, WAITING"> | <img src="../../crates/asperitas-ui/goldens/drone_no_root.png" width="384" alt="Drone home screen, NO ROOT"> |
| **Button 2 held** | **Encoder pressed** |
| <img src="../../crates/asperitas-ui/goldens/drone_button2.png" width="384" alt="Attack and release"> | <img src="../../crates/asperitas-ui/goldens/drone_click.png" width="384" alt="Decay and sustain"> |
| **Both held** | **Knob 1 has not taken over** |
| <img src="../../crates/asperitas-ui/goldens/drone_button2_click.png" width="384" alt="Echo mix and feedback"> | <img src="../../crates/asperitas-ui/goldens/drone_one_knob_waiting.png" width="384" alt="A tick on the cutoff bar"> |
| **Echo off** | **Longest texts** |
| <img src="../../crates/asperitas-ui/goldens/drone_echo_off.png" width="384" alt="ECHO OFF"> | <img src="../../crates/asperitas-ui/goldens/drone_full.png" width="384" alt="Drone home screen with its longest texts"> |

- **Note and cents**: while the pad sounds, its root. With the pedal up, the root a press would take now.
  `--` when there is none: nothing recent, or a press still waiting.
- **Pedal**, top right: `PEDAL UP`, and dark on light while it is down: `WAITING` (the root is not known
  yet), `SOUNDING`, or `NO ROOT` (nothing recent to take one from).
- **Load**: as on the [resonator's home screen](#home).
- **`ECHO ON` or `ECHO OFF`**, its length, `MIX` and `FEEDBACK`: the settings, on every layer.
- **What the controls work now**, the lower three lines. They change as soon as button 2 or the encoder is held
  or let go, and a badge names what is held: `B2`, `CLICK` or `B2+CLICK`.
  - `ENC`: what a turn of the encoder moves, `RESO` (resonance) with its value, or `LENGTH` (of the echo).
  - The control of knob 1, then of knob 2, with its bar and value. **A tick through the bar means the knob has
    not taken the control over yet**, and marks where the knob is. Move the knob by 2 % and it does.

A change of a control opens its value over the home screen for 1 s:

| Knob | Encoder |
|---|---|
| <img src="../../crates/asperitas-ui/goldens/drone_value_cutoff.png" width="384" alt="Cutoff value"> | <img src="../../crates/asperitas-ui/goldens/drone_value_resonance.png" width="384" alt="Resonance value"> |
| **Encoder with button 2** | **Button 2 tap** |
| <img src="../../crates/asperitas-ui/goldens/drone_value_length.png" width="384" alt="Echo length value"> | <img src="../../crates/asperitas-ui/goldens/drone_value_echo.png" width="384" alt="Echo off"> |

- It opens for a control that moved more than 1 % of its range from where it was last shown. When
  several change at once, the first in the order of `DRONE_ECHO_PARAMS` shows.
- The pedal opens none. Pressing or releasing it, button 2 or the encoder closes an open one, so the home
  screen shows what that did.
- Controls that only the host can move have a value screen too.

There is no input level meter: LED 2 shows the level, and a meter would redraw the screen 20 times a second
in a build with little processor time to spare. A screen nobody touches is redrawn only when a load figure
or the root changes. The [dimming times](#dimming) are the same; a pedal that is down, and holding button 2 or
the encoder, count as activity as well.

The echo's line shows its settings also in an image that leaves the echo out (see
[the drone build](daisy-pod.md#drone-mapping-as-built)).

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
