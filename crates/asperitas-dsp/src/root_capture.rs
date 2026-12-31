//! Root capture: listens to an instrument and holds the root of the last thing played.
//!
//! [`RootCapture`] splits its mono input into *events*, one per note or strum, and keeps the root
//! of the last event that had one. It answers "what was just played" even when the event has partly
//! decayed, because the analysis window starts at the onset and not at the question.
//!
//! The chord analysis costs far more than one audio block may take on the device, so
//! [`tick`](RootCapture::tick) does not run it. It says when a window is due, and the window stays
//! due until the next event. The caller then does one of two things:
//!
//! - [`analyse`](RootCapture::analyse) runs the analysis on the spot.
//! - [`take_job`](RootCapture::take_job) copies the window into a [`RootJob`], which
//!   [`run`](RootJob::run)s wherever there is time for it. [`resolve`](RootCapture::resolve) takes
//!   the answer. The job holds everything the answer depends on, so a late answer is the same
//!   answer. If the next event starts first, the answer is dropped and the tracker's pitch stands in.
//!
//! Every count is in samples, so the result does not depend on how the input is chunked.
//!
//! # Onsets
//!
//! A peak follower on the high-passed input, read once per hop, has to rise 6 dB above its minimum
//! over the last 21 ms. The high-pass is what lets a strum be seen over one that still rings: the
//! attack is bright and the ring is not. It also hides rumble.
//!
//! A damped or beating tail rises that much too. So the level must also come within 12 dB of the
//! recent peak, which sinks slowly, or rise by 20 dB, which a tail seldom does and a soft note
//! after a loud damped strum does. An event that passes without such a rise is still dropped as a
//! tail if its window is 12 dB quieter than the event before.
//!
//! # Roots
//!
//! An event is analysed twice: after 180 ms, so that an answer is there for an early press, and
//! again when the window is full, after 341 ms. The more confident answer stands.
//!
//! - A chord gives its root's pitch class at A440.
//! - A single note gives the pitch tracker's frequency if the two agree on the pitch class, so the
//!   root is in tune with the instrument; otherwise the pitch class.
//! - With no answer from either analysis, or when the event ended before the first one (a fast
//!   run), the tracker's last steady pitch in the event stands in.
//! - With no steady pitch either, the event has no root and the previous one stays.
//!
//! The tracker does not decide between note and chord, because it is often confident on a chord and
//! sometimes wrong there.
//!
//! The root is folded into the octave from E2 (82.4 Hz) to D#3.
//!
//! The measurements behind the constants are in `docs/reference/pedal-drone.md`.

use crate::chord::{
    chord_root, ChordEstimate, ChordQuality, Decimator, CHORD_DECIMATION, CHORD_WINDOW,
};
use crate::math::sqrtf;
use crate::pitch::{PitchParams, PitchTracker, PITCH_PARAMS};
use crate::smooth::sanitize;
use core::f32::consts::PI;
use libm::{exp2f, expf as exp, log2f, powf, roundf};

/// Samples between onset decisions.
const HOP: usize = 128;
const HIGH_PASS_HZ: f32 = 1500.0;
const RELEASE_MS: f32 = 30.0;
const LOOK_BACK: usize = 8;
/// Amplitude ratio of an onset, 6 dB, and of one that cannot be a tail, 20 dB.
const RISE: f32 = 1.995;
const CLEAR_RISE: f32 = 10.0;
/// How far below what was played before a tail lies, as an amplitude ratio: 12 dB.
const TAIL: f32 = 0.251;
/// How fast the recent peak and loudness sink, in dB per second.
const PEAK_SINK_DB: f32 = 3.0;
/// Quietest onset, on the high-passed level: -70 dBFS.
const FLOOR: f32 = 3.2e-4;
/// Shortest time between two onsets.
const HOLD_OFF_S: f32 = 0.1;

