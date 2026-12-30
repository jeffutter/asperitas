//! The live pedal drone with the echo matches the offline CLI render bit for bit at any host buffer length.
//!
//! Reference: `asperitas-cli process --processor drone-echo --automation`, run through
//! `run_process` to a 32-bit float WAV. Engine side: an `Engine` over the same clip whose slot is
//! fed the script's controls at every stream position divisible by 32, as the knob view would.

use std::sync::Arc;

use asperitas_cli::automation::Automation;
use asperitas_cli::process::{run_process, ProcessArgs};
use asperitas_cli::wav_io::write_wav;
use asperitas_dsp::drone_echo::DroneEchoControls;
use asperitas_dsp::processor::Frame;
use asperitas_live::{
    load_clip, ControlSlot, EffectKind, Engine, LoopSource, Source, BLOCK_FRAMES, SAMPLE_RATE,
};

/// A press after the first note, one 20 ms after a later note (so it waits for its root), knob
/// moves while held, echoes that change and end, and presses and releases off the block grid.
const SCRIPT: &str = "\
0 attack_ms=100 release_ms=150 echo_length_ms=150 echo_feedback=0.6
0.2501 gate=1
0.35 ramp cutoff_hz=2500
0.5 gate=0
0.6007 gate=1
0.8 ramp echo_length_ms=300 echo_mix=1
0.9 level_db=-20
1.2 echo_on=0
1.3 gate=0
";

fn clip() -> Vec<Frame> {
    let path = format!(
        "{}/../../audio/instruments/mandolin_fast_run.wav",
        env!("CARGO_MANIFEST_DIR")
    );
    load_clip(&path).unwrap()
}

fn offline(clip: &[Frame]) -> Vec<Frame> {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
    write_wav(&path("in.wav"), SAMPLE_RATE, clip).unwrap();
    std::fs::write(path("script.txt"), SCRIPT).unwrap();
    run_process(&ProcessArgs {
        input_path: path("in.wav"),
        output_path: path("out.wav"),
        processor_name: "drone-echo".to_string(),
        params: vec![],
        automation: Some(path("script.txt")),
    })
    .unwrap();
    load_clip(&path("out.wav")).unwrap()
}

/// Render `clip` in host buffers of `host_len()` frames, cut at the block grid's publish points.
/// `external` feeds the clip as line-in.
fn live(clip: &[Frame], external: bool, mut host_len: impl FnMut() -> usize) -> Vec<Frame> {
    let script = Automation::<DroneEchoControls>::parse_for(SCRIPT, SAMPLE_RATE).unwrap();
    let slot = Arc::new(ControlSlot::new(&script.controls_at(0)));
    let source = if external {
        Source::External
    } else {
        Source::Loop(LoopSource::new(clip.to_vec()))
    };
    let mut engine = Engine::with_effect(EffectKind::DroneEcho, source, slot.clone());
    let mut out = vec![[0.0; 2]; clip.len()];
    let mut pos = 0;
    while pos < clip.len() {
        let buffer_end = (pos + host_len()).min(clip.len());
        while pos < buffer_end {
            if pos.is_multiple_of(BLOCK_FRAMES) {
                slot.write(&script.controls_at(pos as u64));
            }
            let end = ((pos / BLOCK_FRAMES + 1) * BLOCK_FRAMES).min(buffer_end);
            engine.render(&clip[pos..end], &mut out[pos..end]);
            pos = end;
        }
    }
    out
}

fn first_difference(a: &[Frame], b: &[Frame]) -> Option<usize> {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .position(|(a, b)| a.map(f32::to_bits) != b.map(f32::to_bits))
}

#[test]
fn engine_matches_cli_process_at_any_host_buffer_size() {
    let clip = clip();
    let want = offline(&clip);
    let script = Automation::parse_for(SCRIPT, SAMPLE_RATE).unwrap();
    let presses =
        asperitas_cli::pedal_drone::render_with_echo(&script, SAMPLE_RATE, &mut clip.clone());
    assert!(presses.iter().any(|p| p.root().is_some()), "{presses:?}");
    let first_press = (0.2501 * f64::from(SAMPLE_RATE)) as usize;
    let echo = first_difference(&want, &clip).expect("the echo never sounded");
    assert!(echo >= first_press, "an echo with the pedal up, at {echo}");
    for external in [false, true] {
        for host in [1, 31, 33, 128, 480, 1024] {
            let got = live(&clip, external, || host);
            assert_eq!(first_difference(&got, &want), None, "host buffer {host}");
        }
    }
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let got = live(&clip, false, || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        1 + (state % 1100) as usize
    });
    assert_eq!(first_difference(&got, &want), None, "random host buffers");
}

/// Controls that stay put need no publishing, so whole host buffers reach the engine.
#[test]
fn fixed_controls_match_with_uncut_host_buffers() {
    let clip = clip();
    let script = "0 attack_ms=100 echo_length_ms=150\n";
    let automation = Automation::<DroneEchoControls>::parse_for(script, SAMPLE_RATE).unwrap();
    let slot = Arc::new(ControlSlot::new(&automation.controls_at(0)));
    let held = {
        let mut c = automation.controls_at(0);
        c.positions[3] = 1.0;
        c
    };
    // Pressed at frame 12000 = 375 blocks, a multiple of every length below.
    const PRESS: usize = 12_000;
    let mut want = clip.clone();
    let pressed = format!("{script}0.25 gate=1\n");
    let reference = Automation::<DroneEchoControls>::parse_for(&pressed, SAMPLE_RATE).unwrap();
    asperitas_cli::pedal_drone::render_with_echo(&reference, SAMPLE_RATE, &mut want);
    for host in [1usize, 25, 75, 480, 500, 1000] {
        slot.write(&automation.controls_at(0));
        let mut engine = Engine::with_effect(
            EffectKind::DroneEcho,
            Source::Loop(LoopSource::new(clip.clone())),
            slot.clone(),
        );
        let mut got = vec![[0.0; 2]; clip.len()];
        for (i, buffer) in got.chunks_mut(host).enumerate() {
            if i * host == PRESS {
                slot.write(&held);
            }
            engine.render(&[], buffer);
        }
        assert_eq!(first_difference(&got, &want), None, "host buffer {host}");
    }
}
