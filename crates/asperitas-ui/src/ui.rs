//! Which screen is up, and its content rounded to pixels and digits.

use crate::draw::{BAR_FILL, METER_FILL, WIDE_FILL};
use crate::snapshot::UiSnapshot;
use asperitas_dsp::{EXCITATION_PRESETS, RESONATOR_CONTROL_PARAMS, RESONATOR_KNOB_COUNT};
use asperitas_pod::load::Load;
use asperitas_pod::preset_gesture::{PresetDisplay, PresetOutcome};
use core::fmt::Write;
use heapless::String;
use libm::{log10f, log2f, roundf};

// Indices into `RESONATOR_CONTROL_PARAMS`.
const ROOT: usize = 0;
const STRUCTURE: usize = 1;
const DAMPING: usize = 2;
const PRESET: usize = 4;
const FOLLOWER_ATTACK: usize = 7;
const FOLLOWER_RELEASE: usize = 8;
const WALK_RATE: usize = 9;
const ROOT_SOURCE: usize = 10;
const OFFSET_SEMITONES: usize = 11;
const OFFSET_CENTS: usize = 12;

/// Overlay title of each control. The two offset controls are shown as one.
const LABELS: [&str; RESONATOR_KNOB_COUNT] = [
    "ROOT",
    "STRUCTURE",
    "DAMPING",
    "SPREAD",
    "EXCITATION PRESET",
    "FOLLOWER DEPTH",
    "WALK DEPTH",
    "FOLLOWER ATTACK",
    "FOLLOWER RELEASE",
    "WALK RATE",
    "ROOT SOURCE",
    "ROOT OFFSET",
    "ROOT OFFSET",
];

/// How long a value overlay stays after the last change, in milliseconds.
pub const OVERLAY_MS: u64 = 1000;
/// How far a knob's control moves before its overlay opens. ADC noise stays below this.
const KNOB_THRESHOLD: f32 = 0.01;
/// The offset's range either way, in cents.
const OFFSET_LIMIT_CENTS: f32 = 4800.0;
/// The input meter's empty end, in dBFS.
const METER_FLOOR_DB: f32 = -60.0;

/// A pitch, to the nearest cent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note {
    /// 0 is C.
    pub class: u8,
    /// Scientific octave: A4 is 440 Hz.
    pub octave: i8,
    /// `-50..=49`.
    pub cents: i8,
}

impl Note {
    /// The note nearest `hz`. `None` when `hz` is no pitch or outside C-1 to G9 (MIDI 0 to 127).
    pub fn from_hz(hz: f32) -> Option<Self> {
        if !hz.is_finite() || hz <= 0.0 {
            return None;
        }
        let total = roundf(100.0 * (69.0 + 12.0 * log2f(hz / 440.0))) as i32;
        let semitone = (total + 50).div_euclid(100);
        if !(0..=127).contains(&semitone) {
            return None;
        }
        Some(Self {
            class: (semitone % 12) as u8,
            octave: (semitone / 12 - 1) as i8,
            cents: (total - 100 * semitone) as i8,
        })
    }

    /// Name and octave, such as `C#3`.
    pub(crate) fn name(&self) -> String<4> {
        const NAMES: [&str; 12] = [
            "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
        ];
        let mut text = String::new();
        // `from_hz` keeps the octave to two characters, so the text always fits.
        let _ = write!(text, "{}{}", NAMES[usize::from(self.class)], self.octave);
        text
    }
}

/// A control's bar, in pixels from the left of its inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    pub fill: u32,
    /// Where the knob sits, while a recalled value still stands in for it.
    pub tick: Option<u32>,
}

/// Where the root comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootStatus {
    Manual,
    /// Following the pitch tracker, transposed by this offset.
    Tracked {
        offset_cents: i32,
    },
}

/// The home screen's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home {
    /// The root in use; `None` while there is none.
    pub note: Option<Note>,
    pub root: RootStatus,
    pub fine: bool,
    pub structure: Bar,
    pub damping: Bar,
    /// Excitation preset, counted from 1.
    pub preset: u8,
    /// Storage slot, counted from 1.
    pub slot: u8,
    /// Lit pixels of the input meter.
    pub input: u32,
    /// Lit pixels of the follower meter.
    pub follower: u32,
    /// The processor load line, when there is one.
    pub load: Option<Load>,
}

/// The value overlay's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    pub label: &'static str,
    pub text: String<12>,
    /// Filled pixels of the bar. `None` for a choice, which has no amount to show.
    pub fill: Option<u32>,
}

/// One full screen. Two equal views are the same picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Home(Home),
    /// A control changed.
    Value(Value),
    /// A storage slot, counted from 1, is being chosen.
    Slot(u8),
    /// How a recall or save ended.
    Result(PresetOutcome),
}

/// The open value overlay.
#[derive(Clone, Copy, Debug)]
struct Overlay {
    index: usize,
    ends_ms: u64,
}

/// The display's own state: which overlay is up, and what was last shown.
#[derive(Clone, Debug, Default)]
pub struct Ui {
    /// Per control, the value a change is measured from. `None` before the first snapshot.
    reference: Option<[f32; RESONATOR_KNOB_COUNT]>,
    overlay: Option<Overlay>,
    shown: Option<View>,
}

impl Ui {
    /// Take the state at `now_ms` (any clock that does not go back) and give the view to draw, or
    /// `None` when the screen already shows it.
    ///
    /// A preset result covers the slot selection, which covers a value overlay, which covers the
    /// home screen.
    pub fn update(&mut self, snapshot: &UiSnapshot, now_ms: u64) -> Option<&View> {
        let view = self.view(snapshot, now_ms);
        if self.shown.as_ref() == Some(&view) {
            return None;
        }
        Some(self.shown.insert(view))
    }

