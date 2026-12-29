# Pedal drone

Play a note or a strum, press the pedal, and a synth pad swells on its root. Release and the pad
fades. The dry signal always passes. There is no arming step: the pedal takes what was *just* played.

`PedalDrone` in `crates/asperitas-dsp/src/pedal_drone.rs` joins three parts: `RootCapture`
(`root_capture.rs`) finds the root, [`Drone`](drone.md) makes the pad, and the input is added to it.
All of it is `no_std` and allocation-free, behind the cargo feature `pedal-drone` (`std` implies it;
off by default so firmware images that do not use it do not shift). On the device it is `main` built
with the feature `drone`: button 1 is the pedal, see
[daisy-pod.md](daisy-pod.md#drone-mapping-as-built).

## Behaviour

| pedal | what happens |
|---|---|
| pressed, something played in the last 6 s | the pad starts on its root |
| pressed right after an onset | the pad waits for the root: normally 180 ms after the onset, at the latest 341 ms unless another onset cuts in |
| pressed, nothing recent | silent until the next press, whatever is played meanwhile |
| held | the root stays; new notes sound dry and change nothing in the pad |
| released | the pad fades on the same root |
| pressed during a fade | the pad swells from where it was to full level and glides to the new root |

The 6 s count from the onset, so a note that has rung for longer no longer counts.

The output is dry plus pad and is not clamped. While the pad is silent it is the input bit for bit.

## Controls

Those of the [drone](drone.md#controls) without `root_hz`, which is an error here: `level_db`,
`cutoff_hz`, `resonance`, `gate` (the pedal), `attack_ms`, `release_ms`, `detune_cents`, `saw`, `decay_ms`, `sustain`.
Ranges and defaults are the drone's own table.

## Command line

```
0    attack_ms=800 release_ms=1000
0.6  gate=1                        # press
2.0  gate=0                        # release
```

```
asperitas-cli process audio/chords/01_Gs_maj_p02.wav out.wav \
    --processor pedal-drone --automation press.txt
press at 0.600 s: G# from a chord, pad at 103.8 Hz, confidence 0.94
```

One line per press says what the pad took, or why it stayed silent. The script grammar is in
[automation.md](automation.md#pedal-drone-keys). On the desktop in real time the pedal is the space
bar: [asperitas-live.md](asperitas-live.md#pedal-drone).

A page of rendered takes to listen to: [review.md](review.md#drone-review).

## How the root is found

1. **Onset.** The level of the input above 1.5 kHz has to rise 6 dB within 21 ms. The high-pass shows
   an attack over a chord that still rings, and hides rumble.
2. **Tail check.** Damped and beating tails rise by that much too. So the level must also be within
   12 dB of the recent peak (which sinks 3 dB per second), and the window within 12 dB of the event
   before. A rise of 20 dB skips both checks: that is a soft note after a damped strum.
3. **Analysis.** [`chord_root`](chord-root.md) runs on a window that starts at the onset, at 180 ms and
   again at 341 ms. The more confident answer stays. A press seconds later uses that answer, not the
   sound at the press.
4. **Note or chord.** `chord_root` decides, because the [pitch tracker](pitch-tracker.md) is often
   confident on a chord and sometimes wrong there. For a single note the tracker gives the exact
   frequency, so the pad is in tune with the instrument. If the next note comes before 180 ms (a fast
   run) or the analyzer has no answer, the tracker's last steady pitch is used.
5. **Register.** The root is folded into E2 to D#3 (82.4 to 155.6 Hz).

### Where the analysis runs

- **On a host**, inside `PedalDrone::tick`.
- **On the device**, outside the audio callback, because one analysis is longer than an audio block. The
  callback uses `tick_deferred`, which never analyses. `take_analysis` copies a due window into a
  `RootJob`, a thread-mode task `run`s it, and `answer` hands the result back
  (`firmware/src/root_analysis.rs`; [measured times](daisy-pod.md#drone-cost-and-timing-on-the-board)). A job nobody takes stays due until the next onset.

The job carries everything the answer depends on, so a late answer gives the same root. A press that
waits starts later by the time the answer took. Two cases differ from a host render:

- An onset before the answer to the last event is in: that answer is dropped, and the tracker's last
  steady pitch stands in. After a strum that can be another note than the root, or none.
- A press while the 341 ms analysis runs takes the 180 ms answer.

## Results

`crates/asperitas-cli/tests/pedal_drone_tests.rs` presses the pedal once at each time into every
root-played clip of [`audio/chords`](../../audio/README.md#chords---labelled-strums) (**GuitarSet
attribution** there), and holds a floor one below each total. Run it with `-- --nocapture` for the row
per clip.

| Labelled root taken | dev | holdout |
|---|--:|--:|
| press at 0.25 s | 19 of 22 | 15 of 15 |
| press at 0.6 s | 19 of 22 | 13 of 15 |
| press at 1.0 s | 20 of 22 | 12 of 15 |
| `chord_root` alone, window at the onset | 21 of 22 | 15 of 15 |

Constants were tuned on `dev` and the instrument clips only. `holdout` was scored once they were
frozen, and again when the analyzer's leak rule and later its tunings changed (see
[chord-root.md](chord-root.md#constants)).
Nothing changed because of it.

| Misses | Pad | Cause |
|---|---|---|
| `20_Fs_min7_p03`, 0.25 s | A | a [close call](chord-root.md#close-calls-with-the-root-played) that the 180 ms window gets wrong; the 341 ms one is right |
| `19_Ds_min7_p03`, 0.25 s | G# | the analyzer takes the wrong root from the 180 ms window; the cause was not looked into |
| `16_Gs_7_p04`, 0.25 and 0.6 s | F# | the analyzer takes the seventh at 180 ms, with a confidence of 0.29, and an onset in the tail at 0.29 s cuts the window short of 341 ms |
| `07_Ds_min_p02`, `19_Ds_min7_p03` (0.6 and 1.0 s) | A or G#, D or G# | an onset in the damped tail, 7 and 9.5 dB below the strum, counts as a new strum |
| `10_As_min_p05` (1.0 s), `15_Ds_5_p01`, `24_Cs_maj7_p05` (0.6 and 1.0 s) | F, G#, A | right at 0.25 s and wrong later, so probably the same; not looked into, being holdout |

A tail limit of 9 dB instead of 12 would drop a real note of the mandolin run, so the two cannot be
told apart by level.

The single-note clips give A at every press from 0.05 to 2.5 s, and a press 40 to 60 ms after each note
of the mandolin run takes that note.

## Known limits

- A press more than half a second after a damped strum can take a stray string from the damping.
- Soft strums over a chord that still rings can be missed. In 50 overlaps of two `dev` clips the second
  onset was missed 3 times at equal peak level, 19 at 6 dB below and 35 at 12 dB below. The pad then
  takes the first chord. One that is heard can still be taken for part of the ringing chord, see
  [chord-root.md](chord-root.md#known-limits).
- Chords are tuned to A440, so the pad beats against an instrument that is off pitch.
- The start of any sound is an onset, and the chord analyzer lets much rumble through. In 40 runs of
  30 s of brown noise at -25 dBFS RMS, 29 captured a root, 28 of them in the first 2 s and 1 later. White noise
  never did.
- Above 96 kHz the window is too short for the chord analyzer and only the pitch tracker answers.
