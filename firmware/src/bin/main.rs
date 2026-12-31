#![no_std]
#![no_main]

include!(concat!(env!("OUT_DIR"), "/asp_pro.inc")); // cfg provenance note, see build.rs

#[cfg(feature = "drone")]
use core::mem::MaybeUninit;

#[cfg(all(feature = "resonator", feature = "drone"))]
compile_error!("`resonator` and `drone` each choose the effect `main` runs: enable one of them");

#[cfg(feature = "resonator")]
use core::sync::atomic::{AtomicU32, Ordering};

use asperitas_firmware::audio::{self, BLOCK_LENGTH, SAMPLE_RATE_HZ};
#[cfg(not(feature = "drone"))]
use asperitas_firmware::audio::{decode_block, encode_block, AudioProcessor};
#[cfg(feature = "resonator")]
use asperitas_firmware::controls::LED_TICKS;
use asperitas_firmware::controls::{ControlState, POLL_INTERVAL_MS};
#[cfg(all(feature = "display", any(feature = "resonator", feature = "drone")))]
use asperitas_firmware::display;
#[cfg(feature = "drone")]
use asperitas_firmware::drone;
use asperitas_firmware::host_control;
use asperitas_firmware::load;
#[cfg(feature = "resonator")]
use asperitas_firmware::{flash::AsyncFlash, preset};

#[cfg(not(any(feature = "resonator", feature = "drone")))]
use asperitas_dsp::asperitas::{Asperitas, Controls};
#[cfg(not(feature = "drone"))]
use asperitas_dsp::processor::Frame;
#[cfg(not(any(feature = "resonator", feature = "drone")))]
use asperitas_dsp::processor::Processor;
#[cfg(feature = "resonator")]
use asperitas_dsp::{ResonatorControls, TrackedResonator};
use asperitas_logging::info;
#[cfg(any(feature = "resonator", feature = "drone"))]
use asperitas_pod::encoder::ControlSurface;
use asperitas_pod::knob::Knobs;
#[cfg(any(feature = "resonator", feature = "drone"))]
use asperitas_pod::led::Led2;
#[cfg(feature = "resonator")]
use asperitas_pod::load::LoadMeter;
#[cfg(feature = "resonator")]
use asperitas_pod::preset_gesture::{PresetOutcome, PresetRequest};
#[cfg(feature = "resonator")]
use asperitas_pod::resonator_surface::{
    led2 as led2_colour, led2_shown, led_root_indicator, ResonatorSurface, Rgb,
};
use asperitas_pod::ticker_guard::should_reset;
#[cfg(any(feature = "resonator", feature = "drone"))]
use daisy_embassy::hal::dma;
#[cfg(any(feature = "resonator", feature = "drone"))]
use daisy_embassy::hal::interrupt;
#[cfg(any(feature = "resonator", feature = "drone"))]
use daisy_embassy::hal::interrupt::InterruptExt;
use daisy_embassy::hal::interrupt::Priority;
#[cfg(feature = "resonator")]
use daisy_embassy::hal::qspi;
#[cfg(feature = "drone")]
use daisy_embassy::hal::usart;
use daisy_embassy::hal::{bind_interrupts, peripherals, usb};
use daisy_embassy::{hal, new_daisy_board, DaisyBoard};
use embassy_executor::raw::Executor;
#[cfg(any(feature = "resonator", feature = "drone"))]
use embassy_executor::InterruptExecutor;
use static_cell::StaticCell;

use asperitas_firmware as _;

bind_interrupts!(pub struct UsbIrqs {
    OTG_FS => usb::InterruptHandler<peripherals::USB_OTG_FS>;
});

// The vectors of the drone's MIDI input.
#[cfg(feature = "drone")]
bind_interrupts!(pub struct MidiIrqs {
    USART1 => usart::InterruptHandler<peripherals::USART1>;
    DMA2_STREAM1 => dma::InterruptHandler<peripherals::DMA2_CH1>;
});

