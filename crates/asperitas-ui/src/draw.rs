//! Drawing a [`View`], and the widgets the screens are made of.

use crate::ui::{offset_text, Bar, Home, Note, RootStatus, Value, View};
use crate::{HEIGHT, WIDTH};
use asperitas_pod::load::Load;
use asperitas_pod::preset_gesture::PresetOutcome;
use core::fmt::Write;
use embedded_graphics::{
    mono_font::{
        ascii::{FONT_10X20, FONT_5X8, FONT_6X10},
        MonoFont, MonoTextStyle,
    },
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
    text::{Alignment, Baseline, Text, TextStyleBuilder},
};
use heapless::String;

const RIGHT: i32 = WIDTH as i32;
const CENTRE: i32 = RIGHT / 2;
/// Right edge of right-aligned text, two pixels in from the screen's.
const TEXT_RIGHT: i32 = RIGHT - 2;

/// Left edge of the home screen's bars and meters; their labels sit to the left of it.
const HOME_BAR_X: i32 = 34;
const HOME_METER_X: i32 = 56;
/// Inside width of a home screen bar, between its two border pixels.
pub(crate) const BAR_FILL: u32 = WIDTH - HOME_BAR_X as u32 - 2;
/// Width of a home screen meter.
pub(crate) const METER_FILL: u32 = WIDTH - HOME_METER_X as u32;
/// Inside width of the value overlay's bar.
pub(crate) const WIDE_FILL: u32 = WIDTH - 2;

/// Left edge of the bars on the drone's home screen, whose width leaves room for the value.
#[cfg(feature = "pedal-drone")]
const DRONE_BAR_X: i32 = 42;
/// Inside width of a bar on the drone's home screen.
#[cfg(feature = "pedal-drone")]
pub(crate) const DRONE_BAR_FILL: u32 = 44;

/// Lit pixels of a meter segment, and the segment's pitch.
const SEGMENT: (u32, u32) = (3, 4);

fn text<D: DrawTarget<Color = BinaryColor>>(
    target: &mut D,
    text: &str,
    at: Point,
    font: &'static MonoFont<'static>,
    alignment: Alignment,
) -> Result<(), D::Error> {
    let style = TextStyleBuilder::new()
        .baseline(Baseline::Top)
        .alignment(alignment)
        .build();
    Text::with_text_style(text, at, MonoTextStyle::new(font, BinaryColor::On), style)
        .draw(target)
        .map(|_| ())
}

