//! The pedal drone and the reverse echo side by side on one input.
//!
//! ```text
//! output = input + pad + echoes
//! ```
//!
//! The echo hears only the input, never the pad. Each part keeps its own guarantees: see
//! [`pedal_drone`](crate::pedal_drone) and [`echo`](crate::echo).

use core::borrow::BorrowMut;

use crate::echo::{Echo, EchoControls, ECHO_KNOB_COUNT, ECHO_PARAMS};
use crate::param::ParamSpec;
use crate::pedal_drone::{
    PedalDrone, PedalDroneControls, PEDAL_DRONE_KNOB_COUNT, PEDAL_DRONE_PARAMS,
};
use crate::processor::{Frame, Processor};

/// Number of controls in [`DRONE_ECHO_PARAMS`].
pub const DRONE_ECHO_KNOB_COUNT: usize = PEDAL_DRONE_KNOB_COUNT + ECHO_KNOB_COUNT;

/// Parameter table for [`DroneEcho`]: [`PEDAL_DRONE_PARAMS`] and then [`ECHO_PARAMS`].
pub const DRONE_ECHO_PARAMS: [ParamSpec; DRONE_ECHO_KNOB_COUNT] = {
    let mut table = [ECHO_PARAMS[0]; DRONE_ECHO_KNOB_COUNT];
    let mut i = 0;
    while i < DRONE_ECHO_KNOB_COUNT {
        table[i] = if i < PEDAL_DRONE_KNOB_COUNT {
            PEDAL_DRONE_PARAMS[i]
        } else {
            ECHO_PARAMS[i - PEDAL_DRONE_KNOB_COUNT]
        };
        i += 1;
    }
    table
};

/// Control surface of [`DroneEcho`]: normalised positions in the order of [`DRONE_ECHO_PARAMS`].
#[derive(Clone, Debug, PartialEq)]
pub struct DroneEchoControls {
    pub positions: [f32; DRONE_ECHO_KNOB_COUNT],
}

impl Default for DroneEchoControls {
    fn default() -> Self {
        let mut positions = [0.0; DRONE_ECHO_KNOB_COUNT];
        let (drone, echo) = positions.split_at_mut(PEDAL_DRONE_KNOB_COUNT);
        drone.copy_from_slice(&PedalDroneControls::default().positions);
        echo.copy_from_slice(&EchoControls::default().positions);
        Self { positions }
    }
}

impl DroneEchoControls {
    /// The drone's share.
    pub fn drone(&self) -> PedalDroneControls {
        PedalDroneControls {
            positions: core::array::from_fn(|i| self.positions[i]),
        }
    }

    /// The echo's share.
    pub fn echo(&self) -> EchoControls {
        EchoControls {
            positions: core::array::from_fn(|i| self.positions[PEDAL_DRONE_KNOB_COUNT + i]),
        }
    }
}

/// The drone and the echo in parallel. See the module docs. The parts are public for a caller that
/// runs the drone's root analysis elsewhere.
pub struct DroneEcho<B: BorrowMut<[f32]>> {
    pub drone: PedalDrone,
    pub echo: Echo<B>,
}

impl<B: BorrowMut<[f32]>> DroneEcho<B> {
    /// Both parts having heard nothing. See [`Echo::new`] for `buffer`.
    pub fn new(sample_rate_hz: f32, buffer: B, controls: &DroneEchoControls) -> Self {
        Self {
            drone: PedalDrone::new(sample_rate_hz, &controls.drone()),
            echo: Echo::new(sample_rate_hz, buffer, &controls.echo()),
        }
    }
}

impl<B: BorrowMut<[f32]>> Processor for DroneEcho<B> {
    type Params = DroneEchoControls;

    fn set_sample_rate(&mut self, hz: f32) {
        self.drone.set_sample_rate(hz);
        self.echo.set_sample_rate(hz);
    }