    fn view(&mut self, snapshot: &UiSnapshot, now_ms: u64) -> View {
        let values = &snapshot.values;
        if let Some(display) = snapshot.preset {
            // A recall moves many controls at once. The result says so; no value overlay follows.
            self.reference = Some(*values);
            self.overlay = None;
            return match display {
                PresetDisplay::Selecting => View::Slot(snapshot.slot + 1),
                PresetDisplay::Result(outcome) => View::Result(outcome),
            };
        }

        let reference = self.reference.get_or_insert(*values);
        let mut changed = None;
        for index in 0..RESONATOR_KNOB_COUNT {
            // Measured from the reference and not the last snapshot, so a slow turn counts too.
            let moved = match index {
                STRUCTURE | DAMPING => (values[index] - reference[index]).abs() > KNOB_THRESHOLD,
                _ => values[index] != reference[index],
            };
            if moved {
                reference[index] = values[index];
                // Button 1 moves the preset and its modulation row together: the first one names it.
                changed = changed.or(Some(index));
            }
        }
        if let Some(index) = changed {
            self.overlay = Some(Overlay {
                index,
                ends_ms: now_ms + OVERLAY_MS,
            });
        }
        self.overlay = self.overlay.filter(|overlay| now_ms < overlay.ends_ms);
        match self.overlay {
            Some(overlay) => View::Value(value(values, overlay.index)),
            None => View::Home(home(snapshot)),
        }
    }
}

/// `fraction` of `pixels`, to the nearest pixel. NaN is 0.
fn scale(fraction: f32, pixels: u32) -> u32 {
    // The cast sends NaN to 0.
    roundf(fraction.clamp(0.0, 1.0) * pixels as f32) as u32
}

fn offset_cents(values: &[f32; RESONATOR_KNOB_COUNT]) -> i32 {
    100 * roundf(values[OFFSET_SEMITONES]) as i32 + roundf(values[OFFSET_CENTS]) as i32
}

/// A transposition in whole semitones, with cents only when there are any: `-12 st`, `-60c` or
/// `-11st -60c`. Both parts carry the sign.
pub(crate) fn offset_text(total_cents: i32) -> String<12> {
    let mut text = String::new();
    // At most 10 characters within the offset's range.
    let _ = match (total_cents / 100, total_cents % 100) {
        (semitones, 0) => write!(text, "{semitones:+} st"),
        (0, cents) => write!(text, "{cents:+}c"),
        (semitones, cents) => write!(text, "{semitones:+}st {cents:+}c"),
    };
    text
}

fn tracked(values: &[f32; RESONATOR_KNOB_COUNT]) -> bool {
    values[ROOT_SOURCE] == 2.0
}

fn home(snapshot: &UiSnapshot) -> Home {
    let values = &snapshot.values;
    let meters = &snapshot.meters;
    let bar = |index: usize, knob: usize| Bar {
        fill: scale(values[index], BAR_FILL),
        tick: snapshot.held[knob].then(|| scale(snapshot.knobs[knob], BAR_FILL - 1)),
    };
    let (root_hz, root) = if tracked(values) {
        let offset_cents = offset_cents(values);
        (
            meters.effective_root_hz,
            RootStatus::Tracked { offset_cents },
        )
    } else {
        (values[ROOT], RootStatus::Manual)
    };
    // Silence is minus infinity and a negative peak is NaN; both are an empty meter.
    let input_db = 20.0 * log10f(meters.input_peak);
    Home {
        note: Note::from_hz(root_hz),
        root,
        fine: snapshot.fine,
        structure: bar(STRUCTURE, 0),
        damping: bar(DAMPING, 1),
        preset: values[PRESET] as u8,
        slot: snapshot.slot + 1,
        input: scale(1.0 - input_db / METER_FLOOR_DB, METER_FILL),
        follower: scale(meters.follower_level, METER_FILL),
        load: meters.load,
    }
}

fn value(values: &[f32; RESONATOR_KNOB_COUNT], index: usize) -> Value {
    let v = values[index];
    let mut text = String::new();
    // Every form fits in 12 characters over the control ranges.
    let _ = match index {
        ROOT => match Note::from_hz(v) {
            Some(note) => write!(text, "{} {:+}c", note.name(), note.cents),
            None => write!(text, "--"),
        },
        PRESET => write!(text, "{}/{}", v as u32, EXCITATION_PRESETS.len()),
        FOLLOWER_ATTACK | FOLLOWER_RELEASE => {
            let tenths = roundf(10.0 * v) as u32;
            if tenths < 100 {
                write!(text, "{}.{} ms", tenths / 10, tenths % 10)
            } else {
                write!(text, "{} ms", roundf(v) as u32)
            }
        }
        WALK_RATE => {
            let hundredths = roundf(100.0 * v) as u32;
            write!(text, "{}.{:02} Hz", hundredths / 100, hundredths % 100)
        }
        ROOT_SOURCE if tracked(values) => write!(text, "TRACKED"),
        ROOT_SOURCE => write!(text, "MANUAL"),
        OFFSET_SEMITONES | OFFSET_CENTS => {
            text = offset_text(offset_cents(values));
            Ok(())
        }
        // Structure, damping, spread and the two depths.
        _ => write!(text, "{} %", roundf(100.0 * v) as u32),
    };
    let position = match index {
        PRESET | ROOT_SOURCE => None,
        OFFSET_SEMITONES | OFFSET_CENTS => {
            Some(0.5 + 0.5 * offset_cents(values) as f32 / OFFSET_LIMIT_CENTS)
        }
        _ => Some(RESONATOR_CONTROL_PARAMS[index].to_normalised(v)),
    };
    Value {
        label: LABELS[index],
        text,
        fill: position.map(|p| scale(p, WIDE_FILL)),
    }
}
