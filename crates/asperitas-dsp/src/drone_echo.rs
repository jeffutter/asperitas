//! The pedal drone and the reverse echo side by side on one input, and a reverb over both.
//!
//! ```text
//! output = input + pad + echoes + reverb(pad + echoes)
//! ```
//!
//! The echo hears only the input, never the pad. The [`reverb`](crate::reverb) hears only the pad
//! and the echoes, so what is played with the pedal up stays dry. The drone's pedal (`gate`) holds both: the echo
//! takes in what is played while it is down and what was just played when it goes down, and after
//! the release its tail rings out beside the fading pad. Each part keeps its own guarantees: see
//! [`pedal_drone`](crate::pedal_drone) and [`echo`](crate::echo).

use core::borrow::BorrowMut;

use crate::echo::{Echo, EchoControls, ECHO_KNOB_COUNT, ECHO_PARAMS};
use crate::param::ParamSpec;
use crate::pedal_drone::{
    PedalDrone, PedalDroneControls, PEDAL_DRONE_KNOB_COUNT, PEDAL_DRONE_PARAMS,
};
use crate::processor::{Frame, Processor};
use crate::reverb::{Reverb, ReverbControls, REVERB_KNOB_COUNT, REVERB_PARAMS};
use crate::smooth::sanitize;

/// Number of controls in [`DRONE_ECHO_PARAMS`].
pub const DRONE_ECHO_KNOB_COUNT: usize =
    PEDAL_DRONE_KNOB_COUNT + ECHO_KNOB_COUNT + REVERB_KNOB_COUNT;

/// Where the reverb's controls start.
const REVERB_FIRST: usize = PEDAL_DRONE_KNOB_COUNT + ECHO_KNOB_COUNT;

