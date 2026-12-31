//! The Pod's mapping onto the pedal drone: which input moves which control, and what the two RGB
//! LEDs show. Pure logic, as [`crate::resonator_surface`] is for the resonator.
//!
//! - button 1 is the pedal: down while it is held;
//! - so is the MIDI sustain pedal ([`crate::midi_pedal`]). The pedal is down while either is, except
//!   that letting go of button 1 lifts both, so a MIDI release that never arrives can be cleared;
//! - an encoder turn moves the resonance by [`RESONANCE_STEP`] per detent, and while button 2 is
//!   held the echo length, by [`LENGTH_STEP`];
//! - a tap of button 2 (released within [`TAP_LIMIT_TICKS`],
//!   with nothing else done) turns the echo off and on, and LED 2 shows which for
//!   [`ECHO_SHOWN_TICKS`];
//! - the two knobs work a page of two controls, which button 2 and the encoder's click select while
//!   they are held:
//!
//! | Held | Knob 1 | Knob 2 |
//! |---|---|---|
//! | neither | cutoff | level |
//! | button 2 | attack | release |
//! | the click | decay | sustain |
//! | button 2 and the click | echo mix | echo feedback |
//!
//! A change of page moves nothing. Each control of the new page keeps its value until its knob has
//! moved more than [`PICKUP_DISTANCE`](crate::resonator_surface::PICKUP_DISTANCE), and then takes the
//! knob's position. At boot cutoff and level follow the knobs at once.
//!
//! Detune and saw have no control here and stay at their defaults, unless a host override merged in
//! downstream of [`DroneSurface::positions`] sets them.

use crate::encoder::ControlEvent;
use crate::preset_gesture::TAP_LIMIT_TICKS;
use crate::resonator_surface::{
    led2_shown, led_level, led_root_colour, Pickup, Rgb, BLUE, CYAN, GREEN, RED, RGB_OFF,
    TRACKED_GAP_PERIOD,
};
use asperitas_dsp::{DroneEchoControls, PedalState, DRONE_ECHO_KNOB_COUNT};

/// Position of each control the Pod works, in [`asperitas_dsp::DRONE_ECHO_PARAMS`].
pub mod control {
    use asperitas_dsp::PEDAL_DRONE_KNOB_COUNT;

    pub const LEVEL: usize = 0;
    pub const CUTOFF: usize = 1;
    pub const RESONANCE: usize = 2;
    pub const GATE: usize = 3;
    pub const ATTACK: usize = 4;
    pub const RELEASE: usize = 5;
    pub const DECAY: usize = 8;
    pub const SUSTAIN: usize = 9;
    // The echo's controls follow the drone's.
    pub const ECHO_ON: usize = PEDAL_DRONE_KNOB_COUNT;
    pub const ECHO_MIX: usize = PEDAL_DRONE_KNOB_COUNT + 1;
    pub const ECHO_LENGTH: usize = PEDAL_DRONE_KNOB_COUNT + 2;
    pub const ECHO_FEEDBACK: usize = PEDAL_DRONE_KNOB_COUNT + 3;
}
use control::*;

/// What is held, which selects what the knobs and the encoder work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layer {
    #[default]
    Plain,
    Button2,
    Click,
    Button2AndClick,
}

impl Layer {
    fn new(button2: bool, click: bool) -> Self {
        match (button2, click) {
            (false, false) => Self::Plain,
            (true, false) => Self::Button2,
            (false, true) => Self::Click,
            (true, true) => Self::Button2AndClick,
        }
    }

    /// The [`control`] each knob works, in knob order.
    pub fn knobs(self) -> [usize; 2] {
        match self {
            Self::Plain => [CUTOFF, LEVEL],
            Self::Button2 => [ATTACK, RELEASE],
            Self::Click => [DECAY, SUSTAIN],
            Self::Button2AndClick => [ECHO_MIX, ECHO_FEEDBACK],
        }
    }

