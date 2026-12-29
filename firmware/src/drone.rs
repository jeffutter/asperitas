//! The pedal drone in `main`: the audio callback, the root analysis and the control task.
//!
//! The callback runs the drone but not its root analysis, which [`analysis_task`] does in thread mode:
//! see [`crate::root_analysis`].
//!
//! The callback also publishes a [`Status`] per block, from which [`drone_control_task`] drives the
//! LEDs and logs each press. The mapping itself is `asperitas_pod::drone_surface`.

use core::sync::atomic::Ordering;

use asperitas_dsp::processor::{Frame, Processor};
use asperitas_dsp::{
    CapturedRoot, PedalDrone, PedalDroneControls, PedalState, RootSource, PEDAL_DRONE_KNOB_COUNT,
};
use asperitas_logging::info;
use asperitas_pod::drone_surface::{led1, led2 as led2_colour, DroneSurface};
use asperitas_pod::encoder::ControlSurface;
use asperitas_pod::led::Led2;
use asperitas_pod::load::LoadMeter;
use asperitas_pod::resonator_surface::Rgb;
use asperitas_pod::ticker_guard::should_reset;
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

/// The pedal drone's control positions, in `PEDAL_DRONE_PARAMS` order. The control task writes them
/// from the Pod surface, and host overrides are merged over them in the callback.
static POSITIONS: ControlState<PEDAL_DRONE_KNOB_COUNT> = ControlState::new();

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

/// The audio callback's state: the shared control positions and the effect they drive.
pub struct DroneChain {
    effect: PedalDrone,
    analysis: CallbackEnd,
    press: u32,
    waited_blocks: u32,
}

/// Build the callback's state, with the controls as the Pod has them at the knob readings `knobs`.
/// Call once.
pub fn init(knobs: [f32; 2]) -> (&'static mut DroneChain, Analyses) {
    let positions = DroneSurface::default().positions(knobs);
    POSITIONS.write(positions);
    let (analysis, analyses) = root_analysis::init();
    let chain = CHAIN.init(DroneChain {
        effect: PedalDrone::new(SAMPLE_RATE_HZ as f32, &PedalDroneControls { positions }),
        analysis,
        press: 0,
        waited_blocks: 0,
    });
    (chain, analyses)
}

impl AudioProcessor for DroneChain {
    fn process(&mut self, input: &[u32], output: &mut [u32]) {
        let positions = host_control::merge(POSITIONS.read());
        self.effect.set_params(&PedalDroneControls { positions });

        let mut frames = [Frame::default(); BLOCK_LENGTH];
        decode_block(input, &mut frames);
        let peak = frames
            .iter()
            .fold(0.0f32, |m, f| m.max(f[0].abs()).max(f[1].abs()));
        let before = self.effect.state();
        self.analysis.process(&mut self.effect, &mut frames);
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

/// Runs the root analyses. The only place that does, and it belongs in thread mode: audio and the
/// controls preempt it there, and only the console and the LED blink wait for it.
#[embassy_executor::task]
pub async fn analysis_task(mut analyses: Analyses) {
    loop {
        analyses.run_next().await;
    }
}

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
/// publishes the control positions for the audio callback, logs each press and drives both LEDs.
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

    loop {
        controls.poll(|event| surface.apply_event(event));
        POSITIONS.write(surface.positions(knob_state.read()));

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
            let shown = led2_colour(status.state, peak, load.low(), refreshes);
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
