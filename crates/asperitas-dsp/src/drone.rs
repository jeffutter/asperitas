//! A synth drone: five detuned voices through a drifting low-pass that sound while a gate is
//! held.
//!
//! The drone is driven only by its params. [`Processor::tick`] ignores its input and returns the
//! synth alone; capturing a root, and mixing the dry signal, belong to the caller.
//!
//! # Signal path
//!
//! 1. Five voices: the root, two copies detuned either way, and the root one and three octaves up.
//!    Each has a slow random drift in pitch and in pan. The waveform is a band-limited (polyBLEP)
//!    saw mixed with a near-sine that has the saw's fundamental, so `saw` scales the harmonics and
//!    leaves the fundamental alone.
//! 2. The panned voices are summed to stereo and scaled.
//! 3. A resonant two-pole low-pass per channel, both on the same coefficients, with a slow random
//!    drift in cutoff. It is the trapezoidal (zero-delay) state-variable form. With no input, each
//!    step cannot raise the sum of the squares of its two states, whatever the cutoff and
//!    resonance do between samples, so it stays stable while they move. Interpolated biquad
//!    coefficients give no such guarantee (see the module `smooth`).
//! 4. A soft limiter with a ceiling of 1, the identity up to half of it.
//! 5. The attack, decay, sustain and release envelope, and the output level.
//!
//! # Guarantees
//!
//! - Bound: the limiter output is at most 1 in magnitude and the envelope at most 1, so the output
//!   never exceeds the linear level, which is at most 1.
//! - Envelope: every ramp moves linearly in time and the amplitude is a smoothstep of it, which has
//!   zero slope at both ends. The amplitude is continuous whenever the gate flips, and after a
//!   release it only falls.
//! - Silence: the output is exactly zero from `release_ms` after the gate drops (within a sample or
//!   two of rounding), whatever the envelope was doing, and an idle drone does no work.
//! - A press from silence starts at the current settings, with no glide from an earlier root. A
//!   press during a release rises to full level from where the release was, and the root glides.

use crate::excitation::soft_limit;
use crate::math::sqrtf;
use crate::param::{ParamSpec, Taper};
use crate::processor::{Frame, Processor};
use crate::random_walk::{RandomWalk, RandomWalkParams};
use crate::smooth::{clean, sanitize, Smoother};
use core::f32::consts::{LN_2, PI, SQRT_2};
use libm::{ceilf, expf as exp, logf as ln, powf, tanf};

/// Number of controls in [`DRONE_PARAMS`].
pub const DRONE_KNOB_COUNT: usize = 11;

/// Parameter table for [`Drone`]; the only source of its ranges, tapers and defaults. `gate` is a
/// switch: 1 is held, 0 is released.
pub const DRONE_PARAMS: [ParamSpec; DRONE_KNOB_COUNT] = [
    ParamSpec {
        name: "root_hz",
        unit: "Hz",
        min: 27.5,
        max: 440.0,
        taper: Taper::Log,
        default: 110.0,
    },
    ParamSpec {
        name: "level_db",
        unit: "dB",
        min: -60.0,
        max: 0.0,
        taper: Taper::Linear,
        default: -12.0,
    },
    ParamSpec {
        name: "cutoff_hz",
        unit: "Hz",
        min: 60.0,
        max: 12_000.0,
        taper: Taper::Log,
        default: 700.0,
    },
    ParamSpec {
        name: "resonance",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 0.15,
    },
    ParamSpec {
        name: "gate",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 0.0,
    },
    ParamSpec {
        name: "attack_ms",
        unit: "ms",
        min: 10.0,
        max: 10_000.0,
        taper: Taper::Log,
        default: 400.0,
    },
    ParamSpec {
        name: "release_ms",
        unit: "ms",
        min: 10.0,
        max: 10_000.0,
        taper: Taper::Log,
        default: 2000.0,
    },
    ParamSpec {
        name: "detune_cents",
        unit: "cents",
        min: 0.0,
        max: 30.0,
        taper: Taper::Linear,
        default: 3.0,
    },
    ParamSpec {
        name: "saw",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 0.1,
    },
    ParamSpec {
        name: "decay_ms",
        unit: "ms",
        min: 10.0,
        max: 10_000.0,
        taper: Taper::Log,
        default: 1000.0,
    },
    ParamSpec {
        name: "sustain",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 1.0,
    },
];

const ROOT: usize = 0;
const LEVEL: usize = 1;
const CUTOFF: usize = 2;
const RESONANCE: usize = 3;
const GATE: usize = 4;
const ATTACK: usize = 5;
const RELEASE: usize = 6;
const DETUNE: usize = 7;
const SAW: usize = 8;
const DECAY: usize = 9;
const SUSTAIN: usize = 10;

/// How one voice relates to the root.
struct Voicing {
    /// Frequency as a multiple of the root.
    ratio: f32,
    /// Multiplies `detune_cents`.
    detune: f32,
    mix: f32,
    /// -1 is left, 1 is right.
    pan: f32,
    /// Phase at the start of a press. Staggered so the voices do not start in step.
    start_phase: f32,
}