    /// The [`control`] an encoder turn moves.
    pub fn encoder(self) -> usize {
        match self {
            Self::Plain | Self::Click => RESONANCE,
            Self::Button2 | Self::Button2AndClick => ECHO_LENGTH,
        }
    }
}

/// How far one encoder detent moves the resonance, as a fraction of its range.
pub const RESONANCE_STEP: f32 = 0.05;
/// How far one encoder detent moves the echo length, as a fraction of its range.
pub const LENGTH_STEP: f32 = 0.025;
/// How long LED 2 shows the echo switching, in calls of [`DroneSurface::tick`].
pub const ECHO_SHOWN_TICKS: u32 = 600;

/// A hold of button 2.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Hold {
    ticks: u32,
    /// Something else was done with it, so its release is no tap.
    used: bool,
}

/// The Pod's state for the pedal drone and its echo.
#[derive(Clone, Debug, PartialEq)]
pub struct DroneSurface {
    /// Every control as last set, whichever page the knobs work.
    positions: [f32; DRONE_ECHO_KNOB_COUNT],
    button2: Option<Hold>,
    /// Which of button 1 and the MIDI pedal hold the pedal down.
    button1: bool,
    midi: bool,
    /// Ticks for which LED 2 still shows the echo switching.
    echo_shown: u32,
    click: bool,
    /// The layer the knobs worked at the last [`Self::positions`].
    knob_layer: Layer,
    pickup: [Pickup; 2],
}

impl Default for DroneSurface {
    /// Nothing held, every control at its default.
    fn default() -> Self {
        Self {
            positions: DroneEchoControls::default().positions,
            button2: None,
            button1: false,
            midi: false,
            echo_shown: 0,
            click: false,
            knob_layer: Layer::Plain,
            pickup: [Pickup::default(); 2],
        }
    }
}

impl DroneSurface {
    /// Apply one decoded control event.
    pub fn apply_event(&mut self, event: ControlEvent) {
        match event {
            ControlEvent::Button1Press => {
                self.button1 = true;
                self.set_gate();
            }
            ControlEvent::Button1Release => {
                self.button1 = false;
                self.midi = false;
                self.set_gate();
            }
            ControlEvent::EncoderDelta(detents) => {
                let control = self.layer().encoder();
                let step = if control == ECHO_LENGTH {
                    LENGTH_STEP
                } else {
                    RESONANCE_STEP
                };
                if let Some(hold) = &mut self.button2 {
                    hold.used = true;
                }
                let moved = self.positions[control] + step * f32::from(detents);
                self.positions[control] = moved.clamp(0.0, 1.0);
            }
            ControlEvent::ClickPress => {
                self.click = true;
                if let Some(hold) = &mut self.button2 {
                    hold.used = true;
                }
            }
            ControlEvent::ClickRelease => self.click = false,
            ControlEvent::Button2Press => {
                self.button2 = Some(Hold {
                    ticks: 0,
                    used: self.click,
                })
            }
            ControlEvent::Button2Release => {
                if let Some(hold) = self.button2.take() {
                    if !hold.used && hold.ticks < TAP_LIMIT_TICKS {
                        let on = self.echo_on();
                        self.positions[ECHO_ON] = if on { 0.0 } else { 1.0 };
                        self.echo_shown = ECHO_SHOWN_TICKS;
                    }
                }
            }
        }
    }

    /// The MIDI pedal went down or up.
    pub fn set_midi_pedal(&mut self, down: bool) {
        self.midi = down;
        self.set_gate();
    }

    fn set_gate(&mut self) {
        self.positions[GATE] = if self.button1 || self.midi { 1.0 } else { 0.0 };
    }

    /// Count one poll of the controls, which come every millisecond.
    pub fn tick(&mut self) {
        if let Some(hold) = &mut self.button2 {
            hold.ticks = hold.ticks.saturating_add(1);
        }
        self.echo_shown = self.echo_shown.saturating_sub(1);
    }