    fn set_params(&mut self, controls: &DroneEchoControls) {
        self.drone.set_params(&controls.drone());
        self.echo.set_params(&controls.echo());
    }

    fn tick(&mut self, input: Frame) -> Frame {
        let dry_and_pad = self.drone.tick(input);
        let echoes = self.echo.wet(input);
        [dry_and_pad[0] + echoes[0], dry_and_pad[1] + echoes[1]]
    }

    fn reset(&mut self) {
        self.drone.reset();
        self.echo.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::echo::ECHO_BUFFER_SAMPLES;
    use crate::pedal_drone::PedalState;
    use core::f32::consts::TAU;

    const FS: f32 = 48_000.0;

    fn index(name: &str) -> usize {
        DRONE_ECHO_PARAMS
            .iter()
            .position(|p| p.name == name)
            .unwrap()
    }

    #[test]
    fn the_echo_hears_the_input_and_not_the_pad() {
        let up = DroneEchoControls::default();
        let mut down = up.clone();
        down.positions[index("gate")] = 1.0;
        down.positions[index("attack_ms")] = 0.0;
        let buffer = || vec![0.0; ECHO_BUFFER_SAMPLES];
        let mut both = DroneEcho::new(FS, buffer(), &up);
        let mut drone = PedalDrone::new(FS, &up.drone());
        let mut echo = Echo::new(FS, buffer(), &up.echo());
        let (mut pad_peak, mut echo_peak) = (0.0f32, 0.0f32);
        for n in 0..3 * 48_000 {
            let t = n as f32 / FS;
            let v = 0.4 * (-2.0 * t).exp() * (TAU * ((220.0 * t) % 1.0)).sin();
            let x = [v, 0.5 * v];
            if n == 24_000 {
                both.set_params(&down);
                drone.set_params(&down.drone());
            }
            let (y, with_pad, echoes) = (both.tick(x), drone.tick(x), echo.wet(x));
            for ch in 0..2 {
                assert!((y[ch] - with_pad[ch] - echoes[ch]).abs() < 1e-6, "{n}");
                pad_peak = pad_peak.max((with_pad[ch] - x[ch]).abs());
                echo_peak = echo_peak.max(echoes[ch].abs());
            }
        }
        assert!(matches!(both.drone.state(), PedalState::Sounding(_)));
        assert!(
            pad_peak > 0.05 && echo_peak > 0.02,
            "{pad_peak} {echo_peak}"
        );
    }

    #[test]
    fn the_table_and_the_controls_are_the_drones_and_then_the_echos() {
        let (drone, echo) = DRONE_ECHO_PARAMS.split_at(PEDAL_DRONE_KNOB_COUNT);
        assert_eq!(drone, PEDAL_DRONE_PARAMS);
        assert_eq!(echo, ECHO_PARAMS);
        assert!(drone.iter().all(|d| echo.iter().all(|e| d.name != e.name)));
        let c = DroneEchoControls::default();
        assert_eq!(c.drone(), PedalDroneControls::default());
        assert_eq!(c.echo(), EchoControls::default());
    }

    #[test]
    fn reset_and_a_new_rate_reach_both_parts() {
        let c = DroneEchoControls::default();
        let render = |stage: &mut DroneEcho<Vec<f32>>| -> Vec<Frame> {
            (0..60_000)
                .map(|n| stage.tick([0.4 * (TAU * ((220.0 * n as f32 / FS) % 1.0)).sin(); 2]))
                .collect()
        };
        let mut stage = DroneEcho::new(44_100.0, vec![0.0; ECHO_BUFFER_SAMPLES], &c);
        render(&mut stage);
        stage.set_sample_rate(FS);
        let fresh = render(&mut DroneEcho::new(FS, vec![0.0; ECHO_BUFFER_SAMPLES], &c));
        assert_eq!(render(&mut stage), fresh);
        stage.reset();
        assert_eq!(render(&mut stage), fresh);
    }
}