const VOICES: [Voicing; 5] = [
    Voicing {
        ratio: 1.0,
        detune: 0.0,
        mix: 1.0,
        pan: 0.0,
        start_phase: 0.0,
    },
    Voicing {
        ratio: 1.0,
        detune: -1.0,
        mix: 0.7,
        pan: -0.6,
        start_phase: 0.37,
    },
    Voicing {
        ratio: 1.0,
        detune: 1.0,
        mix: 0.7,
        pan: 0.6,
        start_phase: 0.71,
    },
    Voicing {
        ratio: 2.0,
        detune: 0.0,
        mix: 0.4,
        pan: -0.25,
        start_phase: 0.19,
    },
    Voicing {
        ratio: 8.0,
        detune: 0.0,
        mix: 0.12,
        pan: 0.25,
        start_phase: 0.53,
    },
];

/// Scales the voice sum so the default voicing stays in the limiter's linear half.
const SUM_GAIN: f32 = 0.25;

const PITCH_DRIFT_CENTS: f32 = 4.0;
const PITCH_DRIFT_HZ: f32 = 0.15;
const PAN_DRIFT: f32 = 0.2;
const PAN_DRIFT_HZ: f32 = 0.1;
const MAX_PAN: f32 = 0.9;
const CUTOFF_DRIFT_OCTAVES: f32 = 0.25;
const CUTOFF_DRIFT_HZ: f32 = 0.07;

/// Seeds of the drift walks: voice `i` takes `i` past the pitch and pan ones.
const PITCH_SEED: u32 = 0x100;
const PAN_SEED: u32 = 0x200;
const CUTOFF_SEED: u32 = 0x300;

const ROOT_SMOOTH_MS: f32 = 50.0;
/// Level, cutoff, resonance, detune, saw and sustain.
const SMOOTH_MS: f32 = 20.0;

/// Range the cutoff is held in after the drift: Hz, and a fraction of the sample rate.
const MIN_CUTOFF_HZ: f32 = 20.0;
const MAX_CUTOFF_FRACTION: f32 = 0.45;

/// Resonance 0 is a Q of `1/sqrt(2)` (no peak) and 1 is this, geometric between.
const MAX_Q: f32 = 8.0;

/// Largest phase step per sample; the polyBLEP correction needs less than half a cycle.
const MAX_PHASE_STEP: f32 = 0.49;

/// The end of an envelope ramp.
const FULL: u32 = 1 << 31;

/// Parameters for [`Drone`]. NaN becomes the table default and other values clamp to the table
/// range.
#[derive(Clone, Debug, PartialEq)]
pub struct DroneParams {
    pub root_hz: f32,
    pub level_db: f32,
    pub cutoff_hz: f32,
    pub resonance: f32,
    /// The drone sounds while this is true.
    pub gate: bool,
    /// Time from silence to full level.
    pub attack_ms: f32,
    /// Time from full level or `sustain` to silence. A release during the attack is over sooner.
    pub release_ms: f32,
    /// How far the two copies of the root sit either side of it.
    pub detune_cents: f32,
    /// How much of a saw's harmonics the voices have: 1 is a saw, 0 almost a sine.
    pub saw: f32,
    /// Time from full level to `sustain`, once the attack is over.
    pub decay_ms: f32,
    /// The level a held drone settles at, as a fraction of full level in linear amplitude.
    pub sustain: f32,
}

impl Default for DroneParams {
    fn default() -> Self {
        Self::from_values(core::array::from_fn(|i| DRONE_PARAMS[i].default))
    }
}

impl DroneParams {
    /// From real-unit values in table order.
    fn from_values(v: [f32; DRONE_KNOB_COUNT]) -> Self {
        Self {
            root_hz: v[ROOT],
            level_db: v[LEVEL],
            cutoff_hz: v[CUTOFF],
            resonance: v[RESONANCE],
            gate: v[GATE] >= 0.5,
            attack_ms: v[ATTACK],
            release_ms: v[RELEASE],
            detune_cents: v[DETUNE],
            saw: v[SAW],
            decay_ms: v[DECAY],
            sustain: v[SUSTAIN],
        }
    }
}

/// A positive value smoothed as its logarithm. `exp` runs only while it moves.
struct LogGlide {
    ln: Smoother,
    /// The smoothed logarithm `value` came from; NaN, equal to nothing, before the first.
    cached_ln: f32,
    value: f32,
}

impl LogGlide {
    fn new(time_ms: f32, sample_rate_hz: f32) -> Self {
        Self {
            ln: Smoother::new(0.0, time_ms, sample_rate_hz),
            cached_ln: f32::NAN,
            value: 1.0,
        }
    }

    #[inline]
    fn advance(&mut self) -> f32 {
        let l = self.ln.advance();
        if l != self.cached_ln {
            self.cached_ln = l;
            self.value = exp(l);
        }
        self.value
    }
}

struct Voice {
    /// Position in the cycle, `[0, 1)`.
    phase: f32,
    pitch_drift: RandomWalk,
    pan_drift: RandomWalk,
}

