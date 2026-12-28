//! Which screen is up and when it is drawn again.

#[allow(dead_code)]
mod screens;

use asperitas_dsp::RESONATOR_CONTROL_PARAMS;
use asperitas_pod::encoder::ControlEvent::{
    Button1Press, Button2Press, Button2Release, ClickPress, EncoderDelta,
};
use asperitas_pod::load::Load;
use asperitas_pod::preset_gesture::PresetOutcome;
use asperitas_pod::resonator_surface::{led_root_colour, ROOT_COLOURS};
use asperitas_ui::{
    draw, Bar, Home, Note, Power, RootStatus, View, DIM_AFTER_MS, HEIGHT, OFF_AFTER_MS, OVERLAY_MS,
    WIDTH,
};
use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::Rectangle};
use screens::Bench;

fn home(bench: &Bench) -> &Home {
    match &bench.view {
        View::Home(home) => home,
        other => panic!("not home: {other:?}"),
    }
}

fn overlay(bench: &Bench) -> (&'static str, &str) {
    match &bench.view {
        View::Value(value) => (value.label, &value.text),
        other => panic!("not a value overlay: {other:?}"),
    }
}

#[test]
fn boot_shows_home_without_an_overlay() {
    let mut bench = Bench::new();
    home(&bench);
    assert!(!bench.run(2000));
}

#[test]
fn an_overlay_starts_extends_and_ends() {
    let mut bench = Bench::new();
    bench.events(&[EncoderDelta(1)]);
    bench.run(50);
    assert_eq!(overlay(&bench), ("ROOT", "A#2 +0c"));
    bench.run(OVERLAY_MS - 50);
    assert_eq!(overlay(&bench).0, "ROOT");
    // A further change starts the time again.
    bench.events(&[EncoderDelta(1)]);
    bench.run(50);
    assert_eq!(overlay(&bench), ("ROOT", "B2 +0c"));
    bench.run(OVERLAY_MS - 50);
    assert_eq!(overlay(&bench).0, "ROOT");
    assert!(bench.run(50));
    home(&bench);
}

#[test]
fn knob_noise_never_opens_an_overlay_and_a_slow_turn_does() {
    for (knob, label) in [(0, "STRUCTURE"), (1, "DAMPING")] {
        let mut bench = Bench::new();
        let rest = bench.knobs[knob];
        for i in 0..200 {
            bench.knobs[knob] = rest + if i % 2 == 0 { 0.009 } else { -0.009 };
            bench.run(50);
            home(&bench);
        }
        // Steps of 0.1 %, each far below the threshold.
        let mut steps = 0;
        bench.knobs[knob] = rest;
        while matches!(bench.view, View::Home(_)) {
            steps += 1;
            bench.knobs[knob] = rest + 0.001 * steps as f32;
            bench.run(50);
        }
        assert!((10..=11).contains(&steps), "{steps}");
        assert_eq!(overlay(&bench).0, label);
    }
}

#[test]
fn an_open_overlay_follows_the_value_below_the_threshold() {
    let mut bench = Bench::new();
    bench.knobs[0] = 0.5;
    bench.run(50);
    assert_eq!(overlay(&bench), ("STRUCTURE", "50 %"));
    bench.knobs[0] = 0.506;
    bench.run(50);
    assert_eq!(overlay(&bench), ("STRUCTURE", "51 %"));
}

#[test]
fn a_recall_shows_its_result_then_ticks_until_each_knob_takes_over() {
    let mut bench = Bench::new();
    assert_eq!(home(&bench).structure.tick, None);
    bench.recall();
    bench.run(50);
    assert_eq!(bench.view, View::Result(PresetOutcome::Recalled));
    while bench.view == View::Result(PresetOutcome::Recalled) {
        bench.run(50);
    }
    // Home at once: the recalled values open no overlay.
    let shown = home(&bench);
    let (structure, damping) = (shown.structure, shown.damping);
    // The bar is at the recalled value and the tick at the knob.
    assert!(structure.tick.unwrap() < structure.fill);
    assert!(damping.tick.unwrap() > damping.fill);

    bench.knobs[0] += 0.03;
    bench.run(50);
    assert_eq!(overlay(&bench), ("STRUCTURE", "33 %"));
    bench.run(OVERLAY_MS);
    assert_eq!(home(&bench).structure.tick, None);
    assert_eq!(home(&bench).damping, damping);
    bench.knobs[1] -= 0.03;
    bench.run(50 + OVERLAY_MS);
    assert_eq!(home(&bench).damping.tick, None);
}

