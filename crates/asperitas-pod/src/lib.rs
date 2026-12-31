//! Daisy Pod control surface drivers for Asperitas firmware.
//!
//! Provides control drivers for the Pod's encoder, knobs and LEDs. Firmware
//! passes board pins to them directly; there is no Pod pin map module.
//!
//! # Features
//!
//! - `pod-hw` — enables embassy-stm32 types (`Peri`, GPIO) for hardware builds.
//!   Without this feature the crate compiles to almost nothing on the host,
//!   matching the `asperitas-logging` pattern.
//! - `pedal-drone` — the Pod's mapping onto the pedal drone. Off by default because every firmware
//!   image links this crate, and one that does not run the drone must not shift.

#![no_std]

// ---------------------------------------------------------------------------
// Feature-gated modules
// ---------------------------------------------------------------------------

#[cfg(feature = "pod-hw")]
pub mod led;

// Knob module: the ADC normalisation is always available for host testing;
// the `Knobs` driver itself requires pod-hw.
pub mod knob;

// Encoder module: algorithmic logic (LUT decoder, debouncer) is always
// available for host testing; ControlSurface requires pod-hw.
pub mod encoder;

// Ticker guard: pure arithmetic on Copy types, always available for host testing.
pub mod ticker_guard;

// Processor load arithmetic. Pure logic, host-testable.
pub mod load;

// The input peak held for the meter and the clip LED. Pure logic, host-testable.
pub mod peak;

// Host override of knob values, upstream of DSP smoothing. Pure logic, host-testable.
pub mod knob_override;

// The preset gestures and their LED 2 feedback. Pure logic, host-testable.
pub mod preset_gesture;

// The Pod's mapping onto the resonator's controls and the two LEDs' colours. Pure logic,
// host-testable.
pub mod resonator_surface;

// The Pod's mapping onto the pedal drone, likewise.
#[cfg(any(test, feature = "pedal-drone"))]
pub mod drone_surface;

// The pedal as MIDI plays it.
#[cfg(any(test, feature = "pedal-drone"))]
pub mod midi_pedal;
