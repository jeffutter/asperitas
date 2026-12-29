//! The Pod's mapping onto the resonator: which input moves which control, and what the two RGB
//! LEDs show. Pure logic over [`ResonatorControls`], so the translation is host-testable and the
//! firmware only feeds it events and latches its output.
//!
//! - knob 1 is structure, knob 2 is damping (the two knobs fill positions 1 and 2);
//! - an encoder turn moves the root by whole semitones, or by cents while fine-tune is on
//!   ([`ResonatorControls::with_root_offset`] is the stepping rule);
//! - while the root is tracked, the encoder moves the transposition offset added to the tracked
//!   root instead (semitones, or cents while fine-tune is on), and the manual root is kept;
//! - the encoder click toggles fine-tune;
//! - button 1 steps the excitation preset, wrapping after the last, and recalls that preset's
//!   modulation depth and rate ([`PRESET_MODULATION`]); depth and rate have no control of their own;
//! - a tap of button 2 switches the root between manual and tracked, on release;
//! - holding button 2 turns the encoder and its click into the preset gestures
//!   ([`crate::preset_gesture`]), whose requests come out of [`ResonatorSurface::tick`].
//!
//! The root, spread, preset, modulation, root-source and offset positions are the surface's own
//! state; the knobs are passed in each time so a host override can be merged into them upstream
//! of this type. The one exception follows a recall: structure and damping hold the recalled value
//! until their knob moves more than [`PICKUP_DISTANCE`] from where it was at the recall.

use crate::encoder::ControlEvent;
use crate::preset_gesture::{PresetDisplay, PresetGesture, PresetOutcome, PresetRequest, Routed};
use asperitas_dsp::{
    ResonatorControls, EXCITATION_PRESETS, RESONATOR_CONTROL_PARAMS, RESONATOR_KNOB_COUNT,
};
use libm::{log2f, roundf};

/// Position index of the structure control.
const STRUCTURE: usize = 1;
/// Position index of the damping control.
const DAMPING: usize = 2;
/// Position index of the root control.
const ROOT: usize = 0;
/// Position index of the excitation preset control.
const PRESET: usize = 4;
/// Position index of the follower depth control; the modulation entries run from here to
/// [`WALK_RATE`].
const FOLLOWER_DEPTH: usize = 5;
const WALK_DEPTH: usize = 6;
const FOLLOWER_ATTACK: usize = 7;
const FOLLOWER_RELEASE: usize = 8;
const WALK_RATE: usize = 9;
/// Position index of the root source control (1 manual, 2 tracked).
const ROOT_SOURCE: usize = 10;
const OFFSET_SEMITONES: usize = 11;
const OFFSET_CENTS: usize = 12;

/// The tracked-root offset range in cents (48 semitones either way).
const OFFSET_LIMIT_CENTS: i32 = 4800;

/// Knob travel, as a fraction of its range, that takes a control back from the value held for it.
pub const PICKUP_DISTANCE: f32 = 0.02;

/// The control position of each knob, in knob order.
const KNOB_POSITIONS: [usize; 2] = [STRUCTURE, DAMPING];

/// What a control shows: its knob, or a value that stands in until the knob moves.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Pickup(Option<Held>);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
    value: f32,
    /// Where the knob was when the value took over.
    anchor: f32,
}

impl Pickup {
    /// `value` stands in for a knob that is now at `knob`.
    pub(crate) fn hold(value: f32, knob: f32) -> Self {
        Self(Some(Held {
            value,
            anchor: knob,
        }))
    }

    pub(crate) fn is_holding(&self) -> bool {
        self.0.is_some()
    }

    /// The control's value with its knob at `knob`. Once the knob has moved more than
    /// [`PICKUP_DISTANCE`] the control follows it for good.
    pub(crate) fn follow(&mut self, knob: f32) -> f32 {
        self.0 = self
            .0
            .filter(|held| (knob - held.anchor).abs() <= PICKUP_DISTANCE || knob.is_nan());
        self.0.map_or(knob, |held| held.value)
    }
}

/// One excitation preset's modulation settings, in real units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModulationPreset {
    pub follower_depth: f32,
    pub walk_depth: f32,
    pub follower_attack_ms: f32,
    pub follower_release_ms: f32,
    pub walk_rate_hz: f32,
}

/// Modulation settings per excitation preset, in the order of [`EXCITATION_PRESETS`]. Button 1
/// recalls the row of the preset it selects. Modulation is on while a row's follower or walk
/// depth is above zero.
///
/// Every row carries the values accepted after the first listen: follower depth 0.6, attack 5 ms,
/// release 200 ms, walk rate 0.3 Hz. The walk depth is 0 in every row: whether the walk to spread
/// is audible has not been judged, so it stays off until it is.
pub const PRESET_MODULATION: [ModulationPreset; 3] = [ModulationPreset {
    follower_depth: 0.6,
    walk_depth: 0.0,
    follower_attack_ms: 5.0,
    follower_release_ms: 200.0,
    walk_rate_hz: 0.3,
}; 3];

