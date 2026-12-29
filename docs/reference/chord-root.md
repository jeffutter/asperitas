# Chord root analyzer

`chord_root` in `crates/asperitas-dsp/src/chord.rs` finds the root of a strummed chord in one
buffered window and says how clearly it won. It is `no_std` and allocation-free, behind the `chord`
cargo feature (`std` implies it; off by default so firmware images that do not use it do not shift).
It exists because [`PitchTracker`](pitch-tracker.md) rejects chords. The [pedal drone](pedal-drone.md)
takes its root from it.

## API

| call | meaning |
|---|---|
| `Decimator::new(rate)`, `tick(x)`, `reset()` | stream 48 kHz audio to 6 kHz; `tick` returns a sample every 8th call |
| `chord_root(&window, rate_hz)` | analyse one window, normally `CHORD_WINDOW` (2048) samples at 6 kHz, 341 ms |

The result, `ChordEstimate`, has `root` (0 = C to 11 = B), `quality`, `bass` and `confidence` (0 to
1). `root` is `None` for silence, noise, a window under 0.17 s, a rate too low for the highest note,
or two roots that tie. Non-finite samples count as silence. Trust `root`, not `quality`: a weak third
or seventh reads as a plainer chord.

**Start the window at the strum.** Players damp strums, and a window that starts 200 ms or later
often holds only the muted tail (see [Results](#results)). A caller that analyses the last 341 ms
before a pedal press gets this wrong.

## Method

1. Goertzel magnitude under a Hann window for every semitone from C2 to E6, at -25, 0 and +25 cents,
   keeping the largest.
2. Tonality gate: the 8 strongest semitones must hold at least 0.6 of the energy, else no root.
3. Subtract from each semitone what lower ones explain as harmonics 2 to 6. Drop one that is only the
   leak of a louder neighbour: it reads strongest at the tuning nearest that neighbour, and holds at
   most 0.6 of its level (any level if the neighbour reads strongest at its near tuning too, because
   the tone may then lie halfway). Fold the rest into 12 pitch classes.
4. Cosine match against note, fifth, major, minor, 7, min7, maj7 and hdim7 on 12 roots. A chord loses
   0.02 per template note and gains 0.05 if its root is the lowest note. Major 6 is tried only from
   the lowest note, because C6 is Am7 with C in the bass.
5. Confidence is the match times its margin over the best other root (0.2 counts as full). Below 0.05
   there is no root.

`rustfft` is in the dependency tree but needs `std` and `alloc`; `libm` and `micromath` have no
transform. `microfft` is `no_std` but would add tables to a nearly full flash and give linear bins
that still need mapping to semitones. Goertzel is a few lines, has no tables and sits on the notes.

## Constants

Tuned on `dev` clips and built strums only. `holdout` was scored once the first version was frozen, and
again when the leak rule of step 3 replaced "keep local maxima". That time it was also seen for three
versions of the rule that were not kept (13 to 14 of 15 at 50 ms), so it is no longer an unseen set
for this rule. No choice was made because of it. For the other constants, dev roots were 19 to 22 of
22 over almost every setting tried, so the method does not hang on them.

- **Gate, 0.6**: over 3000 white-noise windows of 2048 samples the share reached at most 0.46; the lowest dev
  clip had 0.75. The template match cannot reject noise, because some template always fits.
- **Leak, 0.6**: a struck note may be softer than the one a semitone away, as in a major seventh with
  its seventh under the root (B C E G). At 0.5 and below, the 180 ms window the pedal drone uses reads
  `03_C_maj_p02` as G#; at 0.7 more soft roots of flat instruments are lost.
- **Bass, 0.65**: the lowest note must stand clear of its neighbouring semitones. Several recorded
  clips hold a broad peak at 104 to 108 Hz that nobody played (probably the guitar's body resonance,
  not confirmed), and at 0.7 and above it was read as a G# bass on more dev clips.

## Results

`cargo run --release -p asperitas-cli -- chord-corpus docs/reference/chord-root/table.md` writes
[chord-root/table.md](chord-root/table.md): totals by split, quality, inversion and window start, and
one row per clip. `--split dev` scores only the dev clips, for tuning. A test holds a floor of 20 of
22 (dev) and 13 of 15 (holdout) and fails if the committed table is stale. The clips are described,
with the **GuitarSet attribution**, in
[audio/README.md](../../audio/README.md#chords---labelled-strums).

| Root-played clips, window 50 ms in | dev | holdout |
|---|--:|--:|
| root found | 21 of 22 | 14 of 15 |
| of those inverted | 2 of 2 | 4 of 4 |
| rootless (cannot be found, scored apart) | 0 of 3 | 0 of 3 |

### Misses with the root played

| Clip | Heard | Cause |
|---|---|---|
| `20_Fs_min7_p03` (dev) | none, 0.03 | Measured: the A string's note (A3) is by far the loudest, about five times each F#. F#m7 is also A6, so two roots tie. Found when the window starts at 0 or 200 ms. |
| `24_Cs_maj7_p05` (holdout) | F min, 0.09 | Measured: G#3 is the loudest, F4 second, and C#3 is at a quarter of the G#. The upper notes F G# C are an F minor triad. The confidence is low, so it is nearly a tie. |

### Rootless clips

No string plays the root, so the answer is a chord the struck notes do spell, or part of one.

| Clip | Notes struck | Heard |
|---|---|---|
| `28_As_min7_rootless_p03` | G# C# F (C# major) | none (tie) |
| `29_C_hdim7_rootless_p04` | F D# G# (F min7 without its fifth) | F min7 |
| `30_B_7_rootless_p03` | A D# G# | G# 5 |
| `31_B_7_rootless_p00` | A D# G# | G# 5 |
| `32_G_min7_rootless_p05` | F A# D (A# major) | A# maj |
| `33_Fs_maj7_rootless_p05` | F A# C# (A# minor) | A# min7 |

### Late windows

| Window start | dev | holdout |
|---|--:|--:|
| 0 ms | 21 of 22 | 15 of 15 |
| 50 ms | 21 of 22 | 14 of 15 |
| 200 ms | 22 of 22 | 7 of 15 |
| 400 ms | 19 of 22 | 6 of 15 |

The table file lists each late miss with its level. At 200 ms the missed windows are 5 to 27 dB
below the 50 ms one, and at 400 ms all but two are 13 to 32 dB below it: these players damp the
strum. I infer that what is heard then is the damping hand and stray strings rather than the chord.
The exceptions at 400 ms, `15_Ds_5_p01` (no level lost) and `07_Ds_min_p02` (4 dB), have no known
cause.

## Known limits

- **Not every noise is rejected.** The gate is tuned against white noise. Brown noise (strong low
  rumble) had a median share of 0.63 over 300 windows, so more than half passed the gate.
- **A soft root beside a louder seventh can still be lost.** On built major sevenths with the two a
  semitone apart, at equal level the root is nearly always found. Two cases fail: a root at 0.6 of the
  other notes when the instrument is 15 cents or more flat (it passes for a leak), and E G B C with a
  soft C on top, which is E minor with one soft extra note.
- The highest note is E6, and below C2 nothing is analysed.
- The `quality` misreads often: many triads on the clips read as `5`.

## Cost

One analysis is about 330 000 steps of the Goertzel recurrence. On the host it takes 0.35 ms and the
decimator 0.33 us per 32-frame block
(`cargo run --release -p asperitas-dsp --features chord --example chord_cost`). It has not been
measured on the Cortex-M7. Run it outside the audio callback.
