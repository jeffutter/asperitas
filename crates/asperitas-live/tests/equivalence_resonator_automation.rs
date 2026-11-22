//! The live engine running the resonator matches the offline automation render while the controls
//! move by script.
//!
//! Reference: `Automation::<ResonatorControls>::render` over the whole looped clip on a
//! `Resonator` built with the params of `controls_at(0)`, which is what
//! `asperitas-cli process --processor resonator --automation` runs. Engine side: an
//! `Engine` over the same looped source whose `ControlSlot` is fed by a driver standing in for the
//! knob reader. The driver publishes `controls_at(p)` at every stream position `p` divisible by
//! 32 (ramps are sampled per block, so one publish per breakpoint cannot reproduce them) and also
//! at each breakpoint frame that is off the grid. The engine latches only at positions divisible
//! by 32, so an off-grid publish is overwritten by the boundary publish before it is read, and
//! the change lands at the next boundary, as in the offline render. Host buffer lengths are cut
//! at every publish position, so lengths 1, 31 and 33 exercise calls that end mid-block.
//!
//! Tolerance: bit-identical through `f32::to_bits`, because both sides run the same
//! `asperitas-dsp` code on the same input on one machine. The engine's output is pre-clamp; the
//! clamp to [-1, 1] at the device boundary is outside the comparison. No audio device is opened:
//! only `Engine` is used, never the cpal stream.

use std::path::PathBuf;
use std::sync::Arc;

use asperitas_dsp::automation::Automation;
use asperitas_dsp::processor::Frame;
use asperitas_dsp::resonator_controls::ResonatorControls;
use asperitas_dsp::tracked_resonator::TrackedResonator;
use asperitas_live::{
    load_clip, ControlSlot, EffectKind, Engine, LoopSource, Source, BLOCK_FRAMES, SAMPLE_RATE,
};

const TOTAL: usize = 8192;

/// Every control: holds (a control left alone between lines), ramps and steps, at frames that are
/// and are not multiples of 32 (0.0021 s = 101, 0.02 s = 960, 0.0427 s = 2050, 0.0777 s = 3730,
/// 0.1 s = 4800, 0.12 s = 5760, 0.1403 s = 6734; also 0.0031 s = 149, 0.05 s = 2400, 0.0911 s =
/// 4373, 0.13 s = 6240). The excitation preset, the root source and the semitone offset are
/// discrete, so they only step. The tracked root is on from frame 101 to 6240.
const SCRIPT: &str = "\
0.0021 step root_hz=220 damping=0.3 root_source=2
0.0031 step follower_depth=0.6 walk_depth=0.4
0.02 step spread=0.2
0.0427 ramp root_hz=330
0.05 step root_offset_semitones=5
0.0777 step excitation_preset=2
0.0911 ramp walk_rate_hz=8 follower_depth=0.2
0.1 ramp damping=0.8 structure=0.6
0.12 ramp spread=1.0
0.13 step root_source=1 root_offset_semitones=-2
0.1403 step excitation_preset=3 root_hz=110 root_offset_cents=30
";

const BREAKPOINT_FRAMES: [usize; 11] = [
    101, 149, 960, 2050, 2400, 3730, 4373, 4800, 5760, 6240, 6734,
];

fn clip() -> Vec<Frame> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../audio/instruments/mandolin_single_note_hard.wav");
    load_clip(path.to_str().unwrap()).unwrap()
}

fn automation() -> Automation<ResonatorControls> {
    Automation::<ResonatorControls>::parse_for(SCRIPT, SAMPLE_RATE).unwrap()
}

fn looped_input() -> Vec<Frame> {
    let mut src = LoopSource::new(clip());
    let mut input = vec![[0.0; 2]; TOTAL];
    src.fill(&mut input);
    input
}

fn reference(a: &Automation<ResonatorControls>) -> Vec<Frame> {
    let mut frames = looped_input();
    let mut fx = TrackedResonator::new(SAMPLE_RATE as f32, &a.controls_at(0));
    a.render_tracked(&mut fx, &mut frames);
    frames
}

