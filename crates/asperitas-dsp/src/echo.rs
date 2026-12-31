//! Reverse echoes with octaves: what was just played comes back backwards, again and again.
//!
//! [`Echo`] records the input in a buffer its caller provides and plays it back in reverse, one
//! grain of the chosen length after another. Copies an octave up and an octave down can be mixed
//! in, up to the octaves alone. The echoes are recorded again at the feedback level, and each grain
//! lands somewhere else in stereo.
//!
//! # Method
//!
//! Each sample, before the new one is written, a grain that started `a` samples ago reads at a
//! distance of `1 + (1 + r) * a` samples behind the write head, for a playback rate `r`: 1 for the
//! echo itself, 2 and 0.5 for its octaves. So it starts at the newest sample and moves back in
//! time. The distances are whole or half samples and are counted in integers. A slow random walk
//! adds a fraction of a millisecond to them (flutter), and the read interpolates linearly. A much
//! slower and deeper walk for each of the three readers (drift) detunes the echo and its octaves a
//! few cents, each its own way, so that they never hold still against each other or the input.
//!
//! A grain ends in a short crossfade to the next one, whose two gains sum to 1. The rest of the
//! grain plays at full level, because the attack of a reversed note is at its end.
//!
//! What is recorded is
//!
//! ```text
//! line = lowpass(saturate(smear(highpass(send * highpass(input) + feedback * echoes))))
//! ```
//!
//! with the input and the echoes in mono. The first high-pass keeps the input's DC out, and the one
//! in the loop thins the octave-down copies a little more on every repeat. The smear is a chain of
//! all-pass delays, which blurs attacks and, being in the loop, blurs each repeat further. The
//! low-pass darkens each repeat and limits what the octave-up reader folds back.
//!
//! # Half rate
//!
//! All of the above runs at half the sample rate, on the mean of each pair of samples, and the
//! echoes are interpolated back. That halves what it costs and the buffer it takes, and the
//! recording is darkened far below the half rate's limit anyway. Lengths and times below the
//! interface, in samples, count at that rate.
//!
//! # The pedal
//!
//! A caller with a pedal ([`Echo::set_held`]) lets in only what is played while it is down, and what
//! was just played when it goes down. Releasing it stops the recording; the feedback goes on, so the
//! tail rings out.
//!
//! What the line does not take of the input goes to a second line, the history, smeared, filtered
//! and saturated as the recording is. The two shares add up to the input, so nothing is in both.
//!
//! The smear holds energy back: at the press, part of what was just played is still in the history's
//! all-pass stages. The smear's length (the sum of its delays times `echo_smear`, about 0.3 s at
//! 1, nothing at 0) says how long. A press waits that long, but at most half a grain, and only then
//! starts a new grain. The grains from then on hear the line plus the history from one grain length
//! before the press to the end of the smear's length after it, so what was just played comes back
//! reversed. Where the smear is longer than the wait, the rest of it comes with the next grains.
//! Releasing the pedal ends both at once. The grain that fades out does not hear the new stretch,
//! so the press does not click.
//!
//! A press less than one grain length after the last one stretches that press's catch up to the new
//! one, taking in what was played with the pedal up between them, so that a quick re-press loses
//! nothing. A catch that already has its grain is not restarted: that grain plays on and the next one
//! takes the longer stretch.
//!
//! An echo nobody calls `set_held` on is always held.
//!
//! # Guarantees
//!
//! - **Bounded.** The saturation gives at most 1 and the low-pass is an average of what went in, so
//!   the line stays within 1. The reads interpolate, the gains of the readers and of the crossfade
//!   each sum to 1, and pan and mix are at most 1. So no output exceeds its input by more than 1, at
//!   any feedback.
//! - **Decaying.** The saturation never raises a magnitude, and neither filter nor the all-pass
//!   stages raise the level of any frequency. So once the input is silent or the pedal up, each pass
//!   round the loop takes at least the feedback factor off the energy.
//! - **Off means over.** Off stops the recording and the feedback. What is in the line plays out
//!   within three lengths. Once the smoothers have reached exactly zero too, less than a second
//!   later, the output is the input bit for bit.
//! - As in every processor here, a non-finite sample counts as silence.
//!
//! # The buffer
//!
//! A buffer of [`ECHO_BUFFER_SAMPLES`] is split into the line and the history and holds the longest
//! echo at 48 kHz. A shorter one, or a higher sample rate, caps the length, and one too short for a grain gives no echo. The contents need no
//! initialising: anything older than the last reset reads as silence.

use core::borrow::BorrowMut;
use core::f32::consts::TAU;

use crate::math::sqrtf;
use libm::expf;

use crate::param::{ParamSpec, Taper};
use crate::processor::{Frame, Processor};
use crate::random_walk::{RandomWalk, RandomWalkParams};
use crate::smooth::{clean, sanitize, Smoother};

/// Buffer length for the whole range of `echo_length_ms` at 48 kHz: line and history of 5.46 s
/// each, and the all-pass stages that smear them; a little over 1 MiB.
pub const ECHO_BUFFER_SAMPLES: usize = 262_144 + SMEAR_SAMPLES;

/// Number of controls in [`ECHO_PARAMS`].
pub const ECHO_KNOB_COUNT: usize = 9;

/// Parameter table for [`Echo`]; the only source of its ranges, tapers and defaults.
pub const ECHO_PARAMS: [ParamSpec; ECHO_KNOB_COUNT] = [
    ParamSpec {
        name: "echo_on",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 1.0,
    },
    ParamSpec {
        name: "echo_mix",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 0.5,
    },
    ParamSpec {
        name: "echo_length_ms",
        unit: "ms",
        min: 100.0,
        max: 1600.0,
        taper: Taper::Log,
        default: 1000.0,
    },
    ParamSpec {
        name: "echo_feedback",
        unit: "",
        min: 0.0,
        max: 0.95,
        taper: Taper::Linear,
        default: 0.6,
    },
    ParamSpec {
        name: "echo_width",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 0.7,
    },
    ParamSpec {
        name: "echo_octaves",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 1.0,
    },
    ParamSpec {
        name: "echo_smear",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 1.0,
    },
    ParamSpec {
        name: "echo_soften",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 0.7,
    },
    ParamSpec {
        name: "echo_drift",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 0.7,
    },
];

const ON: usize = 0;
const MIX: usize = 1;
const LENGTH: usize = 2;
const FEEDBACK: usize = 3;
const WIDTH: usize = 4;
const OCTAVES: usize = 5;
const SMEAR: usize = 6;
const SOFTEN: usize = 7;
const DRIFT: usize = 8;

/// Crossfade from one grain to the next.
const FADE_MS: f32 = 20.0;
const SMOOTH_MS: f32 = 10.0;

