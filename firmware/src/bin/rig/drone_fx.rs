//! The pedal drone as the rig's effect stage (`CTL FX f=03`), compiled with the feature `drone`.
//!
//! It runs the hand-over `main` runs (`asperitas_firmware::root_analysis`), so the callback cost and
//! the analysis time measured here are `main`'s but for the Pod's controls and LEDs.
//!
//! The console gets one `DRONEPAD` record per change of the pedal's state (see
//! `asperitas_wire::console`) and one line per analysis:
//!
//! ```text
//! rig: root analysis event=1 window=first us=12345
//! ```
//!
//! With the feature `rig-echo` the stage also runs the echo and reverb of `main`'s drone build behind
//! the drone, at their default controls, held while the pedal is.
//!
//! The time is wall time, so it includes the audio callbacks that preempt the analysis. Its steps are
//! the 31 us of `embassy_time`'s clock.

use asperitas_dsp::processor::Frame;
use asperitas_dsp::{PedalDrone, PedalState, RootSource};
use asperitas_firmware::root_analysis::{Analyses, CallbackEnd};
use asperitas_logging::info;
use asperitas_wire::console::{self, DronePad, PadChange, PadRoot};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;

/// From the callback, which never waits, to [`report_task`]. A script changes the pedal far less
/// often than this fills; a record that finds no room is lost.
static CHANGES: Channel<CriticalSectionRawMutex, DronePad, 8> = Channel::new();

/// The callback's part.
pub struct DroneFx {
    analysis: CallbackEnd,
    /// Blocks rendered since the generator started, whatever the stage was.
    block: u32,
    #[cfg(feature = "rig-echo")]
    echo: asperitas_dsp::Echo<&'static mut [f32]>,
    #[cfg(feature = "rig-echo")]
    reverb: asperitas_dsp::Reverb<&'static mut [f32]>,
}

impl DroneFx {
    /// `buffer` is `asperitas_firmware::drone::BUFFER_SAMPLES` long.
    pub fn new(
        analysis: CallbackEnd,
        #[cfg(feature = "rig-echo")] buffer: &'static mut [f32],
    ) -> Self {
        #[cfg(feature = "rig-echo")]
        let (echo, reverb) = {
            use asperitas_dsp::{DroneEchoControls, Echo, Reverb, ECHO_BUFFER_SAMPLES};
            let controls = DroneEchoControls::default();
            let (lines, plate) = buffer.split_at_mut(ECHO_BUFFER_SAMPLES);
            (
                Echo::new(48_000.0, lines, &controls.echo()),
                Reverb::new(48_000.0, plate, &controls.reverb()),
            )
        };
        Self {
            analysis,
            block: 0,
            #[cfg(feature = "rig-echo")]
            echo,
            #[cfg(feature = "rig-echo")]
            reverb,
        }
    }

    /// The stage was reset.
    pub fn discard(&mut self) {
        self.analysis.discard();
    }

    /// Call after every rendered block.
    pub fn end_block(&mut self) {
        self.block = self.block.wrapping_add(1);
    }

    /// Run the drone over one block and report what the pedal did in it.
    pub fn process(&mut self, effect: &mut PedalDrone, frames: &mut [Frame]) {
        let before = effect.state();
        #[cfg(feature = "rig-echo")]
        let dry: [Frame; asperitas_firmware::audio::BLOCK_LENGTH] =
            core::array::from_fn(|i| frames[i]);
        self.analysis.process(effect, frames);
        #[cfg(feature = "rig-echo")]
        {
            self.echo.set_held(effect.state() != PedalState::Up);
            for (frame, input) in frames.iter_mut().zip(dry) {
                *frame = asperitas_dsp::add_echo_and_reverb(
                    &mut self.echo,
                    &mut self.reverb,
                    input,
                    *frame,
                );
            }
        }
        let pad = |did, event| DronePad {
            did,
            block: self.block,
            event,
            root_mhz: 0,
            from: PadRoot::Nothing,
        };
        let change = match (before, effect.state()) {
            (PedalState::Up, PedalState::Up)
            | (PedalState::Waiting { .. }, PedalState::Waiting { .. })
            | (PedalState::Sounding(_), PedalState::Sounding(_))
            | (PedalState::Silent, PedalState::Silent) => return,
            (_, PedalState::Up) => pad(PadChange::Up, 0),
            (_, PedalState::Waiting { event }) => pad(PadChange::Waiting, event),
            (_, PedalState::Silent) => pad(PadChange::Silent, 0),
            (_, PedalState::Sounding(root)) => DronePad {
                root_mhz: (root.hz * 1000.0 + 0.5) as u32,
                from: match root.source {
                    RootSource::Note => PadRoot::Note,
                    RootSource::Chord => PadRoot::Chord,
                },
                ..pad(PadChange::Sounding, root.event)
            },
        };
        let _ = CHANGES.try_send(change);
    }
}

/// Runs the root analyses, in thread mode.
#[embassy_executor::task]
pub async fn analysis_task(mut analyses: Analyses) {
    loop {
        let done = analyses.run_next().await;
        info!(
            "rig: root analysis event={} window={} us={}",
            done.event,
            if done.full_window { "full" } else { "first" },
            done.took.as_micros()
        );
    }
}

/// Sends the `DRONEPAD` records, in thread mode.
#[embassy_executor::task]
pub async fn report_task() {
    loop {
        let pad = CHANGES.receive().await;
        let mut body = [0u8; console::BODY_WINDOW];
        let n = console::dronepad_body(&pad, &mut body);
        crate::emit_console(&body[..n]);
    }
}