/// An RGB LED state: one flag per channel, `true` lit. Matches `RgbLed::set_channels`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rgb {
    pub r: bool,
    pub g: bool,
    pub b: bool,
}

const fn rgb(r: bool, g: bool, b: bool) -> Rgb {
    Rgb { r, g, b }
}

/// All channels off.
pub const RGB_OFF: Rgb = rgb(false, false, false);
pub(crate) const RED: Rgb = rgb(true, false, false);
pub(crate) const GREEN: Rgb = rgb(false, true, false);
pub(crate) const BLUE: Rgb = rgb(false, false, true);
const YELLOW: Rgb = rgb(true, true, false);
pub(crate) const CYAN: Rgb = rgb(false, true, true);
pub(crate) const MAGENTA: Rgb = rgb(true, false, true);
pub(crate) const WHITE: Rgb = rgb(true, true, true);

/// LED 1 colour per pitch class of the root, C first. Naturals take the seven lit colours in order
/// (C red, D yellow, E green, F cyan, G blue, A magenta, B white); with seven colours for twelve
/// classes, a sharp shares the colour of the natural above it.
pub const ROOT_COLOURS: [Rgb; 12] = [
    RED,     // C
    YELLOW,  // C#
    YELLOW,  // D
    GREEN,   // D#
    GREEN,   // E
    CYAN,    // F
    BLUE,    // F#
    BLUE,    // G
    MAGENTA, // G#
    MAGENTA, // A
    WHITE,   // A#
    WHITE,   // B
];

/// Pitch class of `root_hz` (0 = C), rounded to the nearest semitone. A non-positive or NaN
/// frequency has no pitch and gives class 0.
fn pitch_class(root_hz: f32) -> usize {
    if root_hz.is_nan() || root_hz <= 0.0 {
        return 0;
    }
    // MIDI note 69 is A4 = 440 Hz; class 0 is C.
    let midi = 69.0 + 12.0 * log2f(root_hz / 440.0);
    (roundf(midi) as i32).rem_euclid(12) as usize
}

/// LED 1 colour for a root frequency: its pitch class through [`ROOT_COLOURS`].
pub fn led_root_colour(root_hz: f32) -> Rgb {
    ROOT_COLOURS[pitch_class(root_hz)]
}

/// Peak at or above which LED 2 lights at all: -40 dBFS.
pub const LEVEL_GREEN_PEAK: f32 = 0.01;
/// Peak at or above which LED 2 turns yellow: -12 dBFS.
pub const LEVEL_YELLOW_PEAK: f32 = 0.251_188_64;
/// Peak at or above which LED 2 turns red: -1 dBFS.
pub const LEVEL_RED_PEAK: f32 = 0.891_250_9;

/// LED 2 colour for an input peak (linear, full scale 1.0): off below [`LEVEL_GREEN_PEAK`], then
/// green, yellow and red at their thresholds. NaN is off.
pub fn led_level(peak: f32) -> Rgb {
    if peak >= LEVEL_RED_PEAK {
        RED
    } else if peak >= LEVEL_YELLOW_PEAK {
        YELLOW
    } else if peak >= LEVEL_GREEN_PEAK {
        GREEN
    } else {
        RGB_OFF
    }
}

/// LED refreshes per second the LED functions assume (a refresh every 50 ms).
pub const LED_REFRESH_HZ: u32 = 20;
/// Fine-tune blinks LED 1 at about 2 Hz: the colour toggles every this many refreshes.
pub const FINE_BLINK_REFRESHES: u32 = 5;
/// While the root is tracked, LED 1 goes dark for one refresh once per this many (about 1 s).
pub const TRACKED_GAP_PERIOD: u32 = LED_REFRESH_HZ;

/// LED 1 for the root colour `root_hz`, with the root-source and fine-tune markers, at LED refresh
/// number `refresh`. The seven lit colours all name pitch classes, so the markers are patterns:
///
/// - manual: steady colour;
/// - fine-tune: the colour blinks at about 2 Hz ([`FINE_BLINK_REFRESHES`]);
/// - tracked: steady colour with one dark refresh per second ([`TRACKED_GAP_PERIOD`]);
/// - tracked and fine-tune: the colour blinks at 10 Hz (dark on odd refreshes), faster than either
///   marker alone.
///
/// While tracked, the caller passes the effective root (tracker output plus offset), not the
/// manual one.
pub fn led_root_indicator(root_hz: f32, fine: bool, tracked: bool, refresh: u32) -> Rgb {
    let lit = match (fine, tracked) {
        (false, false) => true,
        (true, false) => (refresh / FINE_BLINK_REFRESHES).is_multiple_of(2),
        (false, true) => !refresh.is_multiple_of(TRACKED_GAP_PERIOD),
        (true, true) => refresh.is_multiple_of(2),
    };
    if lit {
        led_root_colour(root_hz)
    } else {
        RGB_OFF
    }
}

