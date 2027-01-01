//! The resonator with modulation and a tracked root: pitch tracker, root-follow stage and
//! [`ModulatedResonator`] composed once, so every host (the offline CLI, and any later runner)
//! renders the same samples from the same controls.
//!
//! # Order of work
//!
//! [`TrackedResonator::process_block`] takes any number of frames and works on a grid of
//! [`BLOCK_FRAMES`] frames counted from the last reset, so the output does not depend on how the
//! caller splits a stream:
//!
//! 1. at the start of each block, [`RootFollow::process_block`] runs once with the tracker's
//!    estimate and confidence;
//! 2. the tracker is fed the mono mean of the input, non-finite samples counting as silence;
//! 3. with tracking on, that block's root is the base root of the modulated resonator;
//! 4. the frames are processed.
//!
//! The root therefore reflects input before the current block, and the tracker's own latency (see
//! `docs/reference/pitch-tracker.md`) and the glide of [`RootFollow`] come on top; the stage does
//! not compensate for any of it.
//!
//! # Tracking off
//!
//! The base root is not touched, so with every modulation depth at 0 the output is bit-identical
//! to a [`Resonator`](crate::resonator_bank::Resonator) driven by the same controls.

use crate::asperitas::BLOCK_FRAMES;
use crate::modulated_resonator::{ModulatedResonator, ModulationParams};
use crate::pitch::{PitchParams, PitchTracker};
use crate::processor::{Frame, Processor};
use crate::resonator_controls::ResonatorControls;
use crate::root_follow::{RootFollow, RootFollowParams};
use crate::smooth::sanitize;

/// The internal signals at the end of the latest block, for plotting and tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trace {
    /// The envelope follower's level, `0..1`.
    pub follower: f32,
    /// The random walk's value, `-1..1`.
    pub walk: f32,
    /// The tracker's held estimate in Hz; 0 before the first confident one.
    pub estimate_hz: f32,
    /// The tracker's clarity at its latest analysis, `0..1`.
    pub confidence: f32,
    /// The root in Hz the bank is tuned to: tracked root and modulation included.
    pub effective_root_hz: f32,
}

/// Tracker, root-follow and modulated resonator. See the module docs.
pub struct TrackedResonator {
    tracker: PitchTracker,
    root_follow: RootFollow,
    stage: ModulatedResonator,
    /// The controls the two parameter sets below came from.
    controls: ResonatorControls,
    modulation: ModulationParams,
    follow: RootFollowParams,
    /// What was last handed to the stage, to skip a redundant `set_params`.
    applied: ModulationParams,
    mono: [f32; BLOCK_FRAMES],
    /// Position in the current block of the grid.
    frames: usize,
    /// The followed root of the current block.
    root: f32,
}

impl TrackedResonator {
    /// A stage at `sample_rate_hz` with `controls` in force and no signal history.
    pub fn new(sample_rate_hz: f32, controls: &ResonatorControls) -> Self {
        let modulation = controls.modulation_params();
        let follow = controls.root_follow_params();
        let mut root_follow = RootFollow::new(sample_rate_hz);
        root_follow.set_params(&follow);
        Self {
            tracker: PitchTracker::new(sample_rate_hz, &PitchParams::default()),
            root_follow,
            stage: ModulatedResonator::new(sample_rate_hz, &modulation),
            controls: controls.clone(),
            follow,
            applied: modulation.clone(),
            modulation,
            mono: [0.0; BLOCK_FRAMES],
            frames: 0,
            root: 0.0,
        }
    }

    /// Put `controls` in force from the next block. Unchanged controls cost a comparison, so a
    /// caller may hand them over every block.
    pub fn set_controls(&mut self, controls: &ResonatorControls) {
        if *controls == self.controls {
            return;
        }
        self.controls = controls.clone();
        self.modulation = controls.modulation_params();
        self.follow = controls.root_follow_params();
        self.root_follow.set_params(&self.follow);
    }

    /// Set the sample rate of every part and keep the current controls in force. The tracker's
    /// windows are kept, so call [`reset`](Self::reset) after a change of rate on a running
    /// stream. A non-positive rate is ignored.
    pub fn set_sample_rate(&mut self, hz: f32) {
        if hz > 0.0 && hz.is_finite() {
            self.tracker.set_sample_rate(hz);
            self.root_follow.set_sample_rate(hz);
            self.stage.set_sample_rate(hz);
        }
    }

    /// Forget all signal history (tracker, root glide, follower, walk, ring) and start from the
    /// controls in force with no smoothing ramp, as [`new`](Self::new) does.
    pub fn reset(&mut self) {
        self.frames = 0;
        self.tracker.reset();
        self.root_follow.reset();
        self.stage.set_params(&self.modulation);
        self.stage.reset();
        self.applied = self.modulation.clone();
    }

    /// Put the controls in force now and jump the bank's smoothed parameters to them, keeping
    /// the signal state. Click-prone by design; the tracked root is not applied until the next
    /// block.
    pub fn snap_params(&mut self) {
        self.stage.set_params(&self.modulation);
        self.applied = self.modulation.clone();
        self.stage.snap_params();
    }