    /// What is held now.
    pub fn layer(&self) -> Layer {
        Layer::new(self.button2.is_some(), self.click)
    }

    /// Per knob, whether its control still waits for it to move, as of the last [`Self::positions`].
    pub fn held_knobs(&self) -> [bool; 2] {
        self.pickup.map(|pickup| pickup.is_holding())
    }

    fn echo_on(&self) -> bool {
        self.positions[ECHO_ON] >= 0.5
    }

    /// What LED 2 shows of the echo switching: green for on, red for off.
    pub fn echo_led(&self) -> Option<Rgb> {
        (self.echo_shown > 0).then(|| if self.echo_on() { GREEN } else { RED })
    }

    /// All control positions for the two knob readings, in the order of
    /// [`asperitas_dsp::DRONE_ECHO_PARAMS`]. A reading that sets a control is passed on as given:
    /// clamping and NaN handling belong to [`DroneEchoControls`].
    pub fn positions(&mut self, knobs: [f32; 2]) -> [f32; DRONE_ECHO_KNOB_COUNT] {
        let layer = self.layer();
        let controls = layer.knobs();
        if layer != self.knob_layer {
            self.knob_layer = layer;
            self.pickup =
                core::array::from_fn(|k| Pickup::hold(self.positions[controls[k]], knobs[k]));
        }
        for (k, control) in controls.into_iter().enumerate() {
            let value = self.pickup[k].follow(knobs[k]);
            // A knob that moved a control has used the hold.
            if value != self.positions[control] {
                if let Some(hold) = &mut self.button2 {
                    hold.used = true;
                }
            }
            self.positions[control] = value;
        }
        self.positions
    }
}

/// LED 1 at LED refresh number `refresh`: the pitch-class colour of a root.
///
/// - while the pad sounds, its root, steady;
/// - with the pedal up, the root a press would take (`recent_hz`), with one dark refresh in
///   [`TRACKED_GAP_PERIOD`], and off when nothing recent has one;
/// - off while the pedal is down without a pad.
pub fn led1(state: PedalState, recent_hz: Option<f32>, refresh: u32) -> Rgb {
    match (state, recent_hz) {
        (PedalState::Sounding(root), _) => led_root_colour(root.hz),
        (PedalState::Up, Some(hz)) if !refresh.is_multiple_of(TRACKED_GAP_PERIOD) => {
            led_root_colour(hz)
        }
        _ => RGB_OFF,
    }
}

