//! The pedal drone in `main`: the audio callback, the root analysis and the control task.
//!
//! The reverse echo runs beside the drone, and the reverb over both, on buffers the caller gives
//! [`init`] (`asperitas_dsp::DroneEcho` is the same chain in one piece). Both need the data cache to
//! fit in the block beside the drone, so an image that runs without it (see [`crate::caches`]) runs
//! the drone alone. A `log-defmt` image leaves them out altogether: it has no data cache, and they do
//! not fit its internal flash.
//!
//! The callback runs the drone but not its root analysis, which [`analysis_task`] does in thread mode:
//! see [`crate::root_analysis`].
//!
//! The callback also publishes a [`Status`] per block, from which [`drone_control_task`] drives the
//! LEDs and the display and logs each press. The mapping itself is `asperitas_pod::drone_surface`.

use core::sync::atomic::{AtomicU32, Ordering};

use asperitas_dsp::processor::{Frame, Processor};
#[cfg(not(feature = "log-defmt"))]
use asperitas_dsp::{add_echo_and_reverb, Echo, Reverb};
use asperitas_dsp::{
    CapturedRoot, DroneEchoControls, PedalDrone, PedalState, RootSource, DRONE_ECHO_KNOB_COUNT,
    ECHO_BUFFER_SAMPLES, REVERB_BUFFER_SAMPLES,
};
use asperitas_logging::info;
use asperitas_pod::drone_surface::{led1, led2 as led2_colour, DroneSurface};
use asperitas_pod::encoder::ControlSurface;
use asperitas_pod::led::Led2;
use asperitas_pod::load::LoadMeter;
use asperitas_pod::midi_pedal::MidiPedal;
use asperitas_pod::resonator_surface::Rgb;
use asperitas_pod::ticker_guard::should_reset;
use daisy_embassy::hal::usart::RingBufferedUartRx;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Ticker};
use static_cell::StaticCell;

use crate::audio::{
    self, decode_block, encode_block, AudioProcessor, BLOCK_LENGTH, SAMPLE_RATE_HZ,
};
use crate::controls::{ControlState, LED_TICKS, POLL_INTERVAL_MS};
use crate::root_analysis::{self, Analyses, CallbackEnd};
use crate::{host_control, load};

/// Samples of the buffer [`init`] takes: the echo's and then the reverb's.
pub const BUFFER_SAMPLES: usize = ECHO_BUFFER_SAMPLES + REVERB_BUFFER_SAMPLES;

/// The control positions of the drone and its echo, in `DRONE_ECHO_PARAMS` order. The control task writes them
/// from the Pod surface, and host overrides are merged over them in the callback.
static POSITIONS: ControlState<DRONE_ECHO_KNOB_COUNT> = ControlState::new();

/// Signalled in the audio interrupt, so its lock has to mask interrupts.
static STATUS: Signal<CriticalSectionRawMutex, Status> = Signal::new();
static CHAIN: StaticCell<DroneChain> = StaticCell::new();

/// What the control task needs to know of one audio block. One value, so that its parts always
/// belong together.
#[derive(Clone, Copy)]
struct Status {
    state: PedalState,
    /// The root a press would take now.
    recent: Option<CapturedRoot>,
    /// Peak of the input, linear.
    peak: f32,
    /// Presses since boot.
    press: u32,
    /// Audio blocks from the last press to its root, or until now.
    waited_blocks: u32,
}

/// The echo beside the drone and the reverb over both.
#[cfg(not(feature = "log-defmt"))]
struct Echoes {
    echo: Echo<&'static mut [f32]>,
    reverb: Reverb<&'static mut [f32]>,
    /// Whether the block has room for the two above.
    fits: bool,
}

#[cfg(not(feature = "log-defmt"))]
impl Echoes {
    fn new(buffer: &'static mut [f32], controls: &DroneEchoControls) -> Self {
        let rate = SAMPLE_RATE_HZ as f32;
        let (lines, plate) = buffer.split_at_mut(ECHO_BUFFER_SAMPLES);
        let mut echo = Echo::new(rate, lines, &controls.echo());
        echo.set_held(false);
        // A pedal that starts up has nothing to ramp down from.
        echo.reset();
        Self {
            echo,
            reverb: Reverb::new(rate, plate, &controls.reverb()),
            fits: cortex_m::peripheral::SCB::dcache_enabled(),
        }
    }

    /// Add them to `frames`, which hold what the drone made of `dry`.
    fn process(
        &mut self,
        controls: &DroneEchoControls,
        held: bool,
        dry: &[Frame; BLOCK_LENGTH],
        frames: &mut [Frame; BLOCK_LENGTH],
    ) {
        if !self.fits {
            return;
        }
        self.echo.set_params(&controls.echo());
        self.echo.set_held(held);
        self.reverb.set_params(&controls.reverb());
        for (frame, input) in frames.iter_mut().zip(dry) {
            *frame = add_echo_and_reverb(&mut self.echo, &mut self.reverb, *input, *frame);
        }
    }
}

#[cfg(feature = "log-defmt")]
struct Echoes;