    /// Process any number of frames in place.
    pub fn process_block(&mut self, block: &mut [Frame]) {
        let mut rest = block;
        while !rest.is_empty() {
            if self.frames == 0 {
                self.root = self
                    .root_follow
                    .process_block(self.tracker.estimate_hz(), self.tracker.confidence());
            }
            let n = (BLOCK_FRAMES - self.frames).min(rest.len());
            let (chunk, tail) = core::mem::take(&mut rest).split_at_mut(n);
            for (m, f) in self.mono.iter_mut().zip(chunk.iter()) {
                *m = 0.5 * (sanitize(f[0]) + sanitize(f[1]));
            }
            self.tracker.process_block(&self.mono[..n]);
            let mut params = self.modulation.clone();
            if self.follow.tracking {
                params.base.root_hz = self.root;
            }
            if params != self.applied {
                self.stage.set_params(&params);
                self.applied = params;
            }
            self.stage.process_block(chunk);
            self.frames = (self.frames + n) % BLOCK_FRAMES;
            rest = tail;
        }
    }

    /// The signals as of the latest block.
    pub fn trace(&self) -> Trace {
        Trace {
            follower: self.stage.follower_value(),
            walk: self.stage.walk_value(),
            estimate_hz: self.tracker.estimate_hz(),
            confidence: self.tracker.confidence(),
            effective_root_hz: self.stage.effective_params().root_hz,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resonator_bank::Resonator;
    use libm::sinf;

    const FS: f32 = 48_000.0;

    fn controls(values: &[(&str, f32)]) -> ResonatorControls {
        ResonatorControls::from_values(values).unwrap()
    }

    fn noise(len: usize) -> Vec<Frame> {
        let mut s = 777u32;
        (0..len)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let v = (s >> 8) as f32 / (1 << 23) as f32 - 1.0;
                [0.5 * v, -0.4 * v]
            })
            .collect()
    }

    /// 0.5 s of 220 Hz then 0.5 s of 330 Hz.
    fn two_notes() -> Vec<Frame> {
        let mut phase = 0.0f32;
        (0..48_000)
            .map(|n| {
                let hz = if n < 24_000 { 220.0 } else { 330.0 };
                phase += 2.0 * core::f32::consts::PI * hz / FS;
                let v = 0.5 * sinf(phase);
                [v, v]
            })
            .collect()
    }

    fn run(c: &ResonatorControls, input: &[Frame]) -> (Vec<Frame>, Vec<Trace>) {
        let mut stage = TrackedResonator::new(FS, c);
        let mut out = input.to_vec();
        let mut traces = Vec::new();
        for chunk in out.chunks_mut(BLOCK_FRAMES) {
            stage.process_block(chunk);
            traces.push(stage.trace());
        }
        (out, traces)
    }

    fn bits(v: &[Frame]) -> Vec<[u32; 2]> {
        v.iter().map(|f| [f[0].to_bits(), f[1].to_bits()]).collect()
    }

    #[test]
    fn tracking_off_at_depth_zero_is_the_bank_bit_for_bit() {
        let c = controls(&[("root_hz", 180.0), ("damping", 0.4)]);
        let input = noise(10_000);
        let (got, _) = run(&c, &input);
        let mut bank = Resonator::new(FS, &c.params());
        let mut want = input.clone();
        for chunk in want.chunks_mut(BLOCK_FRAMES) {
            bank.set_params(&c.params());
            bank.process_block(chunk);
        }
        assert_eq!(bits(&got), bits(&want));
    }

    #[test]
    fn modulation_depth_changes_the_output() {
        let input = noise(20_000);
        let (plain, _) = run(&controls(&[]), &input);
        let (modulated, traces) = run(
            &controls(&[("follower_depth", 1.0), ("walk_depth", 1.0)]),
            &input,
        );
        assert_ne!(bits(&plain), bits(&modulated));
        assert!(traces.iter().any(|t| t.follower > 0.0));
        assert!(traces.iter().any(|t| t.walk != 0.0));
    }

    #[test]
    fn output_does_not_depend_on_the_chunk_size() {
        let c = controls(&[
            ("root_source", 2.0),
            ("follower_depth", 0.5),
            ("walk_depth", 0.5),
        ]);
        let input = two_notes();
        let (want, _) = run(&c, &input);
        for size in [1, 7, 48] {
            let mut stage = TrackedResonator::new(FS, &c);
            let mut got = input.clone();
            for chunk in got.chunks_mut(size) {
                stage.process_block(chunk);
            }
            assert_eq!(bits(&got), bits(&want), "chunks of {size}");
        }
    }

    #[test]
    fn tracked_root_follows_the_note() {
        let (_, traces) = run(&controls(&[("root_source", 2.0)]), &two_notes());
        let first = traces[traces.len() / 2 - 1].effective_root_hz;
        let last = traces.last().unwrap().effective_root_hz;
        assert!((first - 220.0).abs() < 4.0, "first note: {first}");
        assert!((last - 329.63).abs() < 5.0, "second note: {last}");
    }
}