/// The residual that rounds off a saw's jump over the sample either side of it, for a phase `p`
/// and a phase step `dt` per sample.
#[inline]
fn poly_blep(p: f32, dt: f32) -> f32 {
    if p < dt {
        let t = p / dt - 1.0;
        -t * t
    } else if p > 1.0 - dt {
        let t = (p - 1.0) / dt + 1.0;
        t * t
    } else {
        0.0
    }
}

/// Scales the parabola `x * (1 - |x|)` so that its fundamental equals that of the saw `x`, which is
/// `2 / PI`.
const ROUND: f32 = PI * PI / 4.0;

/// One voice at phase `p` with a phase step of `dt` per sample: a saw with its harmonics scaled by
/// about `saw`.
///
/// The other part of the mix is two parabolas, a near-sine: its odd harmonics fall as the cube of
/// their number and it has no even ones. Every harmonic has the sign of the saw's, so no mix of the
/// two cancels one, as a triangle would the third. Its slope has no jump, so it needs no polyBLEP.
#[inline]
fn waveform(p: f32, dt: f32, saw: f32) -> f32 {
    let x = 2.0 * p - 1.0;
    let round = ROUND * x * (1.0 - x.abs());
    // In this form `saw` = 1 is the saw to the last bit.
    saw * (x - poly_blep(p, dt)) + (1.0 - saw) * round
}

/// The amplitude over a press: attack to full level, decay to the sustain level, release to silence.
///
/// It is the product of two smoothsteps, one of a ramp from silence to full level and one of a ramp
/// from full level down to `sustain`, so each has its own timing and neither can lift the other
/// above 1. The ramps are integers, 0 to [`FULL`], because the step of a long one is close to the
/// resolution of an `f32` near 1 and rounding would change its length.
struct Envelope {
    /// How far the attack has come. 0 is silence.
    position: u32,
    /// How far the decay has come.
    decayed: u32,
    decaying: bool,
    /// The gate at the last tick.
    held: bool,
    attack_step: u32,
    decay_step: u32,
    release_step: u32,
    sustain: Smoother,
}

impl Envelope {
    /// A silent envelope that has yet to be configured.
    fn new() -> Self {
        Self {
            position: 0,
            decayed: 0,
            decaying: false,
            held: false,
            attack_step: FULL,
            decay_step: FULL,
            release_step: FULL,
            sustain: Smoother::new(1.0, SMOOTH_MS, 48_000.0),
        }
    }

    /// Take the times and the sustain level from sanitised `params`.
    fn configure(&mut self, params: &DroneParams, sample_rate_hz: f32) {
        // Rounded up, so a ramp never takes longer than asked.
        let step = |ms: f32| {
            let samples = (ms * sample_rate_hz / 1000.0).max(1.0);
            ceilf(FULL as f32 / samples) as u32
        };
        self.attack_step = step(params.attack_ms);
        self.decay_step = step(params.decay_ms);
        self.release_step = step(params.release_ms);
        self.sustain.update_sample_rate(SMOOTH_MS, sample_rate_hz);
        self.sustain.set_target(params.sustain);
    }

    fn is_silent(&self) -> bool {
        self.position == 0
    }

    fn reset(&mut self) {
        self.position = 0;
    }

    /// The gain of the next sample, in `0..=1`.
    #[inline]
    fn tick(&mut self, gate: bool) -> f32 {
        if self.position == 0 {
            self.decayed = 0;
            self.decaying = false;
            self.sustain.snap();
        }
        if gate && !self.held {
            self.decaying = false;
        } else if gate && self.position == FULL && self.decayed == 0 {
            self.decaying = true;
        }
        self.held = gate;

        self.position = if gate {
            self.position.saturating_add(self.attack_step).min(FULL)
        } else {
            self.position.saturating_sub(self.release_step)
        };
        if self.decaying {
            // Through a release too: stopping here would bend the fall for nothing.
            self.decayed = self.decayed.saturating_add(self.decay_step).min(FULL);
        } else if gate {
            // An attack from part-way through a release takes back what had decayed.
            self.decayed = self.decayed.saturating_sub(self.attack_step);
        }

        let smoothstep = |ramp: u32| {
            let x = ramp as f32 / FULL as f32;
            x * x * (3.0 - 2.0 * x)
        };
        let dip = (1.0 - self.sustain.advance()) * smoothstep(self.decayed);
        smoothstep(self.position) * (1.0 - dip)
    }
}

/// The drone synth. See the module docs.
pub struct Drone {
    sample_rate_hz: f32,
    /// Sanitised params. The envelope's steps derive from these and the sample rate, so
    /// `set_params` and `set_sample_rate` commute.
    params: DroneParams,
    voices: [Voice; VOICES.len()],
    cutoff_drift: RandomWalk,
    root: LogGlide,
    /// Filter damping, `1 / Q`.
    damping: LogGlide,
    ln_cutoff: Smoother,
    detune: Smoother,
    saw: Smoother,
    /// Linear output level.
    level: Smoother,
    /// The two states of each channel's low-pass.
    filter: [[f32; 2]; 2],
    envelope: Envelope,
}

