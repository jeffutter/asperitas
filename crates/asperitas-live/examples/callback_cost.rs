//! CPU cost of one audio callback of the live engine running the resonator, with modulation and
//! the tracked root on and with both off.
//!
//! `cargo run --release -p asperitas-live --example callback_cost [CLIP.wav]`
//!
//! The engine is driven in 128-frame callbacks (the default `--buffer`) over a looped clip, as
//! the audio thread drives it, and each `Engine::render` call is timed. The figures are host
//! measurements: they say how much of the callback budget the effect takes on this machine, not
//! on a Cortex-M7.

use std::sync::Arc;
use std::time::Instant;

use asperitas_dsp::resonator_controls::ResonatorControls;
use asperitas_live::{load_clip, ControlSlot, EffectKind, Engine, LoopSource, Source, SAMPLE_RATE};

const CALLBACK_FRAMES: usize = 128;
const CALLBACKS: usize = 100_000;
const WARMUP: usize = 2_000;

fn measure(clip: &[[f32; 2]], controls: &ResonatorControls) -> Vec<f64> {
    let slot = Arc::new(ControlSlot::new(controls));
    let mut engine = Engine::with_effect(
        EffectKind::Resonator,
        Source::Loop(LoopSource::new(clip.to_vec())),
        slot,
    );
    let mut out = vec![[0.0f32; 2]; CALLBACK_FRAMES];
    let mut micros = Vec::with_capacity(CALLBACKS);
    for i in 0..WARMUP + CALLBACKS {
        let start = Instant::now();
        engine.render(&[], &mut out);
        let elapsed = start.elapsed().as_secs_f64() * 1e6;
        std::hint::black_box(&out);
        if i >= WARMUP {
            micros.push(elapsed);
        }
    }
    micros
}

fn report(label: &str, mut micros: Vec<f64>) {
    let budget = CALLBACK_FRAMES as f64 / f64::from(SAMPLE_RATE) * 1e6;
    micros.sort_by(|a, b| a.total_cmp(b));
    let mean = micros.iter().sum::<f64>() / micros.len() as f64;
    let at = |q: f64| micros[((micros.len() - 1) as f64 * q) as usize];
    let pct = |us: f64| 100.0 * us / budget;
    println!(
        "{label:<28} mean {mean:6.1} us ({:4.1} %)  p99 {:6.1} us ({:4.1} %)  p99.9 {:6.1} us ({:4.1} %)  max {:7.1} us ({:5.1} %)",
        pct(mean),
        at(0.99),
        pct(at(0.99)),
        at(0.999),
        pct(at(0.999)),
        micros[micros.len() - 1],
        pct(micros[micros.len() - 1]),
    );
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "audio/instruments/mandolin_single_note_hard.wav".to_string());
    let clip = load_clip(&path).unwrap_or_else(|e| panic!("{e}"));
    let parse = |pairs: &[&str]| {
        let raw: Vec<String> = pairs.iter().map(|p| p.to_string()).collect();
        asperitas_cli::process::parse_resonator_controls(&raw).expect("controls parse")
    };
    println!(
        "clip {path}; {CALLBACKS} callbacks of {CALLBACK_FRAMES} frames, budget {:.0} us each",
        CALLBACK_FRAMES as f64 / f64::from(SAMPLE_RATE) * 1e6
    );
    report(
        "modulation and tracking off",
        measure(&clip, &ResonatorControls::default()),
    );
    report(
        "modulation on",
        measure(&clip, &parse(&["follower_depth=0.6", "walk_depth=0.5"])),
    );
    report("tracking on", measure(&clip, &parse(&["root_source=2"])));
    report(
        "modulation and tracking on",
        measure(
            &clip,
            &parse(&["root_source=2", "follower_depth=0.6", "walk_depth=0.5"]),
        ),
    );
}
