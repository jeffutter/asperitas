//! Host cost of the reverse echo per 32-frame block.
//!
//! `cargo run --release -p asperitas-dsp --features std --example echo_cost`
//!
//! Prints microseconds per block and as a share of the 667 us block (32 frames at 48 kHz). This
//! is a host measurement, not a Cortex-M7 one, where the buffer sits in slow external memory. The
//! cost follows the number of reads per sample: one per grain, or three with the octaves.

use asperitas_dsp::{Echo, EchoControls, Processor, ECHO_BUFFER_SAMPLES, ECHO_PARAMS};
use std::hint::black_box;
use std::time::Instant;

const BLOCK: usize = 32;
const BLOCK_US: f64 = 32.0 / 48_000.0 * 1e6;
const BLOCKS: usize = 200_000;

fn run(name: &str, length_ms: f32, vary: bool) {
    let mut c = EchoControls::default();
    c.positions[2] = ECHO_PARAMS[2].to_normalised(length_ms);
    let mut echo = Echo::new(48_000.0, vec![0.0; ECHO_BUFFER_SAMPLES], &c);
    let mut block = [[0.0f32; 2]; BLOCK];
    let start = Instant::now();
    for b in 0..BLOCKS {
        for (n, frame) in block.iter_mut().enumerate() {
            *frame = [((b * BLOCK + n) % 218) as f32 / 218.0 - 0.5; 2];
        }
        if vary {
            c.positions[2] = (b % 1000) as f32 / 1000.0;
            echo.set_params(&c);
        }
        echo.process_block(&mut block);
        black_box(&block);
    }
    let us = start.elapsed().as_secs_f64() * 1e6 / BLOCKS as f64;
    println!(
        "{name}: {us:.2} us per block, {:.1} % of the {BLOCK_US:.0} us block",
        100.0 * us / BLOCK_US
    );
}

fn main() {
    run("100 ms, no octaves", 100.0, false);
    run("1600 ms, octaves", 1600.0, false);
    run("moving length", 500.0, true);
}