/// Whether the tracker produced an estimate while the reference rendered, so the tracked root
/// really moved.
fn tracker_engaged(a: &Automation<ResonatorControls>) -> bool {
    let mut frames = looped_input();
    let mut fx = TrackedResonator::new(SAMPLE_RATE as f32, &a.controls_at(0));
    let mut engaged = false;
    a.for_each_block(&mut frames, |controls, chunk| {
        fx.set_controls(controls);
        fx.process_block(chunk);
        engaged |= fx.trace().estimate_hz > 0.0;
    });
    engaged
}

/// The next stream position after `pos` at which the driver publishes.
fn next_publish(pos: usize) -> usize {
    let boundary = (pos / BLOCK_FRAMES + 1) * BLOCK_FRAMES;
    BREAKPOINT_FRAMES
        .iter()
        .copied()
        .filter(|f| *f > pos)
        .fold(boundary, usize::min)
}

/// Engine side. `host_len` gives the next host buffer length.
fn run_engine(
    a: &Automation<ResonatorControls>,
    mut host_len: impl FnMut() -> usize,
) -> Vec<Frame> {
    let slot = Arc::new(ControlSlot::new(&a.controls_at(0)));
    let mut engine = Engine::with_effect(
        EffectKind::Resonator,
        Source::Loop(LoopSource::new(clip())),
        slot.clone(),
    );
    let mut out: Vec<Frame> = Vec::with_capacity(TOTAL);
    while out.len() < TOTAL {
        let pos = out.len();
        if pos.is_multiple_of(BLOCK_FRAMES) || BREAKPOINT_FRAMES.contains(&pos) {
            slot.write(&a.controls_at(pos as u64));
        }
        let n = host_len().min(TOTAL - pos).min(next_publish(pos) - pos);
        let mut buf = vec![[0.0; 2]; n];
        engine.render(&[], &mut buf);
        out.extend(buf);
    }
    out
}

/// Wrong behaviour for the negative control: the controls at each breakpoint frame applied at that
/// exact frame, rather than at the next block boundary.
fn run_exact(a: &Automation<ResonatorControls>) -> Vec<Frame> {
    let mut frames = looped_input();
    let mut fx = TrackedResonator::new(SAMPLE_RATE as f32, &a.controls_at(0));
    let mut pos = 0;
    while pos < TOTAL {
        if pos.is_multiple_of(BLOCK_FRAMES) || BREAKPOINT_FRAMES.contains(&pos) {
            fx.set_controls(&a.controls_at(pos as u64));
        }
        let end = next_publish(pos).min(TOTAL);
        fx.process_block(&mut frames[pos..end]);
        pos = end;
    }
    frames
}

fn bits_equal(a: &[Frame], b: &[Frame]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x[0].to_bits() == y[0].to_bits() && x[1].to_bits() == y[1].to_bits())
}

/// Deterministic xorshift, so the random buffer sequence is the same on every run.
struct Xorshift(u64);

impl Xorshift {
    fn next_len(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        1 + (self.0 % 1100) as usize
    }
}

#[test]
fn fixture_mixes_on_and_off_grid_breakpoints() {
    let on = BREAKPOINT_FRAMES
        .iter()
        .filter(|f| *f % BLOCK_FRAMES == 0)
        .count();
    assert!(on >= 1 && on < BREAKPOINT_FRAMES.len());
    // The frames above are the ones the parser derives from the script times.
    let frames: Vec<usize> = SCRIPT
        .lines()
        .map(|l| {
            let s: f64 = l.split_whitespace().next().unwrap().parse().unwrap();
            (s * f64::from(SAMPLE_RATE)).round() as usize
        })
        .collect();
    assert_eq!(frames, BREAKPOINT_FRAMES);
    let want = reference(&automation());
    let flat = {
        let mut frames = looped_input();
        let mut fx = TrackedResonator::new(SAMPLE_RATE as f32, &automation().controls_at(0));
        for chunk in frames.chunks_mut(BLOCK_FRAMES) {
            fx.process_block(chunk);
        }
        frames
    };
    assert!(
        !bits_equal(&want, &flat),
        "automation must change the output"
    );
    assert!(
        tracker_engaged(&automation()),
        "the tracker never produced an estimate"
    );
}