/// Corner of the high-pass on the input, and of the one in the loop, which thins the low octaves a
/// little more on every repeat.
const HIGHPASS_HZ: f32 = 80.0;
/// Corner of each of the two low-pass stages.
const LOWPASS_HZ: f32 = 3000.0;

/// The flutter moves the read position by up to this much either way.
const FLUTTER_MS: f32 = 0.3;
const FLUTTER_HZ: f32 = 6.0;
const FLUTTER_SEED: u32 = 0x400;

/// Each reader also drifts by up to this much either way, with the control at its top. Slow, so
/// that it is heard as a chorus of a few cents and not as vibrato.
const DRIFT_MS: f32 = 6.0;
const DRIFT_HZ: f32 = 0.6;
const DRIFT_SEED: u32 = 0x410;
/// The echo itself, the octave up and the octave down.
const READERS: usize = 3;

/// Level of each octave with the control at its top. The echo itself gives up as much as both get,
/// so at the top only the octaves are left.
const OCTAVE_LEVEL: f32 = 0.5;

/// Delays of the all-pass stages that smear what is recorded. Far enough apart not to ring at one
/// pitch.
const SMEAR_STAGES: usize = 6;
const SMEAR_STAGES_MS: [f32; SMEAR_STAGES] = [8.3, 13.1, 29.3, 47.9, 73.7, 106.9];
const SMEAR_GAIN: f32 = 0.7;
/// Below this an all-pass stage holds silence, so that it ends.
const SMEAR_FLOOR: f32 = 1e-6;
/// Room for the stages of both lines, at the end of the buffer. Enough for 48 kHz; at a higher rate
/// or in a short buffer the delays shrink to fit.
const SMEAR_SAMPLES: usize = 16_384;

/// An attack is what rises faster than this follows.
const SOFTEN_RISE_MS: f32 = 60.0;
/// How long a peak is held, so that the cycles of a held note are not taken for attacks.
const SOFTEN_HOLD_MS: f32 = 50.0;
/// Level below which nothing counts as an attack.
const SOFTEN_FLOOR: f32 = 1e-3;

/// Successive multiples of this, modulo 1, are never close together.
const GOLDEN: f32 = 0.618_034;

/// Input beyond this is far into the saturation. Clamping keeps the high-pass state finite.
const MAX_INPUT: f32 = 16.0;

/// Control surface of the echo. Each entry is a normalised position in `[0, 1]`, mapped through
/// [`ECHO_PARAMS`]; out-of-range positions clamp and NaN falls back to the default.
#[derive(Clone, Debug, PartialEq)]
pub struct EchoControls {
    pub positions: [f32; ECHO_KNOB_COUNT],
}

impl Default for EchoControls {
    fn default() -> Self {
        Self {
            positions: core::array::from_fn(|i| {
                ECHO_PARAMS[i].to_normalised(ECHO_PARAMS[i].default)
            }),
        }
    }
}

impl EchoControls {
    /// Whether `echo_on` is on.
    pub fn is_on(&self) -> bool {
        self.value(ON) >= 0.5
    }

    fn value(&self, index: usize) -> f32 {
        let spec = &ECHO_PARAMS[index];
        clean(spec.from_normalised(self.positions[index]), spec)
    }
}

/// Whether the control at `index` has no values between its settings: only on/off.
#[cfg(feature = "std")]
pub(crate) fn is_discrete(index: usize) -> bool {
    index == ON
}

/// One stretch of the line played backwards.
#[derive(Clone, Copy)]
struct Grain {
    /// Samples since it started.
    age: usize,
    /// Left and right gain. The octaves use them swapped.
    gains: Frame,
    /// The history it hears besides the line.
    catch: Option<Catch>,
}

/// Odd, within 1, and never larger than its argument.
#[inline]
pub(crate) fn saturate(x: f32) -> f32 {
    let x = x.clamp(-3.0, 3.0);
    let x2 = x * x;
    (x * (27.0 + x2) / (27.0 + 9.0 * x2)).clamp(-1.0, 1.0)
}

#[inline]
fn smoothstep(p: f32) -> f32 {
    p * p * (3.0 - 2.0 * p)
}

pub(crate) fn one_pole(corner_hz: f32, sample_rate_hz: f32) -> f32 {
    1.0 - expf(-TAU * corner_hz / sample_rate_hz)
}

/// The stretch of history a press lets in: from `length` samples before the one numbered `at`, the
/// first of the press, up to the one numbered `until`. From the one numbered `due` the press may get
/// its grain. Presses in quick succession share one, with `at` the latest of them.
#[derive(Clone, Copy)]
struct Catch {
    at: u64,
    length: usize,
    due: u64,
    until: u64,
}

/// One all-pass stage: a delay line in the caller's buffer.
#[derive(Clone, Copy, Default)]
struct Stage {
    start: usize,
    length: usize,
    next: usize,
    /// Whether the line has been written all the way round since the last reset.
    filled: bool,
}

impl Stage {
    #[inline]
    fn tick(&mut self, buffer: &mut [f32], x: f32) -> f32 {
        if self.length == 0 {
            return x;
        }
        let slot = &mut buffer[self.start + self.next];
        let delayed = if self.filled { *slot } else { 0.0 };
        let v = sanitize(x + SMEAR_GAIN * delayed);
        *slot = if v.abs() < SMEAR_FLOOR { 0.0 } else { v };
        self.next += 1;
        if self.next == self.length {
            self.next = 0;
            self.filled = true;
        }
        delayed - SMEAR_GAIN * v
    }
}

/// `x` blurred in time by the stages, by `amount` of the way from untouched to all of it.
#[inline]
fn smear(stages: &mut [Stage; SMEAR_STAGES], buffer: &mut [f32], x: f32, amount: f32) -> f32 {
    let mut y = x;
    for stage in stages {
        y = stage.tick(buffer, y);
    }
    x + amount * (y - x)
}

/// Ducks attacks: the gain is how far a slowly rising envelope is behind the peak envelope. It
/// falls with the peak, sample by sample, so the first swing of a pick is held down too.
#[derive(Clone, Copy)]
struct Softener {
    peak: f32,
    slow: f32,
    peak_keep: f32,
    rise: f32,
}

impl Default for Softener {
    fn default() -> Self {
        Self {
            peak: 0.0,
            slow: 0.0,
            peak_keep: 0.0,
            rise: 0.0,
        }
    }
}

impl Softener {
    fn new(sample_rate_hz: f32) -> Self {
        let step = |ms: f32| one_pole(1000.0 / (TAU * ms), sample_rate_hz);
        Self {
            peak_keep: 1.0 - step(SOFTEN_HOLD_MS),
            rise: step(SOFTEN_RISE_MS),
            ..Self::default()
        }
    }