/// Length of the first analysis window. The analyzer needs at least 0.17 s.
const FIRST_S: f32 = 0.18;
/// Time after an onset when the tracker's window still holds what sounded before.
const TRACKER_SETTLE_S: f32 = 0.064;
/// Hops in a row that must agree, within this many semitones, for a pitch to count as steady.
const STEADY_HOPS: u32 = 4;
const STEADY_SEMITONES: f32 = 0.5;

/// Lowest root given, as a MIDI note: E2.
const LOW_ROOT: i32 = 40;

/// How a [`CapturedRoot`] was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootSource {
    /// A single note.
    Note,
    /// The root of several notes.
    Chord,
}

/// The root of one event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CapturedRoot {
    /// Between E2 and D#3, give or take half a semitone.
    pub hz: f32,
    pub source: RootSource,
    /// The chord analyzer's confidence, 0 to 1. 0 when only the pitch tracker heard the event.
    pub confidence: f32,
    /// The event it belongs to, as [`RootCapture::event`] numbers them.
    pub event: u32,
}

/// One analysis to run away from the capture, with its own copy of the window: about 8 KB.
pub struct RootJob {
    window: [f32; CHORD_WINDOW],
    due: Due,
    rate_hz: f32,
    event: u32,
}

impl RootJob {
    /// A job to be filled by [`RootCapture::take_job`]. Its answer resolves nothing.
    pub const fn empty() -> Self {
        Self {
            window: [0.0; CHORD_WINDOW],
            due: Due {
                len: 0,
                pitch_hz: 0.0,
            },
            rate_hz: 0.0,
            event: 0,
        }
    }

    /// Blank the window, for an answer without a root.
    #[cfg(test)]
    pub(crate) fn silence(&mut self) {
        self.window.fill(0.0);
    }

    /// Run the analysis. This is the slow part.
    pub fn run(&self) -> RootAnswer {
        RootAnswer {
            estimate: chord_root(&self.window[..self.due.len], self.rate_hz),
            due: self.due,
            event: self.event,
        }
    }
}

/// What a [`RootJob`] found, for [`RootCapture::resolve`].
#[derive(Clone, Copy, Debug)]
pub struct RootAnswer {
    estimate: ChordEstimate,
    due: Due,
    event: u32,
}

impl RootAnswer {
    /// The event it is for, as [`RootCapture::event`] numbers them.
    pub fn event(&self) -> u32 {
        self.event
    }

    /// Whether it came from the full window rather than the first, shorter one.
    pub fn full_window(&self) -> bool {
        self.due.len == CHORD_WINDOW
    }
}

/// A window to analyse, and what else the answer depends on, as of the sample it fell due.
#[derive(Clone, Copy, Debug)]
struct Due {
    /// How much of the window. It keeps growing after the first analysis fell due.
    len: usize,
    /// The tracker's steady pitch, or 0.
    pitch_hz: f32,
}

/// What [`OnsetDetector::tick`] has to say about a sample.
enum Heard {
    MidHop,
    /// A hop ended with no onset in it.
    Hop,
    /// An event started. `clear` if it rose by [`CLEAR_RISE`].
    Onset {
        clear: bool,
    },
}

/// Finds onsets in the input. See the module docs.
struct OnsetDetector {
    high_pass_k: f32,
    release: f32,
    peak_sink: f32,
    hold_off_hops: u32,
    low: f32,
    level: f32,
    /// Levels of the last hops, in no particular order past the write position.
    history: [f32; LOOK_BACK],
    head: usize,
    recent_peak: f32,
    held_off: u32,
    count: usize,
}

impl OnsetDetector {
    fn new(rate: f32) -> Self {
        let hops_per_s = rate / HOP as f32;
        Self {
            high_pass_k: 1.0 - exp(-2.0 * PI * HIGH_PASS_HZ / rate),
            release: exp(-1000.0 / (RELEASE_MS * rate)),
            peak_sink: powf(10.0, -PEAK_SINK_DB / 20.0 / hops_per_s),
            hold_off_hops: (HOLD_OFF_S * hops_per_s) as u32,
            low: 0.0,
            level: 0.0,
            history: [0.0; LOOK_BACK],
            head: 0,
            recent_peak: 0.0,
            held_off: 0,
            count: 0,
        }
    }

