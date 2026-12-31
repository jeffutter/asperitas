//! A plate reverb, to join the pad and the echoes into one space.
//!
//! This is the plate of J. Dattorro, "Effect Design, Part 1" (J. Audio Eng. Soc., 1997): four
//! all-pass diffusers into a tank of two halves that feed each other, each an all-pass, a delay, a
//! damping low-pass, another all-pass and another delay. The first all-pass of each half moves
//! slowly, which keeps the tail from ringing at fixed pitches. Left and right are different sums of
//! taps from inside the tank. The lengths and taps are the paper's, scaled from its sample rate; the
//! movement is a random walk instead of its sine.
//!
//! [`Reverb::wet`] returns the reverberation alone.
//!
//! The plate runs at half the sample rate, on the mean of each pair of samples, and its output is
//! interpolated back. That halves what it costs and the room it takes. The tail is darkened far
//! below the half rate's limit anyway.
//!
//! # Guarantees
//!
//! - **Bounded.** Each output is saturated to within 1.
//! - **Ending.** Below 1e-6 the lines hold silence, so a tail ends and is then exactly zero.
//! - As in every processor here, a non-finite sample counts as silence.
//!
//! # The buffer
//!
//! A buffer of [`REVERB_BUFFER_SAMPLES`] holds the plate at 48 kHz. In a shorter one, or at a higher
//! rate, the lengths shrink to fit: a smaller plate. The contents need no initialising.

use core::borrow::BorrowMut;

use crate::echo::{one_pole, saturate};
use crate::param::{ParamSpec, Taper};
use crate::processor::Frame;
use crate::random_walk::{RandomWalk, RandomWalkParams};
use crate::smooth::{clean, sanitize, Smoother};

/// Buffer length for the plate at 48 kHz.
pub const REVERB_BUFFER_SAMPLES: usize = 32_768;

/// Number of controls in [`REVERB_PARAMS`].
pub const REVERB_KNOB_COUNT: usize = 2;

/// Parameter table for [`Reverb`]; the only source of its ranges, tapers and defaults.
pub const REVERB_PARAMS: [ParamSpec; REVERB_KNOB_COUNT] = [
    ParamSpec {
        name: "reverb_mix",
        unit: "",
        min: 0.0,
        max: 1.0,
        taper: Taper::Linear,
        default: 0.5,
    },
    ParamSpec {
        name: "reverb_decay",
        unit: "",
        min: 0.0,
        max: 0.95,
        taper: Taper::Linear,
        default: 0.75,
    },
];

const MIX: usize = 0;
const DECAY: usize = 1;

const SMOOTH_MS: f32 = 10.0;
/// The sample rate the paper gives its lengths at.
const PAPER_HZ: f32 = 29_761.0;

/// The four input diffusers, then for each half of the tank: moving all-pass, delay, all-pass,
/// delay. In samples at [`PAPER_HZ`].
const LENGTHS: [usize; LINES] = [
    142, 107, 379, 277, 672, 4453, 1800, 3720, 908, 4217, 2656, 3163,
];
const LINES: usize = 12;
/// The first line of each half of the tank.
const HALVES: [usize; 2] = [4, 8];
const INPUT_GAINS: [f32; 4] = [0.75, 0.75, 0.625, 0.625];
const MOVING_GAIN: f32 = -0.7;

/// The moving all-passes go this far either way, in samples at [`PAPER_HZ`].
const EXCURSION: f32 = 16.0;
const MOVE_HZ: f32 = 1.0;
const MOVE_SEED: u32 = 0x420;

/// Corner of the low-pass in each half, which darkens the tail as it decays.
const DAMPING_HZ: f32 = 4000.0;

/// Below this a line holds silence.
const FLOOR: f32 = 1e-6;
const OUTPUT_GAIN: f32 = 0.6;

/// Where each output listens: line, position in samples at [`PAPER_HZ`], and sign.
const TAPS: [[(usize, usize, f32); 7]; 2] = [
    [
        (9, 266, 1.0),
        (9, 2974, 1.0),
        (10, 1913, -1.0),
        (11, 1996, 1.0),
        (5, 1990, -1.0),
        (6, 187, -1.0),
        (7, 1066, -1.0),
    ],
    [
        (5, 353, 1.0),
        (5, 3627, 1.0),
        (6, 1228, -1.0),
        (7, 2673, 1.0),
        (9, 2111, -1.0),
        (10, 335, -1.0),
        (11, 121, -1.0),
    ],
];