    /// `x`, its attack ducked by `amount` of the way. Never louder than `x`.
    #[inline]
    fn tick(&mut self, x: f32, amount: f32) -> f32 {
        self.peak = sanitize((self.peak * self.peak_keep).max(x.abs()));
        self.slow = sanitize(if self.peak < self.slow {
            self.peak
        } else {
            self.slow + self.rise * (self.peak - self.slow)
        });
        let target = ((self.slow + SOFTEN_FLOOR) / (self.peak + SOFTEN_FLOOR)).min(1.0);
        x * (1.0 - amount * (1.0 - target))
    }
}

/// The reverse echo. See the module docs.
pub struct Echo<B: BorrowMut<[f32]>> {
    buffer: B,
    /// Where the next sample goes.
    write: usize,
    /// Samples written since the last reset, up to the line length.
    written: usize,
    held: bool,
    /// Samples since the pedal last let go, up to the line length. After a reset, the line length.
    since_release: usize,
    /// The last press that has had its grain, for the grains that start from now on.
    catch: Option<Catch>,
    /// A press still waiting for the smear before it gets its grain.
    press: Option<Catch>,
    /// Samples recorded since the last reset.
    clock: u64,
    /// The rate the echo runs at, half the sample rate.
    sample_rate_hz: f32,
    /// The first sample of a pair, waiting for the second.
    pending: Option<f32>,
    /// The echoes of the last pair.
    latest: Frame,
    /// The controls the targets below were derived from.
    controls: EchoControls,
    width: f32,
    /// Grain length in samples.
    length: usize,
    /// Crossfade length in samples.
    fade: usize,
    /// The longest grain the buffer has room for. Below two fades there is no echo.
    max_length: usize,
    send: Smoother,
    feedback: Smoother,
    mix: Smoother,
    octaves: Smoother,
    smear: Smoother,
    soften: Smoother,
    softener: Softener,
    /// The stages for the line, and for the history.
    stages: [[Stage; SMEAR_STAGES]; 2],
    /// Length of the line, and of the history after it.
    line: usize,
    flutter: RandomWalk,
    flutter_samples: f32,
    drift: Smoother,
    drifts: [RandomWalk; READERS],
    drift_samples: f32,
    highpass_alpha: f32,
    lowpass_alpha: f32,
    highpass: f32,
    loop_highpass: f32,
    lowpass: [f32; 2],
    history_lowpass: [f32; 2],
    grain: Grain,
    /// The grain that fades out while `grain` fades in.
    ending: Option<Grain>,
    /// Place of the next grain between left (0) and right (1).
    place: f32,
}

#[cfg(feature = "std")]
impl Default for Echo<Vec<f32>> {
    /// At 48 kHz with the default controls and a buffer of [`ECHO_BUFFER_SAMPLES`].
    fn default() -> Self {
        Self::new(
            48_000.0,
            vec![0.0; ECHO_BUFFER_SAMPLES],
            &EchoControls::default(),
        )
    }
}

impl<B: BorrowMut<[f32]>> Echo<B> {
    /// An echo that has heard nothing. `buffer` may hold anything; see the module docs for its
    /// length.
    pub fn new(sample_rate_hz: f32, buffer: B, controls: &EchoControls) -> Self {
        let smoother = || Smoother::new(0.0, SMOOTH_MS, 48_000.0);
        let mut echo = Self {
            buffer,
            write: 0,
            written: 0,
            held: true,
            since_release: 0,
            catch: None,
            press: None,
            clock: 0,
            sample_rate_hz: 24_000.0,
            pending: None,
            latest: [0.0; 2],
            controls: controls.clone(),
            width: 0.0,
            length: 0,
            fade: 1,
            max_length: 0,
            send: smoother(),
            feedback: smoother(),
            mix: smoother(),
            octaves: smoother(),
            smear: smoother(),
            stages: [[Stage::default(); SMEAR_STAGES]; 2],
            soften: smoother(),
            softener: Softener::default(),
            line: 0,
            flutter: RandomWalk::new(
                48_000.0,
                FLUTTER_SEED,
                &RandomWalkParams {
                    rate_hz: FLUTTER_HZ,
                },
            ),
            flutter_samples: 0.0,
            drift: smoother(),
            drifts: core::array::from_fn(|i| {
                RandomWalk::new(
                    48_000.0,
                    DRIFT_SEED + i as u32,
                    &RandomWalkParams { rate_hz: DRIFT_HZ },
                )
            }),
            drift_samples: 0.0,
            highpass_alpha: 0.0,
            lowpass_alpha: 0.0,
            highpass: 0.0,
            loop_highpass: 0.0,
            lowpass: [0.0; 2],
            history_lowpass: [0.0; 2],
            grain: Grain {
                age: 0,
                gains: [0.0; 2],
                catch: None,
            },
            ending: None,
            place: 0.0,
        };
        // A bad rate is ignored, so the default one has to be in force first.
        echo.set_sample_rate(48_000.0);
        echo.set_sample_rate(sample_rate_hz);
        echo
    }

    /// Put the pedal down or up. See the module docs.
    pub fn set_held(&mut self, held: bool) {
        if held == self.held {
            return;
        }
        self.held = held;
        self.set_send();
        if !held {
            self.since_release = 0;
            // A tap shorter than the wait still brings back what was played, and nothing after it.
            for catch in [&mut self.press, &mut self.catch].into_iter().flatten() {
                catch.due = catch.due.min(self.clock);
                catch.until = catch.until.min(self.clock);
            }
            return;
        }
        let just_played = self.length.min(self.since_release).min(self.written);
        if just_played == 0 || self.controls.value(ON) < 0.5 {
            return;
        }
        let smear = self.smear_length();
        let new = Catch {
            at: self.clock,
            length: just_played,
            // At most half a grain, so that the grain after the wait still reaches back to before
            // the press.
            due: self.clock + smear.min(self.length / 2) as u64,
            until: self.clock + smear as u64,
        };
        // Replacing a young catch would drop what it has not played yet, which was never recorded
        // to the line.
        let young = |old: &Catch| new.at - old.at < self.length as u64;
        let extend = |old: Catch| Catch {
            length: (new.at - old.at) as usize + old.length,
            ..new
        };
        match (self.press, self.catch) {
            (Some(pending), _) if young(&pending) => self.press = Some(extend(pending)),
            (None, Some(playing)) if young(&playing) => self.catch = Some(extend(playing)),
            _ => self.press = Some(new),
        }
    }

    /// How long the smear holds back what goes into it: the sum of the history's delays, scaled by
    /// the control.
    fn smear_length(&self) -> usize {
        let delays: usize = self.stages[1].iter().map(|stage| stage.length).sum();
        (self.controls.value(SMEAR) * delays as f32) as usize
    }

