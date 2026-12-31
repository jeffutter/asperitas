//! Every screen of the display, each reached by driving the real control surface through `Ui`.
//! Shared by the golden test and the contact sheet example, so both show the same set.

use asperitas_dsp::{
    CapturedRoot, DroneEchoControls, PedalState, ResonatorControls, RootSource, DRONE_ECHO_PARAMS,
};
use asperitas_pod::drone_surface::DroneSurface;
use asperitas_pod::encoder::ControlEvent;
use asperitas_pod::load::Load;
use asperitas_pod::preset_gesture::PresetOutcome;
use asperitas_pod::resonator_surface::ResonatorSurface;
use asperitas_ui::{draw, DroneMeters, DroneSnapshot, Meters, Ui, UiSnapshot, View, HEIGHT, WIDTH};
use embedded_graphics::{pixelcolor::BinaryColor, prelude::Size};
use embedded_graphics_simulator::SimulatorDisplay;

/// An ordinary load.
pub const LOAD: Load = Load {
    last_pct: Some(58),
    worst_pct: Some(73),
    idle_pct: Some(31),
    lowest_idle_pct: Some(12),
    audio_stopped: false,
};

/// The Pod, its knobs and the display state, 50 ms per snapshot as on the device.
pub struct Bench {
    pub surface: ResonatorSurface,
    pub knobs: [f32; 2],
    pub meters: Meters,
    /// Host overrides, as a table index and a real-unit value.
    pub overrides: Vec<(&'static str, f32)>,
    pub ui: Ui,
    pub now_ms: u64,
    pub view: View,
}

impl Bench {
    /// Booted, with the first snapshot taken.
    pub fn new() -> Self {
        let mut bench = Self {
            surface: ResonatorSurface::default(),
            knobs: [0.3, 0.7],
            meters: Meters {
                effective_root_hz: 196.0,
                input_peak: 0.1,
                follower_level: 0.4,
                load: Some(LOAD),
            },
            overrides: Vec::new(),
            ui: Ui::default(),
            now_ms: 0,
            view: View::Slot(0),
        };
        assert!(bench.snapshot(), "the first snapshot always draws");
        bench
    }

    pub fn events(&mut self, events: &[ControlEvent]) {
        for &event in events {
            self.surface.apply_event(event);
        }
    }

    /// Take a snapshot now. Whether the screen has to be drawn again.
    pub fn snapshot(&mut self) -> bool {
        let mut controls = self.surface.controls(self.knobs);
        let overrides = ResonatorControls::from_values(&self.overrides).unwrap();
        for (name, _) in &self.overrides {
            let index = asperitas_dsp::RESONATOR_CONTROL_PARAMS
                .iter()
                .position(|spec| spec.name == *name)
                .unwrap();
            controls.positions[index] = overrides.positions[index];
        }
        let snapshot = UiSnapshot::new(&self.surface, &controls, self.knobs, self.meters);
        match self.ui.update(&snapshot, self.now_ms) {
            Some(view) => {
                self.view = view.clone();
                true
            }
            None => false,
        }
    }

    /// Run `ms` milliseconds (a multiple of 50), with a snapshot at the end of each 50. Whether any
    /// of them drew.
    pub fn run(&mut self, ms: u64) -> bool {
        let mut drew = false;
        for _ in 0..ms / 50 {
            for _ in 0..50 {
                self.surface.tick();
            }
            self.now_ms += 50;
            drew |= self.snapshot();
        }
        drew
    }

    /// Recall a preset whose settings all differ from the ones at boot.
    pub fn recall(&mut self) {
        let stored = ResonatorControls::from_values(&[
            ("root_hz", 146.83),
            ("structure", 0.75),
            ("damping", 0.25),
            ("spread", 0.5),
            ("excitation_preset", 2.0),
            ("follower_depth", 0.3),
        ])
        .unwrap();
        self.surface.recall(&stored);
        self.surface.preset_report(PresetOutcome::Recalled);
    }

    fn overlay_after(events: &[ControlEvent]) -> View {
        let mut bench = Self::new();
        bench.events(events);
        bench.run(50);
        bench.view
    }

    fn overlay_of(name: &'static str, value: f32) -> View {
        let mut bench = Self::new();
        bench.overrides.push((name, value));
        bench.run(50);
        bench.view
    }