/// Where the DMA puts the MIDI bytes until the task reads them: about 80 ms of a full line. In D2
/// SRAM with the SAI buffers, which the data cache leaves alone (see `caches`). Nothing zeroes that
/// section at boot.
#[cfg(feature = "drone")]
#[link_section = ".sram1_bss"]
static mut MIDI_DMA: MaybeUninit<[u8; 256]> = MaybeUninit::uninit();

// The QSPI flash's two vectors, for the presets.
#[cfg(feature = "resonator")]
bind_interrupts!(pub struct FlashIrqs {
    QUADSPI => qspi::InterruptHandler<peripherals::QUADSPI>;
    MDMA => dma::InterruptHandler<peripherals::MDMA_CH0>;
});

/// The two knobs, as the knob task last read them.
static KNOB_STATE: ControlState<2> = ControlState::new();

/// The resonator's control positions: root, structure, damping, spread, preset, then the modulation
/// and root-source keys. The control task writes all of them from the Pod surface, and host
/// overrides are merged over them in the callback.
#[cfg(feature = "resonator")]
static CONTROL_STATE: ControlState<{ asperitas_dsp::RESONATOR_KNOB_COUNT }> = ControlState::new();

/// Peak of the last audio block's input, linear, for LED 2. A single value the callback
/// overwrites each block and the control task samples.
#[cfg(feature = "resonator")]
static INPUT_PEAK: AtomicU32 = AtomicU32::new(0);

/// The effect's follower level, walk value and effective root in hertz as of the last audio block,
/// each an `f32` bit pattern, for the LEDs. The callback overwrites them each block and the control
/// task samples them.
#[cfg(feature = "resonator")]
static FOLLOWER_LEVEL: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "resonator")]
static WALK_VALUE: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "resonator")]
static EFFECTIVE_ROOT_HZ: AtomicU32 = AtomicU32::new(0);

/// The audio callback's state: the shared knob readings and the effect they drive.
#[cfg(not(any(feature = "resonator", feature = "drone")))]
struct KnobChain {
    knob_state: &'static ControlState<2>,
    effect: Asperitas,
}

#[cfg(not(any(feature = "resonator", feature = "drone")))]
impl AudioProcessor for KnobChain {
    fn process(&mut self, input: &[u32], output: &mut [u32]) {
        let knobs = host_control::merge(self.knob_state.read());

        // Controls are applied once per block; the effect smooths the change.
        self.effect.set_controls(&Controls { knobs });

        let mut frames = [Frame::default(); BLOCK_LENGTH];
        decode_block(input, &mut frames);
        self.effect.process_block(&mut frames);
        encode_block(&frames, output);
    }
}

/// The audio callback's state when `main` runs the resonator: the shared control positions and
/// the effect they drive.
///
/// Per block the callback reads the control atomics, merges host overrides (one critical section
/// around a copy of the control floats), latches the controls, runs the tracker, root follow and
/// modulated resonator over the block, and stores the input's peak, the follower and walk values and
/// the effective root for the LEDs. It allocates nothing and holds no lock across the block.
#[cfg(feature = "resonator")]
struct ResonatorChain {
    state: &'static ControlState<{ asperitas_dsp::RESONATOR_KNOB_COUNT }>,
    effect: TrackedResonator,
}

#[cfg(feature = "resonator")]
impl AudioProcessor for ResonatorChain {
    fn process(&mut self, input: &[u32], output: &mut [u32]) {
        let positions = host_control::merge(self.state.read());

        // Controls are applied once per block; the effect smooths the change.
        self.effect.set_controls(&ResonatorControls { positions });

        let mut frames = [Frame::default(); BLOCK_LENGTH];
        decode_block(input, &mut frames);
        let peak = frames
            .iter()
            .fold(0.0f32, |m, f| m.max(f[0].abs()).max(f[1].abs()));
        INPUT_PEAK.store(peak.to_bits(), Ordering::Relaxed);
        self.effect.process_block(&mut frames);
        let trace = self.effect.trace();
        FOLLOWER_LEVEL.store(trace.follower.to_bits(), Ordering::Relaxed);
        WALK_VALUE.store(trace.walk.to_bits(), Ordering::Relaxed);
        EFFECTIVE_ROOT_HZ.store(trace.effective_root_hz.to_bits(), Ordering::Relaxed);
        encode_block(&frames, output);
    }
}

