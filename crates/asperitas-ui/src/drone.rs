//! The pedal drone's screens: a home screen that shows what the inputs work right now, under the same
//! value overlay as the resonator's.

use crate::draw::{DRONE_BAR_FILL, WIDE_FILL};
use crate::ui::{scale, Overlay, ACTIVE_PEAK, KNOB_THRESHOLD};
use crate::{Bar, Note, Source, Value, View};
use asperitas_dsp::{DroneEchoControls, PedalState, DRONE_ECHO_KNOB_COUNT, DRONE_ECHO_PARAMS};
use asperitas_pod::drone_surface::control::{
    CUTOFF, ECHO_FEEDBACK, ECHO_LENGTH, ECHO_MIX, ECHO_ON, GATE, RESONANCE,
};
use asperitas_pod::drone_surface::{DroneSurface, Layer};
use asperitas_pod::load::Load;
use core::fmt::Write;
use heapless::String;
use libm::roundf;

/// Name of each control in [`DRONE_ECHO_PARAMS`]. The knobs' ones fit the home screen's 8 characters.
const LABELS: [&str; DRONE_ECHO_KNOB_COUNT] = [
    "LEVEL",
    "CUTOFF",
    "RESONANCE",
    "PEDAL",
    "ATTACK",
    "RELEASE",
    "DETUNE",
    "SAW",
    "DECAY",
    "SUSTAIN",
    "ECHO",
    "ECHO MIX",
    "ECHO LENGTH",
    "FEEDBACK",
    "ECHO WIDTH",
    "ECHO OCTAVES",
    "ECHO SMEAR",
    "ECHO SOFTEN",
    "ECHO DRIFT",
    "REVERB MIX",
    "REVERB DECAY",
];

/// How far a position moves before the home screen follows it. A knob at rest stays below this, so it
/// never causes a redraw, and it is too small to see.
const REST: f32 = 0.001;

/// What the audio side reports for the display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DroneMeters {
    pub pedal: PedalState,
    /// The root a press would take now.
    pub recent_hz: Option<f32>,
    /// Largest input sample since the last snapshot, full scale 1.0.
    pub input_peak: f32,
    /// The processor load. `None` leaves its line off the screen.
    pub load: Option<Load>,
}

/// Everything the display needs at one moment of the pedal drone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DroneSnapshot {
    positions: [f32; DRONE_ECHO_KNOB_COUNT],
    knobs: [f32; 2],
    layer: Layer,
    held: [bool; 2],
    meters: DroneMeters,
}

impl DroneSnapshot {
    /// `controls` are the ones in effect: the surface's positions for `knobs`, with any host override
    /// merged in. The surface does not see host overrides, so every shown value comes from
    /// `controls`. `knobs` are the raw readings.
    pub fn new(
        surface: &DroneSurface,
        controls: &DroneEchoControls,
        knobs: [f32; 2],
        meters: DroneMeters,
    ) -> Self {
        Self {
            positions: controls.positions,
            knobs,
            layer: surface.layer(),
            held: surface.held_knobs(),
            meters,
        }
    }
}

/// What the pedal is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pedal {
    Up,
    /// Down, and the root is not known yet.
    Waiting,
    Sounding,
    /// Down with nothing recent to take a root from.
    NoRoot,
}

/// The echo's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EchoLine {
    pub on: bool,
    pub length_ms: u16,
    pub mix_pct: u8,
    pub feedback_pct: u8,
}

/// The control a knob works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnobLine {
    pub label: &'static str,
    /// Its tick is where the knob is, while the control still waits for it to move.
    pub bar: Bar,
    pub text: String<12>,
}

/// The home screen's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroneHome {
    /// The pad's root, or with the pedal up the one a press would take.
    pub note: Option<Note>,
    pub pedal: Pedal,
    pub echo: EchoLine,
    /// What is held to select the controls below. `None` when nothing is.
    pub held: Option<&'static str>,
    /// What the encoder works.
    pub encoder: String<16>,
    /// What the two knobs work.
    pub knobs: [KnobLine; 2],
    /// The processor load line, when there is one.
    pub load: Option<Load>,
}

