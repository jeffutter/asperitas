//! The rig's pedal drone stage computes what `asperitas-cli process --processor pedal-drone`
//! computes, when each root analysis is answered before the next block.
//!
//! Reference: the CLI's own `run_process` over a WAV of the clip with `--automation`, read back as
//! 32-bit float. Stage side: `FxChain` selected by wire code 3, as `CTL FX` does, its knobs rewritten
//! at each 32-frame block as the rig's override merge does. The knobs come from
//! `Automation::controls_at`, so the wire's 16-bit levels are out of scope.

use asperitas_cli::process::{run_process, ProcessArgs};
use asperitas_cli::wav_io::{read_wav, write_wav};
use asperitas_dsp::automation::Automation;
use asperitas_dsp::processor::{Frame, Processor};
use asperitas_dsp::{PedalDrone, PedalDroneControls, RootJob};
use asperitas_stimulus::fx_chain::FxChain;

const RATE: u32 = 48_000;
const BLOCK: usize = 32;

/// Every control starts at its default, because the stage does. A press long after a note with the
/// filter moving under it, and one during the fade.
const SCRIPT: &str = "\
0.01 attack_ms=100 release_ms=150 detune_cents=12
0.32 gate=1
0.4 ramp cutoff_hz=2500 resonance=0.6
0.5 gate=0
0.62 gate=1
0.7 level_db=-20
";

struct ClipGen<'a>(std::slice::Iter<'a, Frame>);

impl Processor for ClipGen<'_> {
    type Params = ();
    fn set_sample_rate(&mut self, _hz: f32) {}
    fn set_params(&mut self, _params: &()) {}
    fn tick(&mut self, _input: Frame) -> Frame {
        *self.0.next().expect("the clip is long enough")
    }
    fn reset(&mut self) {}
}

fn clip() -> Vec<Frame> {
    let path = format!(
        "{}/../../audio/instruments/mandolin_single_note_soft.wav",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut frames = read_wav(&path).unwrap().1;
    frames.truncate(BLOCK * 1500);
    frames
}

fn offline(clip: &[Frame]) -> Vec<Frame> {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
    write_wav(&path("in.wav"), RATE, clip).unwrap();
    std::fs::write(path("script.txt"), SCRIPT).unwrap();
    run_process(&ProcessArgs {
        input_path: path("in.wav"),
        output_path: path("out.wav"),
        processor_name: "pedal-drone".into(),
        params: vec![],
        automation: Some(path("script.txt")),
    })
    .unwrap();
    read_wav(&path("out.wav")).unwrap().1
}

/// The stage with `drone` running the pedal drone, and the knobs `lag` blocks late.
fn stage(
    clip: &[Frame],
    lag: usize,
    mut drone: impl FnMut(&mut PedalDrone, &mut [Frame]),
) -> Vec<Frame> {
    let script = Automation::<PedalDroneControls>::parse_for(SCRIPT, RATE).unwrap();
    let mut chain = FxChain::new(ClipGen(clip.iter()));
    chain.set_sample_rate(RATE as f32);
    assert!(chain.select(3, 0));
    let mut out = vec![[0.0; 2]; clip.len()];
    for (block, frames) in out.chunks_mut(BLOCK).enumerate() {
        let at = (block.saturating_sub(lag) * BLOCK) as u64;
        let positions = script.controls_at(at).positions;
        chain.process_block_with_drone(
            frames,
            |knobs| knobs[..positions.len()].copy_from_slice(&positions),
            &mut drone,
        );
    }
    out
}

fn bits(frames: &[Frame]) -> Vec<[u32; 2]> {
    frames.iter().map(|f| f.map(f32::to_bits)).collect()
}

#[test]
fn the_stage_matches_the_cli_with_the_analysis_inline_and_deferred() {
    let clip = clip();
    let want = bits(&offline(&clip));
    assert_ne!(want, bits(&clip), "the pad never sounded");

    assert!(bits(&stage(&clip, 0, |d, frames| d.process_block(frames))) == want);

    let mut job = RootJob::empty();
    let deferred = stage(&clip, 0, |d, frames| {
        for frame in frames {
            *frame = d.tick_deferred(*frame);
        }
        if d.take_analysis(&mut job) {
            d.answer(&job.run());
        }
    });
    assert!(bits(&deferred) == want);

    let late = stage(&clip, 1, |d, frames| d.process_block(frames));
    assert!(bits(&late) != want, "a knob schedule one block late");
}
