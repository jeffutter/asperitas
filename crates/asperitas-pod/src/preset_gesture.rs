//! The preset gestures on the Pod, and the LED 2 feedback for them. Pure logic over control events
//! and a 1 ms tick, so it is host-testable; the flash work is the caller's.
//!
//! While button 2 is held:
//!
//! - an encoder turn moves the selected slot (the four slots wrap);
//! - an encoder click released before [`SAVE_HOLD_TICKS`] recalls the slot;
//! - an encoder click held for [`SAVE_HOLD_TICKS`] saves to it, once, and its release does nothing.
//!
//! Releasing button 2 after a hold with no turn and no click, shorter than [`TAP_LIMIT_TICKS`], is a
//! tap, which switches the root source. Releasing button 2 while the click is still down cancels the
//! click. A click that was pressed before button 2 is not a preset gesture.
//!
//! "Slot" is the storage slot, counted from 0 here and from 1 where a person reads it. It is not the
//! excitation preset that button 1 steps.

use crate::encoder::ControlEvent;
use crate::resonator_surface::{Rgb, BLUE, GREEN, MAGENTA, RED, RGB_OFF, WHITE};

/// Slots the Pod offers.
pub const POD_SLOTS: u8 = 4;
/// Button 2 releases sooner than this, with nothing else done, are a tap.
pub const TAP_LIMIT_TICKS: u32 = 500;
/// A click held this long saves; released sooner it recalls.
pub const SAVE_HOLD_TICKS: u32 = 800;
/// Button 2 held this long shows the selected slot on LED 2.
pub const SELECT_SHOW_TICKS: u32 = 300;

/// LED 2 colour of each slot.
pub const SLOT_COLOURS: [Rgb; POD_SLOTS as usize] = [RED, GREEN, BLUE, WHITE];
/// LED 2 colour of a recall or save that failed.
pub const FAILED_COLOUR: Rgb = MAGENTA;

/// What the gestures ask the caller to do with the flash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetRequest {
    /// Load the slot and apply it.
    Recall(u8),
    /// Store the current controls in the slot.
    Save(u8),
}

/// How a [`PresetRequest`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetOutcome {
    Recalled,
    Saved,
    /// The slot is empty or corrupt, or a save did not read back.
    Failed,
}

impl PresetOutcome {
    /// The blink's dark and lit phase length, and the total length, in ticks. All are multiples of
    /// the 50 ms LED refresh.
    const fn blink(self) -> (u32, u32) {
        match self {
            // Two slow blinks.
            Self::Recalled => (200, 800),
            // About a second of fast blinks.
            Self::Saved | Self::Failed => (100, 1000),
        }
    }
}

/// What the gestures have to show, on LED 2 and on a screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetDisplay {
    /// Button 2 is held and the slot is being chosen.
    Selecting,
    /// How the last request ended, for the length of its LED blinks.
    Result(PresetOutcome),
}

/// What an event means to the rest of the surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Routed {
    /// The gesture used it.
    Consumed,
    /// Not the gesture's: apply its usual action.
    Pass,
    /// Button 2 was tapped.
    ToggleRootSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hold {
    ticks: u32,
    /// A turn or a click happened during this hold.
    used: bool,
}

/// The gesture state. One event at a time through [`Self::apply`], then one [`Self::tick`] per
/// millisecond.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PresetGesture {
    slot: u8,
    hold: Option<Hold>,
    /// Ticks the preset click has been down.
    click: Option<u32>,
    request: Option<PresetRequest>,
    /// The last outcome and the ticks since it was reported.
    feedback: Option<(PresetOutcome, u32)>,
}

impl PresetGesture {
    /// Take one control event.
    pub fn apply(&mut self, event: ControlEvent) -> Routed {
        match event {
            ControlEvent::Button2Press => {
                self.hold = Some(Hold {
                    ticks: 0,
                    used: false,
                });
                Routed::Consumed
            }
            ControlEvent::Button2Release => {
                self.click = None;
                match self.hold.take() {
                    Some(hold) if !hold.used && hold.ticks < TAP_LIMIT_TICKS => {
                        Routed::ToggleRootSource
                    }
                    _ => Routed::Consumed,
                }
            }
            ControlEvent::EncoderDelta(detents) => {
                let Some(hold) = &mut self.hold else {
                    return Routed::Pass;
                };
                hold.used = true;
                self.slot = (i32::from(self.slot) + i32::from(detents))
                    .rem_euclid(i32::from(POD_SLOTS)) as u8;
                self.feedback = None;
                Routed::Consumed
            }
            ControlEvent::ClickPress => {
                let Some(hold) = &mut self.hold else {
                    return Routed::Pass;
                };
                hold.used = true;
                self.click = Some(0);
                self.feedback = None;
                Routed::Consumed
            }
            ControlEvent::ClickRelease => {
                if self.click.take().is_some() {
                    self.request = Some(PresetRequest::Recall(self.slot));
                    Routed::Consumed
                } else {
                    Routed::Pass
                }
            }
            ControlEvent::Button1Press | ControlEvent::Button1Release => Routed::Pass,
        }
    }

