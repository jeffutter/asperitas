//! Cost of each part of the resonator callback on the Cortex-M7: mean and worst per 32-frame
//! block, printed on the framed console as `COST` lines. `scripts/cost-bench.sh` builds, flashes
//! and captures it.
//!
//! No SAI or codec is started, so it is safe with the loopback cable connected. Build it with
//! `LAYOUT=bootloaded`: the figures compare with the callback's only when the code runs from AXI
//! SRAM with both caches on.
//!
//! Each part is timed with DWT CYCCNT with interrupts masked, over the same synthetic signal:
//! plucked notes at 82, 110, 196, 440, 659 and 880 Hz and near-silence, changing every 0.25 s,
//! with the controls of the callback figures (follower depth 0.6, walk depth 0.5, tracked root).
//!
//! | part | what one block of it is |
//! |---|---|
//! | `tracker` | `PitchTracker::process_block` on the mono input |
//! | `modulation` | follower and walk ticks, without the route arithmetic |
//! | `retune` | `Resonator::set_params` with damping and spread moving every block |
//! | `resonator` | `Resonator::process_block`, excitation included |
//! | `excitation` | 32 `Excitation::tick_mono` |
//! | `bank` | `resonator` minus `excitation`, block by block: the voices and panning |
//! | `controls` | `TrackedResonator::set_controls`, which the callback does before processing |
//! | `total` | `TrackedResonator::process_block` |
//! | `overhead` | an empty timed section; every other figure includes it |
//!
//! `bank` is a difference, so it carries no overhead. The parts are timed apart, with warmer
//! caches than inside the chain, so their sum need not equal `total`.
//!
//! With the feature `drone` it also times what runs beside the pedal drone, at default controls and
//! with the buffers in cached SDRAM, after enough untimed blocks to fill them. The pedal is pressed and let
//! go every 2 s.
//!
//! | part | what one block of it is |
//! |---|---|
//! | `echo` | 32 `Echo::wet` |
//! | `reverb` | 32 `Reverb::wet` of the pad and echoes |
//! | `pad` | `Drone::process_block`, gate open |
//! | `room` | the three together |
#![no_std]
#![no_main]

include!(concat!(env!("OUT_DIR"), "/asp_pro.inc")); // cfg provenance note, see build.rs

use core::hint::black_box;

use asperitas_dsp::processor::{Frame, Processor};
#[cfg(feature = "drone")]
use asperitas_dsp::{
    Drone, DroneParams, Echo, EchoControls, Reverb, ReverbControls, ECHO_BUFFER_SAMPLES,
    REVERB_BUFFER_SAMPLES,
};
use asperitas_dsp::{
    EnvelopeFollower, Excitation, PitchParams, PitchTracker, RandomWalk, Resonator,
    ResonatorControls, TrackedResonator, MODULATION_WALK_SEED,
};
use asperitas_firmware::audio::{measure_time_base, BLOCK_LENGTH};
use asperitas_logging::{error, info};
use cortex_m::peripheral::DWT;
use daisy_embassy::hal::{bind_interrupts, peripherals, usb};
use daisy_embassy::{hal, new_daisy_board, DaisyBoard};
use embassy_time::Timer;

use asperitas_firmware as _;

bind_interrupts!(struct UsbIrqs {
    OTG_FS => usb::InterruptHandler<peripherals::USB_OTG_FS>;
});

const SAMPLE_RATE: f32 = 48_000.0;
/// Blocks timed per part: 4 s of audio.
const BLOCKS: u32 = 6_000;
/// Blocks per note: 0.25 s.
const NOTE_BLOCKS: u32 = 375;
/// Fundamental in Hz of each note in turn; 0 is near-silence. The tracker answers from its high
/// band only at 550 Hz and above, so the lower notes take the sliced low-band analysis.
const NOTES: [f32; 8] = [82.41, 110.0, 440.0, 880.0, 82.41, 0.0, 659.26, 196.0];

/// The test signal, one block at a time. Deterministic: every part sees the same samples.
struct Signal {
    block: u32,
    phase: f32,
    level: f32,
}

