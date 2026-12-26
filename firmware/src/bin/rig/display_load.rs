//! A steady load from the display task, to measure what the display costs the audio callback.
//!
//! Compiled with the `display` feature: rig then runs the same `display_task` as `main`, fed from here
//! with a home screen that changes every period, so every period draws and sends a full frame. No panel
//! is needed, because the link only transmits. The console gets one line a second:
//!
//! ```text
//! rig: display frames=20 draw_us mean=.. max=.. flush_us mean=.. max=..
//! ```
//!
//! Fewer than 20 frames means thread mode could not keep up. The times include the audio callback's
//! preemption, so the lines from before the host selects an effect, while the callback is in bypass, are
//! the nearly undisturbed ones.

use asperitas_dsp::ResonatorControls;
use asperitas_firmware::audio::TimeBase;
use asperitas_firmware::display;
use asperitas_logging::{error, info};
use asperitas_pod::resonator_surface::ResonatorSurface;
use asperitas_ui::{Meters, UiSnapshot};
use embassy_time::{Duration, Ticker};

/// `main`'s snapshot period.
const PERIOD: Duration = Duration::from_millis(50);
const FRAMES_PER_REPORT: u32 = 20;

/// Signal a changed snapshot every [`PERIOD`] and report the frame times. Never returns.
#[embassy_executor::task]
pub(crate) async fn display_load_task(time_base: TimeBase) {
    let controls = match ResonatorControls::from_values(&[("root_source", 2.0)]) {
        Ok(controls) => controls,
        Err(_) => {
            error!("rig: display load has no controls; no load runs");
            return;
        }
    };
    let surface = ResonatorSurface::default();
    let us = |cycles: u32| cycles / time_base.cycles_per_us;

    let mut ticker = Ticker::every(PERIOD);
    let mut tick = 0u32;
    loop {
        ticker.next().await;
        // Constant controls keep the home screen up. The root climbs 7 cents a tick over two octaves,
        // so the cents always change; the meters sweep empty to full.
        let cents = (tick * 7 % 2400) as f32;
        let sweep = (tick % 64) as f32 / 63.0;
        display::SNAPSHOT.signal(UiSnapshot::new(
            &surface,
            &controls,
            [0.5, 0.5],
            Meters {
                effective_root_hz: 110.0 * libm::exp2f(cents / 1200.0),
                input_peak: sweep,
                follower_level: sweep,
            },
        ));
        tick = tick.wrapping_add(1);

        if tick.is_multiple_of(FRAMES_PER_REPORT) {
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