/// What the screens remember between snapshots. The arrays are `None` before the first one.
#[derive(Clone, Debug, Default)]
pub struct DroneState {
    /// The snapshot as of the last activity.
    touched: Option<DroneSnapshot>,
    /// Per control, the position a change is measured from.
    reference: Option<[f32; DRONE_ECHO_KNOB_COUNT]>,
    /// The positions and knobs shown, which follow the real ones in steps of [`REST`].
    settled: Option<([f32; DRONE_ECHO_KNOB_COUNT], [f32; 2])>,
    overlay: Overlay,
    /// What was held and what the pedal did when the overlay was last looked at.
    under: Option<(Layer, Pedal)>,
}

fn apart(a: f32, b: f32, distance: f32) -> bool {
    (a - b).abs() > distance
}

fn settle<const N: usize>(shown: &mut [f32; N], new: &[f32; N]) {
    for (shown, new) in shown.iter_mut().zip(new) {
        if apart(*shown, *new, REST) {
            *shown = *new;
        }
    }
}

/// Activity is audio on the input, a pedal that is down, a control or a knob that moves, a button, or
/// the audio path ending.
///
/// A value overlay covers the home screen. The pedal opens none, and closes an open one as holding or
/// letting go of a button does, because the home screen shows what those do.
impl Source for DroneSnapshot {
    type State = DroneState;

    fn active(&self, state: &mut DroneState) -> bool {
        let stopped = |s: &Self| s.meters.load.is_some_and(|load| load.audio_stopped);
        let touched = state.touched.get_or_insert(*self);
        let moved = |new: &[f32], old: &[f32]| {
            new.iter()
                .zip(old)
                .any(|(new, old)| apart(*new, *old, KNOB_THRESHOLD))
        };
        let active = self.meters.input_peak >= ACTIVE_PEAK
            || self.meters.pedal != PedalState::Up
            || moved(&self.positions, &touched.positions)
            || moved(&self.knobs, &touched.knobs)
            || self.layer != touched.layer
            || stopped(self) != stopped(touched);
        if active {
            *touched = *self;
        }
        active
    }

    fn view(&self, state: &mut DroneState, now_ms: u64) -> View {
        let reference = state.reference.get_or_insert(self.positions);
        let mut changed = None;
        for index in (0..DRONE_ECHO_KNOB_COUNT).filter(|index| *index != GATE) {
            // Measured from the reference and not the last snapshot, so a slow turn counts too.
            if apart(self.positions[index], reference[index], KNOB_THRESHOLD) {
                reference[index] = self.positions[index];
                changed = changed.or(Some(index));
            }
        }
        let (positions, knobs) = state.settled.get_or_insert((self.positions, self.knobs));
        settle(positions, &self.positions);
        settle(knobs, &self.knobs);
        let under = Some((self.layer, self.pedal()));
        if state.under != under {
            state.under = under;
            state.overlay = Overlay::default();
        }
        match state.overlay.update(changed, now_ms) {
            Some(index) => View::Value(Value {
                label: LABELS[index],
                text: value_text(positions, index),
                // The echo is on or off, which has no amount to show.
                fill: (index != ECHO_ON).then(|| scale(positions[index], WIDE_FILL)),
            }),
            None => View::Drone(self.home(positions, knobs)),
        }
    }
}

impl DroneSnapshot {
    fn pedal(&self) -> Pedal {
        match self.meters.pedal {
            PedalState::Up => Pedal::Up,
            PedalState::Waiting { .. } => Pedal::Waiting,
            PedalState::Sounding(_) => Pedal::Sounding,
            PedalState::Silent => Pedal::NoRoot,
        }
    }