    /// Advance one millisecond and hand out the request that came due, if any.
    pub fn tick(&mut self) -> Option<PresetRequest> {
        if let Some(hold) = &mut self.hold {
            hold.ticks = hold.ticks.saturating_add(1);
        }
        if let Some(ticks) = &mut self.click {
            *ticks += 1;
            if *ticks >= SAVE_HOLD_TICKS {
                self.click = None;
                self.request = Some(PresetRequest::Save(self.slot));
            }
        }
        if let Some((outcome, age)) = &mut self.feedback {
            *age += 1;
            if *age >= outcome.blink().1 {
                self.feedback = None;
            }
        }
        self.request.take()
    }

    /// Show how the last request ended.
    pub fn report(&mut self, outcome: PresetOutcome) {
        self.feedback = Some((outcome, 0));
    }

    /// The selected slot, counted from 0.
    pub fn slot(&self) -> u8 {
        self.slot
    }

    /// What the gestures have to show, if anything. An outcome wins over the selection, and the
    /// selection waits for [`SELECT_SHOW_TICKS`] or the first turn or click, so a tap shows nothing.
    pub fn display(&self) -> Option<PresetDisplay> {
        if let Some((outcome, _)) = self.feedback {
            return Some(PresetDisplay::Result(outcome));
        }
        match &self.hold {
            Some(hold) if hold.used || hold.ticks >= SELECT_SHOW_TICKS => {
                Some(PresetDisplay::Selecting)
            }
            _ => None,
        }
    }