/// Modulation activity at or above which LED 2 lights blue.
pub const MOD_BLUE_ACTIVITY: f32 = 0.02;
/// Modulation activity at or above which LED 2 turns cyan.
pub const MOD_CYAN_ACTIVITY: f32 = 0.3;
/// Modulation activity at or above which LED 2 turns white.
pub const MOD_WHITE_ACTIVITY: f32 = 0.7;

/// LED 2 colour for modulation activity, a colour family the level meter does not use: off below
/// [`MOD_BLUE_ACTIVITY`], then blue, cyan and white. `activity` is the larger of the follower
/// level (`0..1`) and the walk's magnitude (`0..1`); NaN is off.
pub fn led_modulation(follower: f32, walk: f32) -> Rgb {
    let activity = follower.max(walk.abs());
    if activity >= MOD_WHITE_ACTIVITY {
        WHITE
    } else if activity >= MOD_CYAN_ACTIVITY {
        CYAN
    } else if activity >= MOD_BLUE_ACTIVITY {
        BLUE
    } else {
        RGB_OFF
    }
}

/// LED 2: modulation activity while modulation is on, the input level otherwise.
pub fn led2(modulating: bool, peak: f32, follower: f32, walk: f32) -> Rgb {
    if modulating {
        led_modulation(follower, walk)
    } else {
        led_level(peak)
    }
}

/// What LED 2 shows while thread mode is close to starving, when the screen may not be able to say
/// so. Neither the level meter nor the modulation colours use it.
pub const LOAD_ALARM: Rgb = MAGENTA;

/// What LED 2 shows: a preset gesture first, then the load alarm, then the meter.
pub fn led2_shown(gesture: Option<Rgb>, load_low: bool, meter: Rgb) -> Rgb {
    gesture.unwrap_or(if load_low { LOAD_ALARM } else { meter })
}

/// The Pod's state for the resonator: root, spread, preset, modulation, root-source and offset
/// positions, and fine-tune.
#[derive(Clone, Debug, PartialEq)]
pub struct ResonatorSurface {
    controls: ResonatorControls,
    fine: bool,
    gesture: PresetGesture,
    last_knobs: [f32; 2],
    pickup: [Pickup; 2],
}

impl Default for ResonatorSurface {
    fn default() -> Self {
        let mut surface = Self {
            controls: ResonatorControls::default(),
            fine: false,
            gesture: PresetGesture::default(),
            last_knobs: [0.0; 2],
            pickup: [Pickup::default(); 2],
        };
        surface.recall_modulation();
        surface
    }
}

impl ResonatorSurface {
    /// Write the modulation row of the current preset into the modulation positions.
    fn recall_modulation(&mut self) {
        let preset =
            (roundf(self.controls.value(PRESET)) as usize).clamp(1, EXCITATION_PRESETS.len());
        let row = PRESET_MODULATION[preset - 1];
        for (index, value) in [
            (FOLLOWER_DEPTH, row.follower_depth),
            (WALK_DEPTH, row.walk_depth),
            (FOLLOWER_ATTACK, row.follower_attack_ms),
            (FOLLOWER_RELEASE, row.follower_release_ms),
            (WALK_RATE, row.walk_rate_hz),
        ] {
            self.controls.positions[index] = RESONATOR_CONTROL_PARAMS[index].to_normalised(value);
        }
    }

    /// Move the tracked-root offset by `detents` semitones, or cents while fine-tune is on. The
    /// total clamps to 48 semitones either way; cents carry into semitones.
    fn move_offset(&mut self, detents: i32) {
        let total = 100 * roundf(self.controls.value(OFFSET_SEMITONES)) as i32
            + roundf(self.controls.value(OFFSET_CENTS)) as i32;
        let step = if self.fine {
            detents
        } else {
            detents.saturating_mul(100)
        };
        let total = total
            .saturating_add(step)
            .clamp(-OFFSET_LIMIT_CENTS, OFFSET_LIMIT_CENTS);
        let semitones = (total + 50).div_euclid(100);
        let cents = total - 100 * semitones;
        self.controls.positions[OFFSET_SEMITONES] =
            RESONATOR_CONTROL_PARAMS[OFFSET_SEMITONES].to_normalised(semitones as f32);
        self.controls.positions[OFFSET_CENTS] =
            RESONATOR_CONTROL_PARAMS[OFFSET_CENTS].to_normalised(cents as f32);
    }

