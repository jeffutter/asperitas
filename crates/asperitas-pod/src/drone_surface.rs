//! The Pod's mapping onto the pedal drone: which input moves which control, and what the two RGB
//! LEDs show. Pure logic, as [`crate::resonator_surface`] is for the resonator.
//!
//! - button 1 is the pedal: down while it is held;
//! - knob 1 is the filter cutoff, knob 2 the pad's level;
//! - an encoder turn moves the resonance by [`RESONANCE_STEP`] per detent;
//! - the encoder click and button 2 do nothing.
//!
//! Swell, fade, detune and saw have no control here and stay at their defaults, unless a host override
//! merged in downstream of [`DroneSurface::positions`] sets them.

use crate::encoder::ControlEvent;
use crate::resonator_surface::{
    led2_shown, led_level, led_root_colour, Rgb, BLUE, CYAN, RGB_OFF, TRACKED_GAP_PERIOD,
};
use asperitas_dsp::{PedalDroneControls, PedalState, PEDAL_DRONE_KNOB_COUNT};

/// Position indices in [`asperitas_dsp::PEDAL_DRONE_PARAMS`].
const LEVEL: usize = 0;
const CUTOFF: usize = 1;
const RESONANCE: usize = 2;
const GATE: usize = 3;

/// How far one encoder detent moves the resonance, as a fraction of its range.
pub const RESONANCE_STEP: f32 = 0.05;

/// The Pod's state for the pedal drone.
#[derive(Clone, Debug, PartialEq)]
pub struct DroneSurface {
    pedal: bool,
    /// Position in `0..=1`.
    resonance: f32,
}

impl Default for DroneSurface {
    /// Pedal up, resonance at its default.
    fn default() -> Self {
        Self {
            pedal: false,
            resonance: PedalDroneControls::default().positions[RESONANCE],
        }
    }
}

impl DroneSurface {
    /// Apply one decoded control event.
    pub fn apply_event(&mut self, event: ControlEvent) {
        match event {
            ControlEvent::Button1Press => self.pedal = true,
            ControlEvent::Button1Release => self.pedal = false,
            ControlEvent::EncoderDelta(detents) => {
                let moved = self.resonance + RESONANCE_STEP * f32::from(detents);
                self.resonance = moved.clamp(0.0, 1.0);
            }
            ControlEvent::ClickPress
            | ControlEvent::ClickRelease
            | ControlEvent::Button2Press
            | ControlEvent::Button2Release => {}
        }
    }

    /// All control positions for the two knob readings, which are passed on as given: clamping and
    /// NaN handling belong to [`PedalDroneControls`].
    pub fn positions(&self, [cutoff, level]: [f32; 2]) -> [f32; PEDAL_DRONE_KNOB_COUNT] {
        let mut positions = PedalDroneControls::default().positions;
        positions[LEVEL] = level;
        positions[CUTOFF] = cutoff;
        positions[RESONANCE] = self.resonance;
        positions[GATE] = if self.pedal { 1.0 } else { 0.0 };
        positions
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
/// - the load alarm over all of them while `load_low`.
pub fn led2(state: PedalState, peak: f32, load_low: bool, refresh: u32) -> Rgb {
    let shown = match state {
        PedalState::Up => led_level(peak),
        PedalState::Waiting { .. } if !refresh.is_multiple_of(2) => RGB_OFF,
        PedalState::Waiting { .. } | PedalState::Sounding(_) => CYAN,
        PedalState::Silent => BLUE,
    };
    led2_shown(None, load_low, shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resonator_surface::{GREEN, LOAD_ALARM, MAGENTA, RED};
    use asperitas_dsp::{CapturedRoot, RootSource, PEDAL_DRONE_PARAMS};

    const KNOBS: [f32; 2] = [0.3, 0.7];

    /// The position of the control called `name`, so that a reordered table fails here.
    fn position(surface: &DroneSurface, name: &str) -> f32 {
        let i = PEDAL_DRONE_PARAMS
            .iter()
            .position(|p| p.name == name)
            .unwrap();
        surface.positions(KNOBS)[i]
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
    fn everything_else_stays_at_its_default_and_the_other_inputs_do_nothing() {
        let default = DroneSurface::default();
        for name in [
            "swell_ms",
            "fade_ms",
            "detune_cents",
            "saw",
            "resonance",
            "gate",
        ] {
            let i = PEDAL_DRONE_PARAMS
                .iter()
                .position(|p| p.name == name)
                .unwrap();
            assert_eq!(
                default.positions(KNOBS)[i],
                PedalDroneControls::default().positions[i],
                "{name}"
            );
        }
        for event in [
            ControlEvent::ClickPress,
            ControlEvent::ClickRelease,
            ControlEvent::Button2Press,
            ControlEvent::Button2Release,
        ] {
            assert_eq!(surface_after(&[event]), default, "{event:?}");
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
            assert_eq!(lit(|n| led2(state, peak, false, n), colour), want, "{what}");
            assert_eq!(
                lit(|n| led2(state, peak, true, n), LOAD_ALARM),
                all,
                "{what}"
            );
        }
    }
}