impl Signal {
    fn new() -> Self {
        Self {
            block: 0,
            phase: 0.0,
            level: 0.0,
        }
    }

    /// The next block and the frequency of its note (0 in near-silence).
    fn next(&mut self) -> ([f32; BLOCK_LENGTH], f32) {
        let hz = NOTES[(self.block / NOTE_BLOCKS) as usize % NOTES.len()];
        if self.block.is_multiple_of(NOTE_BLOCKS) {
            self.level = if hz > 0.0 { 0.5 } else { 1e-5 };
        }
        self.block += 1;
        let out = core::array::from_fn(|_| {
            let step = if hz > 0.0 { hz } else { 1_000.0 };
            self.phase += step / SAMPLE_RATE;
            if self.phase >= 1.0 {
                self.phase -= 1.0;
            }
            // A pluck: three harmonics, about 12 dB of decay over the note.
            self.level *= 0.999_885;
            let w = core::f32::consts::TAU * self.phase;
            self.level * (libm::sinf(w) + 0.5 * libm::sinf(2.0 * w) + 0.25 * libm::sinf(3.0 * w))
                / 1.75
        });
        (out, hz)
    }
}

#[derive(Clone, Copy)]
struct Stats {
    name: &'static str,
    blocks: u32,
    sum: u64,
    max: u32,
}

impl Stats {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            blocks: 0,
            sum: 0,
            max: 0,
        }
    }

    fn add(&mut self, cycles: u32) {
        self.blocks += 1;
        self.sum += u64::from(cycles);
        self.max = self.max.max(cycles);
    }
}

/// Cycles `section` takes with interrupts masked. Clears `counting` on a zero reading, which a
/// running counter cannot give.
fn timed(counting: &mut bool, section: impl FnOnce()) -> u32 {
    let cycles = cortex_m::interrupt::free(|_| {
        let start = DWT::cycle_count();
        section();
        DWT::cycle_count().wrapping_sub(start)
    });
    *counting &= cycles != 0;
    cycles
}

/// Time every part. `None` if the cycle counter stopped.
fn measure(controls: &ResonatorControls) -> Option<[Stats; 9]> {
    let mut tracker_stats = Stats::new("tracker");
    let mut modulation_stats = Stats::new("modulation");
    let mut retune_stats = Stats::new("retune");
    let mut resonator_stats = Stats::new("resonator");
    let mut excitation_stats = Stats::new("excitation");
    let mut bank_stats = Stats::new("bank");
    let mut controls_stats = Stats::new("controls");
    let mut total_stats = Stats::new("total");
    let mut overhead_stats = Stats::new("overhead");
    let mut counting = true;

    let modulation = controls.modulation_params();

    let mut tracker = PitchTracker::new(SAMPLE_RATE, &PitchParams::default());
    let mut signal = Signal::new();
    for _ in 0..BLOCKS {
        let (mono, _) = signal.next();
        tracker_stats.add(timed(&mut counting, || {
            tracker.process_block(black_box(&mono));
            black_box((tracker.estimate_hz(), tracker.confidence()));
        }));
    }

    let mut follower = EnvelopeFollower::new(SAMPLE_RATE, &modulation.follower);
    let mut walk = RandomWalk::new(SAMPLE_RATE, MODULATION_WALK_SEED, &modulation.walk);
    let mut signal = Signal::new();
    for _ in 0..BLOCKS {
        let (mono, _) = signal.next();
        modulation_stats.add(timed(&mut counting, || {
            for &x in black_box(&mono) {
                black_box(follower.tick(x));
                black_box(walk.tick());
            }
        }));
    }

    // The bank and a second excitation stage side by side, on the same parameters and input.
    let mut params = modulation.base.clone();
    let mut resonator = Resonator::new(SAMPLE_RATE, &params);
    let mut excitation = Excitation::new(SAMPLE_RATE, &params.excitation);
    let mut signal = Signal::new();
    for block in 0..BLOCKS {
        let (mono, hz) = signal.next();
        // What modulation and tracking do: damping and spread move every block, the root
        // changes with the note.
        let sweep = (block % 256) as f32 / 256.0;
        params.damping = 0.5 - 0.3 * sweep;
        params.spread = 0.75 + 0.25 * sweep;
        if hz > 0.0 {
            params.root_hz = hz;
        }
        retune_stats.add(timed(&mut counting, || {
            resonator.set_params(black_box(&params));
        }));
        let mut frames: [Frame; BLOCK_LENGTH] = mono.map(|x| [x, x]);
        let whole = timed(&mut counting, || {
            resonator.process_block(black_box(&mut frames));
        });
        black_box(&frames);
        let stage = timed(&mut counting, || {
            for &x in black_box(&mono) {
                black_box(excitation.tick_mono(x));
            }
        });
        resonator_stats.add(whole);
        excitation_stats.add(stage);
        bank_stats.add(whole.saturating_sub(stage));
    }

    let mut chain = TrackedResonator::new(SAMPLE_RATE, controls);
    let mut signal = Signal::new();
    for _ in 0..BLOCKS {
        let (mono, _) = signal.next();
        let mut frames: [Frame; BLOCK_LENGTH] = mono.map(|x| [x, x]);
        controls_stats.add(timed(&mut counting, || {
            chain.set_controls(black_box(controls));
        }));
        total_stats.add(timed(&mut counting, || {
            chain.process_block(black_box(&mut frames));
        }));
        black_box(&frames);
    }

    for _ in 0..BLOCKS {
        overhead_stats.add(timed(&mut counting, || {}));
    }

    counting.then_some([
        tracker_stats,
        modulation_stats,
        retune_stats,
        resonator_stats,
        excitation_stats,
        bank_stats,
        controls_stats,
        total_stats,
        overhead_stats,
    ])
}