/// Control surface of the reverb: normalised positions in the order of [`REVERB_PARAMS`];
/// out-of-range positions clamp and NaN falls back to the default.
#[derive(Clone, Debug, PartialEq)]
pub struct ReverbControls {
    pub positions: [f32; REVERB_KNOB_COUNT],
}

impl Default for ReverbControls {
    fn default() -> Self {
        Self {
            positions: core::array::from_fn(|i| {
                REVERB_PARAMS[i].to_normalised(REVERB_PARAMS[i].default)
            }),
        }
    }
}

impl ReverbControls {
    fn value(&self, index: usize) -> f32 {
        let spec = &REVERB_PARAMS[index];
        clean(spec.from_normalised(self.positions[index]), spec)
    }
}

/// A delay line in the caller's buffer.
#[derive(Clone, Copy, Default)]
struct Line {
    start: usize,
    /// Samples of delay it is used for.
    delay: usize,
    /// Samples it holds: the delay, and room for it to move.
    size: usize,
    next: usize,
    /// Whether it has been written all the way round since the last reset.
    filled: bool,
}

impl Line {
    /// The sample pushed `ago` pushes ago, from 1, the newest, to `size`.
    #[inline]
    fn at(&self, buffer: &[f32], ago: usize) -> f32 {
        let ago = ago.clamp(1, self.size);
        if ago <= self.next {
            buffer[self.start + self.next - ago]
        } else if self.filled {
            buffer[self.start + self.next + self.size - ago]
        } else {
            0.0
        }
    }

    #[inline]
    fn push(&mut self, buffer: &mut [f32], x: f32) {
        let x = sanitize(x);
        buffer[self.start + self.next] = if x.abs() < FLOOR { 0.0 } else { x };
        self.next += 1;
        if self.next == self.size {
            self.next = 0;
            self.filled = true;
        }
    }

    /// `x` delayed by the line.
    #[inline]
    fn delayed(&mut self, buffer: &mut [f32], x: f32) -> f32 {
        let y = self.at(buffer, self.delay);
        self.push(buffer, x);
        y
    }

    /// `x` through an all-pass of gain `g` around a delay of `delay` samples.
    #[inline]
    fn all_pass(&mut self, buffer: &mut [f32], x: f32, g: f32, delay: f32) -> f32 {
        let whole = delay as usize;
        let newer = self.at(buffer, whole);
        let d = newer + (delay - whole as f32) * (self.at(buffer, whole + 1) - newer);
        let v = x - g * d;
        self.push(buffer, v);
        d + g * v
    }
}

/// The plate reverb. See the module docs.
pub struct Reverb<B: BorrowMut<[f32]>> {
    buffer: B,
    lines: [Line; LINES],
    /// Whether every line got room in the buffer.
    complete: bool,
    /// Where each output listens, in samples back.
    taps: [[usize; 7]; 2],
    /// The rate the plate runs at, half the sample rate.
    plate_hz: f32,
    /// The first sample of a pair, waiting for the second.
    held: Option<f32>,
    /// What the plate put out for the last pair.
    latest: Frame,
    controls: ReverbControls,
    mix: Smoother,
    decay: Smoother,
    moves: [RandomWalk; 2],
    excursion: f32,
    damping_alpha: f32,
    damped: [f32; 2],
    /// What each half last put out, for the other one.
    out: [f32; 2],
}

impl<B: BorrowMut<[f32]>> Reverb<B> {
    /// A reverb that has heard nothing. `buffer` may hold anything.
    pub fn new(sample_rate_hz: f32, buffer: B, controls: &ReverbControls) -> Self {
        let mut reverb = Self {
            buffer,
            lines: [Line::default(); LINES],
            complete: false,
            taps: [[1; 7]; 2],
            plate_hz: 24_000.0,
            held: None,
            latest: [0.0; 2],
            controls: controls.clone(),
            mix: Smoother::new(0.0, SMOOTH_MS, 48_000.0),
            decay: Smoother::new(0.0, SMOOTH_MS, 48_000.0),
            moves: core::array::from_fn(|i| {
                RandomWalk::new(
                    48_000.0,
                    MOVE_SEED + i as u32,
                    &RandomWalkParams { rate_hz: MOVE_HZ },
                )
            }),
            excursion: 0.0,
            damping_alpha: 0.0,
            damped: [0.0; 2],
            out: [0.0; 2],
        };
        // A bad rate is ignored, so the default one has to be in force first.
        reverb.set_sample_rate(48_000.0);
        reverb.set_sample_rate(sample_rate_hz);
        reverb
    }