    /// Apply one decoded control event.
    pub fn apply_event(&mut self, event: ControlEvent) {
        match self.gesture.apply(event) {
            Routed::Consumed => return,
            Routed::ToggleRootSource => {
                let source = if self.tracked() { 1.0 } else { 2.0 };
                self.controls.positions[ROOT_SOURCE] =
                    RESONATOR_CONTROL_PARAMS[ROOT_SOURCE].to_normalised(source);
                return;
            }
            Routed::Pass => {}
        }
        match event {
            ControlEvent::EncoderDelta(detents) => {
                let n = i32::from(detents);
                if self.tracked() {
                    self.move_offset(n);
                } else {
                    self.controls = if self.fine {
                        self.controls.with_root_offset(0, n)
                    } else {
                        self.controls.with_root_offset(n, 0)
                    };
                }
            }
            ControlEvent::ClickPress => self.fine = !self.fine,
            ControlEvent::Button1Press => {
                let count = EXCITATION_PRESETS.len();
                let current = roundf(self.controls.value(PRESET)) as usize;
                let next = current.clamp(1, count) % count + 1;
                self.controls.positions[PRESET] =
                    RESONATOR_CONTROL_PARAMS[PRESET].to_normalised(next as f32);
                self.recall_modulation();
            }
            // Releases carry no meaning here, and button 2 is the gesture's.
            ControlEvent::ClickRelease
            | ControlEvent::Button1Release
            | ControlEvent::Button2Press
            | ControlEvent::Button2Release => {}
        }
    }

    /// Advance one millisecond and hand out the preset request that came due, if any.
    pub fn tick(&mut self) -> Option<PresetRequest> {
        self.gesture.tick()
    }

    /// Replace every control with a recalled preset's. Structure and damping keep the recalled
    /// values until their knobs move; fine-tune is left as it is.
    pub fn recall(&mut self, recalled: &ResonatorControls) {
        self.controls = recalled.clone();
        self.pickup = core::array::from_fn(|k| {
            Pickup::hold(recalled.positions[KNOB_POSITIONS[k]], self.last_knobs[k])
        });
    }

    /// Show on LED 2 how the last preset request ended.
    pub fn preset_report(&mut self, outcome: PresetOutcome) {
        self.gesture.report(outcome);
    }

    /// What LED 2 shows for the preset gestures, if anything.
    pub fn preset_led(&self) -> Option<Rgb> {
        self.gesture.led()
    }

    /// The selected preset slot, counted from 0.
    pub fn preset_slot(&self) -> u8 {
        self.gesture.slot()
    }

    /// What a screen shows for the preset gestures, if anything.
    pub fn preset_display(&self) -> Option<PresetDisplay> {
        self.gesture.display()
    }

    /// Whether a recalled value still stands in for each knob, as of the last [`Self::positions`].
    pub fn held_knobs(&self) -> [bool; 2] {
        self.pickup.map(|p| p.is_holding())
    }

    /// All control positions for the two knob readings: structure and damping from the
    /// knobs as given (clamping and NaN handling belong to [`ResonatorControls`]) unless a recall
    /// is still holding them, the rest from the surface. Remembers the readings for the next recall.
    pub fn positions(&mut self, knobs: [f32; 2]) -> [f32; RESONATOR_KNOB_COUNT] {
        self.last_knobs = knobs;
        let mut positions = self.controls.positions;
        for (k, index) in KNOB_POSITIONS.into_iter().enumerate() {
            positions[index] = self.pickup[k].follow(knobs[k]);
        }
        positions
    }

    /// The controls for the two knob readings.
    pub fn controls(&mut self, knobs: [f32; 2]) -> ResonatorControls {
        ResonatorControls {
            positions: self.positions(knobs),
        }
    }

    /// Whether the encoder currently moves cents instead of semitones.
    pub fn fine(&self) -> bool {
        self.fine
    }

    /// Whether the root follows the pitch tracker.
    pub fn tracked(&self) -> bool {
        roundf(self.controls.value(ROOT_SOURCE)) == 2.0
    }

    /// Whether the current preset modulates (its follower or walk depth is above zero).
    pub fn modulating(&self) -> bool {
        self.controls.value(FOLLOWER_DEPTH) > 0.0 || self.controls.value(WALK_DEPTH) > 0.0
    }

    /// The transposition offset added to the tracked root, in cents.
    pub fn offset_cents(&self) -> i32 {
        100 * roundf(self.controls.value(OFFSET_SEMITONES)) as i32
            + roundf(self.controls.value(OFFSET_CENTS)) as i32
    }

