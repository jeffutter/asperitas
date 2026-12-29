//! The pedal drone over the recorded corpus: which root a press takes.

use asperitas_cli::automation::Automation;
use asperitas_cli::chord_report::{score_corpus, Split, STARTS_MS};
use asperitas_cli::pedal_drone::{pitch_class, render, Press};
use asperitas_cli::wav_io::read_wav;

fn repo(path: &str) -> String {
    format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"))
}

/// Press the pedal once at `at_s` into the clip, which is followed by silence if it is short.
fn press(path: &str, at_s: f64) -> Press {
    let (spec, mut frames) = read_wav(path).unwrap();
    let seconds = at_s + 0.5;
    let len = (seconds * f64::from(spec.sample_rate)) as usize;
    frames.resize(len.max(frames.len()), [0.0; 2]);
    let script = Automation::parse_for(&format!("{at_s} gate=1\n"), spec.sample_rate).unwrap();
    let presses = render(&script, spec.sample_rate, &mut frames);
    assert_eq!(presses.len(), 1);
    presses[0]
}

fn heard(press: &Press) -> &'static str {
    press.root().map_or("silent", |root| pitch_class(root.hz))
}

/// The floors are one below what was measured. Run with `--nocapture` for the table in `docs/reference/pedal-drone.md`.
#[test]
fn a_press_after_a_strum_takes_its_root() {
    const PRESSES_S: [f64; 3] = [0.25, 0.6, 1.0];
    let clips = score_corpus(&repo("audio/chords"), None).unwrap();
    let at_onset = STARTS_MS.iter().position(|ms| *ms == 0).unwrap();
    for (split, floors) in [(Split::Dev, [19, 17, 18]), (Split::Holdout, [14, 12, 11])] {
        let mut hits = [0; PRESSES_S.len()];
        let mut analyzer = 0;
        let mut total = 0;
        for clip in clips
            .iter()
            .filter(|c| c.label.split == split && c.label.root_played)
        {
            let path = repo(&format!("audio/chords/{}", clip.label.file));
            let got = PRESSES_S.map(|at| heard(&press(&path, at)));
            println!(
                "| {} | {} | {} |",
                clip.label.file,
                clip.label.root,
                got.join(" | ")
            );
            for (hit, got) in hits.iter_mut().zip(got) {
                *hit += usize::from(got == clip.label.root);
            }
            analyzer += usize::from(clip.hit(at_onset));
            total += 1;
        }
        println!("{split:?}: presses {hits:?}, analyzer {analyzer}, of {total}");
        for ((hits, floor), at) in hits.iter().zip(floors).zip(PRESSES_S) {
            assert!(*hits >= floor, "{split:?} at {at} s: {hits} of {total}");
        }
    }
}

#[test]
fn a_press_after_a_single_note_takes_that_note() {
    for instrument in ["mandolin", "octave_mandolin"] {
        for touch in ["soft", "hard"] {
            let clip = format!("{instrument}_single_note_{touch}.wav");
            for at in [0.05, 0.25, 1.0, 2.5] {
                let press = press(&repo(&format!("audio/instruments/{clip}")), at);
                assert_eq!(heard(&press), "A", "{clip} at {at} s: {press}");
            }
        }
    }
}

/// The run is an ascending A melodic minor scale, A B C D E F# G# A, pressed shortly after each note.
#[test]
fn a_press_in_a_fast_run_takes_the_note_just_played() {
    let path = repo("audio/instruments/mandolin_fast_run.wav");
    for (at, want) in [
        (0.05, "A"),
        (0.21, "B"),
        (0.35, "C"),
        (0.46, "D"),
        (0.63, "E"),
        (0.79, "F#"),
        (0.94, "G#"),
        (1.10, "A"),
    ] {
        let press = press(&path, at);
        assert_eq!(heard(&press), want, "{press}");
    }
}