    /// Retarget to a new sample rate, forgetting what was heard. A rate that is not positive and
    /// finite is ignored.
    pub fn set_sample_rate(&mut self, hz: f32) {
        if !(hz.is_finite() && hz > 0.0) {
            return;
        }
        let plate_hz = 0.5 * hz;
        self.plate_hz = plate_hz;
        self.mix.update_sample_rate(SMOOTH_MS, hz);
        self.decay.update_sample_rate(SMOOTH_MS, plate_hz);
        for walk in &mut self.moves {
            walk.set_sample_rate(plate_hz);
        }
        self.damping_alpha = one_pole(DAMPING_HZ, plate_hz);
        self.reset();
    }

    /// Set the controls. Controls equal to the ones in force do nothing.
    pub fn set_params(&mut self, controls: &ReverbControls) {
        if *controls != self.controls {
            self.controls = controls.clone();
            self.update_targets();
        }
    }

    fn update_targets(&mut self) {
        self.mix.set_target(self.controls.value(MIX));
        self.decay.set_target(self.controls.value(DECAY));
    }

    /// Silence. The controls are kept, and the buffer is not touched.
    pub fn reset(&mut self) {
        self.lay_out();
        self.update_targets();
        self.mix.snap();
        self.decay.snap();
        for walk in &mut self.moves {
            walk.reset();
        }
        self.damped = [0.0; 2];
        self.out = [0.0; 2];
        self.held = None;
        self.latest = [0.0; 2];
    }

    /// Cut the buffer into the lines, shrinking them all alike if it is too short.
    fn lay_out(&mut self) {
        let len = self.buffer.borrow().len();
        let mut scale = (self.plate_hz / PAPER_HZ).min(1e6);
        let total = LENGTHS.iter().sum::<usize>() as f32 + 4.0 * EXCURSION;
        // Two samples per line are lost to rounding and interpolation.
        scale = scale.min(len.saturating_sub(3 * LINES) as f32 / total);
        self.excursion = EXCURSION * scale;
        let mut start = 0;
        for (i, (line, &length)) in self.lines.iter_mut().zip(&LENGTHS).enumerate() {
            let delay = ((length as f32 * scale) as usize).max(1);
            let room = if HALVES.contains(&i) {
                2.0 * self.excursion
            } else {
                0.0
            };
            let size = delay + room as usize + 2;
            // A buffer too short even for this leaves no reverb.
            let size = if start + size <= len { size } else { 0 };
            *line = Line {
                start,
                delay,
                size,
                next: 0,
                filled: false,
            };
            start += size;
        }
        self.complete = self.lines.iter().all(|line| line.size != 0);
        for (taps, spec) in self.taps.iter_mut().zip(&TAPS) {
            for (tap, &(_, at, _)) in taps.iter_mut().zip(spec) {
                *tap = ((at as f32 * scale) as usize).max(1);
            }
        }
    }

    /// The reverberation of `input`, taken in mono, at `reverb_mix`.
    #[inline]
    pub fn wet(&mut self, input: Frame) -> Frame {
        if !self.complete {
            return [0.0; 2];
        }
        let [left, right] = input.map(|v| sanitize(v).clamp(-16.0, 16.0));
        let x = 0.5 * (left + right);
        let newest = self.latest;
        let out = match self.held.take() {
            None => {
                self.held = Some(x);
                newest
            }
            Some(first) => {
                let next = self.plate(0.5 * (first + x));
                self.latest = next;
                core::array::from_fn(|c| 0.5 * (newest[c] + next[c]))
            }
        };
        let mix = self.mix.advance();
        out.map(|v| mix * v)
    }