    /// The root frequency in hertz, for LED 1.
    pub fn root_hz(&self) -> f32 {
        self.controls.value(ROOT)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn led2_shows_a_gesture_over_the_load_alarm_over_the_meter() {
        use super::{led2_shown, BLUE, LOAD_ALARM, WHITE};
        assert_eq!(led2_shown(Some(WHITE), true, BLUE), WHITE);
        assert_eq!(led2_shown(None, true, BLUE), LOAD_ALARM);
        assert_eq!(led2_shown(None, false, BLUE), BLUE);
    }

    use super::*;

    const KNOBS: [f32; 2] = [0.3, 0.7];

    fn surface_after(events: &[ControlEvent]) -> ResonatorSurface {
        let mut s = ResonatorSurface::default();
        for &e in events {
            s.apply_event(e);
        }
        s
    }

    fn tap_button_two(s: &mut ResonatorSurface) {
        s.apply_event(ControlEvent::Button2Press);
        s.apply_event(ControlEvent::Button2Release);
    }

    fn tracked_after(events: &[ControlEvent]) -> ResonatorSurface {
        let mut s = ResonatorSurface::default();
        tap_button_two(&mut s);
        for &e in events {
            s.apply_event(e);
        }
        s
    }

    fn preset(s: &mut ResonatorSurface) -> f32 {
        s.controls(KNOBS).values()[PRESET]
    }

    #[test]
    fn default_surface_is_the_default_controls_with_the_knobs_in_place() {
        let d = ResonatorControls::default();
        let c =
            ResonatorSurface::default().controls([d.positions[STRUCTURE], d.positions[DAMPING]]);
        // Everything except the modulation entries, which hold the first preset's row.
        for i in (0..FOLLOWER_DEPTH).chain(ROOT_SOURCE..RESONATOR_KNOB_COUNT) {
            assert_eq!(c.positions[i], d.positions[i], "position {i}");
        }
        let v = d.values();
        assert!((v[0] - 110.0).abs() < 1e-3);
        assert_eq!(v[STRUCTURE], 0.0);
        assert_eq!(v[DAMPING], 0.5);
        assert_eq!(v[PRESET], 1.0);
        assert_eq!(v[3], 1.0, "wide spread");
    }

    #[test]
    fn knob_one_is_structure_and_knob_two_is_damping() {
        let c = ResonatorSurface::default().controls([0.25, 0.75]);
        assert_eq!(c.positions[STRUCTURE], 0.25);
        assert_eq!(c.positions[DAMPING], 0.75);
        // A swapped order must be distinguishable.
        assert_ne!(c.positions[STRUCTURE], 0.75);
        assert_ne!(c.positions[DAMPING], 0.25);
    }

    #[test]
    fn out_of_range_and_nan_knobs_reach_the_controls_own_handling() {
        let mut s = ResonatorSurface::default();
        for bad in [f32::NAN, -1.0, 2.0, f32::INFINITY, f32::NEG_INFINITY] {
            for knobs in [[bad, 0.4], [0.4, bad]] {
                let via_surface = s.controls(knobs);
                let mut direct = ResonatorControls::default();
                direct.positions[STRUCTURE] = knobs[0];
                direct.positions[DAMPING] = knobs[1];
                assert_eq!(via_surface.params(), direct.params());
                assert_eq!(
                    via_surface.values().map(f32::is_nan),
                    [false; RESONATOR_KNOB_COUNT]
                );
            }
        }
    }

    #[test]
    fn encoder_steps_semitones_and_clamps_at_the_range_ends() {
        let s = surface_after(&[ControlEvent::EncoderDelta(12)]);
        assert!((s.root_hz() - 220.0).abs() < 0.01, "{}", s.root_hz());
        let s = surface_after(&[ControlEvent::EncoderDelta(-1)]);
        assert!((s.root_hz() - 110.0 * 2f32.powf(-1.0 / 12.0)).abs() < 0.01);
        let s = surface_after(&[ControlEvent::EncoderDelta(i8::MAX); 4]);
        assert_eq!(s.root_hz(), 2000.0);
        let s = surface_after(&[ControlEvent::EncoderDelta(i8::MIN); 4]);
        assert_eq!(s.root_hz(), 20.0);
    }

    #[test]
    fn click_toggles_fine_tune_and_the_encoder_then_moves_cents() {
        let mut s = surface_after(&[ControlEvent::ClickPress]);
        assert!(s.fine());
        s.apply_event(ControlEvent::EncoderDelta(10));
        let want = 110.0 * 2f32.powf(10.0 / 1200.0);
        assert!((s.root_hz() - want).abs() < 0.01, "{}", s.root_hz());
        s.apply_event(ControlEvent::ClickPress);
        assert!(!s.fine());
        s.apply_event(ControlEvent::EncoderDelta(1));
        let want = want * 2f32.powf(1.0 / 12.0);
        assert!((s.root_hz() - want).abs() < 0.02, "{}", s.root_hz());
    }

    #[test]
    fn button_one_cycles_the_presets_and_wraps() {
        let mut s = ResonatorSurface::default();
        let n = EXCITATION_PRESETS.len();
        for step in 0..=2 * n {
            assert_eq!(preset(&mut s), (step % n + 1) as f32, "step {step}");
            s.apply_event(ControlEvent::Button1Press);
        }
    }

    #[test]
    fn releases_change_nothing() {
        let base = surface_after(&[
            ControlEvent::EncoderDelta(3),
            ControlEvent::ClickPress,
            ControlEvent::Button1Press,
        ]);
        for e in [
            ControlEvent::ClickRelease,
            ControlEvent::Button1Release,
            ControlEvent::Button2Release,
        ] {
            let mut s = base.clone();
            s.apply_event(e);
            assert_eq!(s, base, "{e:?}");
        }
    }

    #[test]
    fn root_colour_covers_every_pitch_class_and_a2_is_magenta() {
        assert_eq!(led_root_colour(110.0), MAGENTA);
        // C2 = 65.406 Hz and each semitone above it walks the table in order.
        let c2 = 65.406_39_f32;
        for (pc, colour) in ROOT_COLOURS.iter().enumerate() {
            let hz = c2 * 2f32.powf(pc as f32 / 12.0);
            assert_eq!(led_root_colour(hz), *colour, "class {pc}");
        }
        // Wraps by octave and rounds to the nearest semitone.
        assert_eq!(led_root_colour(c2 * 4.0), ROOT_COLOURS[0]);
        assert_eq!(led_root_colour(c2 * 2f32.powf(0.4 / 12.0)), ROOT_COLOURS[0]);
        assert_eq!(led_root_colour(c2 * 2f32.powf(0.6 / 12.0)), ROOT_COLOURS[1]);
        assert_eq!(led_root_colour(f32::NAN), ROOT_COLOURS[0]);
        assert_eq!(led_root_colour(0.0), ROOT_COLOURS[0]);
    }

    #[test]
    fn level_thresholds_at_each_boundary() {
        assert_eq!(led_level(0.0), RGB_OFF);
        assert_eq!(led_level(LEVEL_GREEN_PEAK * 0.99), RGB_OFF);
        assert_eq!(led_level(LEVEL_GREEN_PEAK), GREEN);
        assert_eq!(led_level(LEVEL_YELLOW_PEAK * 0.99), GREEN);
        assert_eq!(led_level(LEVEL_YELLOW_PEAK), YELLOW);
        assert_eq!(led_level(LEVEL_RED_PEAK * 0.99), YELLOW);
        assert_eq!(led_level(LEVEL_RED_PEAK), RED);
        assert_eq!(led_level(1.0), RED);
        assert_eq!(led_level(f32::NAN), RGB_OFF);
        assert_eq!(led_level(-1.0), RGB_OFF);
    }

    fn values(s: &mut ResonatorSurface) -> [f32; RESONATOR_KNOB_COUNT] {
        s.controls(KNOBS).values()
    }

    fn close(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-3 * b.abs().max(1.0), "{a} vs {b}");
    }

