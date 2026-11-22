//! The rig's selectable effect stage: bypass, the [`Asperitas`] patch `main` runs, or the
//! resonator with modulation and a tracked root ([`TrackedResonator`]).
//!
//! Bypass touches no sample, so the output stays bit-exact with the bare generator or replay.
//! Patch is the same filter-then-gain chain, driven by the same two normalised knobs
//! ([`Controls`]), so the rig measures what `main` ships and no knob mapping lives outside
//! `asperitas-dsp`. The resonator is driven by all of [`ResonatorControls`]' normalised
//! positions, modulation depths, rates and root source included, through `set_controls` before
//! each block, and processes in chunks of [`BLOCK_FRAMES`], as the offline render does.
//!
//! Knobs travel as one array of [`MAX_KNOBS`] positions indexed by knob id; a stage reads the
//! first [`FxKind::knob_count`] of them. State is held by value, so selecting a stage allocates
//! nothing.

use asperitas_dsp::asperitas::{Asperitas, Controls, BLOCK_FRAMES, KNOB_COUNT};
use asperitas_dsp::processor::{Frame, Processor};
use asperitas_dsp::resonator_controls::{ResonatorControls, RESONATOR_KNOB_COUNT};
use asperitas_dsp::tracked_resonator::TrackedResonator;

/// Knob ids any stage accepts: the widest control surface, the resonator's.
pub const MAX_KNOBS: usize = RESONATOR_KNOB_COUNT;

/// Which stage the replay runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FxKind {
    Bypass,
    Patch,
    Resonator,
}

impl FxKind {
    /// Map the wire code (`0` bypass, `1` patch, `2` resonator); `None` for anything else.
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(FxKind::Bypass),
            1 => Some(FxKind::Patch),
            2 => Some(FxKind::Resonator),
            _ => None,
        }
    }

    /// The name `describe()` reports for a non-bypass effect.
    pub fn name(self) -> &'static str {
        match self {
            FxKind::Bypass => "bypass",
            FxKind::Patch => "patch",
            FxKind::Resonator => "resonator",
        }
    }

    /// How many knob ids the stage has: ids at or above this do nothing.
    pub fn knob_count(self) -> usize {
        match self {
            FxKind::Bypass => 0,
            FxKind::Patch => KNOB_COUNT,
            FxKind::Resonator => RESONATOR_KNOB_COUNT,
        }
    }

    /// The knob positions the stage starts from, in id order. Entries past
    /// [`knob_count`](Self::knob_count) are 0.
    pub fn default_knobs(self) -> [f32; MAX_KNOBS] {
        let mut out = [0.0; MAX_KNOBS];
        match self {
            FxKind::Bypass | FxKind::Patch => {
                out[..KNOB_COUNT].copy_from_slice(&Controls::default().knobs)
            }
            FxKind::Resonator => out = ResonatorControls::default().positions,
        }
        out
    }

    /// `knobs` as a full array for this stage: ids the slice does not reach keep the stage's
    /// default, entries beyond [`MAX_KNOBS`] are ignored.
    fn fill(self, knobs: &[f32]) -> [f32; MAX_KNOBS] {
        let mut out = self.default_knobs();
        let n = knobs.len().min(MAX_KNOBS);
        out[..n].copy_from_slice(&knobs[..n]);
        out
    }
}

/// The effect stage. Default is bypass.
pub struct ReplayFx {
    kind: FxKind,
    patch: Asperitas,
    resonator: TrackedResonator,
    smoothing: bool,
    /// The knob positions the stage was last parameterised from.
    knobs: [f32; MAX_KNOBS],
}

impl Default for ReplayFx {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayFx {
    /// Bypass, at 48 kHz.
    pub fn new() -> Self {
        Self {
            kind: FxKind::Bypass,
            patch: Asperitas::default(),
            resonator: TrackedResonator::new(48_000.0, &ResonatorControls::default()),
            smoothing: true,
            knobs: FxKind::Patch.default_knobs(),
        }
    }