    fn result(outcome: PresetOutcome) -> View {
        let mut bench = Self::new();
        bench.surface.preset_report(outcome);
        bench.run(50);
        bench.view
    }
}

/// The Pod as the pedal drone maps it, likewise.
pub struct DroneBench {
    pub surface: DroneSurface,
    pub knobs: [f32; 2],
    pub meters: DroneMeters,
    /// Host overrides, by name and in real units.
    pub overrides: Vec<(&'static str, f32)>,
    pub ui: Ui<DroneSnapshot>,
    pub now_ms: u64,
    pub view: View,
}

impl DroneBench {
    /// Booted with a note just played, and the first snapshot taken.
    pub fn new() -> Self {
        let mut bench = Self {
            surface: DroneSurface::default(),
            knobs: [0.46, 0.8],
            meters: DroneMeters {
                pedal: PedalState::Up,
                recent_hz: Some(146.0),
                input_peak: 0.1,
                load: Some(LOAD),
            },
            overrides: Vec::new(),
            ui: Ui::default(),
            now_ms: 0,
            view: View::Slot(0),
        };
        assert!(bench.snapshot(), "the first snapshot always draws");
        bench
    }

    /// Apply `events` with a poll of the knobs after each, as the device does.
    pub fn events(&mut self, events: &[ControlEvent]) {
        for &event in events {
            self.surface.apply_event(event);
            self.surface.positions(self.knobs);
        }
    }

    /// Take a snapshot now. Whether the screen has to be drawn again.
    pub fn snapshot(&mut self) -> bool {
        let mut controls = DroneEchoControls {
            positions: self.surface.positions(self.knobs),
        };
        for (name, value) in &self.overrides {
            let index = DRONE_ECHO_PARAMS
                .iter()
                .position(|spec| spec.name == *name)
                .unwrap();
            controls.positions[index] = DRONE_ECHO_PARAMS[index].to_normalised(*value);
        }
        let snapshot = DroneSnapshot::new(&self.surface, &controls, self.knobs, self.meters);
        match self.ui.update(&snapshot, self.now_ms) {
            Some(view) => {
                self.view = view.clone();
                true
            }
            None => false,
        }
    }

    /// Run `ms` milliseconds (a multiple of 50), with a snapshot at the end of each 50. Whether any
    /// of them drew.
    pub fn run(&mut self, ms: u64) -> bool {
        let mut drew = false;
        for _ in 0..ms / 50 {
            for _ in 0..50 {
                self.surface.tick();
            }
            self.now_ms += 50;
            drew |= self.snapshot();
        }
        drew
    }

