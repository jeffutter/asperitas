//! A steady load from the display task, to measure what the display costs the audio callback.
//!
//! Compiled with the `display` feature: rig then runs the same `display_task` as `main`, fed from here
//! with a home screen (the drone's when `drone` is on, the resonator's otherwise) that changes every period, so every period draws and sends a full frame. No panel
//! is needed, because the link only transmits. The console gets one line a second:
//!
//! ```text
//! rig: display frames=20 draw_us mean=.. max=.. flush_us mean=.. max=..
//! ```
//!
//! 20 frames is what the default period gives; fewer means thread mode could not keep up. The times include the audio callback's
//! preemption, so the lines from before the host selects an effect, while the callback is in bypass, are
//! the nearly undisturbed ones.
//!
//! # Period
//!
//! 50 ms, `main`'s snapshot period, unless `ASP_RIG_DISPLAY_PERIOD_MS` says otherwise at build time. 50 ms
//! is exactly 75 audio blocks, so every frame of a run meets the callback in the same phase, and
//! repeating the run repeats the phase. Such runs can miss the worst case. Two other periods cover it:
//!
//! - 5 ms is 7.5 blocks and about as fast as frames go out while the resonator runs, so nearly every
//!   block meets a frame.
//! - 60000 ms draws nothing during a session. It is the reference for the other two, because its code is
//!   laid out the same, while a build without `display` is laid out differently.

#[cfg(not(feature = "drone"))]
use asperitas_dsp::ResonatorControls;
use asperitas_firmware::audio::TimeBase;
use asperitas_firmware::display;
#[cfg(not(feature = "drone"))]
use asperitas_logging::error;
use asperitas_logging::info;
use asperitas_pod::load::Load;
#[cfg(not(feature = "drone"))]
use asperitas_pod::resonator_surface::ResonatorSurface;
use embassy_time::{Duration, Ticker};

const PERIOD_MS: u32 = match option_env!("ASP_RIG_DISPLAY_PERIOD_MS") {
    Some(text) => match u32::from_str_radix(text, 10) {
        Ok(ms) if ms > 0 => ms,
        _ => panic!("ASP_RIG_DISPLAY_PERIOD_MS must be a whole number of milliseconds above 0"),
    },
    None => 50,
};
const PERIOD: Duration = Duration::from_millis(PERIOD_MS as u64);
/// About one report a second.
const TICKS_PER_REPORT: u32 = if PERIOD_MS < 1000 {
    1000 / PERIOD_MS
} else {
    1
};

/// Signal a changed snapshot every [`PERIOD`] and report the frame times. Never returns.
#[embassy_executor::task]
pub(crate) async fn display_load_task(time_base: TimeBase) {
    #[cfg(not(feature = "drone"))]
    let controls = match ResonatorControls::from_values(&[("root_source", 2.0)]) {
        Ok(controls) => controls,
        Err(_) => {
            error!("rig: display load has no controls; no load runs");
            return;
        }
    };
    #[cfg(not(feature = "drone"))]
    let surface = ResonatorSurface::default();
    #[cfg(feature = "drone")]
    let surface = {
        use asperitas_pod::{drone_surface::DroneSurface, encoder::ControlEvent};
        // The layer with the most on the screen, its knobs still waiting.
        let mut surface = DroneSurface::default();
        surface.apply_event(ControlEvent::Button2Press);
        surface.apply_event(ControlEvent::ClickPress);
        surface.positions([0.5, 0.5]);
        surface
    };
    let us = |cycles: u32| cycles / time_base.cycles_per_us;

    let mut ticker = Ticker::every(PERIOD);
    let mut tick = 0u32;
    loop {
        ticker.next().await;
        // Constant controls keep the home screen up. The root climbs 7 cents a tick over two octaves,
        // so the cents always change; the meters sweep empty to full.
        let cents = (tick * 7 % 2400) as f32;
        let sweep = (tick % 64) as f32 / 63.0;
        let root_hz = 110.0 * libm::exp2f(cents / 1200.0);
        // Changes every tick, so the load line is priced at its longest.
        let load = Some(Load {
            last_pct: Some(100 + (tick % 10) as u16),
            worst_pct: Some(100),
            idle_pct: Some(100),
            lowest_idle_pct: Some(100),
            audio_stopped: false,
        });
        #[cfg(not(feature = "drone"))]
        let snapshot = asperitas_ui::UiSnapshot::new(
            &surface,
            &controls,
            [0.5, 0.5],
            asperitas_ui::Meters {
                effective_root_hz: root_hz,
                input_peak: sweep,
                follower_level: sweep,
                load,
            },
        );
        #[cfg(feature = "drone")]
        let snapshot = asperitas_ui::DroneSnapshot::new(
            &surface,
            &asperitas_dsp::DroneEchoControls::default(),
            [0.5, 0.5],
            asperitas_ui::DroneMeters {
                pedal: asperitas_dsp::PedalState::Up,
                recent_hz: Some(root_hz),
                input_peak: sweep,
                load,
            },
        );
        display::SNAPSHOT.signal(snapshot);
        tick = tick.wrapping_add(1);

        if tick.is_multiple_of(TICKS_PER_REPORT) {
            let times = display::take_frame_times();
            let mean = |sum: u32| us(sum / times.frames.max(1));
            info!(
                "rig: display frames={} draw_us mean={} max={} flush_us mean={} max={}",
                times.frames,
                mean(times.draw.sum),
                us(times.draw.max),
                mean(times.flush.sum),
                us(times.flush.max),
            );
        }
    }
}
