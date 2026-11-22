//! The live engine running the resonator matches the offline CLI path, whatever the host buffer
//! length.
//!
//! Reference: a `TrackedResonator` built with the controls and run over the clip in 32-frame
//! chunks, which is what `asperitas-cli process --processor resonator --params` runs (pitch
//! tracker, tracked root and modulation included). The engine latches the controls with
//! `set_controls` before every 32-frame block; the reference never calls it after construction,
//! so a bit-identical result also shows that re-applying unchanged controls is a no-op.
//!
//! Tolerance: bit-identical, compared through `f32::to_bits`. Host and device run the same
//! `asperitas-dsp` code on the same input on one machine, so no float slack is needed. Were a
//! reason found that block versus whole-clip processing cannot be bit-identical, the fallback
//! would be the goldens' 1e-6 absolute, stated here.
//!
//! The engine's output is pre-clamp. The clamp to [-1, 1] at the device boundary is outside the
//! comparison.

use std::path::PathBuf;
use std::sync::Arc;

use asperitas_cli::process::parse_resonator_controls;
use asperitas_dsp::processor::Frame;
use asperitas_dsp::resonator_controls::ResonatorControls;
use asperitas_dsp::tracked_resonator::TrackedResonator;
use asperitas_live::{
    load_clip, ControlSlot, EffectKind, Engine, LoopSource, Source, BLOCK_FRAMES, SAMPLE_RATE,
};

fn clips() -> Vec<(String, Vec<Frame>)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../audio/instruments");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "wav"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no clips in {}", dir.display());
    paths
        .into_iter()
        .map(|p| {
            let frames = load_clip(p.to_str().unwrap()).unwrap();
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                frames,
            )
        })
        .collect()
}

/// One control case: the controls, and for a modulated or tracked case the same controls with
/// the modulation and tracking switched off, to prove the case changes the sound.
struct Case {
    label: &'static str,
    controls: ResonatorControls,
    off: Option<ResonatorControls>,
}

fn parse(pairs: &[&str]) -> ResonatorControls {
    let raw: Vec<String> = pairs.iter().map(|p| p.to_string()).collect();
    parse_resonator_controls(&raw).expect("controls parse")
}

fn control_cases() -> Vec<Case> {
    let plain = |label, controls| Case {
        label,
        controls,
        off: None,
    };
    vec![
        plain("default", ResonatorControls::default()),
        plain(
            "root_hz=220 damping=0.4",
            parse(&["root_hz=220", "damping=0.4"]),
        ),
        plain("excitation_preset=3", parse(&["excitation_preset=3"])),
        Case {
            label: "modulation: follower_depth=0.6 walk_depth=0.5 walk_rate_hz=4",
            controls: parse(&["follower_depth=0.6", "walk_depth=0.5", "walk_rate_hz=4"]),
            off: Some(ResonatorControls::default()),
        },
        Case {
            label: "tracked root: root_source=2 root_offset_semitones=3",
            controls: parse(&[
                "root_source=2",
                "root_offset_semitones=3",
                "root_offset_cents=20",
            ]),
            off: Some(parse(&["root_offset_semitones=3", "root_offset_cents=20"])),
        },
        Case {
            label: "modulation and tracked root",
            controls: parse(&[
                "root_source=2",
                "follower_depth=0.6",
                "walk_depth=0.5",
                "damping=0.4",
            ]),
            off: Some(parse(&["damping=0.4"])),
        },
    ]
}

