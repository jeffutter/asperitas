# asperitas-live: the effect in real time on the desktop

`asperitas-live` (crate `crates/asperitas-live`) runs `asperitas_dsp::asperitas::Asperitas` (or, with
`--effect resonator`, the resonator bank, or with `--effect pedal-drone`, the pedal drone, or with `--effect drone-echo`, the pedal drone and
the reverse echo) on the default audio devices through `cpal`, so sound design needs no flash cycle. It plays a looping WAV
(the corpus clips in `audio/instruments`) or live line-in from the default input device.

## Usage

```
cargo run -p asperitas-live --release -- --input audio/instruments/mandolin_chord.wav --params cutoff_hz=2000
cargo run -p asperitas-live --release -- --line-in --params cutoff_hz=800 gain_db=-6 --buffer 64
```

| Flag | Meaning |
|---|---|
| `--input <wav>` | 48 kHz WAV clip, played in a loop. Exactly one of `--input` and `--line-in` is required. |
| `--line-in` | Use the default input device (first channel, treated as mono). macOS asks the terminal for microphone permission on first use. Use headphones: a microphone next to speakers feeds back. |
| `--effect <asperitas\|resonator\|pedal-drone\|drone-echo>` | The effect to run; default `asperitas`, so no selector runs the low-pass and gain patch as before. |
| `--params k=v ...` | Starting knob values in real units, the same syntax and translation as `asperitas-cli process` for the selected effect (`cutoff_hz`, `gain_db` for `asperitas`; the keys below for `resonator`, `pedal-drone` and `drone-echo`). The knob view moves them afterwards. A key of the other effect is an error naming the key and the effect. |
| `--buffer <frames>` | Host buffer size, default 128; `0` takes the device default. Clamped to the device's range. |
| `--record <wav>` | Also write what is sent to the output device, after the clamp, to a 48 kHz stereo 32-bit float WAV (overwritten). Works with `--input` and `--line-in`. |
| `--seconds <n>` | Stop after `n` seconds. Without it the stream runs until esc (knob view) or Enter (no terminal). SIGINT and SIGTERM stop it too (see [Recording](#recording)). |

## Resonator

```
cargo run -p asperitas-live --release -- --effect resonator --input audio/instruments/mandolin_chord.wav --params root_hz=220 damping=0.4
```

`--params` takes the resonator's real-unit keys, parsed and range-checked by the same code as
`asperitas-cli process --processor resonator` (ranges and meanings in
[resonator.md](resonator.md)): `root_hz`, `structure`, `damping`, `spread`, and `excitation_preset`
(a whole number, 1 to 3), and the modulation and tracking keys `follower_depth`, `walk_depth`,
`follower_attack_ms`, `follower_release_ms`, `walk_rate_hz`, `root_source` (1 manual, 2 tracked by
the pitch tracker), `root_offset_semitones` and `root_offset_cents`. `--record`, `--buffer`,
`--seconds` and `--line-in` work as for the default effect.

The engine runs the CLI's own stage, `TrackedResonator` (pitch tracker, root follow, modulated
resonator), so the modulation and the tracked root run in real time on the live signal.

Equivalence guarantee: for the same controls and input, the live engine's output is bit-for-bit
the output of `asperitas-cli process --processor resonator`, with modulation and tracking on or
off, at every host buffer size, including sizes that are not a multiple of 32. The stage runs the
tracker and the root follow once per 32-frame block over the whole block's input, so the engine
always hands it whole blocks, whatever the host buffer length. Controls are latched with
`set_controls` only at stream positions divisible by 32, counted from stream start, and the same
holds with an automation file driving the controls (`--automation` on the CLI; the live tests drive
the slot from the same script). Re-applying unchanged controls every block leaves the output
unchanged, so the CLI's single render and the engine's per-block loop agree.

From a looping clip this costs nothing: the engine reads a whole block ahead. From line-in a block
cannot be processed before all its input has arrived, so a host buffer that is not a multiple of 32
frames delays the output by 31 frames (0.65 ms at 48 kHz, silence at the start, then the CLI render
exactly); a multiple of 32 adds no delay. The default `--buffer 128` adds none.

Tests: `crates/asperitas-live/tests/equivalence_resonator.rs` (modulation, tracked root and both,
each checked to differ from the same controls with them off and the tracker checked to have
produced an estimate; a negative control that latches on a 31-frame grid and differs; the line-in
delay), `equivalence_resonator_automation.rs` (a script moving the new keys at frames on and off
the block grid, also compared with the output of the CLI's `run_process`), and the
counting-allocator check in `no_alloc.rs`, which runs a pitched signal with the modulation and the
root source changing through both a looping and a line-in source.

### CPU cost

`cargo run --release -p asperitas-live --example callback_cost` times each `Engine::render` call of
128 frames (the default `--buffer`, a 2667 us budget) over a looped mandolin note, 100000
callbacks after a warm-up. Host measurement on an Apple M1 Pro (arm64, macOS), not a Cortex-M7.
The tracker runs whether or not the root is tracked, so "off" already includes it.

| controls                    | mean    | p99     | p99.9   | max     |
|-----------------------------|---------|---------|---------|---------|
| modulation and tracking off | 43.6 us (1.6 %) | 47.8 us | 77.4 us | 148.9 us (5.6 %) |
| modulation on               | 66.6 us (2.5 %) | 73.6 us | 79.6 us | 201.9 us (7.6 %) |
| tracking on                 | 45.1 us (1.7 %) | 65.2 us | 69.0 us | 241.5 us (9.1 %) |
| modulation and tracking on  | 66.6 us (2.5 %) | 74.0 us | 86.7 us | 183.4 us (6.9 %) |

Percentages are of the callback budget. The maximum is host scheduling noise and moved between
runs; the mean and p99 are the figures to read. Modulation costs about 23 us per callback and
tracking almost nothing beyond the always-running tracker.

## Pedal drone

```
cargo run -p asperitas-live --release -- --effect pedal-drone --line-in --params cutoff_hz=600 attack_ms=800
```

Play, then press the **space bar**: a pad swells on the root of what you just played, under the dry
signal ([pedal-drone.md](pedal-drone.md)). The view says which of two ways the key works:

- **Held**, like a pedal, in a terminal that reports key releases (the kitty keyboard protocol).
- **Toggled** in any other: press for down, press again for up. Auto-repeat looks like more presses
  there, so a press within 600 ms of the one before is ignored; wait that long between two presses.

The other keys are `q`/`a` level, `w`/`s` cutoff, `e`/`d` resonance, `r`/`f` attack, `t`/`g`
release, `y`/`h` detune, `u`/`j` saw, `i`/`k` decay and `o`/`l` sustain. `--params` takes `level_db`, `cutoff_hz`, `resonance`, `attack_ms`, `release_ms`,
`detune_cents`, `saw`, `decay_ms` and `sustain`. Without a terminal there is no pedal. The view does not show the captured root.

The output is bit for bit that of `asperitas-cli process --processor pedal-drone` for the same
controls, at every host buffer size and with no added delay, line-in included: the stage counts samples
and needs no whole blocks (`crates/asperitas-live/tests/equivalence_pedal_drone.rs`; `no_alloc.rs`
covers it too). The chord analysis runs in the callback, up to twice per note or strum, at about
0.35 ms each on the host.

## Drone and echo

```
cargo run -p asperitas-live --release -- --effect drone-echo --line-in --params echo_length_ms=800 echo_feedback=0.4
```

The pedal drone with [reverse echoes](echo.md) of the dry signal beside it. The pedal holds both: see
[the pedal](echo.md#the-pedal). The drone's keys and `--params` stay the same. The echo adds `1` to switch it off and
on, `p`/`m` mix, `z`/`x` length, `c`/`v` feedback, `b`/`n` width, `,`/`.` octaves, `;`/`'` smear, `[`/`]` soften and `-`/`=` drift, `2`/`3` reverb mix and `4`/`5` reverb decay, and the params `echo_on`,
`echo_mix`, `echo_length_ms`, `echo_feedback`, `echo_width`, `echo_octaves`, `echo_smear`, `echo_soften`, `echo_drift`, `reverb_mix` and `reverb_decay`. Tap `1`: a terminal that does not
report auto-repeat as such switches again and again while it is held.

The output is bit for bit that of `asperitas-cli process --processor drone-echo`, as for the pedal
drone (`crates/asperitas-live/tests/equivalence_drone_echo.rs` and `no_alloc.rs`).

## Recording

`--record out.wav` writes every frame sent to the device, so a session with knob moves can
be listened to afterwards without a loopback cable. The audio callback only pushes into a lock-free
ring and a writer thread does the file I/O. On exit it prints the frames written and dropped; frames
are dropped (and counted) only if the writer falls two seconds behind, so a nonzero count means the
file has gaps. With line-in, the silence sent while waiting for input (at the start and after an
underrun) is recorded too, so the file's length follows the output stream. The file is what was
handed to the device, not what the device played: it cannot show glitches from the host buffer or the
audio path, which you hear on the live output.

SIGINT and SIGTERM (`kill`, or ctrl-c when the knob view is off) stop the run as `--seconds` does: the
recording is finalized and the exit status is that of a normal stop. Another such signal at least
1 s after the first quits at once; an earlier one is ignored, because one request can arrive twice
(GNU `timeout` signals the program and then its process group). That forced quit, SIGKILL or SIGHUP
(closing the terminal window) can leave an unfinished file, whose header shows no data.

A WAV holds at most 4 GiB, so the recording stops at about 3.1 hours. The file is closed there,
the session keeps running, and the status line and the exit report say that the recording stopped.

## Knob view

On a terminal the knobs are live. For `asperitas`, `q`/`a` raise/lower cutoff and `w`/`s` raise/lower
gain, in steps of 0.05 of knob travel. Holding shift (or typing the uppercase letter) takes a fine step of 0.005.
Shift works the same on the punctuation and digit keys, assuming a US layout: a terminal sends only
the shifted symbol (`<` for shift-comma, `!` for shift-1), not the key that typed it. On another
layout shift takes the fine step on letters, but a punctuation or digit key can do nothing or work
another knob, if its symbol is in the US shifted set.
For `resonator` the keys are `q`/`a` root, `w`/`s` structure, `e`/`d` damping, `r`/`f` spread, with
the same coarse and fine steps, `t`/`g` the excitation preset, `y`/`h` follower depth, `u`/`j` walk
depth, `i`/`k` follower attack, `o`/`l` follower release, `p`/`m` walk rate, `z`/`x` the root source
(manual or tracked) and `c`/`v` and `b`/`n` the root offset in semitones and cents. The preset, the
root source and the semitone offset move one setting per press (shift makes no difference, the
controls have no values between settings). Each line shows the normalised position and the
real-unit value (Hz for root, `n of 3` for the preset, `manual` or `tracked` for the source). `esc` or
ctrl-c quits. When stdin or stdout is not a terminal the view is disabled: the knobs stay at their
starting values and Enter ends the run.

A line wider than the terminal is cut with `...`, because a wrapped line would break the redraw. A
long loop path loses its front, so the file name stays in view.

## Exit counts and stream errors

On exit it prints the counts of stream errors, xruns, device changes and, for line-in, ring underruns, overruns and trims. The last three count callbacks (events), not samples: an underrun is an output callback that found the ring short, an overrun an input callback that had to drop samples, a trim an output callback that dropped queued frames.

An xrun (the host missed a deadline, heard as a glitch) and a device change do not fail the run.
When the default output device changes, the output stream moves to the new device and the session
keeps running; `cpal` reports that as a device change. The input stream stays on the device that was
the default at start and does not follow a default-input change.

Every other stream error, such as an unplugged input device or no output device left, exits
non-zero, as does a host buffer too large for the line-in ring. The latest such error is shown in the
knob view and printed on exit.

## Behaviour

- The sample rate is 48 kHz and nothing resamples. A WAV at another rate, or a device that cannot
  open at 48 kHz f32, is refused with a message naming the rate.
- A mono source feeds both channels of the stereo frame, as on the device. Output channels beyond
  the second are silent; a mono output device receives the mean of left and right.
- Output is clamped to [-1, 1] at the device boundary, as the firmware codec boundary does; the
  engine's own output is unclamped.
- Controls are latched only at stream positions divisible by 32, as the firmware calls
  `set_controls` once per 32-frame block, whatever the host buffer length. Decision and evidence:
  [cpal-macos-duplex.md](../investigations/cpal-macos-duplex.md).
- Line-in uses two independent `cpal` streams joined by a lock-free ring; the output side waits
  until one host buffer is queued and trims a large surplus down to a margin above it. It waits
  again after an underrun, and trims back to a margin above one host buffer (halfway to the
  high-water mark) whenever the ring fills past half its capacity (at least two host buffers), so clock drift between the streams does not stick as silence or as
  latency. `--buffer 0` sizes the ring at 16384 frames since the host buffer is unknown up front.