// The tracked resonator takes at most one effect block per call, and the callback hands it whole
// audio blocks.
#[cfg(feature = "resonator")]
const _: () = assert!(BLOCK_LENGTH == asperitas_dsp::asperitas::BLOCK_FRAMES);

asperitas_firmware::audio_sai1_vector!();

/// Executor that owns the control task of the resonator and drone builds, at a priority between
/// thread mode and the interrupts it waits on. Work in thread mode therefore cannot delay the 1 kHz
/// poll, and the poll cannot delay audio.
#[cfg(any(feature = "resonator", feature = "drone"))]
static CONTROL_EXECUTOR: InterruptExecutor = InterruptExecutor::new();

/// Polls [`CONTROL_EXECUTOR`]. The single-wire protocol peripheral is unused, so its vector is only
/// ever pended by software, when a task on that executor wakes.
#[cfg(any(feature = "resonator", feature = "drone"))]
#[interrupt]
unsafe fn SWPMI1() {
    // Safety: this is the vector the executor is started on, and `start` is what unmasks it.
    unsafe { CONTROL_EXECUTOR.on_interrupt() }
}

#[cfg(not(any(feature = "resonator", feature = "drone")))]
static CHAIN: StaticCell<KnobChain> = StaticCell::new();
#[cfg(feature = "resonator")]
static CHAIN: StaticCell<ResonatorChain> = StaticCell::new();

/// Async task that reads the knobs at ~1 kHz and publishes them.
///
/// A read spans most of the period while the ADC and DMA convert, so it has a task of its own and
/// no other poll waits for it. Uses `Ticker` for fixed-period scheduling so ADC read duration does
/// not accumulate drift into the poll interval.
/// Bounded catch-up: if the executor stalls, the ticker is reset
/// on overrun rather than replaying missed ticks back-to-back.
#[embassy_executor::task]
async fn knob_poll_task(knob_state: &'static ControlState<2>, mut knobs: Knobs) {
    let mut ticker =
        embassy_time::Ticker::every(embassy_time::Duration::from_millis(POLL_INTERVAL_MS));
    let mut last_tick = embassy_time::Instant::now();

    loop {
        let (k1, k2) = knobs.read().await;
        knob_state.write([k1, k2]);

        // Bound catch-up bursts: if the executor stalled longer than twice the
        // poll period, reset the ticker to discard its backlog instead of
        // letting next() fire all missed ticks back-to-back. Always await the
        // (possibly just-reset) ticker afterward so the loop cannot spin
        // through an extra zero-wait iteration.
        let now = embassy_time::Instant::now();
        if should_reset(
            now,
            last_tick,
            embassy_time::Duration::from_millis(POLL_INTERVAL_MS),
        ) {
            ticker.reset();
        }
        ticker.next().await;
        last_tick = now;
    }
}

