//! Every screen, enlarged and captioned, in one PNG for review.
//!
//! `cargo run -p asperitas-ui --example contact_sheet -- [out.png]`, by default
//! `target/contact_sheet.png` in the current directory.

#[allow(dead_code)]
#[path = "../tests/screens/mod.rs"]
mod screens;

use asperitas_ui::{HEIGHT, WIDTH};
use embedded_graphics::{
    mono_font::{ascii::FONT_10X20, MonoTextStyle},
    pixelcolor::Gray8,
    prelude::*,
    primitives::Rectangle,
    text::{Baseline, Text},
};
use embedded_graphics_simulator::{OutputSettings, SimulatorDisplay};
use screens::{render, SCREENS};

const SCALE: u32 = 4;
const COLUMNS: u32 = 3;
const GAP: u32 = 24;
const CAPTION: u32 = 28;
const CELL: Size = Size::new(WIDTH * SCALE + GAP, HEIGHT * SCALE + CAPTION + GAP);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "target/contact_sheet.png".into());
    let rows = (SCREENS.len() as u32).div_ceil(COLUMNS);
    let size = Size::new(COLUMNS * CELL.width + GAP, rows * CELL.height + GAP);
    // Grey around the screens, so their edges show.
    let mut sheet = SimulatorDisplay::with_default_color(size, Gray8::new(70));

    for (i, (name, view)) in (0u32..).zip(SCREENS) {
        let at = Point::new(
            (GAP + i % COLUMNS * CELL.width) as i32,
            (GAP + i / COLUMNS * CELL.height) as i32,
        );
        let caption = MonoTextStyle::new(&FONT_10X20, Gray8::WHITE);
        Text::with_baseline(name, at, caption, Baseline::Top).draw(&mut sheet)?;
        let screen = render(&view());
        for pixel in screen.bounding_box().points() {
            let corner = at + Point::new(0, CAPTION as i32) + pixel * SCALE as i32;
            let area = Rectangle::new(corner, Size::new_equal(SCALE));
            sheet.fill_solid(&area, screen.get_pixel(pixel).into())?;
        }
    }
    sheet
        .to_grayscale_output_image(&OutputSettings::default())
        .save_png(&out)?;
    println!("{} screens in {out}", SCREENS.len());
    Ok(())
}