    /// Bypass, at 48 kHz, with parameter smoothing removed: every parameter change takes effect
    /// on the next sample as a step. Intentionally click-prone, for proving that a discontinuity
    /// detector can see what smoothing normally hides. Never the shipped behaviour.
    pub fn new_unsmoothed() -> Self {
        Self {
            smoothing: false,
            ..Self::new()
        }
    }

    /// Set the sample rate and re-derive the current parameters at it, keeping filter history.
    /// A non-positive rate is ignored.
    pub fn set_sample_rate(&mut self, hz: f32) {
        if hz > 0.0 {
            self.patch.set_sample_rate(hz);
            self.resonator.set_sample_rate(hz);
            if !self.smoothing {
                self.patch.snap_params();
                self.resonator.snap_params();
            }
        }
    }

    /// Re-parameterise the selected stage from `knobs` (indexed by knob id; ids the slice does not
    /// reach keep the stage's default) without resetting it: filter or ring history and any
    /// in-flight smoothing ramp carry on, so a sweep is continuous. Bypass: a no-op that touches
    /// nothing. When built unsmoothed the new values are snapped in. Knobs equal to the ones
    /// already applied do nothing, so it is cheap to call every block.
    pub fn set_knobs(&mut self, knobs: impl AsRef<[f32]>) {
        let knobs = self.kind.fill(knobs.as_ref());
        if knobs == self.knobs {
            return;
        }
        self.knobs = knobs;
        self.apply();
    }

    /// Choose the stage and set its knobs. A patch or resonator starts from a clean state with no
    /// smoothing ramp, so the same selection always produces the same output.
    pub fn select(&mut self, kind: FxKind, knobs: impl AsRef<[f32]>) {
        self.kind = kind;
        self.knobs = kind.fill(knobs.as_ref());
        self.apply();
        match kind {
            FxKind::Bypass => {}
            FxKind::Patch => self.patch.reset(),
            FxKind::Resonator => self.resonator.reset(),
        }
    }

    /// Push `self.knobs` into the selected stage.
    fn apply(&mut self) {
        match self.kind {
            FxKind::Bypass => {}
            FxKind::Patch => {
                let mut knobs = [0.0; KNOB_COUNT];
                knobs.copy_from_slice(&self.knobs[..KNOB_COUNT]);
                self.patch.set_controls(&Controls { knobs });
                if !self.smoothing {
                    self.patch.snap_params();
                }
            }
            FxKind::Resonator => {
                let controls = ResonatorControls {
                    positions: self.knobs,
                };
                self.resonator.set_controls(&controls);
                if !self.smoothing {
                    self.resonator.snap_params();
                }
            }
        }
    }

    /// The current selection.
    pub fn kind(&self) -> FxKind {
        self.kind
    }