/// Control task for the resonator build: polls the encoder and buttons at ~1 kHz, takes the knobs
/// from [`knob_poll_task`], applies
/// the events to the Pod mapping, publishes the control positions for the audio callback, and
/// drives both LEDs: LED 1 shows the root colour (the effective root while tracked) with the
/// fine-tune and tracked markers, LED 2 shows modulation activity while the preset modulates and the
/// input level otherwise, or the load alarm while thread mode is close to starving. With the display it also signals what the screen shows, at the LED refresh
/// rate.
///
/// It is also the one owner of the flash, and carries out the preset saves and recalls the surface
/// asks for. Both are awaited in the loop, so the controls and LEDs are not polled for the tens of
/// milliseconds a sector erase takes; the audio callback is not delayed, and the ticker catch-up
/// bound below absorbs the missed polls. While a preset gesture has something to show, LED 2 shows
/// that instead.
///
/// Same ticker and catch-up bound as `knob_poll_task`; `ControlSurface::poll` needs the 1 kHz
/// cadence so it sees at most one quadrature transition per call. It runs on [`CONTROL_EXECUTOR`]
/// to keep that cadence whatever thread mode is doing, so it preempts thread mode at any
/// point: data shared with thread mode needs an atomic or a critical section.
#[cfg(feature = "resonator")]
#[embassy_executor::task]
async fn resonator_control_task(
    state: &'static ControlState<{ asperitas_dsp::RESONATOR_KNOB_COUNT }>,
    knob_state: &'static ControlState<2>,
    mut controls: ControlSurface,
    mut led2: Led2,
    mut flash: AsyncFlash,
    block_period_cycles: u32,
) {
    let mut surface = ResonatorSurface::default();
    let mut ticker =
        embassy_time::Ticker::every(embassy_time::Duration::from_millis(POLL_INTERVAL_MS));
    let mut last_tick = embassy_time::Instant::now();
    let mut tick: u32 = 0;
    let mut refreshes: u32 = 0;
    let mut peak = 0.0f32;
    let mut last_led2: Option<Rgb> = None;
    let mut last_led1: Option<Rgb> = None;
    // Here rather than in thread mode, so the figures and the alarm keep up when that starves.
    let mut meter = LoadMeter::default();

    loop {
        let [k1, k2] = knob_state.read();
        controls.poll(|event| surface.apply_event(event));
        state.write(surface.positions([k1, k2]));
        if let Some(request) = surface.tick() {
            let outcome = run_preset(request, &mut surface, &mut flash, [k1, k2]).await;
            surface.preset_report(outcome);
            state.write(surface.positions([k1, k2]));
        }

        // The callback overwrites the peak every 0.67 ms; keep the largest seen over the window.
        let sample = f32::from_bits(INPUT_PEAK.load(Ordering::Relaxed));
        if sample > peak {
            peak = sample;
        }
        tick += 1;
        if tick >= LED_TICKS {
            tick = 0;
            refreshes = refreshes.wrapping_add(1);

            let follower = f32::from_bits(FOLLOWER_LEVEL.load(Ordering::Relaxed));
            let walk = f32::from_bits(WALK_VALUE.load(Ordering::Relaxed));
            let load = meter.update(
                embassy_time::Instant::now(),
                load::IDLE_TICKS.load(Ordering::Relaxed),
                load::LAST_BLOCK_CYCLES.load(Ordering::Relaxed),
                load::WORST_BLOCK_CYCLES.swap(0, Ordering::Relaxed),
                block_period_cycles,
                audio::AUDIO_EXIT.load(Ordering::Relaxed) != 0,
            );
            let level = led2_shown(
                surface.preset_led(),
                load.low(),
                led2_colour(surface.modulating(), peak, follower, walk),
            );
            #[cfg(feature = "display")]
            {
                let positions = host_control::merge(surface.positions([k1, k2]));
                display::SNAPSHOT.signal(asperitas_ui::UiSnapshot::new(
                    &surface,
                    &ResonatorControls { positions },
                    [k1, k2],
                    asperitas_ui::Meters {
                        effective_root_hz: f32::from_bits(
                            EFFECTIVE_ROOT_HZ.load(Ordering::Relaxed),
                        ),
                        input_peak: peak,
                        follower_level: follower,
                        load: Some(load),
                    },
                ));
            }
            peak = 0.0;
            if last_led2 != Some(level) {
                led2.set_channels(level.r, level.g, level.b);
                last_led2 = Some(level);
            }

            let tracked = surface.tracked();
            let root_hz = if tracked {
                f32::from_bits(EFFECTIVE_ROOT_HZ.load(Ordering::Relaxed))
            } else {
                surface.root_hz()
            };
            let shown = led_root_indicator(root_hz, surface.fine(), tracked, refreshes);
            if last_led1 != Some(shown) {
                asperitas_logging::led::set_user_colour(shown.r, shown.g, shown.b);
                last_led1 = Some(shown);
            }
        }

        let now = embassy_time::Instant::now();
        if should_reset(
            now,
            last_tick,
            embassy_time::Duration::from_millis(POLL_INTERVAL_MS),
        ) {
            ticker.reset();
        }
        ticker.next().await;
        last_tick = now;
    }
}

