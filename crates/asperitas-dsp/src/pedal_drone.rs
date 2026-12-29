//! The drone behind a pedal: press after playing and a pad swells on the root of what was just
//! played; release and it fades.
//!
//! [`PedalDrone`] puts three parts together: [`RootCapture`] listens to the input, [`Drone`] makes
//! the pad, and the dry input always passes.
//!
//! # The root analysis
//!
//! Each note or strum is analysed up to twice. [`Processor::tick`] does it on the spot, which is
//! right for a host. On the device one analysis takes longer than an audio block, so the firmware
//! calls [`tick_deferred`](PedalDrone::tick_deferred), which never analyses. It moves the work with
//! [`take_analysis`](PedalDrone::take_analysis), [`RootJob::run`] and
//! [`answer`](PedalDrone::answer). A press then gets the same root as with `tick`, later by the time
//! the answer took, with two exceptions:
//!
//! - A note that starts before the answer to the last one is in: the answer is dropped, and the
//!   pitch tracker's note stands in.
//! - A press while the second analysis runs takes the first one's root.
//!
//! # The pedal
//!
//! - **Pressed** with something played in the last [`RECENT_S`]: the pad starts on its root.
//! - Pressed so soon after an onset that the root is not known yet: the pad starts when it is,
//!   normally 180 ms after the onset and at the latest 341 ms, unless another onset cuts in.
//! - Pressed with nothing recent: silence until the next press, whatever is played meanwhile.
//! - **Held**: the root stays. New notes sound dry and change nothing in the pad.
//! - **Released**: the pad fades on the same root. A press during the fade takes the new root, and
//!   the pad glides to it.
//!
//! # Guarantees
//!
//! - While the pad is silent the output is the input, bit for bit. As in every processor here, a
//!   non-finite sample counts as silence.
//! - Otherwise the output is the input plus the pad, not clamped. The pad never exceeds its linear
//!   level.
//! - The output does not depend on how the input is chunked, given the same controls at the same
//!   samples.

use crate::drone::{Drone, DroneControls, DroneParams, DRONE_KNOB_COUNT, DRONE_PARAMS};
use crate::param::ParamSpec;
use crate::processor::{Frame, Processor};
use crate::root_capture::{CapturedRoot, RootAnswer, RootCapture, RootJob};
use crate::smooth::sanitize;

/// Number of controls in [`PEDAL_DRONE_PARAMS`].
pub const PEDAL_DRONE_KNOB_COUNT: usize = DRONE_KNOB_COUNT - 1;

/// Parameter table for [`PedalDrone`]: [`DRONE_PARAMS`] without its first entry, the root, which
/// the stage finds itself. `gate` is the pedal.
pub const PEDAL_DRONE_PARAMS: [ParamSpec; PEDAL_DRONE_KNOB_COUNT] = {
    let mut table = [DRONE_PARAMS[1]; PEDAL_DRONE_KNOB_COUNT];
    let mut i = 0;
    while i < PEDAL_DRONE_KNOB_COUNT {
        table[i] = DRONE_PARAMS[i + 1];
        i += 1;
    }
    table
};

/// How long after its onset a note or strum still counts as just played.
pub const RECENT_S: f32 = 6.0;

/// Control surface of the pedal drone. Each entry is a normalised position in `[0, 1]`, mapped
/// through [`PEDAL_DRONE_PARAMS`]; out-of-range positions clamp and NaN falls back to the default.
#[derive(Clone, Debug, PartialEq)]
pub struct PedalDroneControls {
    pub positions: [f32; PEDAL_DRONE_KNOB_COUNT],
}

impl Default for PedalDroneControls {
    fn default() -> Self {
        let drone = DroneControls::default();
        Self {
            positions: core::array::from_fn(|i| drone.positions[i + 1]),
        }
    }
}

impl PedalDroneControls {
    /// The synth's params, with its default root.
    fn drone_params(&self) -> DroneParams {
        let mut drone = DroneControls::default();
        drone.positions[1..].copy_from_slice(&self.positions);
        drone.params()
    }
}

/// What the pedal is doing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PedalState {
    /// Not pressed. The pad is silent or fading.
    Up,
    /// Pressed, and the root of the note or strum numbered `event` is not known yet.
    Waiting { event: u32 },
    /// Pressed, with the pad on this root.
    Sounding(CapturedRoot),
    /// Pressed with nothing recent to take a root from.
    Silent,
}