    fn home(&self, positions: &[f32; DRONE_ECHO_KNOB_COUNT], knobs: &[f32; 2]) -> DroneHome {
        let root_hz = match self.meters.pedal {
            PedalState::Up => self.meters.recent_hz,
            PedalState::Sounding(root) => Some(root.hz),
            PedalState::Waiting { .. } | PedalState::Silent => None,
        };
        let mut encoder = String::new();
        // At most 14 characters. The echo's length is already on the echo's line.
        let _ = match self.layer.encoder() {
            RESONANCE => write!(encoder, "ENC RESO {}%", percent(positions, RESONANCE)),
            _ => write!(encoder, "ENC LENGTH"),
        };
        let controls = self.layer.knobs();
        DroneHome {
            note: root_hz.and_then(Note::from_hz),
            pedal: self.pedal(),
            echo: EchoLine {
                on: real(positions, ECHO_ON) >= 0.5,
                length_ms: roundf(real(positions, ECHO_LENGTH)) as u16,
                mix_pct: percent(positions, ECHO_MIX),
                feedback_pct: percent(positions, ECHO_FEEDBACK),
            },
            held: match self.layer {
                Layer::Plain => None,
                Layer::Button2 => Some("B2"),
                Layer::Click => Some("CLICK"),
                Layer::Button2AndClick => Some("B2+CLICK"),
            },
            encoder,
            knobs: core::array::from_fn(|k| KnobLine {
                label: LABELS[controls[k]],
                bar: Bar {
                    fill: scale(positions[controls[k]], DRONE_BAR_FILL),
                    tick: self.held[k].then(|| scale(knobs[k], DRONE_BAR_FILL - 1)),
                },
                text: value_text(positions, controls[k]),
            }),
            load: self.meters.load,
        }
    }
}

/// The value of the control at `index` in its own unit.
fn real(positions: &[f32; DRONE_ECHO_KNOB_COUNT], index: usize) -> f32 {
    DRONE_ECHO_PARAMS[index].from_normalised(positions[index])
}

fn percent(positions: &[f32; DRONE_ECHO_KNOB_COUNT], index: usize) -> u8 {
    roundf(100.0 * real(positions, index)) as u8
}

/// The value of a control, in at most 7 characters: what the home screen has room for.
fn value_text(positions: &[f32; DRONE_ECHO_KNOB_COUNT], index: usize) -> String<12> {
    let value = real(positions, index);
    let mut text = String::new();
    let _ = match (index, DRONE_ECHO_PARAMS[index].unit) {
        (ECHO_ON, _) => write!(text, "{}", if value >= 0.5 { "ON" } else { "OFF" }),
        (ECHO_LENGTH, _) => write!(text, "{} ms", roundf(value) as u32),
        (CUTOFF, _) => two_digits(&mut text, value, "Hz", "kHz"),
        (_, "ms") => two_digits(&mut text, value, "ms", "s"),
        (_, "dB") => write!(text, "{} dB", roundf(value) as i32),
        (_, "cents") => write!(text, "{} c", roundf(value) as u32),
        _ => write!(text, "{}%", percent(positions, index)),
    };
    text
}

/// `value`, from 10 on, to two digits: `45 ms`, `450 ms`, `4.5 s` or `10 s`.
fn two_digits(text: &mut String<12>, value: f32, unit: &str, thousands: &str) -> core::fmt::Result {
    let whole = roundf(value) as u32;
    if whole < 100 {
        return write!(text, "{whole} {unit}");
    }
    match roundf(value / 10.0) as u32 {
        tens if tens < 100 => write!(text, "{}0 {unit}", tens),
        _ => match roundf(value / 100.0) as u32 {
            tenths if tenths < 100 => write!(text, "{}.{} {thousands}", tenths / 10, tenths % 10),
            _ => write!(text, "{} {thousands}", roundf(value / 1000.0) as u32),
        },
    }
}