/// Carry out one preset request against flash. A save stores what is heard: the surface's positions
/// with any host override merged in. A failed recall leaves the controls as they are.
#[cfg(feature = "resonator")]
async fn run_preset(
    request: PresetRequest,
    surface: &mut ResonatorSurface,
    flash: &mut AsyncFlash,
    knobs: [f32; 2],
) -> PresetOutcome {
    match request {
        PresetRequest::Recall(slot) => match preset::load(flash, slot).await {
            Ok(controls) => {
                surface.recall(&controls);
                info!("Preset slot {} recalled", slot + 1);
                PresetOutcome::Recalled
            }
            Err(_) => {
                info!("Preset slot {} recall failed", slot + 1);
                PresetOutcome::Failed
            }
        },
        PresetRequest::Save(slot) => {
            let positions = host_control::merge(surface.positions(knobs));
            match preset::save(flash, slot, &ResonatorControls { positions }).await {
                Ok(_) => {
                    info!("Preset slot {} saved", slot + 1);
                    PresetOutcome::Saved
                }
                Err(error) => {
                    match error {
                        preset::SaveError::Timeout => {
                            info!("Preset slot {} save failed: flash timeout", slot + 1)
                        }
                        _ => info!("Preset slot {} save failed", slot + 1),
                    }
                    PresetOutcome::Failed
                }
            }
        }
    }
}

/// The thread-mode executor. It is run by [`load::run`], which times its sleep, rather than by
/// `#[embassy_executor::main]`.
static THREAD_EXECUTOR: StaticCell<Executor> = StaticCell::new();

#[cortex_m_rt::entry]
fn main() -> ! {
    let executor = THREAD_EXECUTOR.init(Executor::new(load::THREAD_PENDER));
    let spawner = executor.spawner();
    spawner.spawn(app(spawner).expect("failed to spawn the app task"));
    load::run(executor)
}