    /// The echoes alone, without the input, for mixing with other effects on the same input.
    #[inline]
    pub fn wet(&mut self, input: Frame) -> Frame {
        if self.max_length < 2 * self.fade {
            return [0.0; 2];
        }
        let [left, right] = input.map(|v| sanitize(v).clamp(-MAX_INPUT, MAX_INPUT));
        let mono = 0.5 * (left + right);
        let newest = self.latest;
        match self.pending.take() {
            None => {
                self.pending = Some(mono);
                newest
            }
            Some(first) => {
                let next = self.advance(0.5 * (first + mono));
                self.latest = next;
                core::array::from_fn(|c| 0.5 * (newest[c] + next[c]))
            }
        }
    }

    /// One sample of the echo, at its own rate.
    #[inline]
    fn advance(&mut self, input: f32) -> Frame {
        self.follow_length();

        let octave_level = OCTAVE_LEVEL * self.octaves.advance();
        let unison_level = 1.0 - 2.0 * octave_level;
        let flutter = (1.0 + self.flutter.tick()) * self.flutter_samples;
        let drift = self.drift.advance() * self.drift_samples;
        let offsets: [f32; READERS] =
            core::array::from_fn(|i| flutter + (1.0 + self.drifts[i].tick()) * drift);
        let fade_in = match self.ending {
            Some(_) => smoothstep(self.grain.age as f32 / self.fade as f32),
            None => 1.0,
        };

        let mut mono = 0.0;
        let mut wet = [0.0f32; 2];
        for (grain, window) in [(Some(self.grain), fade_in), (self.ending, 1.0 - fade_in)] {
            let Some(Grain { age, gains, catch }) = grain else {
                continue;
            };
            let read = |half_samples, reader| self.read(half_samples, offsets[reader], catch);
            let unison = window * unison_level * read(2 + 4 * age, 0);
            let octaves = if octave_level > 0.0 {
                window * octave_level * (read(2 + 6 * age, 1) + read(2 + 3 * age, 2))
            } else {
                0.0
            };
            mono += unison + octaves;
            wet[0] += unison * gains[0] + octaves * gains[1];
            wet[1] += unison * gains[1] + octaves * gains[0];
        }

        self.record(input, mono);
        self.grain.age += 1;
        if let Some(ending) = &mut self.ending {
            ending.age += 1;
        }
        let mix = self.mix.advance();
        wet.map(|v| mix * v)
    }

    /// End a crossfade that is over, and start the next one when the grain has reached its length
    /// or a press has waited long enough. The length may have changed under it. A length is at least two fades, so there are never
    /// more than two grains.
    #[inline]
    fn follow_length(&mut self) {
        if self.grain.age >= self.fade {
            self.ending = None;
            // A grain only hears what was written before it started, so the press's catch is
            // handed over once the wait for the smear is over. The grains after it hear the rest.
            let pressed = self.press.filter(|press| self.clock >= press.due);
            if pressed.is_some() {
                self.catch = pressed;
                self.press = None;
            }
            if pressed.is_some() || self.grain.age >= self.length - self.fade {
                self.ending = Some(self.grain);
                self.grain = self.next_grain();
            }
        }
    }

    fn next_grain(&mut self) -> Grain {
        let pan = (2.0 * self.place - 1.0) * self.width;
        self.place += GOLDEN;
        if self.place >= 1.0 {
            self.place -= 1.0;
        }
        Grain {
            age: 0,
            gains: [sqrtf(0.5 * (1.0 - pan)), sqrtf(0.5 * (1.0 + pan))],
            catch: self.catch,
        }
    }

    /// The line `half_samples / 2 + offset` samples behind the write head, 1 being the newest one.
    #[inline]
    fn read(&self, half_samples: usize, offset: f32, catch: Option<Catch>) -> f32 {
        let past = offset + if half_samples % 2 == 1 { 0.5 } else { 0.0 };
        let whole = past as usize;
        let fraction = past - whole as f32;
        let distance = half_samples / 2 + whole;
        let newer = self.at(distance, catch);
        newer + fraction * (self.at(distance + 1, catch) - newer)
    }

    /// The sample written `distance` samples ago, with what `catch` adds to it, and silence from
    /// before the last reset.
    #[inline]
    fn at(&self, distance: usize, catch: Option<Catch>) -> f32 {
        if distance > self.written {
            return 0.0;
        }
        let index = if distance <= self.write {
            self.write - distance
        } else {
            self.write + self.line_length() - distance
        };
        let buffer = self.buffer.borrow();
        let line = buffer[index];
        let Some(Catch {
            at, length, until, ..
        }) = catch
        else {
            return line;
        };
        // How far before the press the sample is; not positive from the press on.
        let before = distance as i64 - (self.clock - at) as i64;
        // How far inside the stretch, from its nearer end.
        let inside = (length as i64 - before).min((until - at) as i64 + before);
        if inside <= 0 {
            return line;
        }
        // Ramped at both ends. The press needs none: line and history add up across it.
        let ramp = (self.fade / 2).max(1);
        let gain = (inside as f32 / ramp as f32).min(1.0);
        (line + gain * buffer[self.line_length() + index]).clamp(-1.0, 1.0)
    }

    /// Length of the line, and of the history after it in the buffer.
    #[inline]
    fn line_length(&self) -> usize {
        self.line
    }

    /// Share the end of the buffer among the all-pass stages, and the rest between the lines.
    fn lay_out(&mut self) {
        let len = self.buffer.borrow().len();
        let wanted =
            SMEAR_STAGES_MS.map(|ms| (ms * self.sample_rate_hz / 1000.0).min(1e9) as usize);
        let room = SMEAR_SAMPLES.min(len / 8);
        let total = 2 * wanted.iter().map(|&n| n as u64).sum::<u64>();
        let scale = (room as f32 / total.max(1) as f32).min(1.0);
        let mut start = len - room;
        for stages in &mut self.stages {
            for (stage, &n) in stages.iter_mut().zip(&wanted) {
                let length = (n as f32 * scale) as usize;
                *stage = Stage {
                    start,
                    length,
                    next: 0,
                    filled: false,
                };
                start += length;
            }
        }
        self.line = (len - room) / 2;
    }