    #[test]
    fn modulation_table_has_one_row_per_preset() {
        assert_eq!(PRESET_MODULATION.len(), EXCITATION_PRESETS.len());
    }

    #[test]
    fn the_default_surface_modulates_with_the_first_listen_values() {
        let mut s = ResonatorSurface::default();
        assert!(s.modulating());
        assert!(!s.tracked());
        let v = values(&mut s);
        close(v[FOLLOWER_DEPTH], 0.6);
        assert_eq!(v[WALK_DEPTH], 0.0);
        close(v[FOLLOWER_ATTACK], 5.0);
        close(v[FOLLOWER_RELEASE], 200.0);
        close(v[WALK_RATE], 0.3);
    }

    #[test]
    fn button_one_recalls_each_presets_depth_and_rate_and_leaves_the_rest() {
        let mut s = surface_after(&[ControlEvent::EncoderDelta(5)]);
        tap_button_two(&mut s);
        s.apply_event(ControlEvent::EncoderDelta(3));
        for (step, row) in PRESET_MODULATION.iter().enumerate().cycle().take(7) {
            let v = values(&mut s);
            assert_eq!(v[PRESET], (step % PRESET_MODULATION.len() + 1) as f32);
            close(v[FOLLOWER_DEPTH], row.follower_depth);
            close(v[WALK_DEPTH], row.walk_depth);
            close(v[FOLLOWER_ATTACK], row.follower_attack_ms);
            close(v[FOLLOWER_RELEASE], row.follower_release_ms);
            close(v[WALK_RATE], row.walk_rate_hz);
            close(v[ROOT_SOURCE], 2.0);
            close(v[OFFSET_SEMITONES], 3.0);
            close(v[0], 110.0 * 2f32.powf(5.0 / 12.0));
            s.apply_event(ControlEvent::Button1Press);
        }
    }

    #[test]
    fn button_two_toggles_the_root_source_and_keeps_root_and_offset() {
        let mut s = surface_after(&[ControlEvent::EncoderDelta(2)]);
        let root = s.root_hz();
        tap_button_two(&mut s);
        assert!(s.tracked());
        s.apply_event(ControlEvent::EncoderDelta(-7));
        assert_eq!(s.offset_cents(), -700);
        tap_button_two(&mut s);
        assert!(!s.tracked());
        assert_eq!(s.root_hz(), root);
        assert_eq!(s.offset_cents(), -700);
        tap_button_two(&mut s);
        assert!(s.tracked());
        assert_eq!(s.offset_cents(), -700);
    }

    #[test]
    fn tracked_encoder_moves_the_offset_not_the_root() {
        let mut s = tracked_after(&[]);
        let root = s.root_hz();
        s.apply_event(ControlEvent::EncoderDelta(3));
        assert_eq!(s.offset_cents(), 300);
        s.apply_event(ControlEvent::ClickPress);
        s.apply_event(ControlEvent::EncoderDelta(-20));
        assert_eq!(s.offset_cents(), 280);
        assert_eq!(s.root_hz(), root);
        let v = values(&mut s);
        assert_eq!(v[OFFSET_SEMITONES], 3.0);
        close(v[OFFSET_CENTS], -20.0);
    }