/// LED 2 at LED refresh number `refresh`: what the pedal is doing.
///
/// - up: the level of the input, whose peak is `peak`;
/// - down and waiting for a root: cyan on every other refresh, because a wait lasts only a few;
/// - down with the pad sounding: cyan;
/// - down with nothing recent to take a root from: blue;
/// - [`DroneSurface::echo_led`], given as `echo`, over all of those;
/// - the load alarm over all of them while `load_low`.
pub fn led2(state: PedalState, peak: f32, load_low: bool, refresh: u32, echo: Option<Rgb>) -> Rgb {
    let shown = match state {
        PedalState::Up => led_level(peak),
        PedalState::Waiting { .. } if !refresh.is_multiple_of(2) => RGB_OFF,
        PedalState::Waiting { .. } | PedalState::Sounding(_) => CYAN,
        PedalState::Silent => BLUE,
    };
    led2_shown(None, load_low, echo.unwrap_or(shown))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi_pedal::MidiPedal;
    use crate::resonator_surface::{GREEN, LOAD_ALARM, MAGENTA, RED};
    use asperitas_dsp::{CapturedRoot, RootSource, PEDAL_DRONE_PARAMS};

    const KNOBS: [f32; 2] = [0.3, 0.7];

    /// The index of the control called `name`, so that a reordered table fails here.
    fn index(name: &str) -> usize {
        PEDAL_DRONE_PARAMS
            .iter()
            .position(|p| p.name == name)
            .unwrap()
    }

    /// The position of the control called `name`, with the knobs at [`KNOBS`].
    fn position(surface: &DroneSurface, name: &str) -> f32 {
        surface.clone().positions(KNOBS)[index(name)]
    }

    fn surface_after(events: &[ControlEvent]) -> DroneSurface {
        let mut s = DroneSurface::default();
        for &e in events {
            s.apply_event(e);
        }
        s
    }

    #[test]
    fn button_one_is_the_pedal_while_it_is_held() {
        let mut s = DroneSurface::default();
        assert_eq!(position(&s, "gate"), 0.0);
        s.apply_event(ControlEvent::Button1Press);
        assert_eq!(position(&s, "gate"), 1.0);
        s.apply_event(ControlEvent::EncoderDelta(1));
        assert_eq!(position(&s, "gate"), 1.0);
        s.apply_event(ControlEvent::Button1Release);
        assert_eq!(position(&s, "gate"), 0.0);
    }

    #[test]
    fn the_midi_pedal_and_button_one_both_hold_the_pedal() {
        let mut s = DroneSurface::default();
        s.set_midi_pedal(true);
        assert_eq!(position(&s, "gate"), 1.0);
        s.set_midi_pedal(false);
        assert_eq!(position(&s, "gate"), 0.0);
        s.apply_event(ControlEvent::Button1Press);
        s.set_midi_pedal(true);
        s.set_midi_pedal(false);
        assert_eq!(position(&s, "gate"), 1.0);
    }

    /// Send a press of the sustain pedal through `midi` to `surface`.
    fn press_midi(midi: &mut MidiPedal, surface: &mut DroneSurface) {
        for byte in [0xB0, 64, 127] {
            if let Some(down) = midi.receive(byte) {
                surface.set_midi_pedal(down);
            }
        }
    }

    #[test]
    fn lost_midi_bytes_lift_the_midi_hold_and_a_new_press_restores_it() {
        let mut midi = MidiPedal::default();
        let mut s = DroneSurface::default();
        press_midi(&mut midi, &mut s);
        assert_eq!(position(&s, "gate"), 1.0);
        s.set_midi_pedal(midi.lost());
        assert_eq!(position(&s, "gate"), 0.0);
        press_midi(&mut midi, &mut s);
        assert_eq!(position(&s, "gate"), 1.0);
    }

    #[test]
    fn lost_midi_bytes_leave_button_one_holding_the_pedal() {
        let mut midi = MidiPedal::default();
        let mut s = surface_after(&[ControlEvent::Button1Press]);
        s.set_midi_pedal(midi.lost());
        assert_eq!(position(&s, "gate"), 1.0);
        press_midi(&mut midi, &mut s);
        s.set_midi_pedal(midi.lost());
        assert_eq!(position(&s, "gate"), 1.0);
        s.apply_event(ControlEvent::Button1Release);
        assert_eq!(position(&s, "gate"), 0.0);
    }

    #[test]
    fn letting_go_of_button_one_lifts_a_stuck_midi_pedal() {
        let mut s = surface_after(&[]);
        s.set_midi_pedal(true);
        s.apply_event(ControlEvent::Button1Press);
        s.apply_event(ControlEvent::Button1Release);
        assert_eq!(position(&s, "gate"), 0.0);
    }

    #[test]
    fn knob_one_is_the_cutoff_and_knob_two_the_level() {
        let s = DroneSurface::default();
        assert_eq!(position(&s, "cutoff_hz"), KNOBS[0]);
        assert_eq!(position(&s, "level_db"), KNOBS[1]);
    }

    #[test]
    fn the_encoder_moves_the_resonance_and_stops_at_the_ends() {
        let start = position(&DroneSurface::default(), "resonance");
        let after = |detents| {
            position(
                &surface_after(&[ControlEvent::EncoderDelta(detents)]),
                "resonance",
            )
        };
        assert!((after(1) - (start + 0.05)).abs() < 1e-6);
        assert!((after(-3) - (start - 0.15)).abs() < 1e-6);
        assert_eq!(after(i8::MAX), 1.0);
        assert_eq!(after(i8::MIN), 0.0);
        // Turning on past an end does not have to be undone.
        let s = surface_after(&[
            ControlEvent::EncoderDelta(i8::MAX),
            ControlEvent::EncoderDelta(-1),
        ]);
        assert!((position(&s, "resonance") - 0.95).abs() < 1e-6);
    }

    #[test]
    fn at_boot_the_knobs_set_cutoff_and_level_at_once_and_the_rest_is_default() {
        let mut want = DroneEchoControls::default().positions;
        want[index("cutoff_hz")] = KNOBS[0];
        want[index("level_db")] = KNOBS[1];
        assert_eq!(DroneSurface::default().positions(KNOBS), want);
    }

    /// The events that open each page and close it again, and its controls in knob order.
    const PAGES: [([ControlEvent; 2], [&str; 2]); 2] = [
        (
            [ControlEvent::Button2Press, ControlEvent::Button2Release],
            ["attack_ms", "release_ms"],
        ),
        (
            [ControlEvent::ClickPress, ControlEvent::ClickRelease],
            ["decay_ms", "sustain"],
        ),
    ];

    #[test]
    fn each_page_sets_its_two_controls_and_no_other() {
        let mut s = DroneSurface::default();
        let mut want = s.positions(KNOBS);
        let mut knobs = KNOBS;
        for ([open, close], names) in PAGES {
            s.apply_event(open);
            assert_eq!(s.positions(knobs), want, "opening {names:?}");
            for (k, name) in names.into_iter().enumerate() {
                knobs[k] = if knobs[k] < 0.5 { 0.81 } else { 0.22 };
                want[index(name)] = knobs[k];
                assert_eq!(s.positions(knobs), want, "{name}");
            }
            // Cutoff and level are where they were, though the knobs are not.
            s.apply_event(close);
            assert_eq!(s.positions(knobs), want, "closing {names:?}");
        }
        // Both pages kept their settings, and are still in force.
        assert_eq!(want[index("cutoff_hz")], KNOBS[0]);
        assert_eq!(want[index("level_db")], KNOBS[1]);
    }

    #[test]
    fn a_knob_takes_a_control_over_past_the_pickup_distance_and_keeps_it() {
        let mut s = DroneSurface::default();
        s.positions(KNOBS);
        for ([open, close], [first, second]) in PAGES {
            let before = s.positions(KNOBS);
            s.apply_event(open);
            s.positions(KNOBS);
            assert_eq!(s.positions([KNOBS[0] + 0.019, KNOBS[1] - 0.019]), before);
            let got = s.positions([KNOBS[0] + 0.021, KNOBS[1]]);
            assert_eq!(got[index(first)], KNOBS[0] + 0.021);
            assert_eq!(got[index(second)], before[index(second)]);
            assert_eq!(s.positions(KNOBS)[index(first)], KNOBS[0]);
            // Back on the first page the knobs have to move again as well.
            s.apply_event(close);
            s.positions(KNOBS);
            let near = s.positions([KNOBS[0] - 0.019, KNOBS[1]]);
            assert_eq!(near[index("cutoff_hz")], KNOBS[0]);
            let past = s.positions([KNOBS[0] - 0.021, KNOBS[1]]);
            assert_eq!(past[index("cutoff_hz")], KNOBS[0] - 0.021);
            s.positions(KNOBS);
        }
    }

    #[test]
    fn the_pedal_works_on_every_page_and_the_encoder_turn_without_button_two() {
        let pages: [&[ControlEvent]; 2] = [&[], &[ControlEvent::ClickPress]];
        for held in pages {
            let mut s = surface_after(held);
            let mut want = s.positions(KNOBS);
            s.apply_event(ControlEvent::Button1Press);
            s.apply_event(ControlEvent::EncoderDelta(2));
            want[index("gate")] = 1.0;
            want[index("resonance")] += 2.0 * RESONANCE_STEP;
            assert_eq!(s.positions(KNOBS), want, "{held:?}");
        }
    }

    fn sounding(hz: f32) -> PedalState {
        PedalState::Sounding(CapturedRoot {
            hz,
            source: RootSource::Chord,
            confidence: 0.5,
            event: 1,
        })
    }

    const A2: f32 = 110.0;
    const C3: f32 = 130.81;
    /// Refreshes over which every pattern repeats.
    const CYCLE: core::ops::Range<u32> = 0..2 * TRACKED_GAP_PERIOD;

    /// How many refreshes of the cycle show `colour`; the others must be dark.
    fn lit(led: impl Fn(u32) -> Rgb, colour: Rgb) -> usize {
        CYCLE
            .map(led)
            .inspect(|c| assert!([colour, RGB_OFF].contains(c), "{c:?}"))
            .filter(|c| *c == colour)
            .count()
    }

    #[test]
    fn led_one_shows_the_root() {
        let all = CYCLE.len();
        // (what, state, recent root, colour, refreshes lit)
        for (what, state, recent, colour, want) in [
            ("sounding", sounding(A2), Some(A2), MAGENTA, all),
            // Something else was played since the press.
            ("held over new notes", sounding(A2), Some(C3), MAGENTA, all),
            ("listening", PedalState::Up, Some(C3), RED, all - 2),
            ("nothing recent", PedalState::Up, None, RED, 0),
            (
                "waiting",
                PedalState::Waiting { event: 2 },
                Some(C3),
                RED,
                0,
            ),
            ("silent", PedalState::Silent, None, RED, 0),
            // Played after a press that found nothing.
            ("silent, then a note", PedalState::Silent, Some(C3), RED, 0),
        ] {
            assert_eq!(lit(|n| led1(state, recent, n), colour), want, "{what}");
        }
    }

    #[test]
    fn led_two_shows_the_pedal_under_the_load_alarm() {
        let all = CYCLE.len();
        for (what, state, peak, colour, want) in [
            ("listening, quiet", PedalState::Up, 0.001, GREEN, 0),
            ("listening", PedalState::Up, 0.1, GREEN, all),
            ("listening, loud", PedalState::Up, 0.95, RED, all),
            (
                "waiting",
                PedalState::Waiting { event: 2 },
                0.95,
                CYAN,
                all / 2,
            ),
            ("sounding", sounding(A2), 0.95, CYAN, all),
            ("nothing recent", PedalState::Silent, 0.95, BLUE, all),
        ] {
            assert_eq!(
                lit(|n| led2(state, peak, false, n, None), colour),
                want,
                "{what}"
            );
            assert_eq!(
                lit(|n| led2(state, peak, true, n, None), LOAD_ALARM),
                all,
                "{what}"
            );
        }
    }

    fn echo_index(name: &str) -> usize {
        asperitas_dsp::DRONE_ECHO_PARAMS
            .iter()
            .position(|p| p.name == name)
            .unwrap()
    }

    fn ticks(surface: &mut DroneSurface, count: u32) {
        for _ in 0..count {
            surface.tick();
        }
    }

    #[test]
    fn the_layer_names_what_the_inputs_work_and_which_knobs_still_wait() {
        let name = |control: usize| asperitas_dsp::DRONE_ECHO_PARAMS[control].name;
        for (events, layer, knobs, encoder) in [
            (
                &[][..],
                Layer::Plain,
                ["cutoff_hz", "level_db"],
                "resonance",
            ),
            (
                &[ControlEvent::Button2Press],
                Layer::Button2,
                ["attack_ms", "release_ms"],
                "echo_length_ms",
            ),
            (
                &[ControlEvent::ClickPress],
                Layer::Click,
                ["decay_ms", "sustain"],
                "resonance",
            ),
            (
                &[ControlEvent::Button2Press, ControlEvent::ClickPress],
                Layer::Button2AndClick,
                ["echo_mix", "echo_feedback"],
                "echo_length_ms",
            ),
        ] {
            let mut s = DroneSurface::default();
            s.positions(KNOBS);
            assert_eq!(s.held_knobs(), [false; 2]);
            for &e in events {
                s.apply_event(e);
            }
            assert_eq!(s.layer(), layer);
            assert_eq!(layer.knobs().map(name), knobs);
            assert_eq!(name(layer.encoder()), encoder);
            s.positions(KNOBS);
            assert_eq!(s.held_knobs(), [layer != Layer::Plain; 2]);
            // One knob moves far enough to take over.
            s.positions([KNOBS[0], KNOBS[1] - 0.03]);
            assert_eq!(s.held_knobs(), [layer != Layer::Plain, false]);
        }
    }

    #[test]
    fn a_tap_of_button_two_turns_the_echo_off_and_on() {
        let on = echo_index("echo_on");
        let mut s = DroneSurface::default();
        assert_eq!(s.positions(KNOBS)[on], 1.0);
        for (want, led) in [(0.0, RED), (1.0, GREEN)] {
            s.apply_event(ControlEvent::Button2Press);
            s.positions(KNOBS);
            ticks(&mut s, 50);
            s.apply_event(ControlEvent::Button2Release);
            assert_eq!(s.positions(KNOBS)[on], want);
            assert_eq!(s.echo_led(), Some(led));
            ticks(&mut s, ECHO_SHOWN_TICKS);
            assert_eq!(s.echo_led(), None);
        }
    }

    #[test]
    fn a_long_or_used_hold_of_button_two_is_no_tap() {
        let on = echo_index("echo_on");
        let holds: [&[ControlEvent]; 3] = [
            &[ControlEvent::EncoderDelta(1)],
            &[ControlEvent::ClickPress, ControlEvent::ClickRelease],
            &[],
        ];
        for (n, events) in holds.into_iter().enumerate() {
            let mut s = DroneSurface::default();
            s.apply_event(ControlEvent::Button2Press);
            for &e in events {
                s.apply_event(e);
            }
            ticks(&mut s, if n == 2 { TAP_LIMIT_TICKS } else { 10 });
            s.apply_event(ControlEvent::Button2Release);
            assert_eq!(s.positions(KNOBS)[on], 1.0, "hold {n}");
        }
        // Turning a knob of the page uses the hold too.
        let mut s = DroneSurface::default();
        s.positions(KNOBS);
        s.apply_event(ControlEvent::Button2Press);
        s.positions(KNOBS);
        s.positions([0.9, KNOBS[1]]);
        s.apply_event(ControlEvent::Button2Release);
        assert_eq!(s.positions(KNOBS)[on], 1.0);
    }

    #[test]
    fn the_encoder_under_button_two_moves_the_echo_length() {
        let length = echo_index("echo_length_ms");
        let mut s = DroneSurface::default();
        let before = s.positions(KNOBS);
        s.apply_event(ControlEvent::Button2Press);
        s.apply_event(ControlEvent::EncoderDelta(-2));
        let after = s.positions(KNOBS);
        assert!((after[length] - (before[length] - 2.0 * LENGTH_STEP)).abs() < 1e-6);
        assert_eq!(after[index("resonance")], before[index("resonance")]);
    }

    #[test]
    fn both_held_the_knobs_set_echo_mix_and_feedback() {
        let (mix, feedback) = (echo_index("echo_mix"), echo_index("echo_feedback"));
        let mut s = DroneSurface::default();
        let before = s.positions(KNOBS);
        s.apply_event(ControlEvent::Button2Press);
        s.apply_event(ControlEvent::ClickPress);
        assert_eq!(s.positions(KNOBS), before);
        let after = s.positions([0.81, 0.22]);
        let mut want = before;
        want[mix] = 0.81;
        want[feedback] = 0.22;
        assert_eq!(after, want);
    }
}