/// Blocks run before timing: long enough to fill both of the echo's lines.
#[cfg(feature = "drone")]
const WARM_BLOCKS: u32 = 9_000;
/// Blocks between a press and a release of the echo's pedal.
#[cfg(feature = "drone")]
const PEDAL_BLOCKS: u32 = 3_000;

/// Time the echo, reverb and pad on buffers of `ECHO_BUFFER_SAMPLES + REVERB_BUFFER_SAMPLES`.
/// `None` if the cycle counter stopped.
#[cfg(feature = "drone")]
fn measure_drone(buffer: &mut [f32]) -> Option<[Stats; 4]> {
    let mut echo_stats = Stats::new("echo");
    let mut reverb_stats = Stats::new("reverb");
    let mut pad_stats = Stats::new("pad");
    let mut room_stats = Stats::new("room");
    let mut counting = true;

    let (lines, plate) = buffer.split_at_mut(ECHO_BUFFER_SAMPLES);
    let mut echo = Echo::new(SAMPLE_RATE, lines, &EchoControls::default());
    let mut reverb = Reverb::new(SAMPLE_RATE, plate, &ReverbControls::default());
    let mut pad = Drone::new(
        SAMPLE_RATE,
        &DroneParams {
            gate: true,
            ..DroneParams::default()
        },
    );
    let mut signal = Signal::new();
    for block in 0..WARM_BLOCKS + BLOCKS {
        let (mono, _) = signal.next();
        if block % PEDAL_BLOCKS == 0 {
            echo.set_held((block / PEDAL_BLOCKS).is_multiple_of(2));
        }
        let mut frames: [Frame; BLOCK_LENGTH] = mono.map(|x| [x, x]);
        let mut wet: [Frame; BLOCK_LENGTH] = [[0.0; 2]; BLOCK_LENGTH];
        let pad_cycles = timed(&mut counting, || {
            pad.process_block(black_box(&mut frames));
        });
        let echo_cycles = timed(&mut counting, || {
            for (out, &x) in wet.iter_mut().zip(black_box(&mono)) {
                *out = echo.wet([x, x]);
            }
        });
        let reverb_cycles = timed(&mut counting, || {
            for (frame, echoes) in frames.iter().zip(black_box(&wet)) {
                black_box(reverb.wet([frame[0] + echoes[0], frame[1] + echoes[1]]));
            }
        });
        if block >= WARM_BLOCKS {
            pad_stats.add(pad_cycles);
            echo_stats.add(echo_cycles);
            reverb_stats.add(reverb_cycles);
            room_stats.add(pad_cycles + echo_cycles + reverb_cycles);
        }
    }

    counting.then_some([echo_stats, reverb_stats, pad_stats, room_stats])
}