fn mono(frame: Frame) -> f32 {
    0.5 * (frame[0] + frame[1])
}

/// The pedal drone. See the module docs.
pub struct PedalDrone {
    capture: RootCapture,
    drone: Drone,
    /// The controls `params` was derived from.
    controls: PedalDroneControls,
    params: DroneParams,
    /// The last captured root, which a fade still sounds on.
    root_hz: f32,
    state: PedalState,
}

impl Default for PedalDrone {
    /// At 48 kHz with the default controls.
    fn default() -> Self {
        Self::new(48_000.0, &PedalDroneControls::default())
    }
}

impl PedalDrone {
    /// A stage that has heard nothing. A pedal already down in `controls` counts as pressed at the
    /// first sample, and so stays silent.
    pub fn new(sample_rate_hz: f32, controls: &PedalDroneControls) -> Self {
        let params = controls.drone_params();
        let mut stage = Self {
            capture: RootCapture::new(sample_rate_hz),
            root_hz: params.root_hz,
            drone: Drone::new(
                sample_rate_hz,
                &DroneParams {
                    gate: false,
                    ..params.clone()
                },
            ),
            controls: controls.clone(),
            params,
            state: PedalState::Up,
        };
        stage.update_drone();
        stage
    }

    /// What the pedal is doing, and the root the pad took.
    pub fn state(&self) -> PedalState {
        self.state
    }

    /// The root a press would take now. `None` when nothing recent has one, and also when only the
    /// note or strum that is still being analysed could give one.
    pub fn recent_root(&self) -> Option<CapturedRoot> {
        self.capture.held(RECENT_S)
    }

    /// As [`Processor::tick`], without ever running the root analysis. See the module docs.
    #[inline]
    pub fn tick_deferred(&mut self, input: Frame) -> Frame {
        let input = input.map(sanitize);
        self.capture.tick(mono(input));
        self.sound(input)
    }

    /// Hand the root analysis that is due over to `job`. `false`, with `job` untouched, when none
    /// is. One that is not taken stays due until the next note or strum.
    pub fn take_analysis(&mut self, job: &mut RootJob) -> bool {
        self.capture.take_job(job)
    }

    /// Take the answer of a job from [`take_analysis`](Self::take_analysis). It counts from the next
    /// sample on, and not at all once another note or strum has started. After a reset, drop the
    /// answers to jobs taken before it.
    pub fn answer(&mut self, answer: &RootAnswer) {
        self.capture.resolve(answer);
    }

    /// Follow the pedal and mix the pad into one sanitised frame.
    #[inline]
    fn sound(&mut self, input: Frame) -> Frame {
        self.follow_pedal();
        let pad = self.drone.tick([0.0; 2]);
        if pad == [0.0; 2] {
            input
        } else {
            [input[0] + pad[0], input[1] + pad[1]]
        }
    }

    fn update_drone(&mut self) {
        self.drone.set_params(&DroneParams {
            root_hz: self.root_hz,
            gate: matches!(self.state, PedalState::Sounding(_)),
            ..self.params.clone()
        });
    }

    /// Follow the pedal, and a press that waits for its root.
    #[inline]
    fn follow_pedal(&mut self) {
        let event = match (self.params.gate, self.state) {
            (true, PedalState::Up) => self.capture.event(),
            (true, PedalState::Waiting { event }) => event,
            (false, PedalState::Up) | (true, _) => return,
            (false, _) => {
                self.state = PedalState::Up;
                self.update_drone();
                return;
            }
        };
        let held = self.recent_root();
        self.state = match held {
            // Later than the pressed event only when that one never got a root.
            Some(root) if root.event >= event => PedalState::Sounding(root),
            _ if self.capture.pending() => PedalState::Waiting { event },
            Some(root) => PedalState::Sounding(root),
            None => PedalState::Silent,
        };
        if let PedalState::Sounding(root) = self.state {
            self.root_hz = root.hz;
            self.update_drone();
        }
    }
}

impl Processor for PedalDrone {
    type Params = PedalDroneControls;

    /// Retarget to a new sample rate, forgetting what was heard. A rate that is not positive and
    /// finite is ignored.
    fn set_sample_rate(&mut self, hz: f32) {
        if hz.is_finite() && hz > 0.0 {
            self.capture = RootCapture::new(hz);
            self.drone.set_sample_rate(hz);
        }
    }