/// The CLI render of `clip` with `controls`: the tracked stage over 32-frame chunks. Also reports
/// whether the tracker produced an estimate, so a tracked case is known to have followed a pitch.
fn reference(clip: &[Frame], controls: &ResonatorControls) -> (Vec<Frame>, bool) {
    let mut out = clip.to_vec();
    let mut stage = TrackedResonator::new(SAMPLE_RATE as f32, controls);
    let mut engaged = false;
    for chunk in out.chunks_mut(BLOCK_FRAMES) {
        stage.process_block(chunk);
        engaged |= stage.trace().estimate_hz > 0.0;
    }
    (out, engaged)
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

enum Chunking {
    Fixed(usize),
    Random(u64),
}

fn render_engine(clip: &[Frame], controls: &ResonatorControls, chunking: &Chunking) -> Vec<Frame> {
    let slot = Arc::new(ControlSlot::new(controls));
    let mut engine = Engine::with_effect(
        EffectKind::Resonator,
        Source::Loop(LoopSource::new(clip.to_vec())),
        slot,
    );
    let mut rng = match chunking {
        Chunking::Random(seed) => Some(Xorshift(*seed)),
        Chunking::Fixed(_) => None,
    };
    let mut out = Vec::with_capacity(clip.len());
    while out.len() < clip.len() {
        let want = match (&mut rng, chunking) {
            (Some(r), _) => r.next_len(),
            (None, Chunking::Fixed(n)) => *n,
            _ => unreachable!(),
        };
        let n = want.min(clip.len() - out.len());
        let mut buf = vec![[0.0; 2]; n];
        engine.render(&[], &mut buf);
        out.extend(buf);
    }
    out
}

fn first_difference(got: &[Frame], want: &[Frame]) -> Option<usize> {
    assert_eq!(got.len(), want.len());
    got.iter()
        .zip(want)
        .position(|(g, w)| g[0].to_bits() != w[0].to_bits() || g[1].to_bits() != w[1].to_bits())
}

#[test]
fn engine_matches_cli_process_at_any_host_buffer_size() {
    let chunkings: Vec<(String, Chunking)> = [1usize, 31, 32, 33, 64, 480, 512, 1024]
        .into_iter()
        .map(|n| (format!("fixed {n}"), Chunking::Fixed(n)))
        .chain([(
            "random seed 1".to_string(),
            Chunking::Random(0x9E37_79B9_7F4A_7C15),
        )])
        .collect();

    let cases = control_cases();
    // Per case: did any clip's render differ from the switched-off render, and did the tracker
    // engage on any clip.
    let mut differs = vec![false; cases.len()];
    let mut tracked = vec![false; cases.len()];
    for (name, clip) in clips() {
        for (
            ci,
            Case {
                label,
                controls,
                off,
            },
        ) in cases.iter().enumerate()
        {
            let (want, engaged) = reference(&clip, controls);
            tracked[ci] |= engaged;
            if let Some(off) = off {
                differs[ci] |= first_difference(&want, &reference(&clip, off).0).is_some();
            }
            assert_ne!(
                want, clip,
                "{name} / {label}: the effect left the clip untouched, the comparison is vacuous"
            );

            for (host, chunking) in &chunkings {
                let got = render_engine(&clip, controls, chunking);
                if let Some(i) = first_difference(&got, &want) {
                    panic!(
                        "{name} / {label} / host {host}: first differing frame {i}: got {:?}, want {:?}",
                        got[i], want[i]
                    );
                }
            }
        }
    }
    for (ci, case) in cases.iter().enumerate() {
        if case.off.is_some() {
            assert!(
                differs[ci],
                "{}: no clip sounded different from the same controls with modulation and \
                 tracking off, so the case is vacuous",
                case.label
            );
        }
        if case.controls.value(10) == 2.0 {
            assert!(
                tracked[ci],
                "{}: the tracker never produced an estimate",
                case.label
            );
        }
    }
}

/// Negative control: latching the controls on a grid other than 32 frames from stream start must
/// give different output once the controls move, so the comparisons above can fail.
#[test]
fn latching_on_the_wrong_grid_differs() {
    let clip = first_clip();
    let from = ResonatorControls::default();
    let to = parse(&[
        "root_hz=330",
        "damping=0.2",
        "follower_depth=0.6",
        "root_source=2",
    ]);
    let total = 8192;
    let mut input = vec![[0.0; 2]; total];
    LoopSource::new(clip).fill(&mut input);

    // Controls switch at frame 4000; `grid` is the period at which the effect looks for it.
    let render = |grid: usize| {
        let mut fx = TrackedResonator::new(SAMPLE_RATE as f32, &from);
        let mut out = input.clone();
        let mut pos = 0;
        while pos < total {
            let c = if pos >= 4000 { &to } else { &from };
            fx.set_controls(c);
            let end = (pos + grid).min(total);
            fx.process_block(&mut out[pos..end]);
            pos = end;
        }
        out
    };
    let on_grid = render(BLOCK_FRAMES);
    let off_grid = render(31);
    assert_ne!(on_grid, off_grid);

    // The engine, fed in 480-frame host buffers with the change published at frame 4000 (the
    // slice ends there), agrees with the 32-frame grid and not with the 31-frame one.
    let slot = Arc::new(ControlSlot::new(&from));
    let mut engine = Engine::with_effect(
        EffectKind::Resonator,
        Source::Loop(LoopSource::new(first_clip())),
        slot.clone(),
    );
    let mut got: Vec<Frame> = Vec::new();
    while got.len() < total {
        if got.len() == 4000 {
            slot.write(&to);
        }
        let limit = if got.len() < 4000 { 4000 } else { total };
        let n = 480.min(limit - got.len());
        let mut buf = vec![[0.0; 2]; n];
        engine.render(&[], &mut buf);
        got.extend(buf);
    }
    assert_eq!(first_difference(&got, &on_grid), None);
    assert!(first_difference(&got, &off_grid).is_some());
}

fn first_clip() -> Vec<Frame> {
    clips().remove(0).1
}

/// An external source (line-in) goes through the same blocks. A host length that is a multiple of
/// the block adds no delay and matches the CLI render exactly; any other length delays the output
/// by one block less one frame of silence, after which it matches exactly.
#[test]
fn external_source_matches_the_cli_render_with_at_most_one_block_of_delay() {
    let clip = first_clip();
    let total = 4096;
    let input: Vec<Frame> = clip[..total].to_vec();
    let controls = parse(&["root_source=2", "follower_depth=0.6", "damping=0.4"]);
    let (want, _) = reference(&input, &controls);
    for host in [1usize, 31, 32, 33, 128, 480] {
        let slot = Arc::new(ControlSlot::new(&controls));
        let mut engine = Engine::with_effect(EffectKind::Resonator, Source::External, slot);
        let mut got: Vec<Frame> = Vec::new();
        while got.len() < total {
            let n = host.min(total - got.len());
            let mut buf = vec![[0.0; 2]; n];
            engine.render(&input[got.len()..got.len() + n], &mut buf);
            got.extend(buf);
        }
        let delay = (0..BLOCK_FRAMES)
            .find(|&d| first_difference(&got[d..], &want[..total - d]).is_none())
            .unwrap_or_else(|| panic!("host {host}: no delay below a block matches"));
        let expected = if host % BLOCK_FRAMES == 0 {
            0
        } else {
            BLOCK_FRAMES - 1
        };
        assert_eq!(delay, expected, "host {host}");
        assert!(got[..delay].iter().all(|f| *f == [0.0; 2]), "host {host}");
    }
}
