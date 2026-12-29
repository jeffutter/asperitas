# Drone

A synth pad that sounds while a gate (a held pedal) is on: `Drone` in
`crates/asperitas-dsp/src/drone.rs`, behind the cargo feature `drone` (implied by `std`). It is
driven only by its params and ignores its audio input. Its output is the pad alone: finding the
root of what was played, and adding the dry signal, are the caller's job. The
[pedal drone](pedal-drone.md) is that caller.

## Signal path

```
5 voices -> pan -> stereo sum -> resonant low-pass -> soft limiter -> swell/fade -> level
```

| voice | pitch | mix | pan |
| --- | --- | --- | --- |
| 1 | root | 1.0 | centre |
| 2 | root, `detune_cents` flat | 0.7 | 0.6 left |
| 3 | root, `detune_cents` sharp | 0.7 | 0.6 right |
| 4 | one octave up | 0.4 | 0.25 left |
| 5 | three octaves up | 0.12 | 0.25 right |

- **Voices.** Each is a mix of a saw and a near-sine (two parabolas) with the same fundamental.
  `saw` sets the mix: 1 is the saw, 0 almost a sine, and the fundamental stays the same between. The
  saw's jump is rounded off with polyBLEP, the usual two-sample correction, to keep aliasing low.

  | `saw` | 2nd harmonic | 3rd harmonic |
  | --- | --- | --- |
  | 1 | -6 dB | -10 dB |
  | 0.6 | -11 dB | -13 dB |
  | 0.35 | -15 dB | -17 dB |
  | 0.1 | -26 dB | -24 dB |

  Against the fundamental of one voice, before the filter.
- **Beating.** The three voices at the root drift through each other, so a held pad's level moves. The
  fewer harmonics, the deeper: over a minute at one root, the 95th percentile of the level (in 0.1 s
  windows) is 3.0 to 3.5 times the 5th at the defaults, and about 2 times with `saw=1`
  `cutoff_hz=900` `resonance=0.25` `detune_cents=7`. `detune_cents` sets how fast it moves, not how
  far: down to 0 the drift alone still does it.
- **Drift.** Each voice has a `RandomWalk` for pitch (up to 4 cents, 0.15 Hz) and one for pan (up to
  0.2, 0.1 Hz). The walks are seeded, so a render repeats exactly.
- **Filter.** A two-pole state-variable low-pass in trapezoidal form, which stays stable while the
  cutoff moves every sample. The cutoff drifts by up to a quarter octave at 0.07 Hz. Resonance 0 to 1
  is a Q of 0.707 to 8, by equal ratios.
- **Limiter.** The soft limiter of the excitation stage with a ceiling of 1. The default voicing stays
  in its linear half; high resonance can reach the knee.
- **Envelope.** A position that moves linearly over `swell_ms` or `fade_ms`, shaped by a smoothstep.

## Controls

| key | range | taper | default |
| --- | --- | --- | --- |
| `root_hz` | 27.5 to 440 Hz | log | 110 |
| `level_db` | -60 to 0 dB | linear | -12 |
| `cutoff_hz` | 60 to 12000 Hz | log | 700 |
| `resonance` | 0 to 1 | linear | 0.15 |
| `gate` | 0 released, 1 held | step only | 0 |
| `swell_ms` | 10 to 10000 ms | log | 600 |
| `fade_ms` | 10 to 10000 ms | log | 2000 |
| `detune_cents` | 0 to 30 cents | linear | 3 |
| `saw` | 0 to 1 | linear | 0.35 |

`DroneControls` holds them as knob positions and `params()` gives the `DroneParams`. The root glides
with a 50 ms time constant; level, cutoff, resonance, detune and saw with 20 ms.

## Behaviour

- **Press from silence:** starts at the current settings, with no glide from an earlier root.
- **Press during a fade:** swells from where the fade was, and the root glides to the new one.
- **Release:** fades to exactly zero within `fade_ms`. A silent drone does no work.
- **Bound:** the output never exceeds the linear level, which is at most 1.
- Changing the gate or any control does not click (`transitions_do_not_click` in
  `crates/asperitas-dsp/tests/property_tests.rs`).

`cargo run --release -p asperitas-dsp --features std --example drone_cost` prints the cost on the
host. It has not been measured on the board.

## Command line

`asperitas-cli process in.wav out.wav --processor drone` takes the controls from `--params` or from
an `--automation` script ([automation.md](automation.md#drone-keys)). The input clip sets only the
length and the sample rate. The gate is off by default, so a render without `gate=1` is silent.

```
0    root_hz=110 swell_ms=800 fade_ms=1000
0.3  gate=1                        # press
1.2  ramp cutoff_hz=900
1.6  ramp cutoff_hz=2500 resonance=0.5
1.8  gate=0                        # release: silent from 2.8 s
```

```
asperitas-cli process audio/instruments/mandolin_single_note_soft.wav drone.wav \
    --processor drone --automation press.txt
```

The golden `drone_default_pluck.wav` in `audio/goldens` freezes the default voicing.
