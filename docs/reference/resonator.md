# Resonator

The resonator work is split so each part can be judged and measured without the others. This page
records the parts that exist: the voice, the excitation stage and the bank that composes them.

## Resonator voice

`ResonatorVoice` in `crates/asperitas-dsp/src/resonator.rs` is one tuned voice: it rings at a set
pitch when excited and decays over a set time. A resonator bank is built from many of these. It is
a `Processor` (`no_std`, no allocation, no `Result`) exported from `asperitas-dsp` together with
`ResonatorVoiceParams` and `RESONATOR_VOICE_PARAMS`.

Out of scope here: more than one voice (see the bank below), stereo, and any host wiring (CLI, live, rig, firmware). Excitation
shaping is the separate stage below.

### Parameters

`RESONATOR_VOICE_PARAMS` is the only source of range, taper and default.

| name       | unit | range      | taper | default | meaning                                      |
|------------|------|------------|-------|---------|----------------------------------------------|
| `pitch_hz` | Hz   | 20 - 8000  | log   | 110     | ring frequency (110 Hz is A2)                |
| `decay_s`  | s    | 0.05 - 10  | log   | 1.0     | time for the ring to fall by 60 dB (T60)     |

The ranges are what a knob sweeps. The processor sanitises values outside them:

- NaN pitch or decay becomes the default.
- Pitch is floored at 1 Hz and held at 0.49 times the sample rate, so a pitch at or above Nyquist
  rings just below it. The ceiling is re-applied when the sample rate changes, so
  `set_params` and `set_sample_rate` commute.
- Decay is clamped to 1 ms - 60 s, so zero or negative decay is the shortest decay, not a freeze.

### Formulation

A damped rotation: the Gordon-Smith "magic circle" coupled oscillator with a pole radius. State
`(x, y)` is updated each sample:

```
x' = r * (cos w * x - sin w * y) + (1 - r) * in
y' = r * (sin w * x + cos w * y)
out = y'
w = 2 * pi * pitch / fs
r = exp(-ln(1000) / (decay * fs))
```

Considered and not used: a direct-form or RBJ biquad band-pass (interpolated coefficient pairs can
leave the stable region while pitch glides), a Chamberlin state-variable filter (unstable near
fs/6, no hard output bound at high pitch), and the undamped magic circle on its own (it has no
decay). `asperitas-dsp` depends only on `libm`, so no filter crate was available to reuse.

#### Bound

The rotation preserves the state norm, so each step contracts the state by `r < 1` and adds at most
`(1 - r) * |in|`. The state, and so the output, never exceeds the input peak, at any pitch up to
Nyquist and while `r` and `w` change every sample. A long decay therefore has a quiet impulse
response: an impulse of 1 peaks at about `1 - r`, roughly `1.4e-4` at 1 s and `1.4e-5` at 10 s. A
bank applies its own makeup gain.

### Smoothing

`ln(pitch)` and `ln(decay)` are smoothed with a 10 ms time constant (`SMOOTH_MS`); `r`, `sin w` and
`cos w` are derived from the smoothed values every sample (the convention in the `smooth` module).
The coefficients are cached on the bit pattern of the smoothed pair, so a settled voice costs no
`exp`, `sin` or `cos`. Recursive state and input are flushed to exact zero below `1e-30`, so tails
end in silence.

### I/O

- `tick(Frame)` averages the two input channels to one mono input and writes the same output to both.
- `tick_mono(f32) -> f32` is the same voice without the stereo duplication; a bank of voices uses it.
- `ResonatorVoice::new(fs, &params)` has the params in force from the first sample.
  `snap_params()` jumps the smoothers to their targets and keeps the ring; `reset()` also clears it.

### Tests

Unit tests in `resonator.rs` measure the ring pitch (within 0.5 % from 20 Hz to 8 kHz) and the
decay (within 0.5 dB at -30 dB and -60 dB), silence after the tail, reset and block/tick
equivalence, hostile parameters, and a pitch step with a negative control (the same test with
`snap_params()` called after the step must fail). The `processor_laws!` instantiation
`resonator_laws` in `crates/asperitas-dsp/tests/property_tests.rs` runs the shared laws.

## Excitation stage