    #[inline]
    fn record(&mut self, mono: f32, echoes: f32) {
        self.highpass = sanitize(self.highpass + self.highpass_alpha * (mono - self.highpass));
        let dry = self
            .softener
            .tick(mono - self.highpass, self.soften.advance());
        let sent = self.send.advance() * dry;
        let fed = sent + self.feedback.advance() * echoes;
        self.loop_highpass =
            sanitize(self.loop_highpass + self.highpass_alpha * (fed - self.loop_highpass));
        let fed = fed - self.loop_highpass;
        let amount = self.smear.advance();
        let [line_stages, history_stages] = &mut self.stages;
        let stages = self.buffer.borrow_mut();
        let mut x = saturate(smear(line_stages, stages, fed, amount));
        let mut heard = saturate(smear(history_stages, stages, dry - sent, amount));
        for (state, history) in self.lowpass.iter_mut().zip(&mut self.history_lowpass) {
            *state = sanitize(*state + self.lowpass_alpha * (x - *state));
            x = *state;
            *history = sanitize(*history + self.lowpass_alpha * (heard - *history));
            heard = *history;
        }
        let length = self.line_length();
        let write = self.write;
        let buffer = self.buffer.borrow_mut();
        buffer[write] = x;
        buffer[length + write] = heard;
        self.write = if write + 1 == length { 0 } else { write + 1 };
        self.written = (self.written + 1).min(length);
        self.clock += 1;
        if !self.held {
            self.since_release = (self.since_release + 1).min(length);
        }
    }

    /// Recording is open while the echo is on and the pedal down.
    fn set_send(&mut self) {
        let open = self.held && self.controls.value(ON) >= 0.5;
        self.send.set_target(f32::from(u8::from(open)));
    }

    /// Derive everything from the controls. The smoothed ones glide there.
    fn update_targets(&mut self) {
        self.set_send();
        let c = &self.controls;
        let on = c.value(ON) >= 0.5;
        self.feedback
            .set_target(if on { c.value(FEEDBACK) } else { 0.0 });
        self.mix.set_target(c.value(MIX));
        self.width = c.value(WIDTH);
        let length_ms = c.value(LENGTH);
        self.octaves.set_target(c.value(OCTAVES));
        self.smear.set_target(c.value(SMEAR));
        self.soften.set_target(c.value(SOFTEN));
        self.drift.set_target(c.value(DRIFT));
        self.length = ((length_ms * self.sample_rate_hz / 1000.0) as usize)
            .min(self.max_length)
            .max(2 * self.fade);
    }
}

impl<B: BorrowMut<[f32]>> Processor for Echo<B> {
    type Params = EchoControls;

    /// Retarget to a new sample rate, forgetting what was recorded. A rate that is not positive and
    /// finite is ignored.
    fn set_sample_rate(&mut self, hz: f32) {
        if !(hz.is_finite() && hz > 0.0) {
            return;
        }
        let hz = 0.5 * hz;
        self.sample_rate_hz = hz;
        for smoother in [
            &mut self.send,
            &mut self.feedback,
            &mut self.mix,
            &mut self.octaves,
            &mut self.smear,
            &mut self.soften,
            &mut self.drift,
        ] {
            smoother.update_sample_rate(SMOOTH_MS, hz);
        }
        self.flutter.set_sample_rate(hz);
        self.flutter_samples = FLUTTER_MS * hz / 1000.0;
        for walk in &mut self.drifts {
            walk.set_sample_rate(hz);
        }
        self.drift_samples = DRIFT_MS * hz / 1000.0;
        self.highpass_alpha = one_pole(HIGHPASS_HZ, hz);
        self.lowpass_alpha = one_pole(LOWPASS_HZ, hz);
        // The octave up reaches three lengths back, plus the flutter and drift, the sample it
        // starts at and the one it interpolates to.
        let spare = (2.0 * (self.flutter_samples + self.drift_samples)) as usize;
        self.lay_out();
        let room = self.line_length();
        self.max_length = room.saturating_sub(spare).saturating_sub(4) / 3;
        // No grain can be longer than the buffer, so neither need a fade be. This also keeps the
        // arithmetic in range at absurd rates.
        self.fade = ((FADE_MS * hz / 1000.0) as usize).clamp(1, room + 1);
        self.reset();
    }

    /// Set the controls. Controls equal to the ones in force do nothing, so it is cheap to call
    /// every block.
    fn set_params(&mut self, controls: &EchoControls) {
        if *controls != self.controls {
            self.controls = controls.clone();
            self.update_targets();
        }
    }

    fn tick(&mut self, input: Frame) -> Frame {
        let wet = self.wet(input);
        let input = input.map(sanitize);
        [input[0] + wet[0], input[1] + wet[1]]
    }