    #[test]
    fn manual_encoder_leaves_the_offset_alone() {
        let s = surface_after(&[ControlEvent::EncoderDelta(4), ControlEvent::ClickPress]);
        assert_eq!(s.offset_cents(), 0);
    }

    #[test]
    fn offset_cents_carry_into_semitones_and_clamp_at_both_ends() {
        let mut s = tracked_after(&[ControlEvent::ClickPress]);
        s.apply_event(ControlEvent::EncoderDelta(60));
        assert_eq!(s.offset_cents(), 60);
        let v = values(&mut s);
        assert_eq!(v[OFFSET_SEMITONES], 1.0);
        close(v[OFFSET_CENTS], -40.0);
        s.apply_event(ControlEvent::EncoderDelta(-120));
        assert_eq!(s.offset_cents(), -60);
        // Whole semitones to the limit, then cents cannot pass it.
        let mut up = tracked_after(&[]);
        for _ in 0..4 {
            up.apply_event(ControlEvent::EncoderDelta(i8::MAX));
        }
        assert_eq!(up.offset_cents(), 4800);
        up.apply_event(ControlEvent::ClickPress);
        up.apply_event(ControlEvent::EncoderDelta(1));
        assert_eq!(up.offset_cents(), 4800);
        let mut down = tracked_after(&[]);
        for _ in 0..4 {
            down.apply_event(ControlEvent::EncoderDelta(i8::MIN));
        }
        assert_eq!(down.offset_cents(), -4800);
        down.apply_event(ControlEvent::ClickPress);
        down.apply_event(ControlEvent::EncoderDelta(-1));
        assert_eq!(down.offset_cents(), -4800);
    }

    #[test]
    fn root_follow_params_follow_the_surface() {
        let mut s = tracked_after(&[ControlEvent::EncoderDelta(2)]);
        let f = s.controls(KNOBS).root_follow_params();
        assert!(f.tracking);
        assert_eq!(f.offset_semitones, 2.0);
        assert!(
            !ResonatorSurface::default()
                .controls(KNOBS)
                .root_follow_params()
                .tracking
        );
        let m = ResonatorSurface::default()
            .controls(KNOBS)
            .modulation_params();
        close(m.follower_depth, 0.6);
        close(m.follower.release_ms, 200.0);
        close(m.walk.rate_hz, 0.3);
    }

    #[test]
    fn root_indicator_patterns() {
        let c = led_root_colour(110.0);
        // Manual: steady.
        assert!((0..40).all(|r| led_root_indicator(110.0, false, false, r) == c));
        // Fine: 5 refreshes lit, 5 dark.
        for r in 0..40 {
            let want = if (r / 5) % 2 == 0 { c } else { RGB_OFF };
            assert_eq!(led_root_indicator(110.0, true, false, r), want, "{r}");
        }
        // Tracked: dark exactly once per second.
        for r in 0..60 {
            let want = if r % 20 == 0 { RGB_OFF } else { c };
            assert_eq!(led_root_indicator(110.0, false, true, r), want, "{r}");
        }
        // Tracked and fine: alternates every refresh, distinct from both.
        for r in 0..10 {
            let want = if r % 2 == 0 { c } else { RGB_OFF };
            assert_eq!(led_root_indicator(110.0, true, true, r), want, "{r}");
        }
        // The colour is the one passed in.
        assert_eq!(led_root_indicator(65.40639, false, false, 1), RED);
    }

    #[test]
    fn modulation_thresholds_at_each_boundary() {
        assert_eq!(led_modulation(0.0, 0.0), RGB_OFF);
        assert_eq!(led_modulation(MOD_BLUE_ACTIVITY * 0.99, 0.0), RGB_OFF);
        assert_eq!(led_modulation(MOD_BLUE_ACTIVITY, 0.0), BLUE);
        assert_eq!(led_modulation(MOD_CYAN_ACTIVITY * 0.99, 0.0), BLUE);
        assert_eq!(led_modulation(MOD_CYAN_ACTIVITY, 0.0), CYAN);
        assert_eq!(led_modulation(MOD_WHITE_ACTIVITY * 0.99, 0.0), CYAN);
        assert_eq!(led_modulation(MOD_WHITE_ACTIVITY, 0.0), WHITE);
        // The walk counts by magnitude, in either direction.
        assert_eq!(led_modulation(0.0, -MOD_CYAN_ACTIVITY), CYAN);
        assert_eq!(led_modulation(0.0, MOD_CYAN_ACTIVITY), CYAN);
        assert_eq!(led_modulation(f32::NAN, f32::NAN), RGB_OFF);
    }

    #[test]
    fn led_two_shows_modulation_only_while_modulating() {
        assert_eq!(led2(true, 1.0, 0.0, 0.0), RGB_OFF);
        assert_eq!(led2(true, 0.0, 0.5, 0.0), CYAN);
        assert_eq!(led2(false, 1.0, 0.9, 0.0), RED);
        assert_eq!(led2(false, 0.02, 0.9, 0.0), GREEN);
        // No colour of the modulation family is one the level meter produces.
        for a in [0.0, 0.05, 0.5, 0.9] {
            let m = led_modulation(a, 0.0);
            for p in [0.0, 0.02, 0.5, 1.0] {
                assert!(m == RGB_OFF || m != led_level(p));
            }
        }
    }