    #[inline]
    fn tick(&mut self, x: f32) -> Heard {
        self.low = sanitize(self.low + self.high_pass_k * (x - self.low));
        self.level = sanitize((x - self.low).abs().max(self.level * self.release));
        self.count += 1;
        if self.count < HOP {
            return Heard::MidHop;
        }
        self.count = 0;

        let before = self.history.iter().fold(f32::MAX, |m, v| m.min(*v));
        let clear = self.level >= CLEAR_RISE * before;
        let rises = clear || (self.level >= RISE * before && self.level >= TAIL * self.recent_peak);
        let onset = rises && self.level >= FLOOR && self.held_off == 0;
        self.held_off = if onset {
            self.hold_off_hops
        } else {
            self.held_off.saturating_sub(1)
        };
        self.recent_peak = (self.recent_peak * self.peak_sink).max(self.level);
        self.history[self.head] = self.level;
        self.head = (self.head + 1) % LOOK_BACK;
        if onset {
            Heard::Onset { clear }
        } else {
            Heard::Hop
        }
    }
}

/// The tracker's pitch over one event.
#[derive(Clone, Copy, Default)]
struct SteadyPitch {
    hops: u32,
    last_hz: f32,
    run: u32,
    /// The latest pitch that held for [`STEADY_HOPS`]; 0 before one has.
    hz: f32,
}

/// Holds the root of the last note or strum. See the module docs.
pub struct RootCapture {
    sample_rate_hz: f32,
    onset: OnsetDetector,
    tracker: PitchTracker,
    decimator: Decimator,
    /// Decimated input from the current event's onset on.
    window: [f32; CHORD_WINDOW],
    filled: usize,
    first_len: usize,
    settle_hops: u32,
    event: u32,
    /// The analysis of the current event that nobody has run or taken yet.
    due: Option<Due>,
    /// The current event has a root, or has none to give.
    answered: bool,
    /// The current event rose by [`CLEAR_RISE`].
    clear: bool,
    /// The current event is the tail of the one before it, and not something played.
    tail: bool,
    /// RMS of the last event that was not a tail, sinking by [`PEAK_SINK_DB`] from its onset on.
    loudness: f32,
    /// Samples since that event's onset.
    loudness_age: u32,
    pitch: SteadyPitch,
    /// Samples since the current event's onset and since the held root's.
    event_age: u32,
    held_age: u32,
    held: Option<CapturedRoot>,
}

impl RootCapture {
    /// Nothing heard yet. The chord analyzer needs a rate of at most 96 kHz for a full-length
    /// window; above that only single notes are found. A rate that is not positive and finite
    /// becomes 48 kHz.
    pub fn new(sample_rate_hz: f32) -> Self {
        let rate = if sample_rate_hz.is_finite() && sample_rate_hz > 0.0 {
            sample_rate_hz
        } else {
            48_000.0
        };
        let decimated = rate / CHORD_DECIMATION as f32;
        Self {
            sample_rate_hz: rate,
            onset: OnsetDetector::new(rate),
            tracker: PitchTracker::new(rate, &PitchParams::default()),
            decimator: Decimator::new(rate),
            window: [0.0; CHORD_WINDOW],
            filled: 0,
            first_len: ((FIRST_S * decimated) as usize).clamp(1, CHORD_WINDOW),
            settle_hops: (TRACKER_SETTLE_S * rate / HOP as f32) as u32,
            event: 0,
            due: None,
            answered: true,
            clear: false,
            tail: false,
            loudness: 0.0,
            loudness_age: 0,
            pitch: SteadyPitch::default(),
            event_age: 0,
            held_age: 0,
            held: None,
        }
    }

