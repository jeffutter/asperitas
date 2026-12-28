//! Every screen of the display, each reached by driving the real control surface through `Ui`.
//! Shared by the golden test and the contact sheet example, so both show the same set.

use asperitas_dsp::ResonatorControls;
use asperitas_pod::encoder::ControlEvent;
use asperitas_pod::load::Load;
use asperitas_pod::preset_gesture::PresetOutcome;
use asperitas_pod::resonator_surface::ResonatorSurface;
use asperitas_ui::{draw, Meters, Ui, UiSnapshot, View, HEIGHT, WIDTH};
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
];