    fn run(s: &mut ResonatorSurface, ticks: u32) -> Option<PresetRequest> {
        (0..ticks).filter_map(|_| s.tick()).last()
    }

    #[test]
    fn a_preset_hold_moves_no_control() {
        let mut s = surface_after(&[ControlEvent::EncoderDelta(2)]);
        let before = s.controls(KNOBS);
        for e in [
            ControlEvent::Button2Press,
            ControlEvent::EncoderDelta(3),
            ControlEvent::ClickPress,
            ControlEvent::ClickRelease,
            ControlEvent::EncoderDelta(-1),
            ControlEvent::Button2Release,
        ] {
            s.apply_event(e);
        }
        assert_eq!(s.controls(KNOBS), before);
        assert!(!s.fine());
        assert_eq!(run(&mut s, 1), Some(PresetRequest::Recall(3)));
    }

    #[test]
    fn a_held_click_asks_for_a_save() {
        let mut s = surface_after(&[ControlEvent::Button2Press, ControlEvent::ClickPress]);
        assert_eq!(run(&mut s, 800), Some(PresetRequest::Save(0)));
        assert!(!s.fine());
    }

    /// Controls with every position away from its default.
    fn stored() -> ResonatorControls {
        let mut s = surface_after(&[ControlEvent::EncoderDelta(7), ControlEvent::Button1Press]);
        tap_button_two(&mut s);
        s.apply_event(ControlEvent::EncoderDelta(5));
        let mut c = s.controls([0.8, 0.2]);
        for (index, position) in [(3, 0.25), (FOLLOWER_DEPTH, 0.9), (WALK_DEPTH, 0.4)] {
            c.positions[index] = position;
        }
        c
    }

    #[test]
    fn recall_restores_every_position() {
        let want = stored();
        let mut s = ResonatorSurface::default();
        s.positions(KNOBS);
        s.recall(&want);
        assert_eq!(s.positions(KNOBS), want.positions);
        assert!(s.tracked());
    }

    #[test]
    fn a_saved_record_recalls_the_same_values() {
        let want = stored();
        let loaded = ResonatorControls::from_stored(&want.stored_values());
        let mut s = ResonatorSurface::default();
        s.positions(KNOBS);
        s.recall(&loaded);
        for (got, want) in values(&mut s).into_iter().zip(want.values()) {
            close(got, want);
        }
    }

    #[test]
    fn a_knob_takes_over_only_once_it_moves_past_the_pickup_distance() {
        let want = stored();
        let mut s = ResonatorSurface::default();
        s.positions(KNOBS);
        s.recall(&want);
        let under = [KNOBS[0] + 0.019, KNOBS[1] - 0.019];
        assert_eq!(s.positions(under)[STRUCTURE], want.positions[STRUCTURE]);
        assert_eq!(s.positions(under)[DAMPING], want.positions[DAMPING]);
        // Each knob on its own.
        let over = [KNOBS[0] + 0.021, KNOBS[1]];
        assert_eq!(s.positions(over)[STRUCTURE], over[0]);
        assert_eq!(s.positions(over)[DAMPING], want.positions[DAMPING]);
        // Once taken over, coming back does not restore the recalled value.
        assert_eq!(s.positions(KNOBS)[STRUCTURE], KNOBS[0]);
    }

    #[test]
    fn a_recall_holds_both_knobs_until_each_moves() {
        let mut s = ResonatorSurface::default();
        s.positions(KNOBS);
        assert_eq!(s.held_knobs(), [false, false]);
        s.recall(&stored());
        assert_eq!(s.held_knobs(), [true, true]);
        s.positions([KNOBS[0] + 0.019, KNOBS[1]]);
        assert_eq!(s.held_knobs(), [true, true]);
        s.positions([KNOBS[0] + 0.021, KNOBS[1]]);
        assert_eq!(s.held_knobs(), [false, true]);
        s.positions([KNOBS[0], KNOBS[1] - 0.021]);
        assert_eq!(s.held_knobs(), [false, false]);
    }

    #[test]
    fn a_second_recall_measures_from_the_knobs_as_they_are_then() {
        let want = stored();
        let mut s = ResonatorSurface::default();
        s.positions(KNOBS);
        s.recall(&want);
        let moved = [0.9, 0.1];
        s.positions(moved);
        s.recall(&want);
        assert_eq!(s.positions(moved), want.positions);
        assert_eq!(s.positions([0.9 - 0.019, 0.1]), want.positions);
    }

    #[test]
    fn the_surface_passes_the_preset_led_through() {
        let mut s = ResonatorSurface::default();
        assert_eq!(s.preset_led(), None);
        s.preset_report(PresetOutcome::Failed);
        assert_eq!(s.preset_led(), Some(RGB_OFF));
    }
}