#[test]
fn a_load_change_draws_and_an_equal_one_does_not() {
    let mut bench = Bench::new();
    bench.meters.load = Some(screens::LOAD);
    assert!(!bench.snapshot());
    bench.meters.load = Some(Load {
        idle_pct: Some(30),
        ..screens::LOAD
    });
    assert!(bench.snapshot());
    assert!(!bench.snapshot());
}

#[test]
fn only_a_visible_change_draws() {
    let mut bench = Bench::new();
    assert!(!bench.snapshot());
    // Less than the rounding of the bars, the meters and the note.
    bench.knobs[0] += 0.0001;
    bench.meters.input_peak *= 1.0001;
    bench.meters.follower_level += 0.0001;
    bench.meters.effective_root_hz = 300.0; // not shown while manual
    assert!(!bench.run(50));
    bench.meters.follower_level += 0.1;
    assert!(bench.run(50));
    assert!(!bench.run(50));
    // Meters move nothing under an overlay.
    bench.events(&[EncoderDelta(1)]);
    assert!(bench.run(50));
    bench.meters.input_peak = 1.0;
    assert!(!bench.run(50));
}

#[test]
fn a_tap_of_button_two_never_shows_the_slot() {
    let mut bench = Bench::new();
    bench.events(&[Button2Press]);
    bench.run(250);
    home(&bench);
    bench.events(&[Button2Release]);
    bench.run(50);
    assert_eq!(overlay(&bench), ("ROOT SOURCE", "TRACKED"));
}

#[test]
fn letting_go_once_the_slot_shows_does_nothing() {
    let mut bench = Bench::new();
    bench.events(&[Button2Press]);
    bench.run(300);
    assert_eq!(bench.view, View::Slot(1));
    bench.events(&[Button2Release]);
    bench.run(50);
    assert_eq!(home(&bench).root, RootStatus::Manual);
}

#[test]
fn only_amounts_have_a_bar() {
    for (name, value, bar) in [
        ("excitation_preset", 2.0, false),
        ("root_source", 2.0, false),
        ("root_offset_semitones", 3.0, true),
        ("spread", 0.5, true),
    ] {
        let mut bench = Bench::new();
        bench.overrides.push((name, value));
        bench.run(50);
        let View::Value(shown) = &bench.view else {
            panic!("{name}: no overlay");
        };
        assert_eq!(shown.fill.is_some(), bar, "{name}");
    }
}

#[test]
fn holding_button_two_shows_the_slot_over_a_value() {
    let mut bench = Bench::new();
    bench.events(&[EncoderDelta(1)]);
    bench.run(50);
    bench.events(&[Button2Press, EncoderDelta(-1)]);
    bench.run(50);
    assert_eq!(bench.view, View::Slot(4));
    bench.events(&[Button2Release]);
    bench.run(50);
    assert_eq!(home(&bench).slot, 4);
}

#[test]
fn button_one_names_the_preset_and_not_its_modulation() {
    let mut bench = Bench::new();
    // Off the preset's own row, so button 1 moves a modulation control as well.
    bench.recall();
    bench.run(1100);
    bench.events(&[Button1Press]);
    bench.run(50);
    assert_eq!(overlay(&bench), ("EXCITATION PRESET", "3/3"));
}