impl Default for Drone {
    fn default() -> Self {
        const FS: f32 = 48_000.0;
        let walk = |seed, rate_hz| RandomWalk::new(FS, seed, &RandomWalkParams { rate_hz });
        let mut d = Self {
            sample_rate_hz: FS,
            params: DroneParams::default(),
            voices: core::array::from_fn(|i| Voice {
                phase: 0.0,
                pitch_drift: walk(PITCH_SEED + i as u32, PITCH_DRIFT_HZ),
                pan_drift: walk(PAN_SEED + i as u32, PAN_DRIFT_HZ),
            }),
            cutoff_drift: walk(CUTOFF_SEED, CUTOFF_DRIFT_HZ),
            root: LogGlide::new(ROOT_SMOOTH_MS, FS),
            damping: LogGlide::new(SMOOTH_MS, FS),
            ln_cutoff: Smoother::new(0.0, SMOOTH_MS, FS),
            detune: Smoother::new(0.0, SMOOTH_MS, FS),
            saw: Smoother::new(0.0, SMOOTH_MS, FS),
            level: Smoother::new(0.0, SMOOTH_MS, FS),
            filter: [[0.0; 2]; 2],
            envelope: Envelope::new(),
        };
        d.set_params(&DroneParams::default());
        d.reset();
        d
    }
}

impl Drone {
    /// A silent drone at `sample_rate_hz` with `params` in force.
    pub fn new(sample_rate_hz: f32, params: &DroneParams) -> Self {
        let mut d = Self::default();
        d.set_sample_rate(sample_rate_hz);
        d.set_params(params);
        d.reset();
        d
    }

    /// Put everything a press starts from in place: settings at their targets, phases staggered,
    /// filter empty. The drift walks run on, so two presses do not sound identical.
    fn start(&mut self) {
        self.root.ln.snap();
        self.damping.ln.snap();
        self.ln_cutoff.snap();
        self.detune.snap();
        self.saw.snap();
        self.level.snap();
        self.filter = [[0.0; 2]; 2];
        for (voice, v) in self.voices.iter_mut().zip(&VOICES) {
            voice.phase = v.start_phase;
        }
    }

    /// Advance every voice and return the panned sum.
    #[inline]
    fn tick_voices(&mut self) -> Frame {
        const CENTS: f32 = LN_2 / 1200.0;
        let root_step = self.root.advance() / self.sample_rate_hz;
        let detune = self.detune.advance();
        let saw = self.saw.advance();
        let mut sum = [0.0f32; 2];
        for (voice, v) in self.voices.iter_mut().zip(&VOICES) {
            let cents = v.detune * detune + PITCH_DRIFT_CENTS * voice.pitch_drift.tick();
            // The first-order expansion of 2^(cents / 1200): within half a cent at 34 cents.
            let dt = (root_step * v.ratio * (1.0 + cents * CENTS)).min(MAX_PHASE_STEP);
            voice.phase += dt;
            if voice.phase >= 1.0 {
                voice.phase -= 1.0;
            }
            let y = v.mix * waveform(voice.phase, dt, saw);
            let pan = (v.pan + PAN_DRIFT * voice.pan_drift.tick()).clamp(-MAX_PAN, MAX_PAN);
            sum[0] += y * sqrtf(0.5 * (1.0 - pan));
            sum[1] += y * sqrtf(0.5 * (1.0 + pan));
        }
        sum
    }

    /// Low-pass both channels.
    #[inline]
    fn tick_filter(&mut self, input: Frame) -> Frame {
        let drift = CUTOFF_DRIFT_OCTAVES * LN_2 * self.cutoff_drift.tick();
        let cutoff = exp(self.ln_cutoff.advance() + drift)
            .max(MIN_CUTOFF_HZ)
            .min(MAX_CUTOFF_FRACTION * self.sample_rate_hz);
        let g = tanf(PI * cutoff / self.sample_rate_hz);
        let a1 = 1.0 / (1.0 + g * (g + self.damping.advance()));
        let a2 = g * a1;
        let a3 = g * a2;
        let mut out = [0.0f32; 2];
        for ((o, x), s) in out.iter_mut().zip(input).zip(&mut self.filter) {
            let v3 = x - s[1];
            let band = a1 * s[0] + a2 * v3;
            let low = s[1] + a2 * s[0] + a3 * v3;
            s[0] = sanitize(2.0 * band - s[0]);
            s[1] = sanitize(2.0 * low - s[1]);
            *o = low;
        }
        out
    }
}

impl Processor for Drone {
    type Params = DroneParams;

    fn set_sample_rate(&mut self, hz: f32) {
        if !(hz.is_finite() && hz > 0.0) {
            return;
        }
        self.sample_rate_hz = hz;
        for v in &mut self.voices {
            v.pitch_drift.set_sample_rate(hz);
            v.pan_drift.set_sample_rate(hz);
        }
        self.cutoff_drift.set_sample_rate(hz);
        self.root.ln.update_sample_rate(ROOT_SMOOTH_MS, hz);
        self.damping.ln.update_sample_rate(SMOOTH_MS, hz);
        for s in [
            &mut self.ln_cutoff,
            &mut self.detune,
            &mut self.saw,
            &mut self.level,
        ] {
            s.update_sample_rate(SMOOTH_MS, hz);
        }
        self.envelope.configure(&self.params, hz);
    }