fn fill<D: DrawTarget<Color = BinaryColor>>(
    target: &mut D,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<(), D::Error> {
    target.fill_solid(
        &Rectangle::new(Point::new(x, y), Size::new(width, height)),
        BinaryColor::On,
    )
}

/// An outlined bar in `area` for a control's setting. The tick is a line through the bar that stands
/// out two pixels above and below it.
pub fn bar<D: DrawTarget<Color = BinaryColor>>(
    target: &mut D,
    area: Rectangle,
    bar: Bar,
) -> Result<(), D::Error> {
    area.into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
        .draw(target)?;
    let Point { x, y } = area.top_left;
    fill(target, x + 1, y + 1, bar.fill, area.size.height - 2)?;
    if let Some(tick) = bar.tick {
        fill(target, x + 1 + tick as i32, y - 2, 1, area.size.height + 4)?;
    }
    Ok(())
}

/// A level meter in `area`: segments up to `level` pixels, over a base line that marks the full
/// range.
pub fn meter<D: DrawTarget<Color = BinaryColor>>(
    target: &mut D,
    area: Rectangle,
    level: u32,
) -> Result<(), D::Error> {
    let Point { x, y } = area.top_left;
    let (lit, pitch) = SEGMENT;
    fill(
        target,
        x,
        y + area.size.height as i32 - 1,
        area.size.width,
        1,
    )?;
    for start in (0..level).step_by(pitch as usize) {
        let width = lit.min(level - start);
        fill(target, x + start as i32, y, width, area.size.height)?;
    }
    Ok(())
}

fn badge_width(text: &str) -> u32 {
    text.len() as u32 * FONT_5X8.character_size.width + 3
}

/// Small dark text on a lit box whose top left corner is `at`. Nine pixels high.
pub fn badge<D: DrawTarget<Color = BinaryColor>>(
    target: &mut D,
    at: Point,
    text: &str,
) -> Result<(), D::Error> {
    let font = &FONT_5X8;
    fill(target, at.x, at.y, badge_width(text), 9)?;
    Text::with_baseline(
        text,
        at + Point::new(2, 1),
        MonoTextStyle::new(font, BinaryColor::Off),
        Baseline::Top,
    )
    .draw(target)
    .map(|_| ())
}

/// A note name in large type with its cents beside it, or `--` for no note. At most 66 by 20 pixels.
pub fn note<D: DrawTarget<Color = BinaryColor>>(
    target: &mut D,
    at: Point,
    note: Option<Note>,
) -> Result<(), D::Error> {
    let Some(note) = note else {
        return text(target, "--", at, &FONT_10X20, Alignment::Left);
    };
    let name = note.name();
    text(target, &name, at, &FONT_10X20, Alignment::Left)?;
    let mut cents = String::<4>::new();
    let _ = write!(cents, "{:+}c", note.cents);
    let x = name.len() as i32 * FONT_10X20.character_size.width as i32;
    text(
        target,
        &cents,
        at + Point::new(x + 2, 0),
        &FONT_6X10,
        Alignment::Left,
    )
}

/// Clear `target` and draw `view` on it. The target is [`WIDTH`] by [`HEIGHT`] pixels.
pub fn draw<D: DrawTarget<Color = BinaryColor>>(
    view: &View,
    target: &mut D,
) -> Result<(), D::Error> {
    target.clear(BinaryColor::Off)?;
    match view {
        View::Home(home) => draw_home(home, target),
        #[cfg(feature = "pedal-drone")]
        View::Drone(home) => draw_drone(home, target),
        View::Value(value) => draw_value(value, target),
        View::Slot(slot) => {
            let mut title = String::<8>::new();
            let _ = write!(title, "SLOT {slot}");
            let centre = |y| Point::new(CENTRE, y);
            text(target, &title, centre(3), &FONT_10X20, Alignment::Center)?;
            let (font, middle) = (&FONT_6X10, Alignment::Center);
            text(target, "click: recall", centre(34), font, middle)?;
            text(target, "hold: save", centre(48), font, middle)
        }
        View::Result(outcome) => {
            let word = match outcome {
                PresetOutcome::Recalled => "RECALLED",
                PresetOutcome::Saved => "SAVED",
                PresetOutcome::Failed => "FAILED",
            };
            let at = Point::new(CENTRE, (HEIGHT as i32 - 20) / 2);
            text(target, word, at, &FONT_10X20, Alignment::Center)
        }
    }
}

fn draw_home<D: DrawTarget<Color = BinaryColor>>(
    home: &Home,
    target: &mut D,
) -> Result<(), D::Error> {
    let small = |target: &mut D, label: &str, x: i32, y: i32| {
        text(target, label, Point::new(x, y), &FONT_5X8, Alignment::Left)
    };

    note(target, Point::zero(), home.note)?;
    // At most 14 characters, which clears the note beside it.
    let mut status = String::<14>::new();
    let _ = match home.root {
        RootStatus::Manual => status.push_str("MANUAL").map_err(|_| core::fmt::Error),
        RootStatus::Tracked { offset_cents } => {
            write!(status, "TRK {}", offset_text(offset_cents))
        }
    };
    let right = |y| Point::new(TEXT_RIGHT, y);
    text(target, &status, right(0), &FONT_5X8, Alignment::Right)?;
    if let Some(load) = home.load {
        text(
            target,
            &load_text(load),
            right(10),
            &FONT_5X8,
            Alignment::Right,
        )?;
    }
    if home.fine {
        badge(target, Point::new(0, 39), "FINE")?;
    }

    for (label, y, value) in [("STRUCT", 22, home.structure), ("DAMP", 31, home.damping)] {
        small(target, label, 0, y)?;
        let area = Rectangle::new(Point::new(HOME_BAR_X, y), Size::new(BAR_FILL + 2, 7));
        bar(target, area, value)?;
    }

    let mut line = String::<8>::new();
    for (label, number, y) in [("EXC", home.preset, 48), ("SLOT", home.slot, 56)] {
        line.clear();
        let _ = write!(line, "{label:<4} {number}");
        small(target, &line, 0, y)?;
    }
    for (label, y, level) in [("IN", 48, home.input), ("FOL", 56, home.follower)] {
        small(target, label, HOME_METER_X - 17, y)?;
        let area = Rectangle::new(Point::new(HOME_METER_X, y), Size::new(METER_FILL, 7));
        meter(target, area, level)?;
    }
    Ok(())
}

#[cfg(feature = "pedal-drone")]
fn draw_drone<D: DrawTarget<Color = BinaryColor>>(
    home: &crate::DroneHome,
    target: &mut D,
) -> Result<(), D::Error> {
    use crate::Pedal;

    let left = |target: &mut D, line: &str, y: i32| {
        text(target, line, Point::new(0, y), &FONT_5X8, Alignment::Left)
    };
    let right = |target: &mut D, line: &str, y: i32| {
        let at = Point::new(TEXT_RIGHT, y);
        text(target, line, at, &FONT_5X8, Alignment::Right)
    };

    note(target, Point::zero(), home.note)?;
    // Dark on light while the pedal is down.
    match home.pedal {
        Pedal::Up => right(target, "PEDAL UP", 1)?,
        Pedal::Waiting => right_badge(target, 0, "WAITING")?,
        Pedal::Sounding => right_badge(target, 0, "SOUNDING")?,
        Pedal::NoRoot => right_badge(target, 0, "NO ROOT")?,
    }
    if let Some(load) = home.load {
        right(target, &load_text(load), 10)?;
    }

    let echo = &home.echo;
    let mut line = String::<13>::new();
    left(target, if echo.on { "ECHO ON" } else { "ECHO OFF" }, 20)?;
    let _ = write!(line, "{} ms", echo.length_ms);
    right(target, &line, 20)?;
    line.clear();
    let _ = write!(line, "MIX {}%", echo.mix_pct);
    left(target, &line, 28)?;
    line.clear();
    let _ = write!(line, "FEEDBACK {}%", echo.feedback_pct);
    right(target, &line, 28)?;

    if let Some(held) = home.held {
        badge(target, Point::new(0, 36), held)?;
    }
    right(target, &home.encoder, 37)?;
    for (knob, y) in home.knobs.iter().zip([46, 55]) {
        left(target, knob.label, y)?;
        let area = Rectangle::new(Point::new(DRONE_BAR_X, y), Size::new(DRONE_BAR_FILL + 2, 7));
        bar(target, area, knob.bar)?;
        right(target, &knob.text, y)?;
    }
    Ok(())
}

/// A [`badge`] against the right edge of the screen.
#[cfg(feature = "pedal-drone")]
fn right_badge<D: DrawTarget<Color = BinaryColor>>(
    target: &mut D,
    y: i32,
    text: &str,
) -> Result<(), D::Error> {
    badge(
        target,
        Point::new(RIGHT - badge_width(text) as i32, y),
        text,
    )
}

/// Callback load as last/worst, then idle time as now/lowest, such as `C58/73 I31/12`: at most 17
/// characters.
fn load_text(load: Load) -> String<17> {
    let mut line = String::new();
    if load.audio_stopped {
        let _ = line.push_str("AUDIO STOPPED");
        return line;
    }
    let figure = |pct: Option<u16>| {
        let mut text = String::<3>::new();
        let _ = match pct {
            // Three digits are all the line has room for.
            Some(pct) => write!(text, "{}", pct.min(999)),
            None => text.push_str("--").map_err(|_| core::fmt::Error),
        };
        text
    };
    let _ = write!(
        line,
        "C{}/{} I{}/{}",
        figure(load.last_pct),
        figure(load.worst_pct),
        figure(load.idle_pct),
        figure(load.lowest_idle_pct),
    );
    line
}

fn draw_value<D: DrawTarget<Color = BinaryColor>>(
    value: &Value,
    target: &mut D,
) -> Result<(), D::Error> {
    text(
        target,
        value.label,
        Point::new(CENTRE, 2),
        &FONT_6X10,
        Alignment::Center,
    )?;
    let text_y = if value.fill.is_some() { 18 } else { 26 };
    text(
        target,
        &value.text,
        Point::new(CENTRE, text_y),
        &FONT_10X20,
        Alignment::Center,
    )?;
    let Some(fill) = value.fill else {
        return Ok(());
    };
    let area = Rectangle::new(Point::new(0, 46), Size::new(WIDTH, 14));
    bar(target, area, Bar { fill, tick: None })
}