#[test]
fn host_overrides_show() {
    let mut bench = Bench::new();
    bench.overrides = vec![("structure", 1.0), ("root_source", 2.0)];
    bench.overrides.push(("root_offset_semitones", -5.0));
    bench.run(50);
    assert_eq!(overlay(&bench), ("STRUCTURE", "100 %"));
    bench.run(OVERLAY_MS);
    let shown = home(&bench);
    assert_eq!(shown.root, RootStatus::Tracked { offset_cents: -500 });
    // The effective root, 196 Hz.
    assert_eq!(shown.note, Note::from_hz(196.0));
}

#[test]
fn the_offset_is_one_control_in_semitones_and_cents() {
    let mut bench = Bench::new();
    bench.events(&[Button2Press, Button2Release, ClickPress, EncoderDelta(60)]);
    bench.run(50 + OVERLAY_MS);
    assert!(home(&bench).fine);
    bench.events(&[EncoderDelta(-120)]);
    bench.run(50);
    assert_eq!(overlay(&bench), ("ROOT OFFSET", "-60c"));
    bench.events(&[EncoderDelta(-100)]);
    bench.run(50);
    assert_eq!(overlay(&bench).1, "-1st -60c");
    bench.events(&[EncoderDelta(-40)]);
    bench.run(50);
    assert_eq!(overlay(&bench).1, "-2 st");
    bench.events(&[EncoderDelta(100), EncoderDelta(100)]);
    bench.run(50);
    assert_eq!(overlay(&bench).1, "+0 st");
}

#[test]
fn values_read_in_their_own_units() {
    for (name, value, want) in [
        ("spread", 0.5, "50 %"),
        ("walk_depth", 1.0, "100 %"),
        ("follower_attack_ms", 0.1, "0.1 ms"),
        ("follower_attack_ms", 9.94, "9.9 ms"),
        ("follower_attack_ms", 9.96, "10 ms"),
        ("follower_release_ms", 5000.0, "5000 ms"),
        ("walk_rate_hz", 0.01, "0.01 Hz"),
        ("walk_rate_hz", 20.0, "20.00 Hz"),
        ("root_offset_semitones", -48.0, "-48 st"),
    ] {
        let mut bench = Bench::new();
        bench.overrides.push((name, value));
        bench.run(50);
        assert_eq!(overlay(&bench).1, want, "{name}");
    }
}

#[test]
fn a_note_is_the_led_colours_pitch_class_with_cents() {
    let note = |hz| Note::from_hz(hz).unwrap();
    assert_eq!(
        note(440.0),
        Note {
            class: 9,
            octave: 4,
            cents: 0
        }
    );
    // Half a semitone up belongs to the next note.
    let sharp = |cents: f32| note(440.0 * 2f32.powf(cents / 1200.0));
    assert_eq!((sharp(49.0).class, sharp(49.0).cents), (9, 49));
    assert_eq!((sharp(50.0).class, sharp(50.0).cents), (10, -50));
    // B to C carries into the octave.
    let c5 = note(440.0 * 2f32.powf(2.9 / 12.0));
    assert_eq!((c5.class, c5.octave, c5.cents), (0, 5, -10));
    for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, 1.0, 1e9] {
        assert_eq!(Note::from_hz(bad), None, "{bad}");
    }
    // 20 Hz to 2 kHz in steps of 10 cents, away from the semitone boundaries.
    let spec = &RESONATOR_CONTROL_PARAMS[0];
    let mut hz = spec.min;
    while hz <= spec.max {
        let n = note(hz);
        if n.cents.abs() < 48 {
            assert_eq!(ROOT_COLOURS[usize::from(n.class)], led_root_colour(hz));
        }
        hz *= 2f32.powf(10.0 / 1200.0);
    }
}

#[test]
fn meters_span_their_range_and_ignore_nan() {
    let levels = |peak, follower| {
        let mut bench = Bench::new();
        bench.meters.input_peak = peak;
        bench.meters.follower_level = follower;
        bench.run(50);
        (home(&bench).input, home(&bench).follower)
    };
    let full = levels(1.0, 1.0);
    assert_eq!(full.0, full.1);
    assert_eq!(levels(2.0, 2.0), full);
    assert_eq!(levels(0.0, 0.0), (0, 0));
    assert_eq!(levels(0.001, -1.0), (0, 0));
    assert_eq!(levels(f32::NAN, f32::NAN), (0, 0));
    // -30 dBFS is the middle.
    assert_eq!(levels(0.031_623, 0.5), (full.0 / 2, full.1 / 2));
}

