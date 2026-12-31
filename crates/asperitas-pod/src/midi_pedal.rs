//! The pedal as MIDI plays it: the sustain pedal (control change 64) on any channel, down at 64 and
//! above, up below 56. A value between leaves it as it was, so a half-damper pedal resting near the
//! threshold does not chatter. The channel mode messages that silence an instrument (all sound off,
//! reset all controllers, all notes off) and a system reset lift it, as does the loss of received bytes.
//! Everything else, notes included, is ignored.

use midi_convert::midi_types::MidiMessage;
use midi_convert::parse::MidiParser;

/// Control change numbers.
const SUSTAIN: u8 = 64;
const ALL_SOUND_OFF: u8 = 120;
const RESET_ALL_CONTROLLERS: u8 = 121;
const ALL_NOTES_OFF: u8 = 123;

/// Sustain values that put the pedal down (from this one up) and lift it (below this one).
const DOWN_FROM: u8 = 64;
const UP_BELOW: u8 = 56;

/// Reads a MIDI byte stream for the pedal. Running status and real-time bytes between the bytes of a
/// message are handled.
#[derive(Default)]
pub struct MidiPedal {
    parser: MidiParser,
}

impl MidiPedal {
    /// Take one byte. `Some` when it completes a message that puts the pedal down (`true`) or up.
    pub fn receive(&mut self, byte: u8) -> Option<bool> {
        match self.parser.parse(byte)? {
            MidiMessage::ControlChange(_, control, value) => match u8::from(control) {
                SUSTAIN => match u8::from(value) {
                    DOWN_FROM.. => Some(true),
                    ..UP_BELOW => Some(false),
                    _ => None,
                },
                ALL_SOUND_OFF | RESET_ALL_CONTROLLERS | ALL_NOTES_OFF => Some(false),
                _ => None,
            },
            MidiMessage::Reset => Some(false),
            _ => None,
        }
    }

    /// Bytes were lost: drop the part of a message read so far, so the next data bytes cannot complete
    /// it. Returns where that puts the pedal, which is always up (`false`): a release may be among
    /// the lost bytes, and pressing again restores a pedal lifted too early.
    #[must_use]
    pub fn lost(&mut self) -> bool {
        self.parser = MidiParser::new();
        false
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;

    fn pedal(bytes: &[u8]) -> Vec<bool> {
        let mut p = MidiPedal::default();
        bytes.iter().filter_map(|&b| p.receive(b)).collect()
    }

    #[test]
    fn the_sustain_pedal_is_down_from_64_and_up_below_56_on_any_channel() {
        assert_eq!(pedal(&[0xB0, 64, 127, 0xB0, 64, 0]), [true, false]);
        assert_eq!(pedal(&[0xBF, 64, 64, 0xB9, 64, 55]), [true, false]);
    }

    #[test]
    fn sustain_values_from_56_to_63_move_nothing() {
        assert_eq!(pedal(&[0xB0, 64, 63, 64, 56]), []);
        assert_eq!(pedal(&[0xB0, 64, 127, 64, 63, 64, 56]), [true]);
        assert_eq!(pedal(&[0xB0, 64, 0, 64, 56, 64, 63]), [false]);
        assert_eq!(pedal(&[0xB0, 64, 64, 64, 63, 64, 64, 64, 63]), [true, true]);
    }

    #[test]
    fn running_status_and_real_time_bytes_are_read_through() {
        assert_eq!(pedal(&[0xB0, 0xF8, 64, 0xFE, 127, 64, 0]), [true, false]);
    }

    #[test]
    fn notes_other_controls_and_system_exclusive_are_ignored() {
        assert_eq!(pedal(&[0x90, 64, 127, 0xB0, 1, 127]), []);
        assert_eq!(pedal(&[0xF0, 0xB0 & 0x7F, 64, 127, 0xF7]), []);
    }

    #[test]
    fn panic_messages_lift_the_pedal() {
        for bytes in [
            &[0xB0, 120, 0][..],
            &[0xB0, 121, 0],
            &[0xB0, 123, 0],
            &[0xFF],
        ] {
            assert_eq!(pedal(bytes), [false], "{bytes:?}");
        }
    }

    #[test]
    fn a_message_cut_by_lost_bytes_is_not_completed() {
        let mut p = MidiPedal::default();
        assert_eq!(p.receive(0xB0), None);
        assert_eq!(p.receive(64), None);
        assert!(!p.lost());
        assert_eq!(p.receive(127), None);
    }

    #[test]
    fn lost_bytes_lift_a_pedal_with_no_message_in_progress() {
        let mut p = MidiPedal::default();
        assert_eq!(p.receive(0xB0), None);
        assert_eq!(p.receive(64), None);
        assert_eq!(p.receive(127), Some(true));
        assert!(!p.lost());
    }
}
