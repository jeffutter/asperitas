//! Host cost of one chord root analysis and of the decimator that feeds it.
//!
//! `cargo run --release -p asperitas-dsp --features chord --example chord_cost`
//!
//! This is a host measurement, not a Cortex-M7 one. The analysis runs once per press, outside the
//! audio callback; the decimator runs in it.

use asperitas_dsp::{chord_root, Decimator, CHORD_DECIMATION, CHORD_WINDOW};
use std::hint::black_box;
use std::time::Instant;

const RUNS: usize = 500;

fn median_us(mut run: impl FnMut()) -> f64 {
    let mut times: Vec<f64> = (0..RUNS)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    times.sort_by(|a, b| a.total_cmp(b));
    times[RUNS / 2]
}

fn main() {
    let two_pi = 2.0 * std::f32::consts::PI;
    let input: Vec<f32> = (0..CHORD_WINDOW * CHORD_DECIMATION)
        .map(|n| {
            [110.0, 164.8, 220.0, 277.2]
                .map(|hz| 0.2 * (two_pi * hz * n as f32 / 48_000.0).sin())
                .iter()
                .sum()
        })
        .collect();
    let mut decimator = Decimator::new(48_000.0);
    let window: Vec<f32> = input.iter().filter_map(|x| decimator.tick(*x)).collect();

    let analysis = median_us(|| {
        black_box(chord_root(black_box(&window), 6_000.0));
    });
    let block = median_us(|| {
        for chunk in input.chunks(32) {
            for x in chunk {
                black_box(decimator.tick(black_box(*x)));
            }
        }
    }) / (input.len() / 32) as f64;
    println!("one analysis: {analysis:.0} us; decimator: {block:.3} us per 32-frame block");
}