    fn set_params(&mut self, params: &Self::Params) {
        let p = DroneParams {
            root_hz: clean(params.root_hz, &DRONE_PARAMS[ROOT]),
            level_db: clean(params.level_db, &DRONE_PARAMS[LEVEL]),
            cutoff_hz: clean(params.cutoff_hz, &DRONE_PARAMS[CUTOFF]),
            resonance: clean(params.resonance, &DRONE_PARAMS[RESONANCE]),
            gate: params.gate,
            attack_ms: clean(params.attack_ms, &DRONE_PARAMS[ATTACK]),
            release_ms: clean(params.release_ms, &DRONE_PARAMS[RELEASE]),
            detune_cents: clean(params.detune_cents, &DRONE_PARAMS[DETUNE]),
            saw: clean(params.saw, &DRONE_PARAMS[SAW]),
            decay_ms: clean(params.decay_ms, &DRONE_PARAMS[DECAY]),
            sustain: clean(params.sustain, &DRONE_PARAMS[SUSTAIN]),
        };
        self.root.ln.set_target(ln(p.root_hz));
        self.level.set_target(powf(10.0, p.level_db / 20.0));
        self.ln_cutoff.set_target(ln(p.cutoff_hz));
        // ln(1/Q), linear in resonance from Q = 1/sqrt(2) to MAX_Q.
        let ln_damping = ln(SQRT_2) - p.resonance * ln(MAX_Q * SQRT_2);
        self.damping.ln.set_target(ln_damping);
        self.detune.set_target(p.detune_cents);
        self.saw.set_target(p.saw);
        self.params = p;
        self.envelope.configure(&self.params, self.sample_rate_hz);
    }

    /// The next frame of the drone. The input is ignored.
    fn tick(&mut self, _input: Frame) -> Frame {
        if self.envelope.is_silent() {
            if !self.params.gate {
                return [0.0, 0.0];
            }
            self.start();
        }
        let gain = self.envelope.tick(self.params.gate) * self.level.advance();
        let sum = self.tick_voices();
        self.tick_filter(sum.map(|s| SUM_GAIN * s))
            .map(|s| gain * soft_limit(s, 1.0))
    }

    /// Silence, with the drift walks back at the start of their sequences. The params are kept: if
    /// the gate is on, the next tick starts a new press.
    fn reset(&mut self) {
        self.envelope.reset();
        for v in &mut self.voices {
            v.pitch_drift.reset();
            v.pan_drift.reset();
        }
        self.cutoff_drift.reset();
        self.start();
    }
}

/// Control surface of the drone. Each entry is a normalised position in `[0, 1]`, mapped through
/// [`DRONE_PARAMS`]; out-of-range positions clamp and NaN falls back to the default.
#[derive(Clone, Debug, PartialEq)]
pub struct DroneControls {
    pub positions: [f32; DRONE_KNOB_COUNT],
}

impl Default for DroneControls {
    fn default() -> Self {
        Self {
            positions: core::array::from_fn(|i| {
                DRONE_PARAMS[i].to_normalised(DRONE_PARAMS[i].default)
            }),
        }
    }
}

/// Whether the control at `index` has no values between its settings: only the gate.
#[cfg(feature = "std")]
pub(crate) fn is_discrete(index: usize) -> bool {
    index == GATE
}