    /// Set the controls. The pedal takes effect at the next sample. Controls equal to the ones in
    /// force do nothing, so it is cheap to call every block.
    fn set_params(&mut self, controls: &PedalDroneControls) {
        if *controls == self.controls {
            return;
        }
        self.controls = controls.clone();
        self.params = controls.drone_params();
        self.update_drone();
    }

    fn tick(&mut self, input: Frame) -> Frame {
        let input = input.map(sanitize);
        if self.capture.tick(mono(input)) {
            self.capture.analyse();
        }
        self.sound(input)
    }

    /// Silence, with everything heard forgotten. The controls are kept.
    fn reset(&mut self) {
        self.capture.reset();
        self.drone.reset();
        self.state = PedalState::Up;
        self.update_drone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::root_capture::RootSource;
    use core::f32::consts::TAU;

    const FS: f32 = 48_000.0;

    fn at(seconds: f32) -> usize {
        (seconds * FS) as usize
    }

    /// `seconds` of input with each `(start, notes, gain)` plucked into it. Notes are MIDI numbers.
    fn play(seconds: f32, plucks: &[(f32, &[i32], f32)]) -> Vec<Frame> {
        let mut x = vec![[0.0f32; 2]; at(seconds)];
        for &(start, notes, gain) in plucks {
            for (n, frame) in x[at(start)..].iter_mut().enumerate() {
                let t = n as f32 / FS;
                for (j, note) in notes.iter().enumerate() {
                    let f = 440.0 * ((*note - 69) as f32 / 12.0).exp2();
                    for k in 1..=8 {
                        let k = k as f32;
                        let v = gain * 0.1 / k
                            * (-t * (1.5 + 0.8 * k)).exp()
                            * (TAU * ((f * k * t) % 1.0) + 1.7 * j as f32 + 0.9 * k).sin();
                        frame[0] += v;
                        frame[1] += 0.8 * v;
                    }
                }
            }
        }
        x
    }

    const A: &[i32] = &[57];
    const D: &[i32] = &[62];
    /// A strummed G major with its root at the bottom, and C major.
    const G_MAJOR: &[i32] = &[43, 47, 50, 55, 59, 67];
    const C_MAJOR: &[i32] = &[48, 52, 55, 60, 64];

    /// Fast envelope, so tests are short.
    fn controls(pedal: bool) -> PedalDroneControls {
        let mut c = PedalDroneControls::default();
        for (name, value) in [
            ("gate", f32::from(u8::from(pedal))),
            ("attack_ms", 20.0),
            ("release_ms", 100.0),
        ] {
            let i = PEDAL_DRONE_PARAMS
                .iter()
                .position(|p| p.name == name)
                .unwrap();
            c.positions[i] = PEDAL_DRONE_PARAMS[i].to_normalised(value);
        }
        c
    }

    /// Run `x` with the pedal moved at each `(seconds, down)`. Returns the output and the state
    /// after every sample.
    fn run(x: &[Frame], pedal: &[(f32, bool)]) -> (Vec<Frame>, Vec<PedalState>) {
        let mut stage = PedalDrone::new(FS, &controls(false));
        x.iter()
            .enumerate()
            .map(|(n, frame)| {
                if let Some((_, down)) = pedal.iter().find(|(s, _)| at(*s) == n) {
                    stage.set_params(&controls(*down));
                }
                (stage.tick(*frame), stage.state())
            })
            .unzip()
    }

    fn root(state: PedalState) -> CapturedRoot {
        match state {
            PedalState::Sounding(root) => root,
            other => panic!("not sounding: {other:?}"),
        }
    }

    fn near(hz: f32, note: i32) -> bool {
        let want = 440.0 * ((note - 69) as f32 / 12.0).exp2();
        (1200.0 * (hz / want).log2()).abs() < 5.0
    }

    #[test]
    fn a_press_after_a_note_starts_the_pad_on_it_in_the_register() {
        // E2 is the bottom of the register and D# the top; A4 comes down two octaves.
        for (played, sounds) in [(40, 40), (57, 45), (69, 45), (62, 50), (75, 51), (76, 40)] {
            let x = play(1.0, &[(0.1, &[played], 1.0)]);
            let (y, state) = run(&x, &[(0.7, true)]);
            assert_eq!(y[..at(0.7)], x[..at(0.7)], "dry until the press");
            assert_ne!(y[at(0.75)..], x[at(0.75)..]);
            let got = root(state[at(0.7)]);
            assert!(near(got.hz, sounds), "{played}: {got:?}");
            assert_eq!(got.source, RootSource::Note);
        }
    }

    #[test]
    fn a_press_after_a_strum_starts_the_pad_on_its_root() {
        for (notes, sounds) in [(G_MAJOR, 43), (C_MAJOR, 48)] {
            let (_, state) = run(&play(1.5, &[(0.1, notes, 1.0)]), &[(1.2, true)]);
            let got = root(state[at(1.2)]);
            assert!(near(got.hz, sounds), "{got:?}");
            assert_eq!(got.source, RootSource::Chord);
        }
    }

    #[test]
    fn an_instrument_off_a440_tunes_the_pad() {
        // A3 30 cents sharp.
        let hz = 220.0 * (30.0f32 / 1200.0).exp2();
        let x: Vec<Frame> = (0..at(0.8))
            .map(|n| [0.3 * (TAU * ((hz * n as f32 / FS) % 1.0)).sin(); 2])
            .collect();
        let got = root(run(&x, &[(0.6, true)]).1[at(0.6)]);
        assert!((got.hz - hz / 2.0).abs() < 0.2, "{got:?}");
    }

    #[test]
    fn other_notes_while_held_change_nothing_in_the_pad() {
        let alone = play(2.5, &[(0.1, A, 1.0)]);
        let more = play(2.5, &[(0.1, A, 1.0), (1.0, D, 1.5), (1.6, G_MAJOR, 1.0)]);
        let pedal = [(0.6, true), (2.2, false)];
        let (y_alone, _) = run(&alone, &pedal);
        let (y_more, state) = run(&more, &pedal);
        assert_eq!(root(state[at(2.1)]), root(state[at(0.6)]));
        for n in 0..alone.len() {
            let pad = |y: &[Frame], x: &[Frame]| y[n][0] - x[n][0];
            assert!((pad(&y_alone, &alone) - pad(&y_more, &more)).abs() < 1e-6);
        }
    }

    #[test]
    fn a_release_fades_to_the_dry_input_in_release_ms() {
        let x = play(1.5, &[(0.1, A, 1.0)]);
        let (y, state) = run(&x, &[(0.6, true), (1.0, false)]);
        assert_eq!(state[at(1.0)], PedalState::Up);
        assert_ne!(y[at(1.0)..at(1.08)], x[at(1.0)..at(1.08)]);
        let silent = at(1.1) + 2;
        assert_eq!(y[silent..], x[silent..]);
    }

    #[test]
    fn a_press_with_nothing_recent_stays_silent_until_the_next_press() {
        // Nothing played before the press, then a note while the pedal is down.
        let x = play(1.6, &[(0.5, A, 1.0)]);
        let (y, state) = run(&x, &[(0.2, true), (1.2, false), (1.3, true)]);
        assert_eq!(state[at(1.1)], PedalState::Silent);
        assert_eq!(y[..at(1.3)], x[..at(1.3)]);
        assert!(near(root(state[at(1.3)]).hz, 45));

        // A note that has been over for too long.
        let x = play(RECENT_S + 1.0, &[(0.1, A, 1.0)]);
        let late = RECENT_S + 0.2;
        let (y, state) = run(&x, &[(late, true)]);
        assert_eq!(state[at(late)], PedalState::Silent);
        assert_eq!(y, x);
        let (_, state) = run(&x, &[(RECENT_S, true)]);
        assert!(near(root(state[at(RECENT_S)]).hz, 45));
    }

    #[test]
    fn a_pedal_down_from_the_start_is_silent() {
        let x = play(1.0, &[(0.1, A, 1.0)]);
        let mut stage = PedalDrone::new(FS, &controls(true));
        let mut y = x.clone();
        stage.process_block(&mut y);
        assert_eq!(y, x);
        assert_eq!(stage.state(), PedalState::Silent);
    }

    #[test]
    fn a_press_right_after_an_onset_waits_for_the_new_root() {
        let x = play(1.5, &[(0.1, A, 1.0), (0.9, C_MAJOR, 1.0)]);
        let (y, state) = run(&x, &[(0.95, true)]);
        assert!(matches!(state[at(0.95)], PedalState::Waiting { .. }));
        assert_eq!(y[..at(1.07)], x[..at(1.07)]);
        assert!(near(root(state[at(1.1)]).hz, 48));
        // Released before the root is known: nothing sounds.
        let (y, _) = run(&x, &[(0.95, true), (1.0, false)]);
        assert_eq!(y, x);
    }

    #[test]
    fn a_press_during_a_fade_takes_the_new_root() {
        let x = play(1.6, &[(0.1, A, 1.0), (0.9, D, 1.0)]);
        let (_, state) = run(&x, &[(0.6, true), (1.27, false), (1.3, true)]);
        assert!(near(root(state[at(1.2)]).hz, 45));
        assert!(near(root(state[at(1.3)]).hz, 50));
    }

    /// Sum of two inputs of one length.
    fn mix(a: &[Frame], b: &[Frame]) -> Vec<Frame> {
        a.iter()
            .zip(b)
            .map(|(a, b)| [a[0] + b[0], a[1] + b[1]])
            .collect()
    }

    #[test]
    fn a_damped_tail_keeps_the_root_and_a_soft_note_after_it_counts() {
        // G major, damped at 0.6 s down to `ring` of itself.
        let damped = |ring: f32| {
            let mut x = play(1.6, &[(0.1, G_MAJOR, 1.0)]);
            for (n, f) in x.iter_mut().enumerate().skip(at(0.6)) {
                let gain = (-((n - at(0.6)) as f32) / (0.03 * FS)).exp().max(ring);
                *f = f.map(|v| v * gain);
            }
            x
        };
        // Other strings sound faintly over what still rings.
        let x = mix(&damped(0.15), &play(1.6, &[(0.9, &[66, 70, 73], 0.05)]));
        assert!(near(root(run(&x, &[(1.4, true)]).1[at(1.4)]).hz, 43));
        // As faint a note, but out of silence.
        let x = mix(&damped(0.0), &play(1.6, &[(1.0, D, 0.06)]));
        assert!(near(root(run(&x, &[(1.4, true)]).1[at(1.4)]).hz, 50));
    }

    /// The chord analyzer lets much brown noise through, so the onset detector has to stop it. It
    /// starts at once, which is an onset, but one too old to count when the pedal goes down.
    #[test]
    fn steady_noise_is_rarely_captured() {
        for (pole, allowed) in [(0.998f32, 1), (0.0, 0)] {
            let mut captured = 0;
            for seed in 1..=10u32 {
                let (mut state, mut low) = (seed.wrapping_mul(2_654_435_761), 0.0f32);
                let x: Vec<Frame> = (0..at(9.0))
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 17;
                        state ^= state << 5;
                        let white = 0.2 * (state as f32 / u32::MAX as f32 - 0.5);
                        low = pole * low + (1.0 - pole * pole).sqrt() * white;
                        [low; 2]
                    })
                    .collect();
                let (_, state) = run(&x, &[(8.5, true)]);
                captured += usize::from(state[x.len() - 1] != PedalState::Silent);
            }
            assert!(captured <= allowed, "pole {pole}: {captured} of 10");
        }
    }

    #[test]
    fn output_does_not_depend_on_the_chunking() {
        let x = play(1.6, &[(0.1, A, 1.0), (0.9, C_MAJOR, 1.0)]);
        let render = |chunk: usize| {
            let mut stage = PedalDrone::new(FS, &controls(false));
            let mut y = x.clone();
            let (before, after) = y.split_at_mut(at(0.5));
            before
                .chunks_mut(chunk)
                .for_each(|c| stage.process_block(c));
            stage.set_params(&controls(true));
            after.chunks_mut(chunk).for_each(|c| stage.process_block(c));
            y
        };
        let whole = render(x.len());
        assert_ne!(whole, x);
        for chunk in [1, 31, 32, 480] {
            assert_eq!(render(chunk), whole, "{chunk}");
        }
    }

    /// As [`run`], in blocks as the firmware does it: the pedal moves at a block start, and each
    /// analysis is answered `late` blocks after the one it was taken in. `lane_free(block)` says
    /// whether a job may be taken then. Returns the state after every block.
    fn run_deferred(
        x: &[Frame],
        pedal: &[(f32, bool)],
        late: usize,
        lane_free: impl Fn(usize) -> bool,
    ) -> Vec<PedalState> {
        let mut stage = PedalDrone::new(FS, &controls(false));
        let mut job = RootJob::empty();
        let mut in_flight: Option<(usize, RootAnswer)> = None;
        x.chunks(BLOCK)
            .enumerate()
            .map(|(b, frames)| {
                if let Some((_, down)) = pedal.iter().find(|(s, _)| at(*s) / BLOCK == b) {
                    stage.set_params(&controls(*down));
                }
                if let Some((_, answer)) = in_flight.take_if(|(due, _)| *due <= b) {
                    stage.answer(&answer);
                }
                for frame in frames {
                    stage.tick_deferred(*frame);
                }
                if in_flight.is_none() && lane_free(b) && stage.take_analysis(&mut job) {
                    in_flight = Some((b + 1 + late, job.run()));
                }
                stage.state()
            })
            .collect()
    }

    const BLOCK: usize = 32;

    fn block(seconds: f32) -> usize {
        at(seconds) / BLOCK
    }

    #[test]
    fn late_answers_give_the_same_presses_and_roots() {
        let x = play(2.6, &[(0.1, A, 1.0), (0.9, C_MAJOR, 1.0), (1.7, D, 1.0)]);
        let presses = [
            // Long after a note, a strum and a note.
            vec![
                (0.55, true),
                (0.85, false),
                (1.3, true),
                (1.65, false),
                (2.2, true),
            ],
            // Right after each onset, so that the press waits.
            vec![
                (0.15, true),
                (0.5, false),
                (0.95, true),
                (1.4, false),
                (1.75, true),
            ],
            // Between the two analyses of the strum.
            vec![(1.15, true)],
        ];
        for pedal in &presses {
            let (_, inline) = run(&x, pedal);
            for late in [0, 1, 15, 60] {
                let deferred = run_deferred(&x, pedal, late, |_| true);
                for (press, down) in pedal {
                    if !down {
                        assert_eq!(deferred[block(*press)], PedalState::Up);
                        continue;
                    }
                    // Past the first analysis of a press that waits, and before any release.
                    let settled = press + 0.24;
                    let want = root(inline[at(settled)]);
                    let got = root(deferred[block(settled)]);
                    assert_eq!(got, want, "{late} blocks late, press at {press}");
                }
            }
        }
    }

    #[test]
    fn a_waiting_press_starts_later_by_the_delay_of_the_answer() {
        let x = play(1.0, &[(0.1, C_MAJOR, 1.0)]);
        let start = |late| {
            run_deferred(&x, &[(0.15, true)], late, |_| true)
                .iter()
                .position(|s| matches!(s, PedalState::Sounding(_)))
                .unwrap()
        };
        for late in [1, 15, 60] {
            assert_eq!(start(late), start(0) + late);
        }
    }

    #[test]
    fn an_answer_for_a_finished_event_is_ignored() {
        // The strum's answer is out when the next note starts. That note is loud enough to be the
        // root over the strum still ringing.
        let x = play(1.4, &[(0.1, C_MAJOR, 1.0), (0.32, D, 4.0)]);
        let state = run_deferred(&x, &[(1.2, true)], 60, |_| true);
        assert!(near(root(state[block(1.2)]).hz, 50));

        let mut stage = PedalDrone::new(FS, &controls(false));
        let mut job = RootJob::empty();
        for frame in &x[..at(0.3)] {
            stage.tick_deferred(*frame);
        }
        assert!(stage.take_analysis(&mut job));
        let answer = job.run();
        for frame in &x[at(0.3)..at(0.34)] {
            stage.tick_deferred(*frame);
        }
        let before = stage.recent_root();
        stage.answer(&answer);
        assert_eq!(stage.recent_root(), before);
        // Nor does a job that was never filled.
        stage.answer(&RootJob::empty().run());
        assert_eq!(stage.recent_root(), before);
    }

    #[test]
    fn a_job_not_taken_stays_due() {
        let x = play(1.0, &[(0.1, C_MAJOR, 1.0)]);
        let pedal = [(0.15, true)];
        // Nobody free for the first window, nor when the second falls due.
        let free = block(0.6);
        let state = run_deferred(&x, &pedal, 0, |b| b >= free);
        assert!(matches!(state[free], PedalState::Waiting { .. }));
        assert!(near(root(state[free + 1]).hz, 48));
        // And a job is handed out once.
        let mut stage = PedalDrone::new(FS, &controls(false));
        for frame in &x {
            stage.tick_deferred(*frame);
        }
        let mut job = RootJob::empty();
        assert!(stage.take_analysis(&mut job));
        assert!(!stage.take_analysis(&mut job));
    }

    /// The answer to the first window comes when the second has fallen due.
    #[test]
    fn a_late_first_answer_without_a_root_does_not_end_the_wait() {
        let mut stage = PedalDrone::new(FS, &controls(false));
        let x = play(0.6, &[(0.1, C_MAJOR, 1.0)]);
        for frame in &x[..at(0.3)] {
            stage.tick_deferred(*frame);
        }
        // The answer the analyzer gives to a window it can do nothing with.
        let mut first = RootJob::empty();
        assert!(stage.take_analysis(&mut first));
        first.silence();
        let nothing = first.run();
        stage.set_params(&controls(true));
        for frame in &x[at(0.3)..at(0.5)] {
            stage.tick_deferred(*frame);
        }
        stage.answer(&nothing);
        stage.tick_deferred([0.0; 2]);
        assert!(matches!(stage.state(), PedalState::Waiting { .. }));
        let mut second = RootJob::empty();
        assert!(stage.take_analysis(&mut second));
        stage.answer(&second.run());
        stage.tick_deferred([0.0; 2]);
        assert!(near(root(stage.state()).hz, 48));
    }

    #[test]
    fn the_recent_root_is_what_a_press_would_take() {
        let x = play(RECENT_S + 1.0, &[(0.1, A, 1.0)]);
        let mut stage = PedalDrone::new(FS, &controls(false));
        assert_eq!(stage.recent_root(), None);
        for frame in &x[..at(1.0)] {
            stage.tick(*frame);
        }
        let recent = stage.recent_root().unwrap();
        assert!(near(recent.hz, 45));
        let mut pressed = PedalDrone::new(FS, &controls(false));
        for frame in &x[..at(1.0)] {
            pressed.tick(*frame);
        }
        pressed.set_params(&controls(true));
        pressed.tick([0.0; 2]);
        assert_eq!(root(pressed.state()), recent);
        for frame in &x[at(1.0)..] {
            stage.tick(*frame);
        }
        assert_eq!(stage.recent_root(), None);
    }

    #[test]
    fn bad_samples_do_not_stick_and_reset_forgets() {
        let mut stage = PedalDrone::new(FS, &controls(false));
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            stage.tick([bad, 0.1]);
        }
        let mut y = play(0.6, &[(0.1, A, 1.0)]);
        stage.process_block(&mut y);
        stage.set_params(&controls(true));
        stage.tick([0.0; 2]);
        assert!(near(root(stage.state()).hz, 45));
        stage.reset();
        assert_eq!(stage.tick([0.25; 2]), [0.25; 2]);
        assert_eq!(stage.state(), PedalState::Silent);
    }

    #[test]
    fn controls_set_again_every_block_change_nothing() {
        let x = play(1.4, &[(0.1, A, 1.0), (0.5, C_MAJOR, 1.0)]);
        let render = |again: bool| {
            let mut stage = PedalDrone::new(FS, &controls(false));
            let mut y = x.clone();
            for (b, frames) in y.chunks_mut(BLOCK).enumerate() {
                let down = (block(0.3)..block(0.9)).contains(&b) || b >= block(1.1);
                let moved = [0.3, 0.9, 1.1].iter().any(|s| b == block(*s));
                if again || moved {
                    stage.set_params(&controls(down));
                }
                stage.process_block(frames);
            }
            y
        };
        let once = render(false);
        assert_ne!(once, x);
        assert_eq!(render(true), once);
    }

    #[test]
    fn odd_sample_rates_still_find_a_note() {
        for fs in [44_100.0f32, 96_000.0] {
            let mut stage = PedalDrone::new(fs, &controls(false));
            for n in 0..(0.5 * fs) as usize {
                stage.tick([0.3 * (TAU * ((220.0 * n as f32 / fs) % 1.0)).sin(); 2]);
            }
            stage.set_params(&controls(true));
            stage.tick([0.0; 2]);
            assert!(near(root(stage.state()).hz, 45), "{fs}");
        }
    }

    #[test]
    fn the_table_is_the_drones_without_its_root() {
        assert_eq!(PEDAL_DRONE_PARAMS[..], DRONE_PARAMS[1..]);
        assert_eq!(
            PedalDroneControls::default().drone_params(),
            DroneParams::default()
        );
    }
}