#[embassy_executor::task]
async fn app(spawner: embassy_executor::Spawner) {
    // Before anything else can touch RCC_RSR: CTL RSN reports what this read.
    host_control::capture_reset_reason();

    let config = daisy_embassy::default_rcc();
    let p = hal::init(config);
    // The audio block period on the cycle counter, from the clock tree's figure.
    #[cfg(any(feature = "resonator", feature = "drone"))]
    let block_period_cycles = hal::rcc::clocks(&p.RCC).sys.to_hertz().map_or(0, |hz| {
        (u64::from(hz.0) * BLOCK_LENGTH as u64 / u64::from(SAMPLE_RATE_HZ)) as u32
    });
    // `None` only if something in `hal::init` had claimed them, and then the caches stay off and
    // the callback is not timed.
    let mut core_peripherals = cortex_m::Peripherals::take();
    if let Some(cp) = core_peripherals.as_mut() {
        asperitas_firmware::caches::enable(&mut cp.MPU, &mut cp.SCB, &mut cp.CPUID);
        load::start_cycle_counter(cp);
    }
    // The flash's DMA channel, taken before the macro, which moves what it uses out of `p`.
    #[cfg(feature = "resonator")]
    let flash_dma = p.MDMA_CH0;
    #[cfg(all(feature = "display", any(feature = "resonator", feature = "drone")))]
    let display_spi = p.SPI1;
    #[cfg(feature = "drone")]
    let midi_uart = p.USART1;
    let board: DaisyBoard<'_> = new_daisy_board!(p);

    // Discard USB peripherals — `asperitas_logging::init` steals them directly via Peri::steal().
    // This field must never be read; using it would create a second Peri handle
    // for the same physical peripheral, defeating Peri's exclusivity guarantee.
    let _ = board.usb_peripherals;

    // Discard knob pins — knob_poll_task steals ADC1/PC4/PC0 directly via
    // Peri::steal(). These fields must not be read; keeping them alive would
    // create duplicate Peri handles for the same physical pins, defeating
    // Peri's exclusivity guarantee. Same invariant as `board.usb_peripherals` above.
    let _ = (
        board.pins.d21, // knob1 / PC4
        board.pins.d15, // knob2 / PC0
    );
    // The resonator and drone builds also own the encoder, its click, both buttons and LED 2, stolen
    // below under the same rule.
    #[cfg(any(feature = "resonator", feature = "drone"))]
    let _ = (
        board.pins.d26, // enc_a / PD11
        board.pins.d25, // enc_b / PA0
        board.pins.d13, // click / PB6
        board.pins.d27, // button1 / PG9
        board.pins.d28, // button2 / PA2
        board.pins.d17, // led2 red / PB1
        board.pins.d24, // led2 green / PA1
        board.pins.d23, // led2 blue / PA4
    );

    // Init RGB LED — single owner for boot stages + panic handler.
    asperitas_logging::led::init(board.pins.d20, board.pins.d19, board.pins.d18);

    // Bring up logging. Records logged before this call are discarded.
    let console = asperitas_logging::init(UsbIrqs);
    info!("Booting...");
    // Host control (VER/RSN/RST/SET/REL). Must precede `console.run()` below, which reads the
    // inbound enable flag once when it starts.
    host_control::spawn(&spawner);

    // Seed the shared knob state with the effect's defaults so the audio callback never sees
    // zeros before the first poll.
    let knob_state = &KNOB_STATE;
    #[cfg(not(any(feature = "resonator", feature = "drone")))]
    knob_state.write(Controls::default().knobs);
    #[cfg(feature = "resonator")]
    let control_state = &CONTROL_STATE;
    #[cfg(feature = "resonator")]
    control_state.write(ResonatorSurface::default().positions([
        ResonatorControls::default().positions[1],
        ResonatorControls::default().positions[2],
    ]));

    // Bring the knob ADC up here, before the audio interface starts. `Knobs::new` enables and
    // calibrates the ADC with blocking waits of a millisecond or more; run inside the knob task
    // it stalls the executor right after the SAI starts, longer than the DMA ring holds, and the
    // first `read` reports `Overrun` (AUDIO_EXIT == 3), which ends `main` before a single block
    // is processed.
    //
    // The Pod's knobs are wired to Seed GPIO breakout pins that `board.pins` also names
    // (d21 == PC4, d15 == PC0). The tuple above discards them unread, so these steals are the
    // only live Peri handles per physical pin.
    let knobs = {
        let adc1 = unsafe { hal::peripherals::ADC1::steal() };
        let knob1 = unsafe { hal::peripherals::PC4::steal() };
        let knob2 = unsafe { hal::peripherals::PC0::steal() };
        let dma = unsafe { hal::peripherals::DMA2_CH0::steal() };
        Knobs::new(adc1, knob1, knob2, dma, Priority::P7)
    };
    // The control task takes the knobs' positions on its first poll, so read them once before it
    // starts.
    #[cfg(any(feature = "resonator", feature = "drone"))]
    let knobs = {
        let mut knobs = knobs;
        let (k1, k2) = knobs.read().await;
        knob_state.write([k1, k2]);
        knobs
    };

    // The rest of the Pod's control surface, for the resonator and drone builds. The matching
    // `board.pins` fields were discarded above, so these are the only live handles.
    #[cfg(any(feature = "resonator", feature = "drone"))]
    let (surface, led2) = {
        let enc_a = unsafe { hal::peripherals::PD11::steal() };
        let enc_b = unsafe { hal::peripherals::PA0::steal() };
        let click = unsafe { hal::peripherals::PB6::steal() };
        let button1 = unsafe { hal::peripherals::PG9::steal() };
        let button2 = unsafe { hal::peripherals::PA2::steal() };
        let red = unsafe { hal::peripherals::PB1::steal() };
        let green = unsafe { hal::peripherals::PA1::steal() };
        let blue = unsafe { hal::peripherals::PA4::steal() };
        (
            ControlSurface::new(enc_a, enc_b, click, button1, button2),
            Led2::new(red, green, blue),
        )
    };

    // The QSPI flash for the presets, with its vectors below the audio executor. Built before audio
    // starts because the build resets the chip with a blocking status wait.
    #[cfg(feature = "resonator")]
    let flash = {
        let flash = AsyncFlash::build(board.flash, flash_dma, FlashIrqs);
        interrupt::QUADSPI.set_priority(Priority::P7);
        interrupt::MDMA.set_priority(Priority::P7);
        flash
    };

    // The effect runs at the device's 48 kHz sample rate.
    #[cfg(not(any(feature = "resonator", feature = "drone")))]
    let chain = CHAIN.init(KnobChain {
        knob_state,
        effect: Asperitas::new(SAMPLE_RATE_HZ as f32, &Controls::default()),
    });
    #[cfg(feature = "resonator")]
    let chain = CHAIN.init(ResonatorChain {
        state: control_state,
        effect: TrackedResonator::new(
            SAMPLE_RATE_HZ as f32,
            &ResonatorSurface::default().controls([
                ResonatorControls::default().positions[1],
                ResonatorControls::default().positions[2],
            ]),
        ),
    });

    // The drone's echo and reverb live in SDRAM, which `sdram` keeps up for as long as this task,
    // which never returns. No DMA of this image touches it, so it can be cached.
    #[cfg(all(feature = "drone", not(feature = "log-defmt")))]
    let mut sdram = {
        let Some(cp) = core_peripherals.as_mut() else {
            panic!("the core peripherals are taken, so the SDRAM cannot be set up");
        };
        let sdram = board.sdram.build(&mut cp.MPU, &mut cp.SCB);
        // After the SDRAM builder, which rewrites the MPU.
        asperitas_firmware::caches::enable(&mut cp.MPU, &mut cp.SCB, &mut cp.CPUID);
        asperitas_firmware::caches::cache_sdram(
            &mut cp.MPU,
            asperitas_firmware::caches::SDRAM_BASE,
            asperitas_firmware::caches::SDRAM_REGION_LOG2,
        );
        sdram
    };
    #[cfg(feature = "drone")]
    let (chain, analyses) = {
        #[cfg(not(feature = "log-defmt"))]
        let buffer = {
            let start = sdram.init(&mut embassy_time::Delay).cast::<f32>();
            // SAFETY: SDRAM is far larger than this, it is up, nothing else in this image uses it,
            // this is the one slice made of it, and every bit pattern is an `f32`.
            unsafe { core::slice::from_raw_parts_mut(start, drone::BUFFER_SAMPLES) }
        };
        // No echo in this image (see `drone`), so no SDRAM.
        #[cfg(feature = "log-defmt")]
        let buffer: &mut [f32] = &mut [];
        drone::init(knob_state.read(), buffer)
    };

    // Prepare the audio interface (SAI + codec init + DMA buffers)
    let interface = board
        .audio_peripherals
        .prepare_interface(Default::default())
        .await;

    // Linger on the pre-init red so it can actually be seen. Everything above
    // this point takes a few milliseconds, so without the delay red -> green
    // reads as "always green" and the two stages can't be distinguished by eye.
    #[cfg(feature = "slow-boot")]
    embassy_time::Timer::after_secs(3).await;

    // Transition LED to Running state (steady green). `audio::start` moves it to Panicked if the
    // interface then fails to start.
    asperitas_logging::led::set_global_state(asperitas_logging::led::LedState::Running);

    // Spawn the knob-polling task (~1 kHz interval).
    #[cfg(not(any(feature = "resonator", feature = "drone")))]
    spawner.spawn(knob_poll_task(knob_state, knobs).expect("failed to spawn knob task"));

    // Start the interface and the audio callback on its own interrupt executor.
    audio::start(interface, chain).await;

    // Start the resonator's control and knob tasks below audio (P6) and the flash and knob DMA
    // interrupts (P7). The callback uses the seeded defaults until then.
    #[cfg(feature = "resonator")]
    {
        interrupt::SWPMI1.set_priority(Priority::P8);
        let executor = CONTROL_EXECUTOR.start(interrupt::SWPMI1);
        executor.spawn(knob_poll_task(knob_state, knobs).expect("failed to spawn knob task"));
        executor.spawn(
            resonator_control_task(
                control_state,
                knob_state,
                surface,
                led2,
                flash,
                block_period_cycles,
            )
            .expect("failed to spawn control task"),
        );
    }

    // The drone's likewise, and its root analysis below them in thread mode.
    #[cfg(feature = "drone")]
    {
        interrupt::SWPMI1.set_priority(Priority::P8);
        let executor = CONTROL_EXECUTOR.start(interrupt::SWPMI1);
        executor.spawn(knob_poll_task(knob_state, knobs).expect("failed to spawn knob task"));
        executor.spawn(
            drone::drone_control_task(knob_state, surface, led2, block_period_cycles)
                .expect("failed to spawn control task"),
        );
        spawner.spawn(drone::analysis_task(analyses).expect("failed to spawn analysis task"));

        // The Pod's MIDI input is USART1's receive pin, D14. Its transmit pin is the encoder's
        // click, so this is receive only.
        let mut config = usart::Config::default();
        config.baudrate = 31_250;
        // An idle line is high; hold it there on a board with nothing driving the pin.
        config.rx_pull = hal::gpio::Pull::Up;
        // SAFETY: nothing else takes this stream.
        let stream = unsafe { peripherals::DMA2_CH1::steal() };
        interrupt::USART1.set_priority(Priority::P7);
        interrupt::DMA2_STREAM1.set_priority(Priority::P7);
        match usart::UartRx::new(midi_uart, board.pins.d14, stream, MidiIrqs, config) {
            Ok(rx) => {
                // SAFETY: this task runs once, so this is the only reference to the buffer.
                let buffer = &raw mut MIDI_DMA;
                let buffer = unsafe { &mut *buffer };
                let rx = rx.into_ring_buffered(buffer.write([0; 256]));
                executor.spawn(drone::midi_task(rx).expect("failed to spawn MIDI task"));
            }
            Err(_) => info!("MIDI input not started"),
        }
    }

    // Last, because its panel reset blocks thread mode for longer than the SAI ring holds.
    #[cfg(all(feature = "display", any(feature = "resonator", feature = "drone")))]
    spawner.spawn(
        display::display_task(display::Wiring {
            spi: display_spi,
            cs: board.pins.d7,
            clock: board.pins.d8,
            dc: board.pins.d9,
            data: board.pins.d10,
            reset: board.pins.d11,
        })
        .expect("failed to spawn display task"),
    );

    // Thread mode keeps what has no deadline: the console, host control, the LED blink, the display
    // and the drone's root analysis, plus the knob poll in the patch build.
    let console_fut = console.run();
    let led_fut = asperitas_logging::led::blink_task();

    // Neither returns. If one does, the audio interrupt would keep playing with nothing
    // reporting on it, so halt instead.
    embassy_futures::select::select(console_fut, led_fut).await;
    #[allow(clippy::empty_loop)]
    loop {}
}