impl DroneControls {
    /// The drone parameters these controls ask for. A control at its default position gives the
    /// table default exactly, not a log taper's round trip of it.
    pub fn params(&self) -> DroneParams {
        DroneParams::from_values(core::array::from_fn(|i| {
            let (spec, position) = (&DRONE_PARAMS[i], self.positions[i]);
            if position.is_nan() || position == spec.to_normalised(spec.default) {
                spec.default
            } else {
                spec.from_normalised(position)
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const FS: f32 = 48_000.0;

    /// Held, at full level almost at once.
    fn held() -> DroneParams {
        DroneParams {
            gate: true,
            attack_ms: 10.0,
            release_ms: 10.0,
            ..DroneParams::default()
        }
    }

    fn run(d: &mut Drone, n: usize) -> Vec<Frame> {
        (0..n).map(|_| d.tick([0.0, 0.0])).collect()
    }

    fn peak(y: &[Frame]) -> f32 {
        y.iter().flatten().fold(0.0, |m, v| m.max(v.abs()))
    }

    /// Average frequency of each voice over `seconds`, from its phase wraps.
    fn voice_hz(fs: f32, params: &DroneParams, seconds: f32) -> [f32; VOICES.len()] {
        let mut d = Drone::new(fs, params);
        let n = (fs * seconds) as usize;
        let mut cycles = [0.0f32; VOICES.len()];
        d.tick([0.0; 2]);
        let first: [f32; VOICES.len()] = core::array::from_fn(|i| d.voices[i].phase);
        for _ in 0..n {
            let before: [f32; VOICES.len()] = core::array::from_fn(|i| d.voices[i].phase);
            d.tick([0.0; 2]);
            for i in 0..VOICES.len() {
                if d.voices[i].phase < before[i] {
                    cycles[i] += 1.0;
                }
            }
        }
        core::array::from_fn(|i| (cycles[i] + d.voices[i].phase - first[i]) * fs / n as f32)
    }

    fn cents(a: f32, b: f32) -> f32 {
        1200.0 * (a / b).log2()
    }

    #[test]
    fn voices_sit_at_the_root_its_detuned_copies_and_the_octaves() {
        for fs in [44_100.0, 48_000.0, 96_000.0] {
            for root_hz in [55.0, 220.0] {
                let p = DroneParams {
                    root_hz,
                    detune_cents: 7.0,
                    ..held()
                };
                let hz = voice_hz(fs, &p, 10.0);
                for (hz, (ratio, offset)) in
                    hz.iter()
                        .zip([(1.0, 0.0), (1.0, -7.0), (1.0, 7.0), (2.0, 0.0), (8.0, 0.0)])
                {
                    let error = cents(*hz, root_hz * ratio) - offset;
                    assert!(
                        error.abs() <= PITCH_DRIFT_CENTS + 0.2,
                        "{fs} {root_hz} x{ratio}: {error}"
                    );
                }
            }
        }
    }

    #[test]
    fn detune_sets_the_spread_of_the_pair() {
        let spread = |detune_cents| {
            let p = DroneParams {
                detune_cents,
                root_hz: 440.0,
                ..held()
            };
            let hz = voice_hz(FS, &p, 60.0);
            cents(hz[2], hz[1])
        };
        // The drift does not depend on the detune, so it cancels out of the difference.
        let base = spread(0.0);
        assert!(base.abs() < PITCH_DRIFT_CENTS, "{base}");
        for detune in [7.0, 20.0] {
            let added = spread(detune) - base;
            assert!((added - 2.0 * detune).abs() < 0.5, "{detune}: {added}");
        }
    }

    /// Mean power at `hz` over Hann windows of 0.1 s, both channels.
    fn power(y: &[Frame], hz: f32) -> f32 {
        const LEN: usize = 4800;
        let mut total = 0.0;
        let mut windows = 0;
        for w in y.chunks_exact(LEN) {
            for c in 0..2 {
                let (mut re, mut im) = (0.0f64, 0.0f64);
                for (n, f) in w.iter().enumerate() {
                    let hann = 0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / LEN as f64).cos();
                    let a = std::f64::consts::TAU * f64::from(hz) * n as f64 / f64::from(FS);
                    re += hann * f64::from(f[c]) * a.cos();
                    im += hann * f64::from(f[c]) * a.sin();
                }
                total += (re * re + im * im) as f32;
            }
            windows += 1;
        }
        total / windows as f32
    }

    #[test]
    fn energy_is_at_the_root_and_octaves_and_not_between_harmonics() {
        let p = DroneParams {
            cutoff_hz: 12_000.0,
            resonance: 0.0,
            saw: 1.0,
            ..held()
        };
        let y = run(&mut Drone::new(FS, &p), 10 * FS as usize);
        let at = |multiple: f32| power(&y[4800..], 110.0 * multiple);
        for (tone, gap) in [(1.0, 1.5), (2.0, 2.5), (8.0, 8.5)] {
            let ratio = at(tone) / at(gap);
            assert!(ratio > 1000.0, "x{tone} over x{gap}: {ratio}");
        }
        // The root's own eighth harmonic falls between its seventh and ninth, so standing above
        // both is the voice three octaves up.
        assert!(at(8.0) > 1.2 * at(7.0), "{} {}", at(8.0), at(7.0));
        assert!(at(8.0) > 1.2 * at(9.0));
    }

    #[test]
    fn a_full_saw_is_the_band_limited_saw() {
        for dt in [0.001, 0.02, 0.3] {
            for i in 0..1000 {
                let p = i as f32 / 1000.0;
                assert_eq!(waveform(p, dt, 1.0), 2.0 * p - 1.0 - poly_blep(p, dt));
            }
        }
    }

    #[test]
    fn less_saw_lowers_the_harmonics_and_not_the_fundamental() {
        // 100 whole cycles, so the harmonics are orthogonal.
        const PERIOD: usize = 480;
        let harmonic_db = |saw: f32, n: usize| {
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for i in 0..100 * PERIOD {
                let p = (i % PERIOD) as f32 / PERIOD as f32;
                let y = f64::from(waveform(p, 1.0 / PERIOD as f32, saw));
                let a = std::f64::consts::TAU * (n * i % PERIOD) as f64 / PERIOD as f64;
                re += y * a.cos();
                im += y * a.sin();
            }
            10.0 * (re * re + im * im).log10()
        };
        let full = harmonic_db(1.0, 1);
        let mut last = [f64::INFINITY; 2];
        for saw in [1.0, 0.6, 0.35, 0.1, 0.0] {
            let fundamental = harmonic_db(saw, 1);
            assert!((fundamental - full).abs() < 0.5, "{saw}: {fundamental}");
            let above = [2, 3].map(|n| harmonic_db(saw, n) - fundamental);
            println!("saw {saw}: 2nd and 3rd {above:.1?} dB");
            for (now, before) in above.iter().zip(last) {
                assert!(*now < before - 2.0, "{saw}: {above:?} after {last:?}");
            }
            last = above;
        }
    }

    #[test]
    fn a_lower_cutoff_darkens_and_resonance_lifts_the_cutoff() {
        let render = |cutoff_hz, resonance| {
            let p = DroneParams {
                cutoff_hz,
                resonance,
                ..held()
            };
            run(&mut Drone::new(FS, &p), 3 * FS as usize)
        };
        let (open, shut) = (render(8000.0, 0.0), render(200.0, 0.0));
        assert!(power(&shut, 1760.0) < 0.01 * power(&open, 1760.0));
        let (flat, peaked) = (render(880.0, 0.0), render(880.0, 1.0));
        assert!(power(&peaked, 880.0) > 10.0 * power(&flat, 880.0));
    }

    #[test]
    fn the_default_is_almost_a_sine_and_swells_quickly_to_a_level_it_holds() {
        let p = DroneParams::default();
        assert_eq!((p.saw, p.attack_ms, p.sustain), (0.1, 400.0, 1.0));
    }

    #[test]
    fn channels_differ() {
        let y = run(&mut Drone::new(FS, &held()), 48_000);
        let side: Vec<Frame> = y.iter().map(|f| [f[0] - f[1]; 2]).collect();
        assert!(peak(&side) > 0.1 * peak(&y), "{} {}", peak(&side), peak(&y));
    }

    #[test]
    fn default_voicing_stays_in_the_limiters_linear_half() {
        let p = DroneParams {
            level_db: 0.0,
            ..held()
        };
        let y = run(&mut Drone::new(FS, &p), 60 * FS as usize);
        assert!((0.3..0.5).contains(&peak(&y)), "{}", peak(&y));
    }

    fn envelope(fs: f32, params: &DroneParams) -> Envelope {
        let mut e = Envelope::new();
        e.configure(params, fs);
        e
    }

    /// The gains of `n` ticks at `gate`.
    fn gains(e: &mut Envelope, gate: bool, n: usize) -> Vec<f32> {
        (0..n).map(|_| e.tick(gate)).collect()
    }

    /// Ticks at `gate` until the gain is within a millionth of `level`, which it must reach.
    fn ticks_to(e: &mut Envelope, gate: bool, level: f32) -> i64 {
        let n = (0..10_000_000).find(|_| (e.tick(gate) - level).abs() < 1e-6);
        n.expect("the level is never reached") + 1
    }

    #[test]
    fn each_stage_takes_its_time() {
        for fs in [44_100.0, 48_000.0, 96_000.0] {
            for ms in [10.0f32, 1500.0, 10_000.0] {
                let p = DroneParams {
                    attack_ms: ms,
                    decay_ms: ms,
                    release_ms: ms,
                    sustain: 0.4,
                    ..held()
                };
                let n = (ms * fs / 1000.0) as i64;
                // Rounding the step up shortens a ramp by at most a thousandth. Close to its end a
                // smoothstep is within the millionth, which is another thousandth.
                let near = |t: i64| t <= n + 2 && t >= n - n / 500 - 1;
                let mut e = envelope(fs, &p);
                let up = ticks_to(&mut e, true, 1.0);
                assert!(near(up), "attack {fs} {ms}: {up} of {n}");
                let down = ticks_to(&mut e, true, 0.4);
                assert!(near(down), "decay {fs} {ms}: {down} of {n}");
                // It stays there.
                for g in gains(&mut e, true, 1000) {
                    assert!((g - 0.4).abs() < 2e-6, "{g}");
                }
                let off = ticks_to(&mut e, false, 0.0);
                assert!(near(off), "release {fs} {ms}: {off} of {n}");
            }
        }
    }

    #[test]
    fn a_release_from_any_stage_only_falls_and_ends_in_exact_silence() {
        let p = DroneParams {
            attack_ms: 100.0,
            decay_ms: 100.0,
            release_ms: 50.0,
            sustain: 0.3,
            ..held()
        };
        // Mid-attack, mid-decay and from sustain.
        for ticks in [2400, 7200, 12_000] {
            let mut e = envelope(FS, &p);
            gains(&mut e, true, ticks);
            let fall = gains(&mut e, false, 2402);
            assert!(fall.windows(2).all(|w| w[1] <= w[0]), "{ticks}");
            assert!(fall[1000] > 0.0, "{ticks}");
            assert_eq!(fall[2401], 0.0, "{ticks}");
        }
    }

    #[test]
    fn a_press_during_a_release_rises_to_full_within_the_attack_and_decays_again() {
        let p = DroneParams {
            attack_ms: 100.0,
            decay_ms: 100.0,
            release_ms: 50.0,
            sustain: 0.3,
            ..held()
        };
        // Released mid-attack, mid-decay and from sustain, for a while and for a moment.
        for ticks in [2400, 7200, 12_000] {
            for released in [1, 1200, 2300] {
                let mut e = envelope(FS, &p);
                gains(&mut e, true, ticks);
                let from = *gains(&mut e, false, released).last().unwrap();
                let rise = gains(&mut e, true, 14_400);
                let full = rise.iter().position(|g| *g == 1.0).unwrap();
                assert!(full <= 4800, "{ticks} {released}: {full}");
                assert!(rise[0] >= from && rise[..=full].windows(2).all(|w| w[1] >= w[0]));
                assert!((rise[14_399] - 0.3).abs() < 1e-6, "{}", rise[14_399]);
            }
        }
    }

    #[test]
    fn at_full_sustain_the_decay_is_not_heard() {
        let render = |decay_ms| {
            let p = DroneParams { decay_ms, ..held() };
            run(&mut Drone::new(FS, &p), 10_000)
        };
        assert_eq!(render(10.0), render(10_000.0));
    }

    fn arb_time() -> impl Strategy<Value = f32> {
        prop_oneof![Just(10.0f32), Just(10_000.0), 10.0f32..200.0]
    }

    fn arb_envelope() -> impl Strategy<Value = DroneParams> {
        let sustain = prop_oneof![Just(0.0f32), Just(1.0), 0.0f32..=1.0];
        (arb_time(), arb_time(), arb_time(), sustain).prop_map(
            |(attack_ms, decay_ms, release_ms, sustain)| DroneParams {
                attack_ms,
                decay_ms,
                release_ms,
                sustain,
                ..DroneParams::default()
            },
        )
    }

    proptest! {
        /// Whatever the settings and wherever the gate flips, the gain has no jump. A smoothstep is
        /// at most 1.5 times as steep as its ramp.
        #[test]
        fn the_envelope_never_jumps(
            steps in prop::collection::vec((arb_envelope(), any::<bool>(), 1usize..8000), 1..20),
        ) {
            let mut e = Envelope::new();
            // Glides as the envelope's own does.
            let mut sustain = Smoother::new(1.0, SMOOTH_MS, FS);
            let mut level = 1.0f32;
            let mut last = 0.0f32;
            for (p, gate, ticks) in steps {
                e.configure(&p, FS);
                sustain.set_target(p.sustain);
                let rate = |ms: f32| 1000.0 / (ms * FS);
                // Up, or down; the decay runs beside either and is taken back at the attack's rate.
                let position = rate(if gate { p.attack_ms } else { p.release_ms });
                let decay = rate(p.decay_ms).max(rate(p.attack_ms));
                for n in 0..ticks {
                    if e.is_silent() {
                        sustain.snap();
                        level = p.sustain;
                    }
                    let g = e.tick(gate);
                    prop_assert!((0.0..=1.0).contains(&g), "{}", g);
                    let moved = sustain.advance();
                    let glide = (moved - level).abs();
                    level = moved;
                    let allowed = 1.5 * (position + decay) + glide + 1e-6;
                    prop_assert!((g - last).abs() <= allowed, "{} to {} at {}", last, g, n);
                    last = g;
                }
            }
        }
    }

    #[test]
    fn a_press_from_silence_starts_at_the_new_settings_and_one_in_a_fade_glides() {
        let root_after_press = |fade_first: usize| {
            let mut d = Drone::new(FS, &held());
            run(&mut d, 4800);
            d.set_params(&DroneParams {
                gate: false,
                ..held()
            });
            run(&mut d, fade_first);
            d.set_params(&DroneParams {
                root_hz: 220.0,
                ..held()
            });
            d.tick([0.0; 2]);
            d.root.value
        };
        assert!((root_after_press(4800) - 220.0).abs() < 0.01);
        assert!((root_after_press(100) - 110.0).abs() < 1.0);
    }

    #[test]
    fn output_does_not_depend_on_the_input() {
        let (mut a, mut b) = (Drone::new(FS, &held()), Drone::new(FS, &held()));
        for n in 0..5000 {
            assert_eq!(a.tick([0.0; 2]), b.tick([(n % 7) as f32, f32::NAN]));
        }
    }

    #[test]
    fn params_and_sample_rate_commute() {
        let p = DroneParams {
            root_hz: 82.0,
            cutoff_hz: 5000.0,
            ..held()
        };
        let (mut a, mut b) = (Drone::default(), Drone::default());
        a.set_params(&p);
        a.set_sample_rate(8000.0);
        b.set_sample_rate(8000.0);
        b.set_params(&p);
        assert_eq!(run(&mut a, 8000), run(&mut b, 8000));
    }

    #[test]
    fn odd_sample_rates_stay_finite_and_bad_ones_are_ignored() {
        for fs in [1.0, 50.0, 4000.0, 768_000.0] {
            let p = DroneParams {
                root_hz: 440.0,
                resonance: 1.0,
                cutoff_hz: 12_000.0,
                level_db: 0.0,
                ..held()
            };
            let y = run(&mut Drone::new(fs, &p), 20_000);
            assert!(y.iter().flatten().all(|v| v.is_finite() && v.abs() <= 1.0));
        }
        let (mut a, mut b) = (Drone::new(FS, &held()), Drone::new(FS, &held()));
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            a.set_sample_rate(bad);
        }
        assert_eq!(run(&mut a, 1000), run(&mut b, 1000));
    }

    #[test]
    fn default_controls_give_the_default_params_and_nan_does_too() {
        assert_eq!(DroneControls::default().params(), DroneParams::default());
        let nan = DroneControls {
            positions: [f32::NAN; DRONE_KNOB_COUNT],
        };
        assert_eq!(nan.params(), DroneParams::default());
    }
}