    /// Feed one mono sample. `true` when a window has just fallen due: call
    /// [`analyse`](Self::analyse) now or [`take_job`](Self::take_job) at any time. A non-finite
    /// sample counts as silence.
    #[inline]
    pub fn tick(&mut self, x: f32) -> bool {
        let x = sanitize(x);
        self.event_age = self.event_age.saturating_add(1);
        self.held_age = self.held_age.saturating_add(1);
        self.loudness_age = self.loudness_age.saturating_add(1);
        self.tracker.tick(x);
        let sample = self.decimator.tick(x);
        match self.onset.tick(x) {
            Heard::Onset { clear } => {
                self.start_event(clear);
                return false;
            }
            Heard::Hop => self.follow_pitch(),
            Heard::MidHop => {}
        }
        let Some(y) = sample else { return false };
        if self.event == 0 || self.tail || self.filled == CHORD_WINDOW {
            return false;
        }
        self.window[self.filled] = y;
        self.filled += 1;
        if self.filled == self.first_len {
            self.judge_loudness();
            self.answered |= self.tail;
        }
        if self.tail || (self.filled != self.first_len && self.filled != CHORD_WINDOW) {
            return false;
        }
        self.due = Some(Due {
            len: self.filled,
            pitch_hz: self.pitch.hz,
        });
        true
    }

    /// Run the analysis that is due, if one is, and take its answer.
    pub fn analyse(&mut self) {
        if let Some(due) = self.due.take() {
            let answer = RootAnswer {
                estimate: chord_root(&self.window[..due.len], self.window_rate_hz()),
                due,
                event: self.event,
            };
            self.resolve(&answer);
        }
    }

    /// Hand the analysis that is due over to `job`. `false`, with `job` untouched, when none is.
    pub fn take_job(&mut self, job: &mut RootJob) -> bool {
        let Some(due) = self.due.take() else {
            return false;
        };
        job.window[..due.len].copy_from_slice(&self.window[..due.len]);
        job.due = due;
        job.rate_hz = self.window_rate_hz();
        job.event = self.event;
        true
    }

    fn window_rate_hz(&self) -> f32 {
        self.sample_rate_hz / CHORD_DECIMATION as f32
    }

    /// The number of the current event; 0 before the first.
    pub fn event(&self) -> u32 {
        self.event
    }

    /// Whether the current event may still get its first answer.
    pub fn pending(&self) -> bool {
        !self.answered
    }

    /// Take the answer of a job. Ignored once another event has started. After a
    /// [`reset`](Self::reset) events are numbered from the start again, so the caller must drop
    /// answers from before it.
    pub fn resolve(&mut self, answer: &RootAnswer) {
        let RootAnswer {
            estimate,
            due,
            event,
        } = *answer;
        if event != self.event || event == 0 {
            return;
        }
        self.answered |= estimate.root.is_some() || due.len == CHORD_WINDOW;
        let root = match (estimate.root, estimate.quality) {
            (Some(root), Some(quality)) => {
                let note = LOW_ROOT + (i32::from(root) - LOW_ROOT).rem_euclid(12);
                let tuned = fold(due.pitch_hz);
                match (quality, tuned) {
                    (ChordQuality::Note, Some((heard, hz))) if heard == note => {
                        Some((hz, RootSource::Note))
                    }
                    (ChordQuality::Note, _) => Some((note_hz(note), RootSource::Note)),
                    _ => Some((note_hz(note), RootSource::Chord)),
                }
            }
            _ => None,
        };
        match root {
            Some((hz, source)) => self.hold(CapturedRoot {
                hz,
                source,
                confidence: estimate.confidence,
                event,
            }),
            None if self.answered => self.hold_pitch(due.pitch_hz),
            None => {}
        }
    }

