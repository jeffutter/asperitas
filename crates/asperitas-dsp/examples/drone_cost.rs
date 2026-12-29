//! Host cost of the drone per 32-frame block.
//!
//! `cargo run --release -p asperitas-dsp --features std --example drone_cost`
//!
//! Prints microseconds per block and as a share of the 667 us block (32 frames at 48 kHz). This
//! is a host measurement, not a Cortex-M7 one. The filter drift recomputes the low-pass (exp, tan)
//! on every sample even with settled params; moving ones add the root and resonance.

use asperitas_dsp::{Drone, DroneParams, Processor};
use std::hint::black_box;
use std::time::Instant;

const BLOCK: usize = 32;
const BLOCK_US: f64 = 32.0 / 48_000.0 * 1e6;
const BLOCKS: usize = 200_000;

fn run(name: &str, gate: bool, vary: bool) {
    let mut p = DroneParams {
        gate,
        ..DroneParams::default()
    };
    let mut d = Drone::new(48_000.0, &p);
    let mut block = [[0.0f32; 2]; BLOCK];
    let start = Instant::now();
    for b in 0..BLOCKS {
        if vary {
            let t = (b % 1000) as f32 / 1000.0;
            p.root_hz = 80.0 + 60.0 * t;
            p.cutoff_hz = 300.0 + 3000.0 * t;
            p.resonance = t;
            d.set_params(&p);
        }
        d.process_block(&mut block);
        black_box(&block);
    }
    let us = start.elapsed().as_secs_f64() * 1e6 / BLOCKS as f64;
    println!(
        "{name}: {us:.2} us per block, {:.1} % of the {BLOCK_US:.0} us block",
        100.0 * us / BLOCK_US
    );
}

fn main() {
    run("idle", false, false);
    run("held, settled params", true, false);
    run("held, moving params", true, true);
}
