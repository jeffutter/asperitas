//! The Pod's 128x64 monochrome display: what it shows and how it is drawn. No hardware types.
//!
//! Data goes one way. A [`UiSnapshot`] of the resonator's control surface, or a `DroneSnapshot` of the
//! pedal drone's, goes into [`Ui::update`], which gives a [`View`] when the screen has to change, and [`draw`] puts a `View` on any
//! `DrawTarget<Color = BinaryColor>`. All rounding to pixels and digits happens in the `View`, so
//! two equal views are the same picture.
//!
//! The screens are described in `docs/reference/display.md`.

#![no_std]

mod draw;
#[cfg(feature = "pedal-drone")]
mod drone;
mod snapshot;
mod ui;

pub use draw::{badge, bar, draw, meter, note};
#[cfg(feature = "pedal-drone")]
pub use drone::{DroneHome, DroneMeters, DroneSnapshot, EchoLine, KnobLine, Pedal};
pub use snapshot::{Meters, UiSnapshot};
pub use ui::{
    Bar, Home, Note, Power, RootStatus, Source, Ui, Value, View, DIM_AFTER_MS, OFF_AFTER_MS,
    OVERLAY_MS,
};

/// Screen width in pixels.
pub const WIDTH: u32 = 128;
/// Screen height in pixels.
pub const HEIGHT: u32 = 64;