    /// Process `frames` in place. No allocation; bypass returns before reading a sample.
    pub fn process(&mut self, frames: &mut [Frame]) {
        match self.kind {
            FxKind::Bypass => {}
            FxKind::Patch => self.patch.process_block(frames),
            FxKind::Resonator => {
                for chunk in frames.chunks_mut(BLOCK_FRAMES) {
                    self.resonator.process_block(chunk);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use asperitas_dsp::resonator_bank::Resonator;
    use std::vec::Vec;

    const DEFAULTS: [f32; KNOB_COUNT] = [0.0; KNOB_COUNT];

    fn defaults() -> [f32; KNOB_COUNT] {
        Controls::default().knobs
    }

    fn ramp() -> [Frame; 32] {
        let mut b = [[0.0; 2]; 32];
        for (i, f) in b.iter_mut().enumerate() {
            let v = (i as f32 - 16.0) / 32.0;
            *f = [v, v];
        }
        b
    }

    fn bits(f: &[Frame]) -> Vec<[u32; 2]> {
        f.iter().map(|x| [x[0].to_bits(), x[1].to_bits()]).collect()
    }

    fn run_block(fx: &mut ReplayFx) -> [Frame; 32] {
        let mut b = [[0.1; 2]; 32];
        fx.process(&mut b);
        b
    }

    #[test]
    fn default_is_bit_exact_bypass() {
        let mut fx = ReplayFx::new();
        let mut b = ramp();
        fx.process(&mut b);
        assert_eq!(bits(&b), bits(&ramp()));
    }

    #[test]
    fn patch_equals_the_asperitas_it_wraps() {
        for knobs in [defaults(), [0.2, 0.5], [0.9, 0.1]] {
            let mut fx = ReplayFx::new();
            fx.select(FxKind::Patch, knobs);
            let mut want = Asperitas::new(48_000.0, &Controls { knobs });
            let (mut a, mut e) = (ramp(), ramp());
            fx.process(&mut a);
            want.process_block(&mut e);
            assert_eq!(bits(&a), bits(&e), "{knobs:?}");
        }
    }

    #[test]
    fn low_gain_attenuates() {
        // Direction only: the dB mapping is the parameter table's own, with its own tests.
        let mut fx = ReplayFx::new();
        fx.select(FxKind::Patch, [1.0, 0.5]);
        let mut b = ramp();
        fx.process(&mut b);
        assert!(b[31][0] > 0.0 && b[31][0] < ramp()[31][0], "{}", b[31][0]);
    }

    #[test]
    fn low_cutoff_alters_output() {
        let mut fx = ReplayFx::new();
        fx.select(FxKind::Patch, [0.2, defaults()[1]]);
        let mut b = ramp();
        fx.process(&mut b);
        assert_ne!(b[31][0].to_bits(), ramp()[31][0].to_bits());
    }

    #[test]
    fn returning_to_bypass_restores_exact_output() {
        let mut fx = ReplayFx::new();
        fx.select(FxKind::Patch, [0.1, 0.1]);
        fx.select(FxKind::Bypass, DEFAULTS);
        let mut b = ramp();
        fx.process(&mut b);
        assert_eq!(bits(&b), bits(&ramp()));
    }

    #[test]
    fn set_knobs_moves_output_between_blocks() {
        let mut fx = ReplayFx::new();
        fx.select(FxKind::Patch, [1.0, 1.0]);
        let loud = run_block(&mut fx)[31][0];
        fx.set_knobs([1.0, 0.2]);
        for _ in 0..200 {
            run_block(&mut fx);
        }
        let quiet = run_block(&mut fx)[31][0];
        assert!(quiet < loud * 0.1, "{loud} -> {quiet}");
    }

    #[test]
    fn set_knobs_on_bypass_is_bit_exact_noop() {
        let mut fx = ReplayFx::new();
        fx.set_knobs([0.3, 0.3]);
        let mut b = ramp();
        fx.process(&mut b);
        assert_eq!(bits(&b), bits(&ramp()));
    }

    #[test]
    fn unsmoothed_steps_within_one_sample_smoothed_ramps() {
        let mut smooth = ReplayFx::new();
        let mut step = ReplayFx::new_unsmoothed();
        for fx in [&mut smooth, &mut step] {
            fx.select(FxKind::Patch, [1.0, 1.0]);
            // Let the open filter settle on the constant input so only the gain ramp is left.
            run_block(fx);
            run_block(fx);
            fx.set_knobs([1.0, 0.5]);
        }
        let target = 0.1 * 10f32.powf((-60.0 + 0.5 * 72.0) / 20.0);
        let s = run_block(&mut smooth);
        let u = run_block(&mut step);
        assert!((u[0][0] - target).abs() < 1e-3, "{} vs {target}", u[0][0]);
        assert!(
            s[0][0] > target * 2.0,
            "smoothed starts far from target: {}",
            s[0][0]
        );
        assert!(s[31][0] < s[0][0], "smoothed is still ramping");
    }

    #[test]
    fn set_knobs_with_unchanged_values_leaves_ramp_alone() {
        let mut fx = ReplayFx::new();
        fx.select(FxKind::Patch, [1.0, 1.0]);
        fx.set_knobs([1.0, 0.5]);
        let a = run_block(&mut fx)[31][0];
        fx.set_knobs([1.0, 0.5]);
        let b = run_block(&mut fx)[31][0];
        assert!(b < a, "ramp continues: {a} -> {b}");
    }

    #[test]
    fn set_knobs_keeps_filter_history() {
        let mut fx = ReplayFx::new_unsmoothed();
        fx.select(FxKind::Patch, [0.5, defaults()[1]]);
        run_block(&mut fx);
        fx.set_knobs([0.6, defaults()[1]]);
        let b = run_block(&mut fx);
        assert!(
            b[0][0] > 0.05,
            "history kept, not restarted from zero: {}",
            b[0][0]
        );
    }

    #[test]
    fn wire_codes() {
        assert_eq!(FxKind::from_code(0), Some(FxKind::Bypass));
        assert_eq!(FxKind::from_code(1), Some(FxKind::Patch));
        assert_eq!(FxKind::from_code(2), Some(FxKind::Resonator));
        assert_eq!(FxKind::from_code(3), None);
    }

    #[test]
    fn resonator_equals_the_bank_it_wraps_and_moves_with_its_knobs() {
        let mut positions = ResonatorControls::default().positions;
        positions[0] = 0.4;
        let params = ResonatorControls { positions }.params();
        let mut fx = ReplayFx::new();
        fx.select(FxKind::Resonator, positions);
        let mut want = Resonator::new(48_000.0, &params);
        let (mut a, mut e) = (ramp(), ramp());
        fx.process(&mut a);
        want.process_block(&mut e);
        assert_eq!(bits(&a), bits(&e));
        // A different structure changes the next block, and a short slice leaves the rest at
        // their defaults.
        let before = run_block(&mut fx);
        fx.set_knobs([0.4, 0.9]);
        let after = run_block(&mut fx);
        assert_ne!(bits(&before), bits(&after));
    }

    #[test]
    fn a_modulation_knob_changes_the_resonator_output() {
        let mut off = ReplayFx::new();
        let mut on = ReplayFx::new();
        let mut knobs = FxKind::Resonator.default_knobs();
        knobs[5] = 0.0;
        knobs[6] = 0.0;
        off.select(FxKind::Resonator, knobs);
        knobs[5] = 1.0;
        knobs[6] = 1.0;
        on.select(FxKind::Resonator, knobs);
        let mut moved = false;
        for _ in 0..400 {
            moved |= bits(&run_block(&mut off)) != bits(&run_block(&mut on));
        }
        assert!(moved, "follower and walk depth had no effect");
    }

    #[test]
    fn resonator_knobs_equal_to_applied_do_nothing_and_unsmoothed_steps() {
        let mut a = ReplayFx::new();
        let mut b = ReplayFx::new();
        let k = FxKind::Resonator.default_knobs();
        a.select(FxKind::Resonator, k);
        b.select(FxKind::Resonator, k);
        b.set_knobs(k);
        assert_eq!(bits(&run_block(&mut a)), bits(&run_block(&mut b)));
        let mut smooth = ReplayFx::new();
        let mut step = ReplayFx::new_unsmoothed();
        let mut moved = k;
        moved[0] = 0.9;
        for fx in [&mut smooth, &mut step] {
            fx.select(FxKind::Resonator, k);
            for _ in 0..50 {
                run_block(fx);
            }
            fx.set_knobs(moved);
        }
        assert_ne!(bits(&run_block(&mut smooth)), bits(&run_block(&mut step)));
    }

    #[test]
    fn a_knob_the_patch_does_not_have_changes_nothing() {
        let mut a = ReplayFx::new();
        let mut b = ReplayFx::new();
        a.select(FxKind::Patch, [0.3, 0.6, 0.0, 0.0, 0.0]);
        b.select(FxKind::Patch, [0.3, 0.6, 0.9, 0.9, 0.9]);
        assert_eq!(bits(&run_block(&mut a)), bits(&run_block(&mut b)));
    }

    #[test]
    fn stage_state_stays_a_few_kilobytes() {
        // The rig callback runs from a static; this pins how much the resonator adds to it.
        assert!(core::mem::size_of::<ReplayFx>() < 8192);
    }
}