#[test]
fn engine_matches_the_offline_render_at_every_host_buffer_size() {
    let a = automation();
    let want = reference(&a);
    for host in [1, 31, 32, 33, 64, 480, 512, 1024] {
        let got = run_engine(&a, || host);
        assert!(bits_equal(&got, &want), "host buffer {host}");
    }
}

#[test]
fn engine_matches_the_offline_render_with_random_host_buffer_lengths() {
    let a = automation();
    let want = reference(&a);
    for seed in [0x9E37_79B9_7F4A_7C15u64, 0xD1B5_4A32_D192_ED03] {
        let mut rng = Xorshift(seed);
        let got = run_engine(&a, || rng.next_len());
        assert!(bits_equal(&got, &want), "seed {seed:#x}");
    }
}

/// Negative control: applying a breakpoint at its exact frame instead of the next 32-frame
/// boundary must give different output, so the comparisons above can fail.
#[test]
fn applying_breakpoints_at_the_exact_frame_differs_from_the_block_grid() {
    let a = automation();
    let want = reference(&a);
    assert!(!bits_equal(&run_exact(&a), &want));
    assert!(!bits_equal(&run_exact(&a), &run_engine(&a, || 33)));
}

/// The CLI's own `run_process` (the binary's code path, reading and writing 32-bit float WAVs
/// losslessly) over the looped input, with `--automation` or `--params`.
fn cli_render(automation: Option<&str>, params: &[&str]) -> Vec<Frame> {
    use asperitas_cli::process::{run_process, ProcessArgs};
    use asperitas_cli::wav_io::{read_wav, write_wav};
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
    let (input, output, script) = (path("in.wav"), path("out.wav"), path("script.txt"));
    write_wav(&input, SAMPLE_RATE, &looped_input()).unwrap();
    if let Some(text) = automation {
        std::fs::write(&script, text).unwrap();
    }
    run_process(&ProcessArgs {
        input_path: input,
        output_path: output.clone(),
        processor_name: "resonator".into(),
        params: params.iter().map(|p| p.to_string()).collect(),
        automation: automation.map(|_| script),
    })
    .unwrap();
    read_wav(&output).unwrap().1
}

#[test]
fn engine_matches_asperitas_cli_process_with_modulation_and_tracking_on() {
    let a = automation();
    let want = cli_render(Some(SCRIPT), &[]);
    assert!(
        bits_equal(&want, &reference(&a)),
        "CLI differs from the reference"
    );
    for host in [1, 33, 128, 480] {
        assert!(
            bits_equal(&run_engine(&a, || host), &want),
            "automation, host buffer {host}"
        );
    }

    let params = [
        "root_hz=196",
        "root_source=2",
        "follower_depth=0.6",
        "walk_depth=0.5",
        "walk_rate_hz=4",
    ];
    let want = cli_render(None, &params);
    let controls = asperitas_cli::process::parse_resonator_controls(
        &params.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
    )
    .unwrap();
    for host in [1, 33, 128, 480] {
        let slot = Arc::new(ControlSlot::new(&controls));
        let mut engine = Engine::with_effect(
            EffectKind::Resonator,
            Source::Loop(LoopSource::new(clip())),
            slot,
        );
        let mut got: Vec<Frame> = Vec::new();
        while got.len() < TOTAL {
            let mut buf = vec![[0.0; 2]; host.min(TOTAL - got.len())];
            engine.render(&[], &mut buf);
            got.extend(buf);
        }
        assert!(bits_equal(&got, &want), "params, host buffer {host}");
    }
}