    /// Silence, with everything recorded forgotten. The controls are kept. The buffer is not
    /// touched, so this takes no longer for a long one.
    fn reset(&mut self) {
        self.write = 0;
        self.written = 0;
        self.lay_out();
        self.since_release = self.line_length();
        self.catch = None;
        self.press = None;
        self.clock = 0;
        self.update_targets();
        self.feedback.snap();
        self.mix.snap();
        self.octaves.snap();
        self.smear.snap();
        self.soften.snap();
        self.drift.snap();
        for walk in &mut self.drifts {
            walk.reset();
        }
        self.softener = Softener::new(self.sample_rate_hz);
        // The recording fades in, so that a signal already there does not start with a step.
        self.send = Smoother::new(0.0, SMOOTH_MS, self.sample_rate_hz);
        self.set_send();
        self.flutter.reset();
        self.highpass = 0.0;
        self.loop_highpass = 0.0;
        self.lowpass = [0.0; 2];
        self.history_lowpass = [0.0; 2];
        self.place = 0.0;
        self.ending = None;
        self.grain = self.next_grain();
        self.pending = None;
        self.latest = [0.0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f32 = 48_000.0;

    /// The defaults with real-unit `values` set.
    fn controls(values: &[(usize, f32)]) -> EchoControls {
        let mut c = EchoControls::default();
        c.positions[SMEAR] = 0.0;
        c.positions[SOFTEN] = 0.0;
        c.positions[DRIFT] = 0.0;
        for &(i, v) in values {
            c.positions[i] = ECHO_PARAMS[i].to_normalised(v);
        }
        c
    }

    fn wet(echo: &mut Echo<Vec<f32>>, x: &[f32]) -> Vec<Frame> {
        x.iter().map(|v| echo.wet([*v; 2])).collect()
    }

    fn echo(c: &EchoControls) -> Echo<Vec<f32>> {
        Echo::new(FS, vec![0.0; ECHO_BUFFER_SAMPLES], c)
    }

    fn sine(hz: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| 0.5 * (TAU * ((hz * n as f32 / FS) % 1.0)).sin())
            .collect()
    }

    /// Best normalised correlation of `y` with `x` over small shifts of `y` around `start`.
    fn likeness(y: &[f32], start: usize, x: &[f32]) -> f32 {
        let energy = |v: &[f32]| v.iter().map(|a| a * a).sum::<f32>();
        (start - 60..start + 60)
            .map(|s| {
                let y = &y[s..s + x.len()];
                let dot: f32 = y.iter().zip(x).map(|(a, b)| a * b).sum();
                dot / (energy(y) * energy(x)).sqrt().max(1e-9)
            })
            .fold(-1.0, f32::max)
    }

    /// Amplitude of `y` at `hz`, under a Hann window.
    fn level_at(y: &[f32], hz: f32) -> f32 {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (n, v) in y.iter().enumerate() {
            let phase = std::f64::consts::TAU * f64::from(hz) * n as f64 / f64::from(FS);
            let turn = std::f64::consts::TAU * n as f64 / y.len() as f64;
            let v = f64::from(*v) * (1.0 - turn.cos());
            re += v * phase.cos();
            im += v * phase.sin();
        }
        (2.0 * re.hypot(im) / y.len() as f64) as f32
    }

    #[test]
    fn a_rising_and_growing_sweep_comes_back_reversed() {
        // At 100 ms a grain starts every 80 ms, so the third starts at sample 7680 and is the only
        // one to play this sweep.
        let (from, len) = (4_000, 2_600);
        let sweep: Vec<f32> = (0..len)
            .map(|n| {
                let t = n as f32 / FS;
                0.4 * n as f32 / len as f32 * (TAU * (400.0 * t + 7_000.0 * t * t)).sin()
            })
            .collect();
        let mut x = vec![0.0; 14_000];
        x[from..from + len].copy_from_slice(&sweep);
        let c = controls(&[
            (LENGTH, 100.0),
            (OCTAVES, 0.0),
            (FEEDBACK, 0.0),
            (WIDTH, 0.0),
            (MIX, 1.0),
        ]);
        let y: Vec<f32> = wet(&mut echo(&c), &x).iter().map(|f| f[0]).collect();

        let reversed: Vec<f32> = sweep.iter().rev().copied().collect();
        let start = 2 * 7_680 - (from + len);
        let backwards = likeness(&y, start, &reversed);
        assert!(backwards > 0.95, "{backwards}");
        let forwards = likeness(&y, start, &sweep);
        assert!(forwards < 0.5, "{forwards}");
        // And nothing but that. The high-pass rings on after the sweep, so that comes back first.
        let elsewhere = y[..start - 1_000].iter().chain(&y[start + len + 100..]);
        assert!(elsewhere.fold(0.0f32, |m, v| m.max(v.abs())) < 2e-3);
    }

    #[test]
    fn the_octave_control_brings_in_the_octaves_at_any_length() {
        for (length, octaves) in [(100.0, 0.0), (100.0, 1.0), (1600.0, 0.0), (1600.0, 0.6)] {
            let c = controls(&[
                (LENGTH, length),
                (OCTAVES, octaves),
                (FEEDBACK, 0.0),
                (MIX, 1.0),
                (WIDTH, 0.0),
            ]);
            let y: Vec<f32> = wet(&mut echo(&c), &sine(440.0, 6 * 48_000))
                .iter()
                .map(|f| f[0])
                .collect();
            // The middle of the first grain that starts after 3 s.
            let period = ((length - FADE_MS) * FS / 1000.0) as usize;
            let middle = (3 * 48_000 / period + 1) * period + period / 2;
            let settled = &y[middle - 1_440..middle + 1_440];
            let level = level_at(settled, 440.0);
            assert_eq!(
                level > 0.05,
                octaves < 1.0,
                "{length} ms, {octaves}: {level}"
            );
            for hz in [220.0, 880.0] {
                let level = level_at(settled, hz);
                assert_eq!(level > 0.03, octaves > 0.0, "{length} ms, {hz} Hz: {level}");
                assert!(
                    octaves > 0.0 || level < 0.003,
                    "{length} ms, {hz} Hz: {level}"
                );
            }
        }
    }

    #[test]
    fn smear_spreads_an_attack_and_more_on_every_repeat() {
        // Share of the energy of each repeat that its loudest millisecond holds.
        let peaks = |amount: f32| -> [f32; 2] {
            let c = controls(&[
                (LENGTH, 500.0),
                (OCTAVES, 0.0),
                (SMEAR, amount),
                (FEEDBACK, 0.9),
                (MIX, 1.0),
                (WIDTH, 0.0),
            ]);
            let mut x = vec![0.0f32; 3 * 48_000];
            x[4_800..4_896].fill(0.8);
            let y: Vec<f32> = wet(&mut echo(&c), &x).iter().map(|f| f[0]).collect();
            let period = ((500.0 - FADE_MS) * FS / 1000.0) as usize;
            [1, 3].map(|grain| {
                let repeat = &y[grain * period..(grain + 1) * period];
                let total: f32 = repeat.iter().map(|v| v * v).sum();
                let most = repeat
                    .chunks(96)
                    .map(|c| c.iter().map(|v| v * v).sum::<f32>())
                    .fold(0.0, f32::max);
                most / total
            })
        };
        let (clean, smeared) = (peaks(0.0), peaks(1.0));
        assert!(smeared[0] < 0.5 * clean[0], "{clean:?} {smeared:?}");
        assert!(smeared[1] < smeared[0], "{clean:?} {smeared:?}");
    }

    #[test]
    fn soften_ducks_an_attack_and_leaves_a_held_note() {
        let mut softener = Softener::new(FS);
        let out: Vec<f32> = sine(220.0, 48_000)
            .iter()
            .map(|&x| softener.tick(x, 1.0))
            .collect();
        let peak = |r: core::ops::Range<usize>| out[r].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak(0..480) < 0.15, "{}", peak(0..480));
        assert!(peak(24_000..48_000) > 0.46, "{}", peak(24_000..48_000));
    }

    #[test]
    fn soften_leaves_no_subnormal_state_after_silence() {
        // The echo runs the softener at half rate.
        for fs in [FS / 2.0, FS] {
            let mut softener = Softener::new(fs);
            for x in sine(220.0, fs as usize) {
                softener.tick(x, 1.0);
            }
            for _ in 0..10 * fs as usize {
                softener.tick(0.0, 1.0);
            }
            assert_eq!([softener.peak, softener.slow], [0.0; 2], "{fs}");
        }
    }

    #[test]
    fn each_echo_lands_somewhere_else_and_no_width_is_mono() {
        let balance = |width: f32| -> Vec<f32> {
            let c = controls(&[
                (LENGTH, 100.0),
                (OCTAVES, 0.0),
                (FEEDBACK, 0.0),
                (WIDTH, width),
            ]);
            let y = wet(&mut echo(&c), &sine(440.0, 20 * 3_840));
            // Between the crossfades. The first two grains are silent or partly so.
            (2..20)
                .map(|g| {
                    let part = &y[g * 3_840 + 960..(g + 1) * 3_840];
                    let rms = |ch: usize| part.iter().map(|f| f[ch] * f[ch]).sum::<f32>().sqrt();
                    (rms(1) - rms(0)) / (rms(1) + rms(0))
                })
                .collect()
        };
        let wide = balance(1.0);
        for pair in wide.windows(2) {
            assert!((pair[0] - pair[1]).abs() > 0.3, "{wide:?}");
        }
        assert!(balance(0.0).iter().all(|b| *b == 0.0));
    }