Code: `crates/asperitas-dsp/src/excitation.rs`, exported as `Excitation`, `ExcitationParams`,
`EXCITATION_PARAMS` and `EXCITATION_PRESETS`. It is an ordinary stereo `Processor` and needs no
resonator bank to run, test or listen to (`asperitas-dsp` is `no_std` and allocation free).

A resonator bank driven by the raw instrument signal rings with the low body of the signal and its
loudest transients, which is harsh and level dependent. The stage shapes what reaches the bank and
keeps the drive bounded. Each channel is processed independently with identical coefficients, so a
mono signal on either or both sides behaves the same.

### Signal flow

1. Low cut: a one-pole high-pass (input minus a one-pole low-pass of it).
2. Transient emphasis: the signal is multiplied by `1 + 2 * transient * attack`. `attack` is
   `max(fast - slow, 0) / (fast + 1e-4)`, with `fast` and `slow` `EnvelopeFollower`s (1 ms and 40 ms,
   attack equal to release) of the high-passed magnitude. It is a ratio, so it does not depend on level, and it is 0 in a
   steady tone or a decay. The multiplier is at most 3.
3. Soft limiter: the identity up to half the ceiling, then a tanh knee that is continuous in value
   and slope and approaches the ceiling from below. It is last, so the output never exceeds the
   ceiling whatever the other stages do.

### Parameters

| Name | Unit | Range | Taper | Default | Why |
|------|------|-------|-------|---------|-----|
| `low_cut_hz` | Hz | 10 - 1000 | log | 10 | Removes the low body that makes a bank boom. At 10 Hz it is about -0.29 dB at 41 Hz (bass low E), so the default is transparent. Smoothed as `ln(Hz)` over 5 ms. |
| `transient` | - | 0 - 1 | linear | 0 | Attack emphasis. 0 leaves the signal as the high-pass made it. Smoothed over 5 ms, the same speed as the low cut, so a step in both does not combine into a click. |
| `drive_limit` | amplitude | 0.25 - 2.0 | linear | 2.0 | Limiter ceiling. At 2.0 the linear region reaches 1.0, full scale. Smoothed over 10 ms. |

NaN parameters fall to the default; infinities clamp to the range. Input samples that are not
finite are treated as 0.

### Presets

`EXCITATION_PRESETS` is data only; nothing wires it to a control yet.

| Preset | `low_cut_hz` | `transient` | `drive_limit` |
|--------|-------------|-------------|---------------|
| 1 gentle (equals `Default`) | 10 | 0 | 2.0 |
| 2 medium | 80 | 0.3 | 1.0 |
| 3 hard | 200 | 0.6 | 0.5 |

### Measured behaviour

From the tests in `excitation.rs` and `crates/asperitas-dsp/tests/property_tests.rs`:

- Default gain of 0.25 amplitude sines (dB): 41 Hz -0.29, 82 Hz -0.07, 165 Hz -0.02, 330 Hz -0.01,
  660 Hz and above about -0.006. The test requires every one within 0.5 dB of unity.
- Raising `low_cut_hz` from 10 to 200 lowers a 55 Hz sine by over 10 dB and moves 2 kHz by less
  than 0.25 dB (measured -0.15).
- `transient = 1` raises the peak of the first 10 ms of a 220 Hz note by over 3 dB and leaves its
  tail (from 150 ms on) within 1 dB.
- Lowering `drive_limit` lowers the peak of a full-scale sine, which stays under the ceiling.
- Bound: output magnitude is at most `min(drive_limit_max, 6 * input_peak)`. The high-pass output is
  at most twice the input peak, the transient multiplier at most 3, and the limiter never raises a
  magnitude. Property tests cover finite and bounded output, silence in and out, `process_block`
  equal to repeated `tick`, `reset` forgetting history, parameter steps without clicks, and hostile
  parameters and input.

## Envelope follower

Code: `crates/asperitas-dsp/src/envelope.rs`, exported as `EnvelopeFollower`, `EnvelopeParams` and
`ENVELOPE_PARAMS`. A mono, `no_std`, allocation-free level follower: a modulation source, not a
`Processor`, because its output is a control signal. A stereo user holds one per channel. The
excitation stage's two followers are instances of it, so there is one follower implementation.