    fn after(change: impl FnOnce(&mut Self)) -> View {
        let mut bench = Self::new();
        change(&mut bench);
        bench.run(50);
        bench.view
    }
}

/// A pad on `hz`.
pub fn sounding(hz: f32) -> PedalState {
    PedalState::Sounding(CapturedRoot {
        hz,
        source: RootSource::Chord,
        confidence: 0.5,
        event: 1,
    })
}

/// `view` as pixels.
pub fn render(view: &View) -> SimulatorDisplay<BinaryColor> {
    let mut display = SimulatorDisplay::new(Size::new(WIDTH, HEIGHT));
    draw(view, &mut display).unwrap();
    display
}

const TAP: [ControlEvent; 2] = [ControlEvent::Button2Press, ControlEvent::Button2Release];

fn home_manual() -> View {
    Bench::new().view
}

fn home_tracked() -> View {
    let mut bench = Bench::new();
    bench.events(&TAP);
    bench.events(&[ControlEvent::EncoderDelta(-12)]);
    bench.run(1100);
    bench.view
}

fn home_fine() -> View {
    let mut bench = Bench::new();
    bench.events(&[ControlEvent::ClickPress, ControlEvent::EncoderDelta(-24)]);
    bench.run(1100);
    bench.view
}

fn home_after_recall() -> View {
    let mut bench = Bench::new();
    bench.recall();
    bench.run(1100);
    bench.view
}

fn home_with_load(load: Load) -> View {
    let mut bench = Bench::new();
    bench.meters.load = Some(load);
    bench.run(50);
    bench.view
}

/// The longest line there is.
fn home_load_full() -> View {
    home_with_load(Load {
        last_pct: Some(100),
        worst_pct: Some(104),
        idle_pct: Some(100),
        lowest_idle_pct: Some(100),
        audio_stopped: false,
    })
}

fn home_load_unavailable() -> View {
    home_with_load(Load::default())
}

fn home_audio_stopped() -> View {
    home_with_load(Load {
        audio_stopped: true,
        ..LOAD
    })
}

fn value_root() -> View {
    Bench::overlay_after(&[ControlEvent::EncoderDelta(4)])
}

fn value_structure() -> View {
    let mut bench = Bench::new();
    bench.knobs[0] = 0.62;
    bench.run(50);
    bench.view
}

fn value_damping() -> View {
    let mut bench = Bench::new();
    bench.knobs[1] = 0.18;
    bench.run(50);
    bench.view
}

fn value_preset() -> View {
    Bench::overlay_after(&[ControlEvent::Button1Press])
}

fn value_root_source() -> View {
    Bench::overlay_after(&TAP)
}

fn value_offset() -> View {
    let mut bench = Bench::new();
    bench.events(&TAP);
    bench.run(1100);
    bench.events(&[ControlEvent::EncoderDelta(7)]);
    bench.run(50);
    bench.view
}

fn value_follower_release() -> View {
    Bench::overlay_of("follower_release_ms", 850.0)
}

fn slot() -> View {
    Bench::overlay_after(&[ControlEvent::Button2Press, ControlEvent::EncoderDelta(1)])
}

fn recalled() -> View {
    Bench::result(PresetOutcome::Recalled)
}

fn saved() -> View {
    Bench::result(PresetOutcome::Saved)
}

fn failed() -> View {
    Bench::result(PresetOutcome::Failed)
}

fn drone_home() -> View {
    DroneBench::new().view
}

fn drone_nothing_recent() -> View {
    DroneBench::after(|bench| bench.meters.recent_hz = None)
}

fn drone_waiting() -> View {
    DroneBench::after(|bench| bench.meters.pedal = PedalState::Waiting { event: 1 })
}

fn drone_sounding() -> View {
    DroneBench::after(|bench| bench.meters.pedal = sounding(98.4))
}

fn drone_no_root() -> View {
    DroneBench::after(|bench| {
        bench.meters.recent_hz = None;
        bench.meters.pedal = PedalState::Silent;
    })
}

fn drone_button2() -> View {
    DroneBench::after(|bench| bench.events(&[ControlEvent::Button2Press]))
}

fn drone_click() -> View {
    DroneBench::after(|bench| bench.events(&[ControlEvent::ClickPress]))
}

fn drone_button2_click() -> View {
    DroneBench::after(|bench| {
        bench.events(&[ControlEvent::Button2Press, ControlEvent::ClickPress]);
    })
}

/// Back from another layer, one knob has moved and taken its control over and the other has not.
fn drone_one_knob_waiting() -> View {
    let mut bench = DroneBench::new();
    bench.events(&[ControlEvent::Button2Press]);
    bench.run(50);
    bench.knobs = [0.9, 0.3];
    bench.run(50);
    bench.events(&[ControlEvent::Button2Release]);
    bench.run(50);
    bench.knobs[1] = 0.35;
    bench.run(1100);
    bench.view
}

fn drone_echo_off() -> View {
    let mut bench = DroneBench::new();
    bench.events(&TAP);
    bench.run(1100);
    bench.view
}

/// Every text on the screen at its longest.
fn drone_full() -> View {
    let mut bench = DroneBench::new();
    bench.events(&[ControlEvent::Button2Press, ControlEvent::ClickPress]);
    bench.overrides = vec![
        ("echo_mix", 1.0),
        ("echo_length_ms", 1600.0),
        ("echo_feedback", 0.95),
    ];
    // C#3 less 48 cents.
    bench.meters.pedal = sounding(134.8);
    bench.meters.load = Some(Load {
        last_pct: Some(100),
        worst_pct: Some(104),
        idle_pct: Some(100),
        lowest_idle_pct: Some(100),
        audio_stopped: false,
    });
    bench.run(1100);
    bench.view
}

fn drone_value_cutoff() -> View {
    DroneBench::after(|bench| bench.knobs[0] = 0.62)
}

fn drone_value_resonance() -> View {
    DroneBench::after(|bench| bench.events(&[ControlEvent::EncoderDelta(3)]))
}

fn drone_value_length() -> View {
    DroneBench::after(|bench| {
        bench.events(&[ControlEvent::Button2Press, ControlEvent::EncoderDelta(-4)]);
    })
}

fn drone_value_echo() -> View {
    DroneBench::after(|bench| bench.events(&TAP))
}

/// Name (also the golden's file stem) and view of one screen.
pub type Screen = (&'static str, fn() -> View);

macro_rules! screens {
    ($($name:ident),* $(,)?) => { &[$((stringify!($name), $name as fn() -> View)),*] };
}

pub const SCREENS: &[Screen] = screens![
    home_manual,
    home_tracked,
    home_fine,
    home_after_recall,
    home_load_full,
    home_load_unavailable,
    home_audio_stopped,
    value_root,
    value_structure,
    value_damping,
    value_preset,
    value_root_source,
    value_offset,
    value_follower_release,
    slot,
    recalled,
    saved,
    failed,
    drone_home,
    drone_nothing_recent,
    drone_waiting,
    drone_sounding,
    drone_no_root,
    drone_button2,
    drone_click,
    drone_button2_click,
    drone_one_knob_waiting,
    drone_echo_off,
    drone_full,
    drone_value_cutoff,
    drone_value_resonance,
    drone_value_length,
    drone_value_echo,
];