    /// The root of the last event that had one, if that event began at most `max_age_s` ago.
    pub fn held(&self, max_age_s: f32) -> Option<CapturedRoot> {
        self.held
            .filter(|_| self.held_age as f32 <= max_age_s * self.sample_rate_hz)
    }

    /// Forget everything heard.
    pub fn reset(&mut self) {
        self.onset = OnsetDetector::new(self.sample_rate_hz);
        self.tracker.reset();
        self.decimator.reset();
        self.filled = 0;
        self.event = 0;
        self.due = None;
        self.answered = true;
        self.loudness = 0.0;
        self.pitch = SteadyPitch::default();
        self.held = None;
    }

    fn start_event(&mut self, clear: bool) {
        if !self.answered {
            if self.filled < self.first_len {
                self.judge_loudness();
            }
            if !self.tail {
                self.hold_pitch(self.pitch.hz);
            }
        }
        // Skips 0, which means no event.
        self.event = self.event.wrapping_add(1).max(1);
        self.event_age = 0;
        self.due = None;
        self.answered = false;
        self.clear = clear;
        self.tail = false;
        self.filled = 0;
        self.pitch = SteadyPitch::default();
    }

    /// Decide from the window so far whether the current event is only a tail.
    fn judge_loudness(&mut self) {
        let energy: f32 = self.window[..self.filled].iter().map(|v| v * v).sum();
        let rms = sqrtf(energy / self.filled.max(1) as f32);
        let seconds = self.loudness_age as f32 / self.sample_rate_hz;
        let before = self.loudness * powf(10.0, -PEAK_SINK_DB / 20.0 * seconds);
        self.tail = !self.clear && rms < TAIL * before;
        if !self.tail {
            self.loudness = rms;
            self.loudness_age = self.event_age;
        }
    }

    /// Keep `root` unless this event already has a more confident one.
    fn hold(&mut self, root: CapturedRoot) {
        let better =
            |held: CapturedRoot| held.event != root.event || root.confidence >= held.confidence;
        if self.held.is_none_or(better) {
            self.held = Some(root);
            self.held_age = self.event_age;
        }
    }

    /// Let the tracker's steady pitch, if it is not 0, stand in for the current event.
    fn hold_pitch(&mut self, pitch_hz: f32) {
        if let Some((_, hz)) = fold(pitch_hz) {
            self.hold(CapturedRoot {
                hz,
                source: RootSource::Note,
                confidence: 0.0,
                event: self.event,
            });
        }
    }

    /// Once per hop: follow the tracker through the current event.
    fn follow_pitch(&mut self) {
        let p = &mut self.pitch;
        p.hops = p.hops.saturating_add(1);
        let hz = self.tracker.estimate_hz();
        let sure = self.tracker.confidence() >= PITCH_PARAMS[0].default && hz > 0.0;
        if !sure || p.hops <= self.settle_hops {
            p.run = 0;
            return;
        }
        let agrees = p.run > 0 && (12.0 * log2f(hz / p.last_hz)).abs() <= STEADY_SEMITONES;
        p.run = if agrees { p.run.saturating_add(1) } else { 1 };
        p.last_hz = hz;
        if p.run >= STEADY_HOPS {
            p.hz = hz;
        }
    }
}

/// Frequency of a MIDI note.
fn note_hz(note: i32) -> f32 {
    440.0 * exp2f((note - 69) as f32 / 12.0)
}

/// The nearest note to `hz`, moved by octaves into the register, and `hz` moved with it. Folding
/// the note and not the frequency keeps a slightly flat E at the bottom of the register.
fn fold(hz: f32) -> Option<(i32, f32)> {
    if hz <= 0.0 {
        return None;
    }
    let heard = roundf(69.0 + 12.0 * log2f(hz / 440.0)) as i32;
    let note = LOW_ROOT + (heard - LOW_ROOT).rem_euclid(12);
    Some((note, hz * exp2f(((note - heard) / 12) as f32)))
}
