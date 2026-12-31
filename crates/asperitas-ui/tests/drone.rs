//! The pedal drone's screens: what they show and when they are drawn again.

#[allow(dead_code)]
mod screens;

use asperitas_dsp::PedalState;
use asperitas_pod::encoder::ControlEvent::{
    Button2Press, Button2Release, ClickPress, ClickRelease, EncoderDelta,
};
use asperitas_ui::{DroneHome, Pedal, Power, View, DIM_AFTER_MS, OFF_AFTER_MS, OVERLAY_MS};
use screens::{sounding, DroneBench};

fn home(bench: &DroneBench) -> &DroneHome {
    match &bench.view {
        View::Drone(home) => home,
        other => panic!("not home: {other:?}"),
    }
}

fn overlay(bench: &DroneBench) -> (&'static str, &str) {
    match &bench.view {
        View::Value(value) => (value.label, &value.text),
        other => panic!("not a value overlay: {other:?}"),
    }
}

#[test]
fn the_pedal_and_its_root_show() {
    let up = PedalState::Up;
    for (pedal, recent, want, note) in [
        (up, None, Pedal::Up, None),
        (up, Some(110.0), Pedal::Up, Some("A2")),
        // The pad's root, whatever was played since.
        (sounding(110.0), Some(98.0), Pedal::Sounding, Some("A2")),
        (
            PedalState::Waiting { event: 3 },
            Some(98.0),
            Pedal::Waiting,
            None,
        ),
        (PedalState::Silent, Some(98.0), Pedal::NoRoot, None),
    ] {
        let mut bench = DroneBench::new();
        bench.meters.pedal = pedal;
        bench.meters.recent_hz = recent;
        bench.run(50);
        assert_eq!(home(&bench).pedal, want);
        let shown = home(&bench).note.map(|n| (n.class, n.octave, n.cents));
        assert_eq!(shown, note.map(|_| (9, 2, 0)), "{pedal:?}");
    }
}

#[test]
fn the_layer_shows_while_it_is_held() {
    for (events, held, knobs, encoder) in [
        (&[][..], None, ["CUTOFF", "LEVEL"], "ENC RESO 15%"),
        (
            &[Button2Press],
            Some("B2"),
            ["ATTACK", "RELEASE"],
            "ENC LENGTH",
        ),
        (
            &[ClickPress],
            Some("CLICK"),
            ["DECAY", "SUSTAIN"],
            "ENC RESO 15%",
        ),
        (
            &[Button2Press, ClickPress],
            Some("B2+CLICK"),
            ["ECHO MIX", "FEEDBACK"],
            "ENC LENGTH",
        ),
    ] {
        let mut bench = DroneBench::new();
        bench.events(events);
        bench.run(50);
        let shown = home(&bench);
        assert_eq!(shown.held, held);
        assert_eq!([shown.knobs[0].label, shown.knobs[1].label], knobs);
        assert_eq!(shown.encoder, encoder);
    }
}

#[test]
fn a_tick_marks_each_knob_that_has_not_taken_its_control_over() {
    let mut bench = DroneBench::new();
    let ticks = |bench: &DroneBench| [0, 1].map(|k| home(bench).knobs[k].bar.tick.is_some());
    assert_eq!(ticks(&bench), [false, false]);
    bench.events(&[Button2Press]);
    bench.run(50);
    assert_eq!(ticks(&bench), [true, true]);
    bench.knobs[0] += 0.03;
    bench.run(50 + OVERLAY_MS);
    assert_eq!(ticks(&bench), [false, true]);
    bench.events(&[Button2Release]);
    bench.run(50);
    assert_eq!(ticks(&bench), [true, true]);
}

#[test]
fn a_change_opens_its_value_and_a_button_or_the_pedal_brings_home_back() {
    let mut bench = DroneBench::new();
    bench.knobs[0] = 0.5;
    bench.run(50);
    assert_eq!(overlay(&bench), ("CUTOFF", "850 Hz"));
    bench.run(OVERLAY_MS - 50);
    assert_eq!(overlay(&bench).0, "CUTOFF");
    bench.run(50);
    home(&bench);

    bench.events(&[EncoderDelta(1)]);
    bench.run(50);
    assert_eq!(overlay(&bench), ("RESONANCE", "20%"));
    bench.events(&[ClickPress]);
    bench.run(50);
    assert_eq!(home(&bench).held, Some("CLICK"));

    bench.events(&[ClickRelease, EncoderDelta(1)]);
    bench.run(50);
    assert_eq!(overlay(&bench), ("RESONANCE", "25%"));
    bench.meters.pedal = sounding(110.0);
    bench.run(50);
    assert_eq!(home(&bench).pedal, Pedal::Sounding);
}