/// Print the results every two seconds, so a host that attaches late still gets them.
async fn report<const N: usize>(
    results: Option<[Stats; 9]>,
    drone: [Stats; N],
    cycles_per_us: u32,
) {
    let ns = |cycles: u64| cycles * 1_000 / u64::from(cycles_per_us);
    loop {
        match &results {
            Some(parts) => {
                for p in parts.iter().chain(&drone) {
                    info!(
                        "COST part={} blocks={} mean_ns={} worst_ns={}",
                        p.name,
                        p.blocks,
                        ns(p.sum / u64::from(p.blocks)),
                        ns(u64::from(p.max))
                    );
                    // Let the console drain: the lines together are a good part of its ring.
                    Timer::after_millis(20).await;
                }
            }
            None => error!("costbench: cycle counter stopped during the run; no figures"),
        }
        Timer::after_secs(2).await;
    }
}

#[embassy_executor::main]
async fn main(_spawner: embassy_executor::Spawner) {
    let core_peripherals = cortex_m::Peripherals::take();
    let config = daisy_embassy::default_rcc();
    let p = hal::init(config);
    let declared_hz = hal::rcc::clocks(&p.RCC).sys.to_hertz().map(|hz| hz.0);
    let board: DaisyBoard<'_> = new_daisy_board!(p);
    // `asperitas_logging::init` steals the USB peripherals itself.
    let _ = board.usb_peripherals;
    asperitas_logging::led::init(board.pins.d20, board.pins.d19, board.pins.d18);
    let console = asperitas_logging::init(UsbIrqs);
    info!("costbench booting");

    let bench = async {
        let Some(mut cp) = core_peripherals else {
            error!("costbench: core peripherals already claimed");
            return;
        };
        #[cfg(feature = "drone")]
        let mut sdram = board.sdram.build(&mut cp.MPU, &mut cp.SCB);
        // After the SDRAM builder, which rewrites the MPU.
        asperitas_firmware::caches::enable(&mut cp.MPU, &mut cp.SCB, &mut cp.CPUID);
        #[cfg(feature = "drone")]
        let sdram_start = sdram.init(&mut embassy_time::Delay).cast::<f32>();
        // Nothing here gives the SDRAM to a DMA.
        #[cfg(feature = "drone")]
        asperitas_firmware::caches::cache_sdram(
            &mut cp.MPU,
            asperitas_firmware::caches::SDRAM_BASE,
            asperitas_firmware::caches::SDRAM_REGION_LOG2,
        );
        let Some(time_base) = measure_time_base(&mut cp, declared_hz).await else {
            return;
        };
        let Ok(controls) = ResonatorControls::from_values(&[
            ("follower_depth", 0.6),
            ("walk_depth", 0.5),
            ("root_source", 2.0),
        ]) else {
            error!("costbench: controls refused");
            return;
        };
        asperitas_logging::led::set_global_state(asperitas_logging::led::LedState::Running);
        // Let the console enumerate first: the measurement below never yields.
        Timer::after_millis(1_000).await;
        let results = measure(&controls);
        #[cfg(feature = "drone")]
        let drone = {
            // SAFETY: SDRAM is far larger than this, it is up, nothing else in this image uses it,
            // and every bit pattern is an `f32`.
            let buffer = unsafe {
                core::slice::from_raw_parts_mut(
                    sdram_start,
                    ECHO_BUFFER_SAMPLES + REVERB_BUFFER_SAMPLES,
                )
            };
            match measure_drone(buffer) {
                Some(parts) => parts,
                None => {
                    error!("costbench: cycle counter stopped during the drone parts");
                    return;
                }
            }
        };
        #[cfg(not(feature = "drone"))]
        let drone: [Stats; 0] = [];
        report(results, drone, time_base.cycles_per_us).await;
    };

    embassy_futures::join::join3(console.run(), asperitas_logging::led::blink_task(), bench).await;
}