#[cfg(feature = "log-defmt")]
impl Echoes {
    fn new(_: &'static mut [f32], _: &DroneEchoControls) -> Self {
        Self
    }

    fn process(
        &mut self,
        _: &DroneEchoControls,
        _: bool,
        _: &[Frame; BLOCK_LENGTH],
        _: &mut [Frame; BLOCK_LENGTH],
    ) {
    }
}

/// The audio callback's state: the shared control positions and the effect they drive.
pub struct DroneChain {
    effect: PedalDrone,
    echoes: Echoes,
    analysis: CallbackEnd,
    press: u32,
    waited_blocks: u32,
}

/// Build the callback's state, with the controls as the Pod has them at the knob readings `knobs`.
/// `buffer` holds the echoes and the reverb, [`BUFFER_SAMPLES`] long. Call once.
pub fn init(knobs: [f32; 2], buffer: &'static mut [f32]) -> (&'static mut DroneChain, Analyses) {
    let positions = DroneSurface::default().positions(knobs);
    POSITIONS.write(positions);
    let (analysis, analyses) = root_analysis::init();
    let controls = DroneEchoControls { positions };
    let chain = CHAIN.init(DroneChain {
        effect: PedalDrone::new(SAMPLE_RATE_HZ as f32, &controls.drone()),
        echoes: Echoes::new(buffer, &controls),
        analysis,
        press: 0,
        waited_blocks: 0,
    });
    (chain, analyses)
}

impl AudioProcessor for DroneChain {
    fn process(&mut self, input: &[u32], output: &mut [u32]) {
        let controls = DroneEchoControls {
            positions: host_control::merge(POSITIONS.read()),
        };
        self.effect.set_params(&controls.drone());

        let mut frames = [Frame::default(); BLOCK_LENGTH];
        decode_block(input, &mut frames);
        let peak = frames
            .iter()
            .fold(0.0f32, |m, f| m.max(f[0].abs()).max(f[1].abs()));
        let before = self.effect.state();
        let dry = frames;
        self.analysis.process(&mut self.effect, &mut frames);
        // The pedal holds the echo while it holds the drone.
        let held = self.effect.state() != PedalState::Up;
        self.echoes.process(&controls, held, &dry, &mut frames);
        encode_block(&frames, output);

        let state = self.effect.state();
        match (before, state) {
            (PedalState::Up, PedalState::Up) => {}
            (PedalState::Up, _) => {
                self.press = self.press.wrapping_add(1);
                self.waited_blocks = 0;
            }
            (PedalState::Waiting { .. }, _) => self.waited_blocks += 1,
            _ => {}
        }
        STATUS.signal(Status {
            state,
            recent: self.effect.recent_root(),
            peak,
            press: self.press,
            waited_blocks: self.waited_blocks,
        });
    }
}

/// The last the MIDI pedal did, until the control task takes it.
static MIDI_PEDAL: Signal<CriticalSectionRawMutex, bool> = Signal::new();

/// Reads the Pod's MIDI input for the sustain pedal (`asperitas_pod::midi_pedal`).
#[embassy_executor::task]
pub async fn midi_task(mut rx: RingBufferedUartRx<'static>) {
    let mut pedal = MidiPedal::default();
    let mut bytes = [0; 16];
    loop {
        match rx.read(&mut bytes).await {
            Ok(read) => {
                for &byte in &bytes[..read] {
                    if let Some(down) = pedal.receive(byte) {
                        MIDI_PEDAL.signal(down);
                    }
                }
            }
            // The next read starts the reception again.
            Err(_) => pedal.lost(),
        }
    }
}

/// The longest root analysis since the load figures were last logged, in milliseconds. Wall time, with
/// everything that preempted it.
static LONGEST_ANALYSIS_MS: AtomicU32 = AtomicU32::new(0);

/// Runs the root analyses. The only place that does, and it belongs in thread mode: audio and the
/// controls preempt it there, and only the console, the display and the LED blink wait for it.
#[embassy_executor::task]
pub async fn analysis_task(mut analyses: Analyses) {
    loop {
        let done = analyses.run_next().await;
        LONGEST_ANALYSIS_MS.fetch_max(done.took.as_millis() as u32, Ordering::Relaxed);
    }
}

/// LED refreshes between two lines of the load figures: ten seconds.
const LOAD_LOG_REFRESHES: u32 = (10_000 / (LED_TICKS as u64 * POLL_INTERVAL_MS)) as u32;

/// Log a press once it has come to something: a pad, silence, or a release before either. Taken
/// from the merged controls, so a press by a host override is logged too.
fn log_press(status: &Status) {
    let ms =
        u64::from(status.waited_blocks) * BLOCK_LENGTH as u64 * 1000 / u64::from(SAMPLE_RATE_HZ);
    match status.state {
        PedalState::Sounding(root) => {
            let tenths = (root.hz * 10.0 + 0.5) as u32;
            info!(
                "Pedal sounding: root {}.{} Hz from a {}, pad started {} ms after the press",
                tenths / 10,
                tenths % 10,
                match root.source {
                    RootSource::Note => "note",
                    RootSource::Chord => "chord",
                },
                ms
            );
        }
        PedalState::Silent => info!("Pedal silent: no recent root, decided after {} ms", ms),
        PedalState::Up => info!("Pedal released after {} ms, before a root was known", ms),
        PedalState::Waiting { .. } => {}
    }
}

