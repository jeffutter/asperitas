# Daisy Pod — Hardware Reference

The Pod is a carrier board: it provides controls, jacks and MIDI around a Seed module
that plugs into it. Since the [Seed3](./daisy-seed3.md) is pin-for-pin compatible with
the original Seed pinout, it seats in the Pod normally. daisy-embassy PR #80's author
verified Seed3-in-Pod specifically: buttons, encoder, LEDs and both knobs all work.

## Controls

- 2 potentiometers ("knobs")
- 1 rotary encoder with push switch
- 2 pushbuttons
- 2 RGB LEDs
- Stereo audio in / out on 3.5 mm
- MIDI in / out - **MIDI in wants a TRS Type A** cable or DIN adapter (from Electro-Smith forum replies, not tried
  here; see [drone mapping](#drone-mapping-as-built))
- SD card, gate in/out

## Pin map

Transcribed from `libDaisy/src/daisy_pod.cpp` (the Rev3/Rev4 pinout — the current one;
libDaisy retains Rev1/Rev2 maps only as commented-out dead code). Pin names are Seed
`D<n>` designators.

| Function | Seed pin |
|---|---|
| Button 1 (`SW_1`) | `D27` |
| Button 2 (`SW_2`) | `D28` |
| Encoder A | `D26` |
| Encoder B | `D25` |
| Encoder click | `D13` |
| LED 1 — red | `D20` |
| LED 1 — green | `D19` |
| LED 1 — blue | `D18` |
| LED 2 — red | `D17` |
| LED 2 — green | `D24` |
| LED 2 — blue | `D23` |
| Knob 1 | `D21` |
| Knob 2 | `D15` |

Knobs are analog and read via ADC. Knob 1 is `PC4` (ADC1_INP4), Knob 2 is `PC0`
(ADC1_INP10).

### The STM32H7 ADC resets to 16-bit, not 12-bit (verified the hard way)

**`ADC_CFGR.RES` on the STM32H7 has a reset value of `0b000`, which selects 16-bit
resolution.** A conversion therefore returns 0..65535, not 0..4095.

This is a trap rather than a curiosity, because of how embassy-stm32 exposes it.
`AdcConfig { resolution: None, .. }` does not mean "use the default 12 bits" — it means
embassy skips the `RES` write entirely and leaves the reset value in place
(`embassy-stm32-0.6.0/src/adc/v4.rs:222`). Pair that with the reflex of dividing by
4095 to normalise, and every reading past 4095 — **6.25% of pot travel** — clamps to
1.0.

The symptom does not look like a scaling bug. It looks like broken pots: the knob reads
full scale across roughly 94% of its rotation, including at the physical centre, then
collapses to 0 in the last few degrees near one stop. A `podtest` capture of a full
sweep showed only `0`, `1`, `3`, `208`, `363`, `757`, `800`, `1000` per mille across
1030 samples, with just two or three intermediate values per sweep and no smooth travel
at all.

`crates/asperitas-pod/src/knob.rs` now programs the resolution explicitly and derives
its normalisation divisor from `resolution_to_max_count()`, with a `const` assertion
tying the two together so they cannot drift apart again silently.

Note also that `Averaging::Samples16` sets the oversampling right-shift (OVSS) to match
the sample count, so hardware averaging returns results on the same scale as a single
conversion. Averaging does not change the full-scale count, and is not part of this
trap.

### Knob rotation direction: clockwise increases (verified)

**Both pots read *higher* as they turn clockwise.** This is the conventional direction;
nothing needs inverting in software.

Verified on hardware 2026-08-08 against a corrected build, with a capture whose protocol
fixed the starting position: each knob was turned fully clockwise to the stop first, then
swept slowly to the opposite stop and back. Both sweeps rise on the first move and reach
raw 65535 at the clockwise stop and raw 0 at the counter-clockwise stop.

An earlier note here recorded the opposite as a suspicion. It was wrong. The inference
came from a capture taken *through* the 12-bit-divisor bug described above, where the
value clamps to 1.0 across 94% of travel and collapses near one stop — which reads as an
inverted sweep when only the endpoints are visible. That is worth remembering on its own:
**a broken normalisation can masquerade as a direction error.** Establish scaling before
concluding anything about polarity.

### Encoder detent ratio: 4 quadrature transitions per physical detent (verified)

**The Pod's encoder is detented at every *fourth* quadrature state, so one physical
detent produces four A/B transitions, not one.** A decoder that emits ±1 per transition
reports four increments per click.

Measured 2026-08-08: 10 deliberate clockwise detents produced a net +40, and 10
counter-clockwise detents a net −38, with per-detent clusters
`[4,4,3,4,4,3,4,4,4,4,4]` and `[-4,-4,-3,-4,-4,-4,-3,-4,-3,-4]`. Direction is correct
(clockwise is positive); only the ratio was wrong. Note that neither cluster array sums
to its stated net (+42 against +40, −37 against −38) — the record is aggregate, and the
host tests assert carry invariants rather than those totals.

**Shipped as of ASP-24 (2026-09-09):** `QUARTER_STEPS_PER_DETENT = 4` in
`crates/asperitas-pod/src/encoder.rs`. `EncoderDecoder::update()` still counts raw
transitions; `EncoderDecoder::drain_detents()` converts them to whole detents and is what
`ControlSurface::poll()` calls, so `ControlEvent::EncoderDelta` carries detents.

Two properties of that conversion are load-bearing:

- **The remainder is carried across drains, not truncated per poll.** Three of the ten
  counter-clockwise detents registered 3 counted transitions instead of 4 — contact bounce
  the transition table filters, plus two edges arriving closer together than the poll
  period, which the decoder sees as a both-bits change and counts as nothing. Draining
  keeps those quarter-steps, so the next click completes sooner.
- **Truncation is toward zero** (plain Rust `/`), never `div_euclid`: `(-3).div_euclid(4)`
  is `-1`, which would report a detent whose four transitions never arrived. Toward zero,
  a detent is never fabricated and the retained remainder keeps the rotation's sign.

What this rules out and what it does not: the divide-by-four removes the 4× unit error at
any poll rate, but it cannot invent a transition that was never sampled. A click whose
transitions straddle one poll window contributes fewer than four counts and therefore
**defers** a step rather than losing one — replaying the recorded counter-clockwise run
through the decoder reports nine detents for ten clicks and retains the leftover
quarter-step. Whether that deficit survives at the corrected ~1 kHz poll rate is
ASP-29's question, on hardware, with ASP-29.1's raw A/B logging supplying the
per-transition data this capture never recorded.

### LED drive polarity: active-low (verified)

**The Pod's RGB LEDs are active-low.** Driving a channel pin `Low` lights it; `High`
turns it off. This matches libDaisy, whose LED driver inverts. `LED_ACTIVE_LOW = true`
in `crates/asperitas-pod/src/led.rs` (shared by the Pod LED 2 driver and the logging boot LED) is therefore correct.

Verified on hardware 2026-08-01 with `firmware/src/bin/ledtest.rs`, which drives
D20/D19/D18 directly and walks a fixed five-step sequence. Observed colours were white,
red, green, blue, black — one step out of phase with the source order, because the
observer joins mid-cycle. Mapping back:

| Step | R / G / B levels | Observed |
|---|---|---|
| 1 | Low, High, High | red |
| 2 | High, Low, High | green |
| 3 | High, High, Low | blue |
| 4 | High, High, High | black (all off) |
| 5 | Low, Low, Low | white (all on) |

`Low` → lit in every row. Under active-high the sequence would have read as its
complement (cyan, magenta, yellow, white, black), which is unambiguously different — so
this is a positive identification, not an absence of contradiction.

## Defaults worth matching

libDaisy's `DaisyPod::Init` sets an audio **block size of 48**, and `daisy_pod.cpp`
defines `SAMPLE_RATE` as **48014.f** — not 48000. That odd figure is a consequence of
the achievable clock divider, not a typo. Nothing forces us to match it, but it explains
any small discrepancy when comparing against C++ reference behaviour.

## Resonator mapping as built

`main` runs the low-pass and gain patch by default. Building it with `--features resonator`
runs the resonator, with modulation and the pitch tracker, under the mapping below instead. It does
not fit the 128 KB internal flash of the console build (the pitch tracker overflows it by about 28 KB),
so build it with the bootloaded layout:
`cd firmware && make build BINARY=main FEATURES="seed3 resonator" LAYOUT=bootloaded` (159,425 bytes
against 491,520), or the RTT-only internal build, which fits at 106,492 bytes. The effect is chosen at build time: the feature is additive, needs no boot-time
control, and leaves the patch build untouched. The mapping lives in one pure type,
`asperitas_pod::resonator_surface::ResonatorSurface`, on top of the shared `ResonatorControls`; the
firmware only feeds it decoded events and latches the result. It is covered by host tests
(`cargo test -p asperitas-pod`).

| Input | Control |
|---|---|
| Knob 1 | Structure |
| Knob 2 | Damping |
| Encoder turn, root manual | Root, whole semitones per detent (one cent per detent while fine-tune is on), clamped to 20 Hz to 2 kHz |
| Encoder turn, root tracked | Transposition offset added to the tracked root, whole semitones per detent (one cent while fine-tune is on), cents carry into semitones, clamped to 48 semitones either way; the manual root is kept |
| Encoder click | Toggles fine-tune |
| Button 1 | Next excitation preset, wrapping after the last; also recalls that preset's modulation depth and rate |
| Button 2 tap (released within 300 ms, nothing else done) | Switches the root between manual and tracked (`root_source` 1 and 2), on release; the manual root and the offset are kept across the switch |
| Button 2 held + encoder turn | Selects the preset slot, 1 to 4, wrapping |
| Button 2 held + encoder click, released before 800 ms | Recalls the selected slot |
| Button 2 held + encoder click, held 800 ms | Saves the controls to the selected slot |

Modulation depth and rate have no control of their own. Each excitation preset carries a row of
modulation settings (`PRESET_MODULATION`), written into the control positions when the preset is
selected, so the Pod starts with the first preset's row and button 1 recalls the next. Modulation is
on whenever the row's follower or walk depth is above zero. Every row holds the values accepted after
the first listen: follower depth 0.6, attack 5 ms, release 200 ms, walk rate 0.3 Hz. The walk depth is
0 in every row (open point: whether the walk to spread is audible has not been judged), so only the
follower modulates today. Live depth and rate gestures are deferred until hardware use shows what is
reached for.

Spread is not on the Pod; it stays at its default (wide) unless a host override sets it. Host
overrides (`CTL SET`) merge over all thirteen positions, as for the rig.

### Presets

Four slots (the first four of the flash preset area, `asperitas_wire::preset`) hold all thirteen
control positions; `main` saves what is heard, host overrides included. The slots are not the
excitation presets of button 1. The gesture state is `asperitas_pod::preset_gesture`.

- While button 2 is held the encoder and its click drive only the presets: the root, the offset and
  fine-tune do not move. The selected slot persists between holds and starts at 1.
- The save happens once, when the click reaches 800 ms; releasing it then does nothing. Releasing
  button 2 while the click is still down cancels it. A click pressed before button 2 keeps its
  fine-tune action.
- A hold of 300 ms or more with no turn and no click shows the slot and does nothing else.
- After a recall, structure and damping keep the recalled values until their knob moves more than
  2 % of its travel from where it was at the recall; then the knob takes over. Fine-tune is not
  part of a preset.
- Nothing is loaded at power-up.

LED 2 shows the gestures in place of its meter:

| State | LED 2 |
|---|---|
| Selecting (button 2 held 300 ms, or after a turn or click) | steady slot colour: 1 red, 2 green, 3 blue, 4 white |
| Recalled | two blinks in the slot colour, 200 ms dark and 200 ms lit |
| Saved | fast blinks in the slot colour, 100 ms dark and 100 ms lit, for 1 s |
| Failed (empty or corrupt slot, or a save that did not read back) | magenta fast blinks for 1 s; controls unchanged |

The controls and LEDs are not polled while a save erases its flash sector (tens of milliseconds).
The gestures and patterns are host-tested and have not been tried on a board.

### LEDs

LED 1 shows the root's pitch class (nearest semitone, C first), through `ROOT_COLOURS`:

| Class | C | C# | D | D# | E | F | F# | G | G# | A | A# | B |
|---|---|---|---|---|---|---|---|---|---|---|---|
| Colour | red | yellow | yellow | green | green | cyan | blue | blue | magenta | magenta | white | white |

Seven on/off colours cover twelve classes, so a sharp shares the colour of the natural above it. The
default root, A2 (110 Hz), is magenta. While the root is tracked the colour is that of the effective
root (tracker output plus offset). All seven lit colours are taken by pitch classes, so the root
source and fine-tune are marked by pattern (`led_root_indicator`, refreshed every 50 ms):

| Root | Fine-tune | LED 1 |
|---|---|---|
| manual | off | steady colour |
| manual | on | blinks at about 2 Hz (5 refreshes lit, 5 dark) |
| tracked | off | steady colour with one 50 ms dark gap per second |
| tracked | on | blinks at 10 Hz (dark on alternate refreshes) |

LED 1 keeps its boot red and panic red: the colour only applies once the state is Running
(`asperitas_logging::led::set_user_colour`).

LED 2 is magenta while thread mode is close to starving (under 10 % idle over the last half second,
see [processor load in `main`](#processor-load-in-main)); only a preset gesture covers that.
Otherwise it shows the input peak of the last 50 ms while the preset does not modulate: off below -40 dBFS,
green from -40 dBFS, yellow from -12 dBFS, red from -1 dBFS. While modulation is on it shows
modulation activity instead (`led_modulation`), in colours the level meter does not use, driven by
the larger of the follower level and the walk's magnitude:

| Activity | below 0.02 | 0.02 | 0.3 | 0.7 |
|---|---|---|---|---|
| Colour | off | blue | cyan | white |

The LED colours and thresholds are host-tested as tables and have not been looked at on a board.

### Display

Adding the `display` feature to the resonator or [drone](#drone-mapping-as-built) build drives a 2.42 inch SSD1309 128x64 OLED
(`firmware/src/display.rs`). Without `resonator` or `drone`, `main` ignores the
display.

`cd firmware && make build BINARY=main FEATURES="seed3 resonator display" LAYOUT=bootloaded`
(191,855 bytes against 491,520; 163,620 without the display). For the drone,
`FEATURES="seed3 drone display"` (220,206 bytes; 185,411 without the display).

The wiring below has driven a panel from `main`. The firmware cannot tell whether one is connected, because
the panel never answers.

All pins are on the Pod's `P2` header:

| Panel | Pod header | Seed pin |
|---|---|---|
| SCL (clock) | SCK | D8 / PG11 |
| SDA (data) | MO | D10 / PB5 |
| CS | SS | D7 / PG10 |
| DC | MI (the panel sends nothing back) | D9 / PB4 |
| RES | SCL | D11 / PB8 |
| VCC | 3V3 Digital | - |
| GND | GND | - |

- **Bus:** SPI1, mode 0, 6 MHz. The kernel clock is PLL1_Q at 48 MHz, divided by 8. The SSD1309 allows
  10 MHz (clock cycle at least 100 ns, datasheet v1.1 table 13-4). The derivation is in the module docs
  of `display.rs`.
- **The module must be set to SPI** (the `R8` position on its back, not `R9`).
- **Not checked:** how much of the Seed3's 3.3 V rail the panel draws.
- **After an SPI error** the firmware logs one line, then resets and restarts the panel every second
  until a screen gets through.

Time for one frame of the home screen, measured on the board with no panel connected (`rig` with the
display load at the default 50 ms period, all three excerpts of
[the callback measurement](#audio-callback-cost-with-the-display)):

| Step | Effect in bypass, mean | Resonator running, highest 1 s mean | Resonator running, longest frame |
|---|---:|---:|---:|
| Draw into the buffer | 0.29 to 0.31 ms | 0.84 ms | 1.33 ms |
| Send 1024 bytes | 1.39 ms | 4.25 ms | 5.21 ms |

The frame itself costs the same in each column. The rest is audio preempting it. Every period got its
frame: 20 a second.

What the screens show is in [display.md](display.md).

### Audio callback cost

Measured on the board (Seed3, bootloaded `rig`, resonator with follower depth 0.6, walk depth 0.5
and tracked root, 480 MHz), 32-frame block of 667 us. `max_block_us` over one 10 s excerpt capture
each, played with `captures/ASP-151.14/tracked.txt`:

| Excerpt | Worst block |
|---|---:|
| `mandolin_single_note_soft` | 498 us |
| `mandolin_fast_run` | 500 us |
| `octave_mandolin_fast_run` | 500 us |

Captures and reports: `captures/ASP-167/`. All three are within the 600 us worst-block budget of
decision-001. The committed `octave_mandolin_fast_run` report records a failed comparison with the
offline render (residual -22.5 dB against a -25 dB limit) from an analysis that did not model the
loop's AC coupling; `asperitas-measure analyze` now passes that capture
(see [asperitas-rig.md](asperitas-rig.md#blind-spots)).

The pan gains follow the smoothed spread once per block, the one cut that changes output samples
(host renders differ by at most -82 dB, measured when the cut was chosen; goldens pass unchanged).
The other cuts below took the fast runs to 571 us.

Before those cuts the fast runs took 678 and 679 us, over the block period, and audio stopped
(`audio_exit=3`); the soft pluck took 594 us.

What else keeps the cost down, none of which changes an output sample on the host:

| Cut | `total` worst block in `costbench`, before and after |
|---|---|
| Fat LTO and one codegen unit (`firmware/Cargo.toml`), and `tick_mono` forced inline | 674 to 648 us |
| `sanitize` as one integer range check | 648 to 614 us |
| Low-band lags rebalanced, so the slice that also runs the high band takes fewer | 614 to 597 us |
| The bank renders voice by voice over the block | 597 to 561 us |

`set_controls` also returns early on unchanged controls, which saves `main` about 10 us a block
(`main` hands them over every block; `rig` only when they change, and `costbench`'s `total` excludes
it). The callback depends on both CPU caches (`firmware/src/caches.rs`): with both off the first
block took 860 us and audio stopped.

### Audio callback cost with the display

**The display adds at most 5 us to the worst block.** It stays under 500 us of the 600 us budget, with no
overrun. Measured on the board as above, with `rig` running the display task on a home screen that changes
every period ([asperitas-rig.md](asperitas-rig.md#display-load)). Worst block in us, lowest to highest over
all runs:

| Excerpt | Without `display` (3 runs) | Idle (5 runs) | Frame every 50 ms (7 runs) | Frame every 5 ms (5 runs) |
|---|---:|---:|---:|---:|
| `mandolin_single_note_soft` | 494 | 487 to 491 | 487 to 488 | 488 to 492 |
| `mandolin_fast_run` | 494 | 488 to 491 | 489 | 489 to 493 |
| `octave_mandolin_fast_run` | 495 | 489 to 492 | 489 to 490 | 493 to 496 |

- **Idle** is the display build with nothing drawn. Compare the loads with it, not with the build without
  `display`: that one is a few us slower with less work, probably because its code is laid out
  differently. Two builds of the same source also differed by 3 us.
- **50 ms** is `main`'s period. It is exactly 75 audio blocks, so every run draws in the same phase and
  could miss the worst case. **5 ms** keeps the display busy during most blocks, which covers that gap.
- Every run delivered 30 of 30 blocks with `overrun=0`, `audio_exit=0` and `underruns=0`, and every
  committed capture passes `asperitas-measure analyze`.

One capture per cell, with its report, is in `captures/ASP-168.4/` (`-baseline`, `-display-idle`,
`-display`, `-display-5ms`). The baselines are from commit 80adbc8, the others from 88d1aaf.

`rig` has no control task, so these figures do not cover `main`: see
[processor load in `main`](#processor-load-in-main). Only the home screen was drawn.

### Processor load in `main`

**Audio is by far the largest load, and nothing else may busy-wait.** Measured on the board with `main`,
resonator, at 480 MHz:

| Work | Time | Period | Share of the processor |
|---|---:|---:|---:|
| Audio callback, last block / worst | 372 to 376 us / 490 us | 667 us | 56 to 73% |
| Control poll, shortest | 0.6 us | 1 ms | under 0.1% |
| Control poll, longest (wall time, audio preempting) | 464 us | - | - |

The knobs are converted by ADC1 and DMA2 channel 0 in a task of their own on the control executor, so the
620 us a read of both takes is waiting, not work. At rest the readings and their noise match a blocking read
(standard deviation 2.9 and 2.1 counts of 65535 over 15 s in `podtest`, against 2.8 and 2.1).

**Why it matters.** With a blocking read every 1 ms the total passed 100%. Thread mode, which answers USB and
draws the display, got no time: the board never enumerated (macOS logs `setAddress` timing out, then
`persistent enumeration failures`) and the screen redrew seconds late or froze, while audio and the controls
carried on. How close a build sits to 100% depends on the audio load, which moves with the controls and the
input.

To measure this, read counters from DTCM with `probe-rs read` once, at the end: attaching overruns the SAI
ring, and after the probe detaches the DWT cycle counter is stopped.

#### On the device

`main` shows the load on the display's home screen ([display.md](display.md#home)) and LED 2 turns
magenta while the idle share is under 10 %. The control task computes both, so they keep up when
thread mode does not (`firmware/src/load.rs` measures, `asperitas_pod::load` computes).

- **Callback:** DWT `CYCCNT` around the processor in the SAI callback, against 320,000 cycles a block.
  It leaves out what the driver does around the callback.
- **Idle:** `main` runs its own thread executor and times its `WFE` with the `embassy_time` tick
  (32768 Hz), with interrupts masked so the waking interrupt is not counted. Against a 240 MHz
  timer as a check, the tick total read 1.2 to 1.4 % higher, which is under 0.6 percentage points of the idle figure.

Measured with the resonator and display, the input silent, at the preset the board boots with: callback
40 to 62 % last and 72 % worst, idle 44 %. A 4 s busy loop put into thread mode for the test read 0 %
and turned LED 2 magenta (read back from the port registers).

What measuring costs, timed on the board with temporary probes:

| Work | Cycles | How often | Share of the processor |
|---|---:|---|---:|
| Callback bookkeeping | 25 to 29 | each block | under 0.01 % |
| Idle bookkeeping | 67 to 70 mean, 132 worst | each wake, about 7,600 a second | 0.1 % |
| Computing the figures | about 500 | every 50 ms | under 0.01 % |

What drawing the line costs, from `rig`'s display load with and without it (worst block over three
excerpts, at a 50 ms and a 5 ms period):

| | Without the line | With it |
|---|---:|---:|
| Draw, effect in bypass, mean | 296 to 319 us | 380 to 399 us |
| Draw, resonator running, mean over a run | 417 to 440 us | 528 to 554 us |
| Draw, resonator running, highest 1 s mean | 652 to 1038 us | 832 to 1281 us |
| Worst audio block | 488 to 494 us | 488 to 493 us |

The line changes at most twice a second (`AUDIO STOPPED` at once), and each change sends one more frame.
Every run had `overrun=0` and `underruns=0`. The loopback cable was not passing signal, so these
captures carry no audio verdict. Captures: `captures/ASP-169/`.

#### Stack headroom and overruns

The screen shows neither as a number.

- **Stack:** `main` with the resonator and display used at most 20,724 bytes of the 110,020 above its
  statics in DTCM, leaving 87 KiB. How deep it goes is expected to depend on the build far more than on the controls,
  so it was measured rather than displayed: build with `--features cortex-m-rt/paint-stack`, run, and read
  DTCM for the lowest word that no longer holds `0xcccccccc`. The run moved five parameters from the
  host and, from temporary code, recalled presets, switched the root source and stepped the excitation
  preset. It did not save a preset or turn a physical control.
- **Overruns:** one overrun ends the audio path for good, so a count could only read 0 or 1. The
  screen says `AUDIO STOPPED`; a near miss shows as a worst callback figure close to 100 %.

### Audio callback cost by part

Measured before the pan gains moved to once per block, so `bank` and `total` read high.

`bash scripts/cost-bench.sh` (nix dev shell, board with the Daisy bootloader and a probe) flashes
`costbench` and prints these. The binary's module docs
([`costbench.rs`](../../firmware/src/bin/costbench.rs)) define each part and the synthetic signal.
Capture: `captures/ASP-163.2/2026-12-24-costbench.console.zst`, 6000 blocks per part, interrupts
masked around each timed section.

| Part | Mean per block | Worst block |
|---|---:|---:|
| `tracker` (pitch tracker) | 110 us | 165 us |
| `modulation` (follower and walk) | 6.3 us | 6.4 us |
| `excitation` | 19 us | 19 us |
| `bank` (the eight voices and panning) | 253 us | 363 us |
| `resonator` (`bank` plus `excitation`) | 272 us | 382 us |
| `retune` (`Resonator::set_params`) | 7.7 us | 8.1 us |
| `controls` (`set_controls`, unchanged controls) | 0.3 us | 0.4 us |
| `total` (`TrackedResonator::process_block`) | 391 us | 561 us |

The voices are the largest part, about two thirds of the mean, then the tracker.

The signal changes note every 0.25 s, by up to several octaves. Note changes move the tracked root and
make every voice recompute its pitch, which is what sets the worst case (inferred from a run before the
cuts above with every note at 110 Hz, where `total` fell from 674 to 501 us worst; no capture kept).

The parts are timed with warmer caches than inside the chain, and without the codec conversion or
interrupts, so they do not add up exactly to the callback's figures.

## Drone mapping as built

Building `main` with the feature `drone` runs the [pedal drone](pedal-drone.md): play something, hold
button 1, and a pad swells on its root. The [reverse echo with octaves and its reverb](echo.md) run beside
it, held by the same button. It replaces the default patch, and enabling it together with
`resonator` is a compile error.

`cd firmware && make build BINARY=main FEATURES="seed3 drone" LAYOUT=bootloaded` (185,667 bytes against
491,520). The echo and reverb need the data cache, so they run only in this bootloaded console build: an
internal-flash or `log-defmt` image runs the drone alone.

The mapping and the LEDs are host-tested (`asperitas_pod::drone_surface`). On a board, `main` enumerates,
its audio keeps running (`AUDIO_EXIT` 0), and a press sent by the host turns LED 2 blue with nothing
played, and off again on release (read from the LED's GPIO output registers, not by eye). Not tried on a
board: button 1, the knobs and their pages, and the sound of the pad.

| Input | Control |
|---|---|
| Button 1, held | The pedal (`gate`) |
| MIDI sustain pedal (CC64), any channel | The pedal (`gate`), as button 1 |
| Knob 1 | `cutoff_hz` |
| Knob 2 | `level_db` |
| Knob 1 while button 2 is held | `attack_ms` |
| Knob 2 while button 2 is held | `release_ms` |
| Knob 1 while the encoder is pressed | `decay_ms` |
| Knob 2 while the encoder is pressed | `sustain` |
| Encoder turn | `resonance`, 5 % of its range per detent, stopping at the ends |
| Encoder turn while button 2 is held | `echo_length_ms`, 2.5 % of its range per detent |
| Button 2 tap (released within 300 ms, nothing else done) | Echo off and on; LED 2 shows red or green for 0.6 s |
| Knob 1 while button 2 and the encoder are both pressed | `echo_mix` |
| Knob 2 while button 2 and the encoder are both pressed | `echo_feedback` |

**MIDI.** A CC64 value of 64 or more on the Pod's MIDI input puts the pedal down, one below 56
lifts it, and values from 56 to 63 change nothing (`asperitas_pod::midi_pedal`). All sound off, all
notes off, reset all controllers and a system reset lift it too; notes are ignored. The pedal is down
while button 1 or MIDI holds it. A receive error (framing, noise or overrun) lifts the MIDI hold,
because a release may be among the lost bytes. Button 1's hold stays, and pressing the MIDI pedal
again restores the hold; a sender using running status is heard again only from its next status byte.
Letting go of button 1 lifts both, which clears a MIDI release that goes missing with no error. The input
is USART1 receive on D14 at 31,250 baud, on the pin libDaisy's `daisy_pod` uses. It is a 3.5 mm TRS
jack that expects a Type A cable or adapter (from Electro-Smith forum replies, not tried here). Not
tried on a board with a MIDI source.

The pedal works the same whatever is held. With the echo off, the reverb still sounds on the pad.

**Holding or letting go of button 2 or the encoder moves no control.** A control keeps its value until its
knob has moved more than 2 % of its travel, and then jumps to the knob's position. That goes for `cutoff_hz` and
`level_db` too when the knobs come back to them. At power-on those two follow the knobs at once.

The [display](display.md#pedal-drone) shows what the knobs and the encoder work at the moment, and marks
a knob that has not taken its control over yet. No LED shows either. All settings are lost at power-off.

`detune_cents` and `saw` stay at their defaults. The host can override every control (`CTL SET`), with
these ids (the echo's mix, length, feedback and the rest follow from id 10 in the order of
`DRONE_ECHO_PARAMS`, of which the host reaches ids up to 12):

| Id | 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Control | `level_db` | `cutoff_hz` | `resonance` | `gate` | `attack_ms` | `release_ms` | `detune_cents` | `saw` | `decay_ms` | `sustain` | `echo_on` | `echo_mix` | `echo_length_ms` |

There are no presets.

### Echo cost on the board

Measured 2026-12-30, the echo and reverb at their defaults beside the drone, within the 600 us budget with no
overrun and `audio_exit=0`. Captures in [`captures/ASP-191/`](../../captures/ASP-191/README.md). The drone's own
figures [below](#drone-cost-and-timing-on-the-board) are from before the echo.

| Image | Worst audio block | Thread mode |
|---|---|---|
| `rig`, `seed3 stim-excerpt rig-echo`, three clips with the pedal scripted | 530 to 556 us of 667 | root analysis 10 to 23 ms (180 ms window), 25 to 55 ms (341 ms window) |
| `main`, `seed3 drone`, pedal held by the host, loopback cable in | 81 % of the block (540 us) | lowest idle 20 % |

`main` logs those two figures every 10 s as a `Load:` line, with the longest root analysis since the line
before.

**With the display, the worst block stays under 600 us and thread mode keeps at least 17 %.** Measured the
same day, with no overrun and `audio_exit=0`; captures in
[`captures/ASP-199/`](../../captures/ASP-199/README.md):

| Image | Worst audio block | Thread mode |
|---|---|---|
| `rig` as above plus `display`, a frame every 50 ms | 545 to 570 us | root analysis 10 to 25 ms (180 ms window), 25 to 61 ms (341 ms window) |
| the same, fast run, a frame every 5 ms | 571 us | 11 to 25 ms, 61 ms |
| `main`, `seed3 drone display`, pedal held by the host, screen still | 82 % of the block (547 us) | lowest idle 20 %, root analysis up to 30 ms |
| the same, screen drawn 20 times a second | 81 % | lowest idle 17 %, root analysis up to 41 ms |

The `rig` image is 14 to 19 us slower in its worst block than the same clips without `display`. Drawing ten times
as often adds only 1 us, so most of that is probably code laid out differently, not the drawing.

A frame of the drone's home screen takes 0.47 ms to draw and 1.39 ms to send undisturbed, and at most 3.2
and 6.7 ms in these runs with audio preempting it.

### Drone LEDs

LED 1 is the colour of a root's pitch class, from the [same table](#leds) as the resonator's:

| Pedal | LED 1 | LED 2 |
|---|---|---|
| Up | the root a press would take, with one 50 ms dark gap per second; off when nothing recent has one | input level: off, green, yellow, red, at the resonator's thresholds |
| Down, waiting for the root | off | cyan, blinking at 10 Hz |
| Down, pad sounding | the pad's root, steady | cyan |
| Down, nothing recent to take | off | blue |

LED 2 is magenta over all of these while thread mode is close to starving.

### Drone log

Each press logs one line once it has come to something, whether button 1 or the host pressed. The time
counts in audio blocks (0.67 ms) from the block that saw the pedal go down.

```
Pedal sounding: root 98.0 Hz from a chord, pad started 0 ms after the press
Pedal silent: no recent root, decided after 0 ms
Pedal released after 12 ms, before a root was known
```

### Where the drone's work runs

The callback never runs the root analysis. `firmware/src/root_analysis.rs`, which the measurement firmware
`rig` uses too, copies the window to a task in thread mode, below audio and the controls, which run on the same interrupt executors as in the resonator build.
While an analysis runs, the console and the LED blink wait for it.

Statics take 34,832 bytes of DTCM, 8 KB of it the copy of the window. That leaves 96,240 bytes for the
stack. `main` used 39,344 of them, measured as under [stack headroom](#stack-headroom-and-overruns) with
nothing played, so without a root analysis. The `rig` build with the drone, which did run analyses, used
50,944 of its 78,432.

### Drone cost and timing on the board

Measured 2026-12-29 with `rig` and the features `seed3 stim-excerpt drone`, which runs the same drone and
the same hand-over as `main` on a clip from flash, pressed by a script
([asperitas-rig.md](asperitas-rig.md#the-pedal-drone-stage)). Six runs over a single note, a fast run and
a strum; captures and scripts in [`captures/ASP-178.2/`](../../captures/ASP-178.2/README.md). Every run had
`overrun=0`, `audio_exit=0` and `underruns=0`. The single note and strum runs match the offline render; the
fast run misses one limit for a reason outside the drone
([README](../../captures/ASP-178.2/README.md#the-fast-run)).

| Figure | Value | How |
|---|---|---|
| Worst audio block | 352 to 360 us of 667 | `CAPSTAT max_block_us`: the whole callback, so clip playback, drone and conversion. The highest is the fast run with the filter moving under a held pad |
| Root analysis, 180 ms window | 6.8 to 10.2 ms | `rig: root analysis ... us=`: wall time in thread mode, with the audio callbacks that preempt it. The longest are while a pad sounds |
| Root analysis, 341 ms window | 16.8 to 24.9 ms | the same |

`main` also has its controls and LEDs to serve, which `rig` does not. Its load with the drone, logged once a
second by a temporary build ([how](../../captures/ASP-178.2/README.md)):

| `main`, `seed3 drone` | Callback | Thread mode idle |
|---|---:|---:|
| Pad silent | 5 to 11 % of the block | about 91 % (76 to 89 % in a second that takes a press) |
| Pad sounding or fading | 51 to 53 %, worst 54 % (360 us) | 45 to 46 % |

From press to pad, in parts:

| Part | Time | How |
|---|---|---|
| Button 1 debounce | about 5 ms | not measured: 5 equal readings at 1 kHz (`DEBOUNCE_TICKS`, `crates/asperitas-pod/src/encoder.rs`). A host press has none |
| Press to pad, root already known | same block | no `DRONEPAD did=waiting` came before `did=sounding` in the three runs that pressed late |
| Note or strum to pad, pressed before the root is known | 192 ms (note), 189 ms (strum) after the clip's first sample | block of `DRONEPAD did=sounding` times 0.667 ms |
| - of that, the analysis | 6.8 ms | the logged time of the 180 ms window; the rest is the window filling, the clip's own start and the onset detector |
| Attack | `attack_ms`, 400 ms by default | the control's value, not measured |
| Converters, in and out together | 81 samples, 1.7 ms | the loop delay of [earlier captures](asperitas-rig.md) |

So a press after the note has rung for 0.2 s starts the attack within about 6 ms, and a press together with
the note about 0.19 s after it. The attack itself is by far the longest part.

## No Pod support exists in daisy-embassy

`daisy-embassy` has `src/pins/pins_seed.rs` and `src/pins/pins_patch_sm.rs` — there is
no Pod module. Neither daisy-embassy nor this repo has a Pod pin map module: firmware
takes the board pins directly, and no upstream contribution is planned.

## Audio I/O is line level, not instrument level

**The Pod's 3.5 mm audio input is line level.** A mandolin, octave mandolin, upright
bass, bass guitar or jazz guitar pickup plugged straight in will be quiet and impedance-
mismatched — a passive magnetic or piezo pickup expects a high-impedance (≥1 MΩ) input,
and the Pod does not provide one.

This matters more than it sounds: the symptom is thin, noisy, low-level audio, and the
natural instinct is to blame the DSP. Feed the Pod from a DI box, a preamp, or an audio
interface's line output during development, and keep gain staging in mind when
comparing device output against desktop CLI output on the same source material.

## Self-loopback channel mapping (measured)

Measured 2026-10-08 with a stereo 3.5 mm cable from the Pod's output jack to its input jack and
`rig`'s 1 kHz sine at -20 dBFS (ASP-38.5 AC #8). In the codec's interleaved SAI words, word 0 is
what `rig` and `main.rs` call **Left** (`console::MonoLane::Left`) and word 1 is **Right**. Each run
drove one output word and recorded one input word, 10 s each, with every block proved by
`dump_reassemble`:

| Output driven | Lane recorded | Peak | RMS |
|---|---|---:|---:|
| Left only | Left | -20.42 dBFS | -23.43 dBFS |
| Left only | Right | -84.29 dBFS (2 LSB) | -93.31 dBFS |
| Right only | Right | -20.40 dBFS | -23.42 dBFS |

So the loop is straight. Output Left returns on input Left and Right on Right, both paths have the
same gain (-0.41 dB end to end at -20 dBFS; the 300 s run in ASP-38.5 repeats it), and Left-to-Right
crosstalk is below the 16-bit capture floor, more than 64 dB down. `rig` records Left by default, and
that lane carries the stimulus.

The loopback proves both jacks use the same contact for word 0. It does not prove that contact is
the tip, which is the left channel by the usual TRS convention. One listen settles it: play a
left-only tone into headphones and hear which ear it is in.

## Lab setup: permanent self-loopback (measured)

Recorded 2026-10-15 with the owner at the bench (ASP-34).

- **Cable:** a male-to-male 3.5 mm TRS (stereo) cable, roughly 1 ft, coiled, from the Pod's output
  jack to its input jack. It stays in place; every automated `rig` run assumes it is there. To use
  headphones or a phone on the output, unplug the output end for the duration and put it back.
- **Loop gain:** -0.41 dB end to end at a -20 dBFS, 1 kHz sine (peak -20.41 dBFS, RMS -23.42 dBFS),
  no clipping. Normalise later loopback measurements against this.
- **Hum, buzz, DC:** a 30 s capture shows DC of -0.50 LSB and a worst 20 to 120 Hz bin of -122.5 dBFS
  at 60 Hz, about 100 dB below the tone. The loudest spur outside the tone is the 2 kHz harmonic at
  -114.6 dBFS. After a fitted 1 kHz sine is removed the residual is 0.35 LSB RMS (-99.5 dBFS), at the
  16-bit capture floor. There is no audible or measurable hum; the loop is limited by the capture format.
- **Independent observer:** headphones on the output jack, with `rig` playing the sine. The owner heard
  a steady, clean 1 kHz tone at a sane level in both ears. This is the check the device cannot make
  about itself: a shared clock fault or a lane error inside the capture code would still produce a
  tidy self-measurement, but would be audible as a wrong pitch or level. No scope was used.
- **Stimulus level:** -20 dBFS, the `rig` default.
- **How it was measured:** `rig` with the default `stim-sine`, `ASP_RIG_CAPTURE_SECONDS=30`, reset over
  the probe; raw console bytes captured to a file, rebuilt with `dump_reassemble` (every block proved,
  0 discarded bytes), then analysed offline.

## Listening with `main`

Durable facts from a bench listening session; the full record is in
[pod-listening-session.md](../investigations/pod-listening-session.md).

- **The audio callback must run on an interrupt executor** (SAI1, priority P6). A callback has about
  1.3 ms per half-transfer before `read` returns `sai::Error::Overrun`; after an overrun the audio loop
  ends and stays ended.
- **The control task of the resonator and drone builds has its own interrupt executor** (the unused SWPMI1 vector,
  priority P8). It reads the knobs, polls the encoder and buttons at 1 kHz, sets the LEDs and saves presets. P8
  is above thread mode, so slow work there cannot make the encoder miss steps, and below audio (P6) and
  the flash interrupts (P7), so audio preempts it and its flash waits still complete. It starts after
  the audio task. Data it shares with thread mode needs an atomic or a critical section. The patch
  build's knob poll stays in thread mode.
- **The display task runs in thread mode**, with the USB console, host control and the LED blink. It
  starts after audio and the control task. Drawing and sending a frame blocks the rest of thread mode
  (about 1.7 ms, and up to 6.5 ms while the resonator preempts it), but not the controls or audio, which preempt it.
- **Do not attach a probe while listening.** Attaching halts the core and overruns the SAI ring.
- **Seat plugs fully**; a half-inserted input cable gave odd output-jack behaviour.
- **Judge a low-pass on broadband material**, not a sine.
- **Line level:** a Mac headphone output is far below line level; play at 50 to 80% and keep Mac mic
  input volume at 5 to 15% when recording the Pod's output.

## Both output jacks in use: the channels mix (observed, cause unknown)

Observed at the bench with `main` running and the Mac feeding the Pod input.

- **Use one output jack at a time when judging left versus right.** With headphones in *either* the
  Pod's headphone out *or* its line out (never both), a right-only source came out the right side only
  and a left-only source came out the left side only.
- **With both output jacks plugged, a one-channel signal came out of both sides.** The codec was not at
  fault: with a right-only source the SAI buffers read RX left -79.7 dBFS, RX right -26.2 dBFS, and TX
  left -79.3 dBFS, TX right -28.8 dBFS (`/tmp/rxlevel.py`-style `probe-rs read` of `0x30000000` and
  `0x30000200`). Whatever mixes the sides sits after the codec output, in the jack or output stage. The
  mechanism is not known; it was not measured with a scope.
- **It likely explains the earlier half-plug oddity**, where the output was only audible when a second
  cable was partly inserted. Expect a signal on only one channel to look like a stereo signal as soon as
  a second output jack, or the permanent loopback cable's output end, is connected. Unplug the other
  output before a left/right check, and before trusting a hard-panned listening test.
- **Does not contradict the loopback measurement** in *Self-loopback channel mapping*: that run used the
  output-to-input cable only, with nothing else on the output jacks.
- **Buffer addresses:** in the bootloaded layout the SAI DMA buffers read at `0x30000000` (RX) and
  `0x30000200` (TX); the non-bootloaded layout differs.