    /// What LED 2 shows instead of its meter: the outcome's blinks, or the selected slot's colour
    /// while button 2 is held. `None` leaves LED 2 to the meter.
    pub fn led(&self) -> Option<Rgb> {
        let slot_colour = SLOT_COLOURS[usize::from(self.slot)];
        match self.display()? {
            PresetDisplay::Selecting => Some(slot_colour),
            PresetDisplay::Result(outcome) => {
                let colour = match outcome {
                    PresetOutcome::Failed => FAILED_COLOUR,
                    _ => slot_colour,
                };
                let age = self.feedback.map_or(0, |(_, age)| age);
                // Dark first, so the blinks stand apart from the steady selection colour.
                let lit = (age / outcome.blink().0) % 2 == 1;
                Some(if lit { colour } else { RGB_OFF })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::vec::Vec;
    use ControlEvent::{
        Button1Press, Button2Press, Button2Release, ClickPress, ClickRelease, EncoderDelta,
    };

    fn run(g: &mut PresetGesture, ticks: u32) -> Vec<PresetRequest> {
        (0..ticks).filter_map(|_| g.tick()).collect()
    }

    fn held() -> PresetGesture {
        let mut g = PresetGesture::default();
        g.apply(Button2Press);
        g
    }

    #[test]
    fn a_short_unused_hold_is_a_tap() {
        for (ticks, want) in [
            (0, Routed::ToggleRootSource),
            (TAP_LIMIT_TICKS - 1, Routed::ToggleRootSource),
            (TAP_LIMIT_TICKS, Routed::Consumed),
        ] {
            let mut g = held();
            assert!(run(&mut g, ticks).is_empty());
            assert_eq!(g.apply(Button2Release), want, "{ticks}");
        }
    }

    #[test]
    fn a_hold_with_a_turn_or_a_click_is_not_a_tap() {
        let mut g = held();
        g.apply(EncoderDelta(1));
        assert_eq!(g.apply(Button2Release), Routed::Consumed);
        let mut g = held();
        g.apply(ClickPress);
        g.apply(ClickRelease);
        assert_eq!(g.apply(Button2Release), Routed::Consumed);
    }

    #[test]
    fn click_released_before_the_save_time_recalls() {
        for ticks in [0, SAVE_HOLD_TICKS - 1] {
            let mut g = held();
            g.apply(ClickPress);
            assert!(run(&mut g, ticks).is_empty());
            g.apply(ClickRelease);
            assert_eq!(run(&mut g, 2), [PresetRequest::Recall(0)], "{ticks}");
        }
    }

    #[test]
    fn click_held_to_the_save_time_saves_once() {
        let mut g = held();
        g.apply(ClickPress);
        assert!(run(&mut g, SAVE_HOLD_TICKS - 1).is_empty());
        assert_eq!(g.tick(), Some(PresetRequest::Save(0)));
        assert!(run(&mut g, 3 * SAVE_HOLD_TICKS).is_empty());
        assert_eq!(g.apply(ClickRelease), Routed::Pass);
        assert!(run(&mut g, 2).is_empty());
    }

    #[test]
    fn releasing_button_two_first_cancels_the_click() {
        let mut g = held();
        g.apply(ClickPress);
        run(&mut g, 100);
        assert_eq!(g.apply(Button2Release), Routed::Consumed);
        assert!(run(&mut g, 2 * SAVE_HOLD_TICKS).is_empty());
        g.apply(ClickRelease);
        assert!(run(&mut g, 2).is_empty());
    }

    #[test]
    fn without_a_hold_the_encoder_and_click_pass_through() {
        let mut g = PresetGesture::default();
        for e in [EncoderDelta(1), ClickPress, ClickRelease, Button1Press] {
            assert_eq!(g.apply(e), Routed::Pass, "{e:?}");
        }
        // A click that began before button 2 is not a preset gesture.
        g.apply(ClickPress);
        g.apply(Button2Press);
        assert!(run(&mut g, 2 * SAVE_HOLD_TICKS).is_empty());
        g.apply(ClickRelease);
        assert!(run(&mut g, 2).is_empty());
    }

    #[test]
    fn the_slot_wraps_and_persists_across_holds() {
        let mut g = held();
        for (turn, want) in [(-1, 3), (1, 0), (5, 1), (-6, 3), (i8::MIN, 3)] {
            g.apply(EncoderDelta(turn));
            assert_eq!(g.slot, want, "{turn}");
        }
        g.apply(Button2Release);
        g.apply(Button2Press);
        g.apply(ClickPress);
        g.apply(ClickRelease);
        assert_eq!(g.tick(), Some(PresetRequest::Recall(3)));
    }

    #[test]
    fn selection_shows_after_the_delay_or_the_first_use() {
        let mut g = held();
        run(&mut g, SELECT_SHOW_TICKS - 1);
        assert_eq!(g.led(), None);
        g.tick();
        assert_eq!(g.led(), Some(RED));
        g.apply(Button2Release);
        assert_eq!(g.led(), None);

        let mut g = held();
        for colour in [GREEN, BLUE, WHITE, RED] {
            g.apply(EncoderDelta(1));
            assert_eq!(g.led(), Some(colour));
        }
        let mut g = held();
        g.apply(ClickPress);
        assert_eq!(g.led(), Some(RED));
    }

    /// LED 2 sampled every tick from the report until the meter takes over again.
    fn blinks(outcome: PresetOutcome) -> Vec<Rgb> {
        let mut g = held();
        g.apply(EncoderDelta(1));
        g.apply(Button2Release);
        g.report(outcome);
        let mut seen = Vec::new();
        while let Some(colour) = g.led() {
            seen.push(colour);
            g.tick();
        }
        seen
    }

    fn phases(half: usize, pairs: usize, colour: Rgb) -> Vec<Rgb> {
        (0..2 * pairs)
            .flat_map(|i| core::iter::repeat_n(if i % 2 == 1 { colour } else { RGB_OFF }, half))
            .collect()
    }

    #[test]
    fn outcome_patterns() {
        assert_eq!(blinks(PresetOutcome::Recalled), phases(200, 2, GREEN));
        assert_eq!(blinks(PresetOutcome::Saved), phases(100, 5, GREEN));
        assert_eq!(blinks(PresetOutcome::Failed), phases(100, 5, MAGENTA));
    }

    #[test]
    fn a_new_turn_replaces_the_outcome_with_the_selection() {
        let mut g = held();
        g.report(PresetOutcome::Failed);
        g.apply(EncoderDelta(2));
        assert_eq!(g.led(), Some(BLUE));
    }
}