/// A screen that refuses pixels outside it.
struct Strict;

impl OriginDimensions for Strict {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for Strict {
    type Color = BinaryColor;
    type Error = Point;

    fn draw_iter<I: IntoIterator<Item = Pixel<BinaryColor>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Point> {
        let screen = Rectangle::new(Point::zero(), self.size());
        for Pixel(at, _) in pixels {
            if !screen.contains(at) {
                return Err(at);
            }
        }
        Ok(())
    }
}

#[test]
fn nothing_is_drawn_off_the_screen() {
    // The widest home screen and the bars and ticks at both ends.
    let full = Home {
        note: Some(Note {
            class: 1,
            octave: -1,
            cents: -50,
        }),
        root: RootStatus::Tracked {
            offset_cents: -4799,
        },
        fine: true,
        structure: Bar {
            fill: 0,
            tick: Some(0),
        },
        damping: Bar {
            fill: 0,
            tick: Some(0),
        },
        preset: 3,
        slot: 4,
        input: 0,
        follower: 0,
        load: Some(Load {
            last_pct: Some(u16::MAX),
            worst_pct: Some(u16::MAX),
            idle_pct: Some(u16::MAX),
            lowest_idle_pct: Some(u16::MAX),
            audio_stopped: false,
        }),
    };
    assert_eq!(draw(&View::Home(full), &mut Strict), Ok(()));

    let mut bench = Bench::new();
    bench.recall();
    bench.knobs = [1.0, 1.0];
    bench.surface.positions(bench.knobs);
    bench.recall();
    bench.meters.input_peak = 1.0;
    bench.meters.follower_level = 1.0;
    bench.run(1100);
    assert!(home(&bench).structure.tick.is_some());
    assert_eq!(draw(&bench.view, &mut Strict), Ok(()));

    for (_, view) in screens::SCREENS {
        assert_eq!(draw(&view(), &mut Strict), Ok(()));
    }
    // Every control's overlay at both ends of its range.
    for spec in &RESONATOR_CONTROL_PARAMS {
        for value in [spec.min, spec.max] {
            let mut bench = Bench::new();
            bench.overrides.push((spec.name, value));
            bench.run(50);
            assert_eq!(draw(&bench.view, &mut Strict), Ok(()), "{}", spec.name);
        }
    }
}

#[test]
fn an_idle_screen_dims_then_goes_off_and_a_control_wakes_it() {
    let mut bench = Bench::new();
    bench.meters.input_peak = 0.0;
    bench.run(DIM_AFTER_MS - 100);
    assert_eq!(bench.ui.power(), Power::On);
    assert!(bench.run(100), "dimming draws the screen again");
    assert_eq!(bench.ui.power(), Power::Dim);
    bench.run(OFF_AFTER_MS - DIM_AFTER_MS);
    assert_eq!(bench.ui.power(), Power::Off);
    assert!(!bench.run(1000));
    bench.events(&[EncoderDelta(1)]);
    assert!(bench.run(50));
    assert_eq!(bench.ui.power(), Power::On);
    assert_eq!(overlay(&bench).0, "ROOT");
}

#[test]
fn audio_keeps_the_screen_on_and_wakes_it_with_the_same_picture_drawn_again() {
    let mut bench = Bench::new();
    bench.meters.input_peak = 0.01;
    bench.run(2 * OFF_AFTER_MS);
    assert_eq!(bench.ui.power(), Power::On);
    // Below -50 dBFS is not activity.
    bench.meters.input_peak = 0.001;
    bench.run(OFF_AFTER_MS + 100);
    assert_eq!(bench.ui.power(), Power::Off);
    bench.meters.input_peak = 0.01;
    assert!(bench.run(50));
    assert_eq!(bench.ui.power(), Power::On);
}
