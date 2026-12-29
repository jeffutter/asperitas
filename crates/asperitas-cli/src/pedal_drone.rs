//! Offline render of the pedal drone, with a log of its presses.

use asperitas_dsp::asperitas::BLOCK_FRAMES;
use asperitas_dsp::pedal_drone::{PedalDrone, PedalDroneControls, PedalState};
use asperitas_dsp::processor::{Frame, Processor};
use asperitas_dsp::root_capture::{CapturedRoot, RootSource};
use std::fmt;

use crate::automation::Automation;
use crate::chord_report::PITCH_CLASSES;

/// One press of the pedal in a render.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Press {
    /// When the pedal went down, in seconds from the start of the clip.
    pub at_s: f64,
    /// The pedal at its release, or at the end of the clip: `Sounding`, `Silent`, or `Waiting` if
    /// the root was never found in time.
    pub state: PedalState,
}

impl Press {
    /// The root the pad took, if it sounded.
    pub fn root(&self) -> Option<CapturedRoot> {
        match self.state {
            PedalState::Sounding(root) => Some(root),
            _ => None,
        }
    }
}

/// The name of the note nearest to `hz`, with no octave.
pub fn pitch_class(hz: f32) -> &'static str {
    let note = (69.0 + 12.0 * (hz / 440.0).log2()).round() as i32;
    PITCH_CLASSES[note.rem_euclid(12) as usize]
}

/// What the root was taken from, in a word.
pub fn source_name(source: RootSource) -> &'static str {
    match source {
        RootSource::Note => "note",
        RootSource::Chord => "chord",
    }
}

impl fmt::Display for Press {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "press at {:.3} s: ", self.at_s)?;
        match self.state {
            PedalState::Sounding(root) => write!(
                f,
                "{} from a {}, pad at {:.1} Hz, confidence {:.2}",
                pitch_class(root.hz),
                source_name(root.source),
                root.hz,
                root.confidence
            ),
            PedalState::Silent => write!(f, "silent, nothing played just before"),
            PedalState::Waiting { .. } | PedalState::Up => {
                write!(f, "silent, released before the root was known")
            }
        }
    }
}

/// Render `frames` in place through the pedal drone, on the block grid of
/// [`Automation::for_each_block`], and list the presses.
pub fn render(
    automation: &Automation<PedalDroneControls>,
    sample_rate: u32,
    frames: &mut [Frame],
) -> Vec<Press> {
    let mut stage = PedalDrone::new(sample_rate as f32, &automation.controls_at(0));
    let mut presses: Vec<Press> = Vec::new();
    let mut down = false;
    let mut block = 0usize;
    automation.for_each_block(frames, |controls, chunk| {
        stage.set_params(controls);
        stage.process_block(chunk);
        let state = stage.state();
        if state == PedalState::Up {
            down = false;
        } else if !down {
            down = true;
            presses.push(Press {
                at_s: (block * BLOCK_FRAMES) as f64 / f64::from(sample_rate),
                state,
            });
        } else if let Some(press) = presses.last_mut() {
            press.state = state;
        }
        block += 1;
    });
    presses
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{run_process, ProcessArgs};
    use crate::synth::{generate_pluck, to_stereo};
    use crate::wav_io::{read_wav, write_wav};

    /// Run the CLI's `process` over `clip` with `script`.
    fn process(
        clip: &[Frame],
        params: &[&str],
        script: Option<&str>,
    ) -> Result<Vec<Frame>, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
        write_wav(&path("in.wav"), 48_000, clip).unwrap();
        if let Some(script) = script {
            std::fs::write(path("script.txt"), script).unwrap();
        }
        run_process(&ProcessArgs {
            input_path: path("in.wav"),
            output_path: path("out.wav"),
            processor_name: "pedal-drone".to_string(),
            params: params.iter().map(|p| p.to_string()).collect(),
            automation: script.map(|_| path("script.txt")),
        })?;
        Ok(read_wav(&path("out.wav")).unwrap().1)
    }

    const AT: fn(f64) -> usize = |seconds| (seconds * 48_000.0) as usize;

    /// 330 Hz (E4), and 220 Hz (A3) from 1.5 s on.
    fn two_notes() -> Vec<Frame> {
        let mut clip = to_stereo(&generate_pluck(48_000, 3.0, 330.0));
        clip.truncate(AT(1.5));
        clip.extend(to_stereo(&generate_pluck(48_000, 1.5, 220.0)));
        clip
    }

    const TWO_PRESSES: &str = "\
0    attack_ms=50 release_ms=200
0.5  gate=1
0.9  gate=0
2.0  gate=1
2.4  gate=0
";

    #[test]
    fn timed_presses_put_the_pad_over_the_dry_clip() {
        let clip = two_notes();
        let y = process(&clip, &[], Some(TWO_PRESSES)).unwrap();
        // A block of grace: presses and releases land on the block grid.
        for (from, to) in [(0.0, 0.5), (1.1, 2.0), (2.6, 3.0)] {
            let range = AT(from) + if from > 0.0 { 34 } else { 0 }..AT(to);
            assert_eq!(y[range.clone()], clip[range], "dry from {from} to {to} s");
        }
        for (from, to) in [(0.6, 0.9), (2.1, 2.4)] {
            let pad = (AT(from)..AT(to)).fold(0.0f32, |m, n| m.max((y[n][0] - clip[n][0]).abs()));
            assert!(pad > 0.02, "{from} to {to} s: {pad}");
        }
    }

    #[test]
    fn the_log_names_each_press_and_its_root() {
        let script = Automation::parse_for(&format!("{TWO_PRESSES}2.7 gate=1\n"), 48_000).unwrap();
        let mut frames = two_notes();
        let presses = render(&script, 48_000, &mut frames);
        let lines: Vec<String> = presses.iter().map(Press::to_string).collect();
        assert_eq!(lines.len(), 3);
        assert!(
            lines[0].starts_with("press at 0.500 s: E from a note"),
            "{lines:?}"
        );
        assert!(
            lines[1].starts_with("press at 2.000 s: A from a"),
            "{lines:?}"
        );
        assert!(lines[2].starts_with("press at 2.700 s: A"), "{lines:?}");

        let early = Automation::parse_for("0.1 gate=1\n0.2 gate=0\n", 48_000).unwrap();
        let silent = render(&early, 48_000, &mut vec![[0.0; 2]; 24_000]);
        assert!(
            silent[0].to_string().contains("nothing played"),
            "{silent:?}"
        );
        let hasty = Automation::parse_for("0.05 gate=1\n0.1 gate=0\n", 48_000).unwrap();
        let hasty = render(&hasty, 48_000, &mut two_notes());
        assert!(
            hasty[0].to_string().contains("released before"),
            "{hasty:?}"
        );
        assert_eq!(hasty[0].root(), None);
    }

    #[test]
    fn a_root_and_a_ramped_or_partial_gate_are_refused() {
        let clip = [[0.0; 2]; 64];
        for (script, word) in [
            ("0 root_hz=110\n", "root_hz"),
            ("0 gate=0\n1 ramp gate=1\n", "gate"),
            ("0 gate=0.5\n", "gate"),
        ] {
            let e = process(&clip, &[], Some(script)).unwrap_err();
            assert!(e.contains(word), "{script}: {e}");
        }
        let e = process(&clip, &["root_hz=110"], None).unwrap_err();
        assert!(e.contains("root_hz") && e.contains("pedal-drone"), "{e}");
        assert!(process(&clip, &["cutoff_hz=600"], None).is_ok());
    }
}