The input is rectified and fed to a one-pole smoother. While the rectified input is above the state
the attack coefficient applies, otherwise the release coefficient; each is
`1 - exp(-1000 / (ms * rate))`, which lies in `[0, 1]`, so the state never overshoots the input.
Non-finite input counts as silence and the state is flushed through `sanitize`, so a tail reaches
exactly 0.

| Name | Unit | Range | Taper | Default |
|------|------|-------|-------|---------|
| `attack_ms` | ms | 0.1 - 500 | log | 5 |
| `release_ms` | ms | 1 - 5000 | log | 100 |

NaN parameters fall to the default; others clamp. `tick`, `process_block(&[f32], &mut [f32])`,
`value`, `reset`, `set_params` and `set_sample_rate` make up the interface; `set_params` and
`set_sample_rate` commute.

Measured accuracy (`envelope.rs` tests, 48 kHz and 44.1 kHz, attack/release of 0.5/20, 5/100,
20/300 and 100/2000 ms): a step to 1 reaches 1 - 1/e = 0.632 after `attack_ms` and a step down from
1 falls to 1/e = 0.368 after `release_ms`, both within 0.001 (the only error is rounding the
duration to whole samples; the tests allow 0.02). A follower with attack and release swapped misses
that window. Property tests cover finite, non-negative output no larger than the input peak (to one
part in a million of f32 rounding) for any parameters and any input including NaN and infinities,
`process_block` equal to repeated `tick`, and an idempotent `reset`.

## Random walk

Code: `crates/asperitas-dsp/src/random_walk.rs`, exported as `RandomWalk`, `RandomWalkParams` and
`RANDOM_WALK_PARAMS`. A mono, `no_std`, allocation-free slowly wandering control value: a
modulation source, not a `Processor`. The modulation stage below routes it to spread.

The walk moves between random targets in -1..1. A phase, a `u32` fraction of a cycle, advances by
`rate_hz / sample_rate` of a cycle per sample; the output is `from + (to - from) * smoothstep(phase)`,
and when the phase wraps the remainder is carried, `from` becomes `to` and a new target is drawn.
Smoothstep has zero slope at both ends, so segments join without corners.

| Name | Unit | Range | Taper | Default |
|------|------|-------|-------|---------|
| `rate_hz` | Hz (targets per second) | 0.01 - 20 | log | 0.5 |

NaN falls to the default; others clamp. The seed is a `new(sample_rate_hz, seed, &params)` argument,
not a parameter. `tick`, `process_block(&mut [f32])`, `value`, `reset`, `max_step`, `set_params`
and `set_sample_rate` make up the interface; `set_params` and `set_sample_rate` commute.

- Range: the output is a convex combination of two targets in -1..1, so it stays in -1..1 for any
  parameters.
