//! The input peak held between the audio callback and a slower meter. Pure logic, host-testable.

use core::sync::atomic::{AtomicU32, Ordering};

use asperitas_dsp::processor::Frame;

/// The largest absolute sample, linear, of the blocks recorded since the last take.
///
/// The audio callback records every block and a control task takes at its own slower rate, so no
/// block's peak is overwritten before it is seen. Lock-free, so it can sit in a `static`.
#[derive(Debug, Default)]
pub struct PeakHold(
    /// The bit pattern of a non-negative `f32`, whose integer order is the float order.
    AtomicU32,
);

impl PeakHold {
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    /// Add one block, both channels.
    pub fn record(&self, frames: &[Frame]) {
        // `abs` clears the sign and `f32::max` drops a NaN, so the fold is never negative, as the
        // integer comparison below needs.
        let peak = frames
            .iter()
            .fold(0.0f32, |m, f| m.max(f[0].abs()).max(f[1].abs()));
        self.0.fetch_max(peak.to_bits(), Ordering::Relaxed);
    }

    /// The peak since the previous take, 0.0 if nothing was recorded, and start over.
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loud_block_outlasts_the_quieter_ones_after_it() {
        let hold = PeakHold::new();
        hold.record(&[[0.9, 0.0]]);
        hold.record(&[[0.1, 0.1]]);
        hold.record(&[[0.0, 0.0]]);
        assert_eq!(hold.take(), 0.9);
    }

    #[test]
    fn take_starts_over() {
        let hold = PeakHold::new();
        assert_eq!(hold.take(), 0.0);
        hold.record(&[[0.5, 0.5]]);
        assert_eq!(hold.take(), 0.5);
        assert_eq!(hold.take(), 0.0);
        hold.record(&[[0.25, 0.0]]);
        assert_eq!(hold.take(), 0.25);
    }

    #[test]
    fn negative_samples_and_the_right_channel_count() {
        let hold = PeakHold::new();
        hold.record(&[[0.1, 0.0], [-0.7, 0.0]]);
        assert_eq!(hold.take(), 0.7);
        hold.record(&[[0.1, -0.8]]);
        assert_eq!(hold.take(), 0.8);
    }

    #[test]
    fn a_nan_sample_does_not_stick() {
        let hold = PeakHold::new();
        hold.record(&[[f32::NAN, -f32::NAN], [0.3, 0.0]]);
        assert_eq!(hold.take(), 0.3);
    }
}