/// Control task: polls the encoder and buttons at ~1 kHz, takes the knobs from `main`'s knob task,
/// publishes the control positions for the audio callback, logs each press and drives both LEDs. With the
/// display it also signals what the screen shows, at the LED refresh rate.
///
/// `ControlSurface::poll` needs the 1 kHz cadence so it sees at most one quadrature transition per
/// call, so this runs on `main`'s control executor, above thread mode. The ticker is reset after a
/// stall rather than replaying the missed ticks back to back.
#[embassy_executor::task]
pub async fn drone_control_task(
    knob_state: &'static ControlState<2>,
    mut controls: ControlSurface,
    mut led2: Led2,
    block_period_cycles: u32,
) {
    const PERIOD: Duration = Duration::from_millis(POLL_INTERVAL_MS);

    let mut surface = DroneSurface::default();
    let mut ticker = Ticker::every(PERIOD);
    let mut last_tick = Instant::now();
    let mut tick: u32 = 0;
    let mut refreshes: u32 = 0;
    let mut status = Status {
        state: PedalState::Up,
        recent: None,
        peak: 0.0,
        press: 0,
        waited_blocks: 0,
    };
    let mut logged_press = 0;
    let mut peak = 0.0f32;
    let mut last_led1: Option<Rgb> = None;
    let mut last_led2: Option<Rgb> = None;
    // Here rather than in thread mode, so the alarm keeps up when that starves.
    let mut meter = LoadMeter::default();
    let mut echo_on = true;
    let mut midi_down = false;

    loop {
        controls.poll(|event| surface.apply_event(event));
        if let Some(down) = MIDI_PEDAL.try_take() {
            if down != midi_down {
                midi_down = down;
                info!("MIDI pedal {}", if down { "down" } else { "up" });
            }
            surface.set_midi_pedal(down);
        }
        surface.tick();
        let knobs = knob_state.read();
        let positions = surface.positions(knobs);
        POSITIONS.write(positions);
        let on = DroneEchoControls { positions }.echo().is_on();
        if on != echo_on {
            echo_on = on;
            info!("Echo {}", if on { "on" } else { "off" });
        }

        if let Some(new) = STATUS.try_take() {
            status = new;
            // The callback runs every 0.67 ms; keep the largest peak seen between refreshes.
            peak = peak.max(status.peak);
            if status.press != logged_press && !matches!(status.state, PedalState::Waiting { .. }) {
                logged_press = status.press;
                log_press(&status);
            }
        }

        tick += 1;
        if tick >= LED_TICKS {
            tick = 0;
            refreshes = refreshes.wrapping_add(1);
            let load = meter.update(
                Instant::now(),
                load::IDLE_TICKS.load(Ordering::Relaxed),
                load::LAST_BLOCK_CYCLES.load(Ordering::Relaxed),
                load::WORST_BLOCK_CYCLES.swap(0, Ordering::Relaxed),
                block_period_cycles,
                audio::AUDIO_EXIT.load(Ordering::Relaxed) != 0,
            );
            if refreshes.is_multiple_of(LOAD_LOG_REFRESHES) {
                info!(
                    "Load: worst block {} %, lowest idle {} %, longest root analysis {} ms, audio {}",
                    load.worst_pct.unwrap_or(0),
                    load.lowest_idle_pct.unwrap_or(0),
                    LONGEST_ANALYSIS_MS.swap(0, Ordering::Relaxed),
                    if load.audio_stopped {
                        "stopped"
                    } else {
                        "running"
                    }
                );
            }
            #[cfg(feature = "display")]
            crate::display::SNAPSHOT.signal(asperitas_ui::DroneSnapshot::new(
                &surface,
                &DroneEchoControls {
                    positions: host_control::merge(positions),
                },
                knobs,
                asperitas_ui::DroneMeters {
                    pedal: status.state,
                    recent_hz: status.recent.map(|root| root.hz),
                    input_peak: peak,
                    load: Some(load),
                },
            ));
            let shown = led2_colour(
                status.state,
                peak,
                load.low(),
                refreshes,
                surface.echo_led(),
            );
            peak = 0.0;
            if last_led2 != Some(shown) {
                led2.set_channels(shown.r, shown.g, shown.b);
                last_led2 = Some(shown);
            }
            let shown = led1(status.state, status.recent.map(|root| root.hz), refreshes);
            if last_led1 != Some(shown) {
                asperitas_logging::led::set_user_colour(shown.r, shown.g, shown.b);
                last_led1 = Some(shown);
            }
        }

        let now = Instant::now();
        if should_reset(now, last_tick, PERIOD) {
            ticker.reset();
        }
        ticker.next().await;
        last_tick = now;
    }
}
