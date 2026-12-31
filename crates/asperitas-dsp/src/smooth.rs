//! Parameter smoothing utilities.
//!
//! One-pole exponential smoothing with a time-constant-based alpha. Keeps parameter
//! transitions free of clicks and pops.
//!
//! # Smoothing-domain convention
//!
//! Smooth the perceptual parameter, then derive whatever the signal path needs from the
//! smoothed value every sample. A frequency is smoothed as `ln(Hz)`, so a glide moves equal
//! pitch intervals per unit time, and the filter coefficient is computed from it per sample.
//! Smoothing the coefficient itself is not allowed for a recursive filter: the coefficient is a
//! nonlinear function of frequency, so the glide is non-uniform in pitch, and for a resonator
//! (poles, not just one real pole) interpolated coefficient pairs can leave the stable region.
//!
//! The one exception is a memoryless multiplier such as [`crate::gain::Gain`]: it has no
//! recursion to destabilise, so it smooths the linear amplitude directly and avoids a `powf`
//! per sample.
//!
//! Time constants live next to the processor that uses them as a named `SMOOTH_MS` constant.

use crate::param::ParamSpec;
use libm::expf as exp;

/// Magnitudes below this are flushed to zero. It is far below any audible level (-600 dB
/// relative to full scale) and far above the subnormal range, so exponential tails reach exactly
/// zero without depending on the host's flush-to-zero flags.
const FLUSH_THRESHOLD: f32 = 1e-30;

/// Replace a non-finite or near-zero value with `0.0`.
///
/// Applied to input samples and to recursive state so a NaN or infinity cannot persist in a
/// feedback path and decaying tails never linger in the subnormal range.
#[inline]
pub(crate) fn sanitize(x: f32) -> f32 {
    // One integer range check on the magnitude bits covers both conditions: from the threshold
    // up to, not including, infinity.
    let magnitude = x.to_bits() & 0x7fff_ffff;
    let (low, inf) = (FLUSH_THRESHOLD.to_bits(), f32::INFINITY.to_bits());
    if magnitude.wrapping_sub(low) < inf - low {
        x
    } else {
        0.0
    }
}

/// NaN becomes the spec's default and everything else clamps to its range.
pub(crate) fn clean(v: f32, spec: &ParamSpec) -> f32 {
    if v.is_nan() {
        spec.default
    } else {
        v.clamp(spec.min, spec.max)
    }
}

/// Exponential smoother for a single floating-point value.
///
/// Derived from a time constant (milliseconds): the value reaches ~63 % of a step change
/// after `time_ms` milliseconds at the current sample rate, and in the end exactly the target.
pub(crate) struct Smoother {
    current: f32,
    target: f32,
    alpha: f32,
}

impl Smoother {
    /// Create a new smoother starting at `initial` with the given time constant and sample rate.
    ///
    /// `time_ms` — smoothing time constant in milliseconds (> 0).
    /// `sample_rate_hz` — audio sample rate (> 0).
    pub fn new(initial: f32, time_ms: f32, sample_rate_hz: f32) -> Self {
        // alpha = 1 - exp(-1 / (time_constant_samples))
        let time_constant_samples = time_ms * sample_rate_hz / 1000.0;
        let alpha = 1.0 - exp(-1.0 / time_constant_samples);
        Self {
            current: initial,
            target: initial,
            alpha,
        }
    }

    /// Update the target value. Call this whenever the parameter changes.
    ///
    /// A non-finite value is ignored, so the previous target stays in force rather than
    /// poisoning the smoothed value.
    pub fn set_target(&mut self, val: f32) {
        if val.is_finite() {
            self.target = val;
        }
    }

    /// Advance the smoother by one sample and return the smoothed value.
    pub fn advance(&mut self) -> f32 {
        let next = self.current + self.alpha * (self.target - self.current);
        // Close to the target the step rounds to nothing, which would leave the value short of it.
        self.current = sanitize(if next == self.current {
            self.target
        } else {
            next
        });
        self.current
    }

    /// Snap current to target instantly. Used during reset or when disabling smoothing.
    pub fn snap(&mut self) {
        self.current = self.target;
    }

    /// Update the alpha coefficient when sample rate changes.
    pub fn update_sample_rate(&mut self, time_ms: f32, sample_rate_hz: f32) {
        let time_constant_samples = time_ms * sample_rate_hz / 1000.0;
        self.alpha = 1.0 - exp(-1.0 / time_constant_samples);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_keeps_finite_values_at_or_above_the_threshold() {
        let edges = [
            0.0,
            f32::from_bits(1),
            f32::from_bits(FLUSH_THRESHOLD.to_bits() - 1),
            FLUSH_THRESHOLD,
            1.0,
            f32::MAX,
            f32::INFINITY,
            f32::NAN,
        ];
        for x in edges.into_iter().flat_map(|x| [x, -x]) {
            let keep = x.is_finite() && x.abs() >= FLUSH_THRESHOLD;
            let want = if keep { x } else { 0.0 };
            assert_eq!(sanitize(x).to_bits(), want.to_bits(), "{x}");
        }
    }

    #[test]
    fn smoother_reaches_its_target_exactly() {
        let (low, high) = (libm::logf(110.0), libm::logf(220.0));
        for fs in [48_000.0, 384_000.0] {
            for (from, to) in [(low, high), (high, low)] {
                let mut smoother = Smoother::new(from, 50.0, fs);
                smoother.set_target(to);
                for _ in 0..10 * fs as usize {
                    smoother.advance();
                }
                assert_eq!(
                    smoother.current.to_bits(),
                    to.to_bits(),
                    "{fs}: {from} to {to}"
                );
            }
        }
    }
}