#[test]
fn a_tap_shows_the_echo_switching() {
    let mut bench = DroneBench::new();
    for (word, on) in [("OFF", false), ("ON", true)] {
        bench.events(&[Button2Press]);
        bench.run(100);
        bench.events(&[Button2Release]);
        bench.run(50);
        assert_eq!(overlay(&bench), ("ECHO", word));
        bench.run(OVERLAY_MS);
        assert_eq!(home(&bench).echo.on, on);
    }
}

#[test]
fn values_read_in_their_own_units() {
    for (name, value, label, text) in [
        ("level_db", -60.0, "LEVEL", "-60 dB"),
        ("cutoff_hz", 64.0, "CUTOFF", "64 Hz"),
        ("cutoff_hz", 996.0, "CUTOFF", "1.0 kHz"),
        ("cutoff_hz", 12_000.0, "CUTOFF", "12 kHz"),
        ("attack_ms", 12.0, "ATTACK", "12 ms"),
        ("release_ms", 9_970.0, "RELEASE", "10 s"),
        ("sustain", 0.5, "SUSTAIN", "50%"),
        ("detune_cents", 12.0, "DETUNE", "12 c"),
        ("saw", 0.6, "SAW", "60%"),
        ("echo_length_ms", 437.0, "ECHO LENGTH", "437 ms"),
        ("echo_mix", 0.2, "ECHO MIX", "20%"),
        ("echo_feedback", 0.95, "FEEDBACK", "95%"),
        ("reverb_decay", 0.1, "REVERB DECAY", "10%"),
    ] {
        let mut bench = DroneBench::new();
        bench.overrides.push((name, value));
        bench.run(50);
        assert_eq!(overlay(&bench), (label, text), "{name}");
    }
}

#[test]
fn every_control_but_the_pedal_opens_a_value_named_after_it() {
    for spec in asperitas_dsp::DRONE_ECHO_PARAMS {
        let mut bench = DroneBench::new();
        let far = if spec.to_normalised(spec.default) < 0.5 {
            spec.max
        } else {
            spec.min
        };
        bench.overrides.push((spec.name, far));
        bench.run(50);
        if spec.name == "gate" {
            home(&bench);
            continue;
        }
        let word = spec.name.split('_').next().unwrap().to_uppercase();
        let (label, _) = overlay(&bench);
        assert!(
            label.starts_with(&word) || (label == "FEEDBACK" && spec.name == "echo_feedback"),
            "{} shows {label}",
            spec.name
        );
    }
}

/// The processor has little time left, so a screen nobody touches must not be drawn.
#[test]
fn knobs_at_rest_draw_nothing() {
    for start in 0..100 {
        let mut bench = DroneBench::new();
        let rest = [0.01 * start as f32, 1.0 - 0.01 * start as f32];
        bench.knobs = rest;
        // With ticks and without.
        if start % 2 == 0 {
            bench.events(&[Button2Press]);
        }
        // Several times the noise of the knobs.
        let noisy =
            |i: usize| rest.map(|knob| knob + if i.is_multiple_of(2) { 0.0004 } else { -0.0004 });
        // A knob that stopped right at the overlay's threshold may still open it once.
        for i in 0..60 {
            bench.knobs = noisy(i);
            bench.run(50);
        }
        for i in 0..20 {
            bench.knobs = noisy(i);
            assert!(!bench.run(50), "{start}");
        }
    }
}

#[test]
fn an_idle_screen_goes_off_unless_the_pedal_is_down() {
    let quiet = || {
        let mut bench = DroneBench::new();
        bench.meters.input_peak = 0.0;
        bench
    };
    let mut bench = quiet();
    bench.run(DIM_AFTER_MS);
    assert_eq!(bench.ui.power(), Power::Dim);
    bench.run(OFF_AFTER_MS - DIM_AFTER_MS);
    assert_eq!(bench.ui.power(), Power::Off);
    // Holding a button is enough, though it changes no control.
    bench.events(&[ClickPress]);
    assert!(bench.run(50));
    assert_eq!(bench.ui.power(), Power::On);

    let mut bench = quiet();
    bench.meters.pedal = sounding(110.0);
    bench.run(2 * OFF_AFTER_MS);
    assert_eq!(bench.ui.power(), Power::On);
}