/// Parameter table for [`DroneEcho`]: [`PEDAL_DRONE_PARAMS`], [`ECHO_PARAMS`] and then
/// [`REVERB_PARAMS`].
pub const DRONE_ECHO_PARAMS: [ParamSpec; DRONE_ECHO_KNOB_COUNT] = {
    let mut table = [ECHO_PARAMS[0]; DRONE_ECHO_KNOB_COUNT];
    let mut i = 0;
    while i < DRONE_ECHO_KNOB_COUNT {
        table[i] = if i < PEDAL_DRONE_KNOB_COUNT {
            PEDAL_DRONE_PARAMS[i]
        } else if i < REVERB_FIRST {
            ECHO_PARAMS[i - PEDAL_DRONE_KNOB_COUNT]
        } else {
            REVERB_PARAMS[i - REVERB_FIRST]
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
        let (drone, rest) = positions.split_at_mut(PEDAL_DRONE_KNOB_COUNT);
        let (echo, reverb) = rest.split_at_mut(ECHO_KNOB_COUNT);
        drone.copy_from_slice(&PedalDroneControls::default().positions);
        echo.copy_from_slice(&EchoControls::default().positions);
        reverb.copy_from_slice(&ReverbControls::default().positions);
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

    /// The reverb's share.
    pub fn reverb(&self) -> ReverbControls {
        ReverbControls {
            positions: core::array::from_fn(|i| self.positions[REVERB_FIRST + i]),
        }
    }
}

fn pedal_down(controls: &DroneEchoControls) -> bool {
    let gate = DRONE_ECHO_PARAMS
        .iter()
        .position(|p| p.name == "gate")
        .expect("the drone has a gate");
    DRONE_ECHO_PARAMS[gate].from_normalised(controls.positions[gate]) >= 0.5
}

/// One frame of what [`DroneEcho`] puts out, for a caller that runs the drone itself: `input`, what
/// the drone made of it (`dry_and_pad`, which holds the input too), and the echoes and reverb beside
/// them.
#[inline]
pub fn add_echo_and_reverb<B: BorrowMut<[f32]>>(
    echo: &mut Echo<B>,
    reverb: &mut Reverb<B>,
    input: Frame,
    dry_and_pad: Frame,
) -> Frame {
    let echoes = echo.wet(input);
    let dry = input.map(sanitize);
    let pad_and_echoes = core::array::from_fn(|c| dry_and_pad[c] - dry[c] + echoes[c]);
    let room = reverb.wet(pad_and_echoes);
    core::array::from_fn(|c| dry_and_pad[c] + echoes[c] + room[c])
}

/// The drone and the echo in parallel, into the reverb. See the module docs. The parts are public for a caller that
/// runs the drone's root analysis elsewhere.
pub struct DroneEcho<B: BorrowMut<[f32]>> {
    pub drone: PedalDrone,
    pub echo: Echo<B>,
    pub reverb: Reverb<B>,
}

impl<B: BorrowMut<[f32]>> DroneEcho<B> {
    /// All parts having heard nothing. See [`Echo::new`] and [`Reverb::new`] for the buffers.
    pub fn new(
        sample_rate_hz: f32,
        echo_buffer: B,
        reverb_buffer: B,
        controls: &DroneEchoControls,
    ) -> Self {
        let mut echo = Echo::new(sample_rate_hz, echo_buffer, &controls.echo());
        echo.set_held(pedal_down(controls));
        // A pedal that starts up has nothing to ramp down from.
        echo.reset();
        Self {
            drone: PedalDrone::new(sample_rate_hz, &controls.drone()),
            echo,
            reverb: Reverb::new(sample_rate_hz, reverb_buffer, &controls.reverb()),
        }
    }
}

impl<B: BorrowMut<[f32]>> Processor for DroneEcho<B> {
    type Params = DroneEchoControls;

    fn set_sample_rate(&mut self, hz: f32) {
        self.drone.set_sample_rate(hz);
        self.echo.set_sample_rate(hz);
        self.reverb.set_sample_rate(hz);
    }

    fn set_params(&mut self, controls: &DroneEchoControls) {
        self.drone.set_params(&controls.drone());
        self.echo.set_params(&controls.echo());
        self.echo.set_held(pedal_down(controls));
        self.reverb.set_params(&controls.reverb());
    }

    fn tick(&mut self, input: Frame) -> Frame {
        let dry_and_pad = self.drone.tick(input);
        add_echo_and_reverb(&mut self.echo, &mut self.reverb, input, dry_and_pad)
    }

    fn reset(&mut self) {
        self.drone.reset();
        self.echo.reset();
        self.reverb.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::echo::ECHO_BUFFER_SAMPLES;
    use crate::pedal_drone::PedalState;
    use crate::reverb::REVERB_BUFFER_SAMPLES;
    use core::f32::consts::TAU;

    const FS: f32 = 48_000.0;

    fn room() -> Vec<f32> {
        vec![0.0; REVERB_BUFFER_SAMPLES]
    }

    fn index(name: &str) -> usize {
        DRONE_ECHO_PARAMS
            .iter()
            .position(|p| p.name == name)
            .unwrap()
    }

    #[test]
    fn the_echo_hears_the_input_and_not_the_pad() {
        let mut up = DroneEchoControls::default();
        up.positions[index("reverb_mix")] = 0.0;
        let mut down = up.clone();
        down.positions[index("gate")] = 1.0;
        down.positions[index("attack_ms")] = 0.0;
        let buffer = || vec![0.0; ECHO_BUFFER_SAMPLES];
        let mut both = DroneEcho::new(FS, buffer(), room(), &up);
        let mut drone = PedalDrone::new(FS, &up.drone());
        let mut echo = Echo::new(FS, buffer(), &up.echo());
        echo.set_held(false);
        echo.reset();
        let (mut pad_peak, mut echo_peak) = (0.0f32, 0.0f32);
        for n in 0..3 * 48_000 {
            let t = n as f32 / FS;
            let v = 0.4 * (-2.0 * t).exp() * (TAU * ((220.0 * t) % 1.0)).sin();
            let x = [v, 0.5 * v];
            if n == 24_000 {
                both.set_params(&down);
                drone.set_params(&down.drone());
                echo.set_held(true);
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
    fn the_reverb_hears_the_pad_and_echoes_and_never_the_dry_signal() {
        let up = DroneEchoControls::default();
        let mut down = up.clone();
        down.positions[index("gate")] = 1.0;
        let run = |controls: &DroneEchoControls| {
            let mut stage = DroneEcho::new(FS, vec![0.0; ECHO_BUFFER_SAMPLES], room(), controls);
            let mut added = 0.0f32;
            for n in 0..3 * 48_000 {
                let x = [0.4 * (TAU * ((220.0 * n as f32 / FS) % 1.0)).sin(); 2];
                let y = stage.tick(x);
                added = added.max((y[0] - x[0]).abs()).max((y[1] - x[1]).abs());
            }
            added
        };
        assert_eq!(run(&up), 0.0);
        let mut without = down.clone();
        without.positions[index("reverb_mix")] = 0.0;
        assert!((run(&down) - run(&without)).abs() > 0.01);
    }

    #[test]
    fn the_table_and_the_controls_are_the_drones_the_echos_and_the_reverbs() {
        let (drone, rest) = DRONE_ECHO_PARAMS.split_at(PEDAL_DRONE_KNOB_COUNT);
        let (echo, reverb) = rest.split_at(ECHO_KNOB_COUNT);
        assert_eq!(drone, PEDAL_DRONE_PARAMS);
        assert_eq!(echo, ECHO_PARAMS);
        assert_eq!(reverb, REVERB_PARAMS);
        for (i, p) in DRONE_ECHO_PARAMS.iter().enumerate() {
            assert_eq!(index(p.name), i, "{}", p.name);
        }
        let c = DroneEchoControls::default();
        assert_eq!(c.drone(), PedalDroneControls::default());
        assert_eq!(c.echo(), EchoControls::default());
        assert_eq!(c.reverb(), ReverbControls::default());
    }

    /// Echo peak per half second for a note at `note_s` and the pedal down over `held`.
    fn echo_peaks(note_s: f32, held: (f32, f32)) -> Vec<f32> {
        let up = DroneEchoControls::default();
        let mut down = up.clone();
        down.positions[index("gate")] = 1.0;
        let mut with = DroneEcho::new(FS, vec![0.0; ECHO_BUFFER_SAMPLES], room(), &up);
        let mut peaks = vec![0.0f32; 16];
        for n in 0..8 * 48_000 {
            let t = n as f32 / FS;
            if n == (held.0 * FS) as usize {
                with.set_params(&down);
            }
            if n == (held.1 * FS) as usize {
                with.set_params(&up);
            }
            let age = t - note_s;
            let v = if (0.0..0.3).contains(&age) {
                0.4 * (TAU * ((220.0 * t) % 1.0)).sin() * (1.0 - age / 0.3)
            } else {
                0.0
            };
            let echoes = with.echo.wet([v; 2]);
            let slot = &mut peaks[n / 24_000];
            *slot = slot.max(echoes[0].abs()).max(echoes[1].abs());
            with.drone.tick([v; 2]);
        }
        peaks
    }

    #[test]
    fn the_pedal_lets_in_what_was_just_played_and_what_is_played_while_down() {
        let loudest = |p: &[f32]| p.iter().fold(0.0f32, |a, v| a.max(*v));
        // Just before the press, and while it is down.
        assert!(loudest(&echo_peaks(0.5, (1.0, 2.0))) > 0.02);
        assert!(loudest(&echo_peaks(1.2, (1.0, 2.0))) > 0.02);
        // After the release, long before the press, and with no press at all.
        assert!(loudest(&echo_peaks(2.5, (1.0, 2.0))) < 1e-6);
        // The smear is still ringing, far below the note, when this press reaches back.
        assert!(loudest(&echo_peaks(0.5, (3.0, 4.0))) < 1e-3);
        assert!(loudest(&echo_peaks(0.5, (9.0, 9.5))) < 1e-6);
    }

    #[test]
    fn the_tail_rings_on_after_the_release() {
        let p = echo_peaks(0.5, (1.0, 2.0));
        // Half seconds 6 to 10: from 1 s to 3 s after the release.
        assert!(p[6..10].iter().any(|v| *v > 0.005), "{p:?}");
        assert!(p[14] < p[4], "{p:?}");
    }

    #[test]
    fn reset_and_a_new_rate_reach_both_parts() {
        let c = DroneEchoControls::default();
        let render = |stage: &mut DroneEcho<Vec<f32>>| -> Vec<Frame> {
            (0..60_000)
                .map(|n| stage.tick([0.4 * (TAU * ((220.0 * n as f32 / FS) % 1.0)).sin(); 2]))
                .collect()
        };
        let mut stage = DroneEcho::new(44_100.0, vec![0.0; ECHO_BUFFER_SAMPLES], room(), &c);
        render(&mut stage);
        stage.set_sample_rate(FS);
        let fresh = render(&mut DroneEcho::new(
            FS,
            vec![0.0; ECHO_BUFFER_SAMPLES],
            room(),
            &c,
        ));
        assert_eq!(render(&mut stage), fresh);
        stage.reset();
        assert_eq!(render(&mut stage), fresh);
    }
}