    /// One sample of the plate, at its own rate.
    #[inline]
    fn plate(&mut self, input: f32) -> Frame {
        let decay = self.decay.advance();
        let diffusion = (decay + 0.15).clamp(0.25, 0.5);
        let buffer = self.buffer.borrow_mut();

        let mut x = input;
        for (line, g) in self.lines.iter_mut().zip(INPUT_GAINS) {
            x = line.all_pass(buffer, x, g, line.delay as f32);
        }

        let feeds = [self.out[1], self.out[0]];
        for (side, &first) in HALVES.iter().enumerate() {
            let half = &mut self.lines[first..first + 4];
            let delay = half[0].delay as f32 + (1.0 + self.moves[side].tick()) * self.excursion;
            let v = half[0].all_pass(buffer, x + decay * feeds[side], MOVING_GAIN, delay);
            let v = half[1].delayed(buffer, v);
            let damped = &mut self.damped[side];
            *damped = sanitize(*damped + self.damping_alpha * (v - *damped));
            if damped.abs() < FLOOR {
                *damped = 0.0;
            }
            let delay = half[2].delay as f32;
            let v = half[2].all_pass(buffer, decay * *damped, diffusion, delay);
            self.out[side] = half[3].delayed(buffer, v);
        }

        core::array::from_fn(|channel| {
            let sum: f32 = TAPS[channel]
                .iter()
                .zip(&self.taps[channel])
                .map(|(&(line, _, sign), &ago)| sign * self.lines[line].at(buffer, ago))
                .sum();
            saturate(OUTPUT_GAIN * sum)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f32 = 48_000.0;

    fn controls(mix: f32, decay: f32) -> ReverbControls {
        ReverbControls {
            positions: [
                REVERB_PARAMS[MIX].to_normalised(mix),
                REVERB_PARAMS[DECAY].to_normalised(decay),
            ],
        }
    }

    /// Peak per second of the response to a 10 ms burst, over `seconds`.
    fn tail(reverb: &mut Reverb<Vec<f32>>, seconds: usize) -> Vec<f32> {
        let mut peaks = vec![0.0f32; seconds];
        for n in 0..seconds * 48_000 {
            let x = if n < 480 {
                0.5 * libm::sinf(n as f32 * 0.05)
            } else {
                0.0
            };
            let y = reverb.wet([x; 2]);
            peaks[n / 48_000] = peaks[n / 48_000].max(y[0].abs()).max(y[1].abs());
        }
        peaks
    }

    #[test]
    fn a_burst_rings_on_dies_away_and_ends_in_exact_silence() {
        let buffer = vec![f32::NAN; REVERB_BUFFER_SAMPLES];
        let mut reverb = Reverb::new(FS, buffer, &controls(1.0, 0.75));
        let peaks = tail(&mut reverb, 30);
        assert!(peaks[0] > 0.02 && peaks[2] > 1e-3, "{peaks:?}");
        assert!(peaks[5] < 0.3 * peaks[0], "{peaks:?}");
        assert_eq!(peaks[29], 0.0, "{peaks:?}");
    }

    #[test]
    fn a_shorter_decay_is_a_shorter_tail_and_no_mix_is_silence() {
        let make = |c| Reverb::new(FS, vec![0.0; REVERB_BUFFER_SAMPLES], &c);
        let long = tail(&mut make(controls(1.0, 0.9)), 4);
        let short = tail(&mut make(controls(1.0, 0.3)), 4);
        assert!(long[3] > 10.0 * short[3], "{long:?} {short:?}");
        assert_eq!(tail(&mut make(controls(0.0, 0.9)), 2), [0.0; 2]);
    }

    #[test]
    fn stays_within_one_under_full_scale_and_left_differs_from_right() {
        let mut reverb = Reverb::new(FS, vec![0.0; REVERB_BUFFER_SAMPLES], &controls(1.0, 0.95));
        let mut apart = 0.0f32;
        for n in 0..4 * 48_000 {
            let x = if (n / 109) % 2 == 0 { 16.0 } else { -16.0 };
            let y = reverb.wet([x; 2]);
            assert!(y.iter().all(|v| v.abs() <= 1.0), "{y:?}");
            apart = apart.max((y[0] - y[1]).abs());
        }
        assert!(apart > 0.1, "{apart}");
    }

    #[test]
    fn short_buffers_and_absurd_rates_do_not_panic() {
        for len in [0, 1, 40, 1000, REVERB_BUFFER_SAMPLES] {
            for rate in [1.0, 48_000.0, 1e12] {
                let mut reverb = Reverb::new(rate, vec![0.0; len], &controls(1.0, 0.9));
                for _ in 0..2000 {
                    assert!(reverb.wet([1.0, f32::NAN])[0].is_finite());
                }
                if len == 0 {
                    assert_eq!(reverb.wet([1.0; 2]), [0.0; 2]);
                }
            }
        }
    }
}