- Step bound: consecutive samples differ by at most `3 * rate_hz / sample_rate` (`max_step()`;
  smoothstep's slope is at most 1.5 and two targets are at most 2 apart). At 20 Hz that is 0.0014
  at 44.1 kHz and 0.00125 at 48 kHz, small enough not to click a smoothed parameter.
- Determinism: all random state is `u32` moved with wrapping integer operations and a draw becomes
  a float by an exact 24-bit conversion, so a seed gives the same bits on host and device, for any
  split of the samples into blocks. `reset()` restores exactly what `new()` built, the value 0 and
  the start of the seed's sequence. Different seeds give different sequences.
- PRNG: the MurmurHash3 32-bit finalizer scrambles the seed (neighbouring seeds are unrelated and
  seed 0 is valid), then xorshift32 (13, 17, 5) draws the targets. `asperitas-dsp` depends only on
  `libm`, so no generator crate was present to reuse.

Measured (`random_walk.rs` tests): the mean over 8 seeds is within 0.05 of 0 at 44.1 and 48 kHz. The
time for the normalised autocorrelation to fall below 1/e is 76.5 ms at 10 Hz and 38.2 ms at 20 Hz,
identical at 44.1 and 48 kHz to within 0.1 %, so it scales as `0.765 / rate_hz` (the tests allow
10 %). Property tests cover finite output in -1..1 and the step bound for any seed, rate (including
hostile values) and sample rate, `process_block` equal to repeated `tick` for any split, and `reset`
replaying the start.

## Resonator bank

Code: `crates/asperitas-dsp/src/resonator_bank.rs`, exported as `Resonator`, `ResonatorParams`,
`RESONATOR_PARAMS`, `VOICE_COUNT` and `BANK_GAIN`. It is the effect itself: a `Processor`
(`no_std`, no allocation, no `Result`) beside `Asperitas`, which is unchanged. The tuning model,
voice count and default voicing follow `backlog/decisions/decision-001 - M5-resonator-tuning-voices-and-pod-mapping.md`:
a root note plus a structure series, the root a plain input to the bank so a pitch tracker can
later drive it, 8 voices, and a default voicing of A2, structure 0, damping 0.5, gentle excitation,
wide spread. Not part of it: the knob mapping (`Controls`), host wiring, pitch tracking, modulation.

### Signal flow

1. The two input channels are averaged to one: `0.5 * (l + r)`.
2. `Excitation` shapes it. The stage is stereo, so it is fed the mono signal on both channels and
   channel 0 is taken; the second channel is wasted work, accepted to reuse the stage unchanged.
3. Each of the 8 `ResonatorVoice`s rings from that signal (`tick_mono`).
4. Each voice output is scaled by `BANK_GAIN` (2), a smoothed mute gain and an equal-power pan
   gain, and summed into left and right.

### Parameters

`RESONATOR_PARAMS` is the only source of range, taper and default for the four bank fields. The
excitation fields are the nested `ResonatorParams::excitation` and are described by
`EXCITATION_PARAMS` above. NaN becomes the default and everything else clamps.

| name        | unit | range     | taper  | default | meaning |
|-------------|------|-----------|--------|---------|---------|
| `root_hz`   | Hz   | 20 - 2000 | log    | 110     | pitch of voice 1 (110 Hz is A2); the processor holds 1 Hz - 20 kHz |
| `structure` | -    | 0 - 1     | linear | 0       | 0 pure harmonic series, 1 most stretched (inharmonic) |
| `damping`   | -    | 0 - 1     | linear | 0.5     | higher is a shorter, darker ring |
| `spread`    | -    | 0 - 1     | linear | 1       | 0 mono, 1 widest placement; smoothed over 10 ms |

### Tuning model

Voice `n` (1 to 8) rings at `root * n * sqrt(1 + B * (n^2 - 1))` with `B = structure * 0.02`. This
is the stiff-string stretch of a harmonic series: structure 0 gives `n * root`; at structure 1
partial 8 sits at about 12 times the root instead of 8, and the root itself never moves. It is a
single smooth control that goes from a pure series to a bell-like one. A partial above 0.49 of the
sample rate has its gain glided to zero (10 ms) instead of stacking at the voice's pitch ceiling.
Pitch changes are smoothed by the voices (`ln(pitch)`, 10 ms).

### Damping

Root T60 is `10 s * 0.01^damping`: 10 s at 0, 1 s at 0.5 (the default), 0.1 s at 1. Partial `n`
rings for the root T60 divided by `1 + 0.5 * damping * (n - 1)`, so the more the bank is damped
the sooner its higher partials die: the tail is shorter and darker together. At damping 0 every
partial rings 10 s. `ResonatorParams::root_decay_s` gives the root T60. Decay changes are
smoothed by the voices (`ln(decay)`, 10 ms).

### Spread

Voice `i` (0-based) sits at pan `(-1)^(i+1) * (i + 1) / 8`: alternating left and right, the root
at -0.125 and the highest partial at +1 (hard right). The effective pan is that times `spread`.
Gains are `cos` and `sin` of `pi/4 * (pan + 1)`, evaluated as `(cos t -/+ sin t) / sqrt(2)` with
`t = pi/4 * pan`, so equal power at any pan and, at pan 0, one expression for both channels:
spread 0 gives left equal to right bit for bit. The pan gains follow the smoothed
spread once every 32 frames, counted from the last reset, and are recomputed only when it has
changed.

### Makeup gain and bound

A voice is unit gain at its resonance and its impulse response is small (see Bound above), so the
bank applies `BANK_GAIN = 2`, which also returns the 3 dB the centre of the field loses to equal
power. The bound is

```
|out| <= BANK_GAIN * VOICE_COUNT * min(2.0, 6 * input_peak)
```

(a voice never exceeds its input, an equal-power gain never exceeds 1, the excitation output never
exceeds `min(drive_limit_max, 6 * peak)`): 32 for a full-scale input. It holds while parameters
glide. It is a bound, not a level.

### Cost

`cargo run --release -p asperitas-dsp --example bank_cost` times `process_block` over 32 frames.
Host measurement (not the Cortex-M7; the device check is the budget check on the rig, against the
decision record's worst block of at most 600 us):

| case | per 32-frame block | share of 667 us |
|------|--------------------|-----------------|
| settled params, default voicing | 2.14 us | 0.3 % |
| params moved every block (every voice recomputes `exp`, `sin`, `cos` every sample) | 8.92 us | 1.3 % |

On the Seed3 the bank and excitation take far longer than the host figures suggest: 272 us mean and
382 us worst per block with modulation and a tracked root
([daisy-pod.md](daisy-pod.md#audio-callback-cost-by-part)).

### Tests

Unit tests in `resonator_bank.rs`: the ring pitch of every partial at structure 0 and 1 (within
0.5 %), the damping direction with a swapped negative control, the default one-second root ring,
spread 0 giving identical channels and spread 1 putting voice 8 only on the right (with the
spread 0 negative control), muting above the pitch ceiling, silence after the tail, `reset`
idempotence and determinism, `process_block` equal to repeated `tick`, a parameter step
under 0.08 per sample against a snapped-smoother negative control, and hostile parameters. The
`processor_laws!` instantiation `resonator_bank_laws` and `bank_worst_case_stays_under_the_bound`
in `crates/asperitas-dsp/tests/property_tests.rs` cover finite and bounded output (longest
decay, both ends of structure, the whole root range, full-scale and non-finite input).

## Modulation stage

Code: `crates/asperitas-dsp/src/modulated_resonator.rs`, exported as `ModulatedResonator`,
`ModulationParams`, `MODULATION_ROUTES` and the `Source`, `Target`, `Polarity` and `Route` types. A
`Processor` that owns a `Resonator`, an `EnvelopeFollower` and a `RandomWalk` (seed
`MODULATION_WALK_SEED`); `no_std` and allocation-free. `Resonator` and `Asperitas` are unchanged.
The routing is decision-002 section 1.

`ModulationParams` holds the unmodulated `base: ResonatorParams`, `follower_depth` and `walk_depth`
(both default 0), the follower's attack and release and the walk's rate.

### Targets and polarity

One constant table, `MODULATION_ROUTES`, so a target change is a one-line edit:

| Source | Target | Polarity | Effect |
|--------|--------|----------|--------|
| follower, level `0..1` | damping | down (unipolar) | lowers damping from the base value, so the ring only gets longer and the knob is the floor |
| random walk, `-1..1` | spread | up (bipolar) | moves spread both ways around the base value |

The table can name any of root (in cents), structure, damping and spread; the other targets are not
routed by default.

### Depth law

`depth_eff = depth^2`, with depth clamped to `0..1` and NaN counting as 0. The offset of a target is
`sign * depth_eff * source` and is added to the base value in the unit of the target: the parameter
range for structure, damping and spread, `ROOT_CENTS_SPAN` (100 cents) for the root. The sum is
clamped to the range of the parameter's `ParamSpec` in `RESONATOR_PARAMS`; there are no new range
tables. So damping becomes `clamp(base - depth^2 * level)` and spread `clamp(base + depth^2 * walk)`.

### Update rate

Every sample the follower is fed the mean of the two input channels (non-finite samples count as
silence) and the walk advances, so the sources do not depend on how the samples are split into
blocks. Every 32 frames (`BLOCK_FRAMES`) the effective parameters are computed and, if they differ
bitwise from the last set, applied with `Resonator::set_params`; the bank's 10 ms smoothing keeps
the change click-free. `set_params` on the stage applies the effective values at once.
`effective_params()` returns what the bank currently targets. `reset()` resets the bank, follower
and walk, so the walk replays the start of its sequence.

### Depth 0

A target whose offset is exactly 0 keeps the base value's bits, so with every depth 0 the output is
bit-identical to `Resonator` for the same input and params.

### Bound

Modulation only changes parameter values, and the bank's bound holds at any parameters, so
`|out| <= BANK_GAIN * VOICE_COUNT * min(2.0, 6 * input_peak)`, at most 32, for any depth, params
and input including NaN and infinities.

### Tests

Unit tests in `modulated_resonator.rs`: depth 0 (and NaN depths) bit-identical to `Resonator` over
noise and a tone, with a negative control that differs when either depth is non-zero; a settled
follower level `x` gives damping `base - depth^2 * x` (loud against quiet) and never exceeds the
base; the effective spread equals `base + depth^2 * walk` at every block end of a 10 s trace
against a reference walk, deviates both ways by at most `depth^2` and stays in `0..1`; untargeted
parameters keep the base bits; hostile depths, params and input stay finite and under 32; a
parameter step with both routes at full depth moves the output under 0.08 per sample at every
phase (the bank's step detector and limit); `process_block` equals repeated `tick` for odd block
splits; `reset` replays the same output and walk trace.

## Tracked root

Code: `crates/asperitas-dsp/src/root_follow.rs`, exported as `RootFollow`, `RootFollowParams` and the
constants `CONFIDENCE_THRESHOLD`, `GLIDE_MS`, `STABLE_MS`, `LEAP_STABLE_MS`, `LEAP_SEMITONES`, `SNAP_SEMITONES`, `LOW_CONFIDENCE_HOLDS` and the table
`ROOT_FOLLOW_PARAMS`. A control-rate stage, `no_std` and allocation-free, that turns the pitch
tracker's estimate and confidence into the `root_hz` fed to the bank. The bank is unchanged. The
behaviour is decision-002 section 3. The stage does not own a `PitchTracker` (the `pitch` feature is
off by default for firmware flash reasons); the caller passes `estimate_hz()` and `confidence()` to
`process_block`, once per 32-frame block (`BLOCK_FRAMES`), and gives the result to the bank.

### Behaviour

| Setting | Value |
|---|---|
| Confidence threshold | 0.8, equal to the tracker's default clarity threshold (a test asserts they match) |
| Low confidence, unvoiced or non-finite input | hold the last target |
| Snapping | the estimate is rounded to the nearest equal-tempered semitone, A4 = 440 Hz |
| Stability guard | a new snapped semitone becomes the target only after it has been the candidate for 10 ms (`STABLE_MS`) of consecutive voiced blocks when it is at most 7 semitones (`LEAP_SEMITONES`) from the target, 170 ms (`LEAP_STABLE_MS`) when it is further; a different candidate restarts the count, a candidate equal to the target clears it, unvoiced blocks leave it alone; the first target after tracking starts needs only 10 ms |
| Glide | one-pole in the semitone (log-frequency) domain, time constant 20 ms, one step per block |
| Offset | `offset_semitones` (-48..48) plus `offset_cents` (-100..100) added to the glided value, a transposition |
| Clamp | the result is clamped to the `root_hz` range of `RESONATOR_PARAMS`, 20 Hz to 2 kHz |

Before the first voiced estimate the target is the manual root, and switching tracking on starts the
glide at the manual root (not snapped), so a switch does not jump. The output is never NaN: every
input is checked and a NaN result falls back to the default root.

### Tracking off

With `tracking: false` the stage returns `manual_root_hz` with its bits untouched (no snapping,
glide or offset), so a bank driven by the stage is bit-identical to one driven by the manual root.

### Added latency

Tracking adds the tracker's onset latency (4 ms at 1760 Hz to 52 ms at 41 Hz, from
`docs/reference/pitch-tracker.md`), one to two 32-frame blocks (0.67 to 1.33 ms at 48 kHz: the root of a
block comes from input before it) and the glide.
Measured with sine notes through the tracker and the stage (`root_follow_tests.rs`, 220 Hz to 330 Hz,
a 7 semitone change): the root is within 20 cents of the new note 145 ms after the change, of which
the glide is most (about 3.5 time constants, 70 ms, to cover 7 semitones to within 0.2). The
stability guard adds `STABLE_MS` (10 ms, rounded up to whole blocks) to a note change within 7
semitones and `LEAP_STABLE_MS` (170 ms) to a leap of more than 7 semitones, so a real octave jump is
followed 170 ms late. An octave
jump from 110 Hz to 880 Hz moves at most 118 cents per block.

### Known limits

The stage follows whatever the tracker is confident about. The tracker's limits carry over: a close
chromatic cluster reads as a confident wrong note and a major triad as no estimate (the root then
holds). Noise and the chords tested produce confidence under 0.8, so the root does not move. A
The stability guard rejects the tracker's short wrong estimates (octave and sub-harmonic
excursions: up to 128 ms on the decaying soft mandolin note, 45 ms in the fast run, where real note
changes are within 2 semitones and last at least 21 ms), which otherwise made the root scoop up and
snap back; see `docs/investigations/tracked-root-scoop.md`. It cannot reject a wrong estimate that
holds longer than its time: a chord whose sub-harmonic stays confident for hundreds of milliseconds is
still followed, and a chord's root can alternate between a note and its octave below on runs longer
than the guard. A
note that ends abruptly drops the tracker's confidence to 0 within one or two analyses, so the root
holds instead of following a stale reading.

### Tests

Unit tests in `root_follow.rs`: tracking off returns the manual root bits for hostile inputs, with a
negative control that tracking on differs; low confidence, unvoiced and NaN hold the root bit for
bit; the manual root before the first voiced estimate; snapping at 30 and 60 cents; the glide step is
bounded by the coefficient and takes many blocks; the offset; finite, in-range output over a grid of
hostile inputs; the restart on switching on; a blip one block short of the stability time never moves the target and a
held change does (for a note change and a leap); a different candidate restarts the count; unvoiced
blocks leave the count alone; the first target needs only the short time; the times in milliseconds at
three sample rates. Integration tests in
`crates/asperitas-dsp/tests/root_follow_tests.rs`: follow time, hold on silence, noise and a chord
leave the root alone, glide and range, a replay of the recorded scoop pattern keeping the root on the played note, and the whole chain with tracking off bit-identical to the
manual-root bank (negative control: tracking on differs). A test in
`crates/asperitas-measure/src/pitch_accuracy.rs` feeds the tracker trace of the synthetic plucked
notes to the stage and checks the root sits on the snapped note during each decay.

## Controls

`ResonatorControls` (`crates/asperitas-dsp/src/resonator_controls.rs`) is the one definition of the
resonator's control surface, the counterpart of `Controls` for the low-pass and gain patch. Every
surface (Pod, a future `--params`, `CTL SET`, automation) translates its input into it.
`Controls`, `Asperitas` and `ASPERITAS_PARAMS` are unchanged.

`RESONATOR_CONTROL_PARAMS` is the table, thirteen entries in this order. The first four are copied
from `RESONATOR_PARAMS` and the modulation and offset entries from `ENVELOPE_PARAMS`,
`RANDOM_WALK_PARAMS` and `ROOT_FOLLOW_PARAMS`, so ranges are defined once. The first five keys, their
order and defaults are those of the original surface; the rest are appended.

| key | unit | range | taper | default | Pod control |
|-----|------|-------|-------|---------|-------------|
| `root_hz` | Hz | 20 to 2000 | log | 110 | encoder |
| `structure` | | 0 to 1 | linear | 0 | knob 1 |
| `damping` | | 0 to 1 | linear | 0.5 | knob 2 |
| `spread` | | 0 to 1 | linear | 1 | none |
| `excitation_preset` | | 1 to 3 | linear | 1 | button 1 |
| `follower_depth` | | 0 to 1 | linear | 0 | per preset |
| `walk_depth` | | 0 to 1 | linear | 0 | per preset |
| `follower_attack_ms` | ms | 0.1 to 500 | log | 5 | per preset |
| `follower_release_ms` | ms | 1 to 5000 | log | 100 | per preset |
| `walk_rate_hz` | Hz | 0.01 to 20 | log | 0.5 | per preset |
| `root_source` | | 1 to 2 (1 manual, 2 tracked) | linear | 1 | button 2 tap |
| `root_offset_semitones` | st | -48 to 48 | linear | 0 | encoder while tracked |
| `root_offset_cents` | cents | -100 to 100 | linear | 0 | encoder while tracked, fine-tune |

"Per preset" means button 1 recalls the selected preset's row of modulation settings, and there is no
control for the value itself ([daisy-pod.md](daisy-pod.md#resonator-mapping-as-built)). Spread has no
Pod control: on the Pod it stays at its default (widest) and can only be set by key, or recalled
from a preset that was saved with it set. The Pod saves and recalls all thirteen positions in four
flash slots ([daisy-pod.md](daisy-pod.md#presets)).

- Positions are normalised in `[0, 1]`. Out-of-range positions clamp; NaN falls back to the
  parameter's default (`values()` and `params()`).
- `from_values` takes real-unit `key=value` pairs and refuses, never clamps: an unknown key, a
  non-finite value, a value outside the range, and a non-integer value for a discrete key. Each message
  names the parameter. Unnamed keys keep their default; a repeated key takes its last value.
- `excitation_preset` is the 1-based index into `EXCITATION_PRESETS`. It is discrete: its position
  rounds to the nearest preset, and button 1 cycles it. `root_source` and `root_offset_semitones`
  are discrete too: whole numbers, positions round, automation cannot ramp them.
- Default positions leave modulation off (both depths 0) and the root manual, and the default
  position of every key maps to its table default exactly, so the default controls translate to
  `ModulationParams::default()` and `RootFollowParams::default()`. The first-listen values
  (follower depth 0.6, release 200 ms, walk 0.3 Hz) are for the host wiring to preset, not table defaults; the Pod presets them per excitation preset.
- `modulation_params()` gives the `ModulationParams` for `ModulatedResonator` (base `params()`, the
  two depths, the follower's attack and release, the walk's rate); `root_follow_params()` gives the
  `RootFollowParams` for `RootFollow` (tracking when `root_source` is 2, `root_hz` as the manual
  root, the semitone and cent offsets). `TrackedResonator` takes both from one `ResonatorControls`,
  and the CLI, live, rig and firmware `main` (under `resonator`) run it.
- `values()` gives the real-unit values for display; `params()` (also `From<&ResonatorControls>`)
  gives the `ResonatorParams` for `Resonator::set_params`.
- Encoder stepping rule: `with_root_offset(semitones, cents)` multiplies the root by
  `2^((100 * semitones + cents) / 1200)` and clamps to 20 to 2000 Hz. A detent is one semitone, or
  one cent while fine-tune is on. The Pod mapping as built (LEDs, fine-tune, build feature) is in
  [daisy-pod.md](daisy-pod.md#resonator-mapping-as-built).
- Controls latch on the 32-frame block grid (`BLOCK_FRAMES`) exactly as for `Controls`.

## Command line

`asperitas-cli process in.wav out.wav --processor resonator [--params key=value ...]` renders a clip
through `TrackedResonator` (`asperitas-dsp/src/tracked_resonator.rs`): the pitch tracker, the
root-follow stage and the modulated resonator. The root steps once per 32-frame block, from the
input before that block, so the output does not depend on how the stream is chunked. With
`root_source` manual and both depths 0 this is bit-identical to the bank alone. With `root_source`
tracked the root lags the note by the tracker latency ([pitch-tracker.md](pitch-tracker.md)) plus the
glide; the stage does not compensate. The output is stereo at the input's rate. `--params` takes the real-unit keys of
[Controls](#controls) through `ResonatorControls::from_values`: `root_hz`, `structure`, `damping`,
`spread` and `excitation_preset`, and the modulation and root-source keys of the table. Unnamed keys keep their default. An unknown key, a non-numeric
value or a value outside the range is refused with a message naming the key; nothing is clamped.

A page of rendered corpus clips, sweeps and response plots for listening away from the bench is
built by `asperitas-cli review` ([review.md](review.md#resonator-review)).

The `resonator_*` goldens in `audio/goldens` freeze this render for the default voicing and the
extremes of damping and structure (see [audio/README.md](../../audio/README.md)).

```
asperitas-cli process in.wav out.wav --processor resonator \
    --params root_hz=220 structure=0.5 damping=0.4 spread=1 excitation_preset=2
```

`--automation knobs.txt` moves the controls over the clip with the grammar in
[automation.md](automation.md#resonator-keys), latched on the 32-frame block grid. It replaces
`--params`; giving both is refused. The render is deterministic: the same input and arguments give
identical output.

`asperitas-cli analyze` shows the same bank as an impulse and frequency response without a clip, and
`asperitas-cli trace` plots the follower, random walk, pitch estimate, confidence and effective root
of a rendered clip over time; see [analyze.md](analyze.md).