    #[test]
    fn a_buffer_too_short_for_a_grain_gives_the_input_alone() {
        for len in [0, 1, 16, 1_000] {
            let mut echo = Echo::new(FS, vec![f32::NAN; len], &EchoControls::default());
            for v in sine(440.0, 5_000) {
                assert_eq!(echo.tick([v, -v]), [sanitize(v), sanitize(-v)], "{len}");
            }
        }
    }

    /// Every read of a short buffer stays inside it (the index is checked), and what comes back is
    /// the input within the shorter grain.
    #[test]
    fn a_short_buffer_or_a_high_rate_caps_the_length() {
        for (rate, len) in [(FS, 16_000), (FS, 96_000), (192_000.0, ECHO_BUFFER_SAMPLES)] {
            let c = controls(&[(LENGTH, 1600.0), (FEEDBACK, 0.95), (MIX, 1.0)]);
            let mut echo = Echo::new(rate, vec![f32::NAN; len], &c);
            assert!(6 * echo.length <= len && echo.length >= 2 * echo.fade);
            let mut peak = 0.0f32;
            for _ in 0..4 {
                for v in sine(440.0, len) {
                    let y = echo.wet([v; 2]);
                    assert!(y.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
                    peak = peak.max(y[0].abs());
                }
            }
            assert!(peak > 0.1, "{rate} Hz, {len} samples: {peak}");
        }
    }

    #[test]
    fn absurd_sample_rates_do_not_panic() {
        for rate in [f32::MIN_POSITIVE, 1.0, 100.0, 1e12, f32::MAX, f32::NAN, 0.0] {
            let mut echo = Echo::new(rate, vec![0.0; 4_096], &EchoControls::default());
            for v in sine(440.0, 10_000) {
                assert!(echo.tick([v; 2]).iter().all(|v| v.is_finite()), "{rate}");
            }
        }
    }

    #[test]
    fn the_saturation_is_odd_bounded_and_never_louder() {
        for i in -5_000..=5_000 {
            let x = i as f32 * 1e-3;
            let y = saturate(x);
            assert!(y.abs() <= 1.0 && y.abs() <= x.abs(), "{x} -> {y}");
            assert_eq!(saturate(-x), -y);
        }
    }

    #[test]
    fn default_controls_are_the_table_defaults() {
        let c = EchoControls::default();
        for (i, spec) in ECHO_PARAMS.iter().enumerate() {
            assert!((c.value(i) - spec.default).abs() < 1e-3 * spec.max);
            let mut bad = c.clone();
            bad.positions[i] = f32::NAN;
            assert_eq!(bad.value(i), spec.default, "{}", spec.name);
        }
    }

    /// Cents from `hz` of the tone `x` in each quarter second, from its rising zero crossings.
    fn detunes(x: &[f32], hz: f32) -> Vec<f32> {
        x.chunks_exact(12_000)
            .map(|window| {
                let crossings: Vec<f32> = window
                    .windows(2)
                    .enumerate()
                    .filter(|(_, p)| p[0] < 0.0 && p[1] >= 0.0)
                    .map(|(n, p)| n as f32 + p[0] / (p[0] - p[1]))
                    .collect();
                let periods = (crossings.len() - 1) as f32;
                let measured = FS * periods / (crossings[crossings.len() - 1] - crossings[0]);
                1200.0 * libm::log2f(measured / hz)
            })
            .collect()
    }

    #[test]
    fn drift_detunes_a_steady_tone_by_a_few_cents() {
        let worst = |amount: f32| {
            let c = controls(&[
                (FEEDBACK, 0.0),
                (OCTAVES, 0.0),
                (LENGTH, 1600.0),
                (DRIFT, amount),
            ]);
            let mut e = echo(&c);
            let x: Vec<f32> = (0..12 * 48_000)
                .map(|n| 0.3 * (TAU * ((220.0 * n as f32 / FS) % 1.0)).sin())
                .collect();
            let y: Vec<f32> = wet(&mut e, &x).iter().map(|f| f[0]).collect();
            // Whole quarter seconds inside one grain, clear of its crossfades.
            (2..7)
                .flat_map(|grain| {
                    let start = grain * 76_800 + 4_800;
                    detunes(&y[start..start + 60_000], 220.0)
                })
                .fold(0.0f32, |m, c| m.max(c.abs()))
        };
        let (still, drifting) = (worst(0.0), worst(1.0));
        assert!(still < 10.0, "{still}");
        assert!(
            drifting > still + 4.0 && drifting < 30.0,
            "{still} {drifting}"
        );
    }

    /// Frames from `from_s` to `to_s` seconds.
    fn span(from_s: f32, to_s: f32) -> core::ops::Range<usize> {
        (from_s * FS) as usize..(to_s * FS) as usize
    }

    /// A tone burst over each of `notes`, in seconds, in `len_s` of silence.
    fn bursts(notes: &[(f32, f32)], len_s: f32) -> Vec<f32> {
        let mut x = vec![0.0; (len_s * FS) as usize];
        for &(from, to) in notes {
            let part = &mut x[span(from, to)];
            part.copy_from_slice(&sine(440.0, part.len()));
        }
        x
    }

    /// The left channel of the echoes of `x`, with nothing but the echo itself, with the pedal moved
    /// at each `(seconds, down)`. It starts down.
    fn pedalled(
        length_ms: f32,
        smear: f32,
        x: &[f32],
        pedal: &[(f32, bool)],
    ) -> (Echo<Vec<f32>>, Vec<f32>) {
        let c = controls(&[
            (LENGTH, length_ms),
            (SMEAR, smear),
            (OCTAVES, 0.0),
            (FEEDBACK, 0.0),
            (MIX, 1.0),
            (WIDTH, 0.0),
        ]);
        let mut e = echo(&c);
        let y = x
            .iter()
            .enumerate()
            .map(|(n, &v)| {
                if let Some(&(_, down)) = pedal.iter().find(|(s, _)| (s * FS) as usize == n) {
                    e.set_held(down);
                }
                e.wet([v; 2])[0]
            })
            .collect();
        (e, y)
    }

    fn energy(y: &[f32]) -> f32 {
        y.iter().map(|v| v * v).sum()
    }

    /// How much louder, in dB, the echo of `note` is with a press at 0.4 s than with the pedal down
    /// all along. Grains of 1 s start every 0.98 s, and up to 3 s both have played everything that
    /// was recorded of the note once: what the smear still held after the press comes with the
    /// next grain.
    fn press_against_held(note: (f32, f32)) -> f32 {
        let x = bursts(&[note], 3.0);
        let (_, held) = pedalled(1000.0, 1.0, &x, &[]);
        let (_, pressed) = pedalled(1000.0, 1.0, &x, &[(0.0, false), (0.4, true)]);
        let heard = span(0.4, 3.0);
        10.0 * libm::log10f(energy(&pressed[heard.clone()]) / energy(&held[heard]))
    }

    #[test]
    fn a_note_caught_soon_after_it_was_played_comes_back_at_full_level() {
        let db = press_against_held((0.28, 0.3));
        assert!(db.abs() < 1.5, "{db} dB");
    }

    #[test]
    fn a_note_across_the_press_is_heard_once() {
        // Twice would be 3 dB up.
        let db = press_against_held((0.35, 0.45));
        assert!(db.abs() < 1.5, "{db} dB");
    }

    #[test]
    fn what_is_recorded_does_not_also_go_to_the_history() {
        let (e, _) = pedalled(1000.0, 1.0, &bursts(&[(0.5, 0.6)], 1.5), &[]);
        let line = &e.buffer[..e.line];
        let history = &e.buffer[e.line..2 * e.line];
        // From well after the recording has faded in.
        let from = 4_800;
        assert!(energy(&line[from..]) > 1.0);
        // The send glides to within a rounding step of 1, so a trace 90 dB down remains.
        assert!(history[from..].iter().all(|v| v.abs() < 3e-5));
    }

    #[test]
    fn a_tap_catches_what_was_played_and_nothing_after_it() {
        let tap = [(0.0, false), (0.4, true), (0.45, false)];
        let (_, alone) = pedalled(1000.0, 1.0, &bursts(&[(0.28, 0.3)], 2.5), &tap);
        let (_, more) = pedalled(1000.0, 1.0, &bursts(&[(0.28, 0.3), (0.6, 0.7)], 2.5), &tap);
        assert!(energy(&alone) > 1.0, "{}", energy(&alone));
        let apart = alone
            .iter()
            .zip(&more)
            .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(apart < 1e-4, "{apart}");
    }

    /// Down at 0.4 s, up 1 ms later and down again 1 ms after that.
    const RE_PRESS: [(f32, bool); 4] = [(0.0, false), (0.4, true), (0.401, false), (0.402, true)];

    /// Energy from `from_s` to 3 s of the echoes of `x` in grains of 1 s, in dB over that with
    /// `against` as the pedal.
    fn level_against(
        smear: f32,
        from_s: f32,
        x: &[f32],
        pedal: &[(f32, bool)],
        against: &[(f32, bool)],
    ) -> f32 {
        let heard = |pedal| energy(&pedalled(1000.0, smear, x, pedal).1[span(from_s, 3.0)]);
        10.0 * libm::log10f(heard(pedal) / heard(against))
    }

    /// Without smear, so that nothing of the note is left in the all-pass stages to stand in for a
    /// lost catch.
    #[test]
    fn a_quick_re_press_keeps_the_catch() {
        let x = bursts(&[(0.28, 0.3)], 3.0);
        let db = level_against(0.0, 0.4, &x, &RE_PRESS, &[(0.0, false), (0.4, true)]);
        assert!(db.abs() < 1.5, "{db} dB");
    }

    /// The grain at 0.98 s starts before the smear's wait after the first press is over.
    #[test]
    fn a_re_press_while_the_catch_waits_keeps_it() {
        let x = bursts(&[(0.87, 0.89)], 3.0);
        let again = [(0.0, false), (0.985, true), (0.986, false), (0.987, true)];
        let db = level_against(1.0, 0.985, &x, &again, &[(0.0, false), (0.985, true)]);
        assert!(db.abs() < 0.5, "{db} dB");
    }

    /// One note before the first press and one with the pedal up before the second. Either one lost
    /// is 3 dB down, either one twice about 2 dB up.
    #[test]
    fn a_re_press_brings_what_was_played_in_between_and_nothing_twice() {
        let x = bursts(&[(0.28, 0.3), (0.6, 0.7)], 3.0);
        let again = [(0.0, false), (0.4, true), (0.45, false), (0.75, true)];
        let db = level_against(1.0, 0.4, &x, &again, &[]);
        assert!(db.abs() < 1.5, "{db} dB");
    }

    #[test]
    fn a_release_after_a_re_press_ends_the_catch() {
        let pedal: Vec<_> = RE_PRESS.into_iter().chain([(0.45, false)]).collect();
        let (_, alone) = pedalled(1000.0, 1.0, &bursts(&[(0.28, 0.3)], 2.5), &pedal);
        let (_, more) = pedalled(
            1000.0,
            1.0,
            &bursts(&[(0.28, 0.3), (0.6, 0.7)], 2.5),
            &pedal,
        );
        assert!(energy(&alone) > 1.0, "{}", energy(&alone));
        let apart = alone
            .iter()
            .zip(&more)
            .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(apart < 1e-4, "{apart}");
    }

    #[test]
    fn a_short_grain_still_catches_the_note_just_before_the_press() {
        let x = bursts(&[(0.38, 0.4)], 1.0);
        let (_, caught) = pedalled(100.0, 1.0, &x, &[(0.0, false), (0.4, true)]);
        let (_, missed) = pedalled(100.0, 1.0, &x, &[(0.0, false)]);
        assert!(energy(&caught) > 1.0, "{}", energy(&caught));
        assert!(energy(&missed) < 1e-6, "{}", energy(&missed));
    }

    /// Over several places of the press among the grains: a short grain is over long before the
    /// smear has let go of the note.
    #[test]
    fn a_note_caught_at_a_short_length_comes_back_at_full_level() {
        for (length_ms, within_db) in [(100.0, 2.0), (200.0, 1.5), (300.0, 1.5), (1000.0, 1.5)] {
            let length_s = length_ms / 1000.0;
            let (mut held, mut pressed) = (0.0, 0.0);
            for step in 0..20 {
                let press = 0.4 + step as f32 * length_s / 20.0;
                let end = press - (0.3 * length_s).min(0.1);
                let x = bursts(&[(end - 0.02, end)], press + 4.0 * length_s + 1.0);
                let pedal = [(0.0, false), (press, true)];
                held += energy(&pedalled(length_ms, 1.0, &x, &[]).1);
                pressed += energy(&pedalled(length_ms, 1.0, &x, &pedal).1);
            }
            let db = 10.0 * libm::log10f(pressed / held);
            assert!(db.abs() < within_db, "{length_ms} ms: {db} dB");
        }
    }
}
