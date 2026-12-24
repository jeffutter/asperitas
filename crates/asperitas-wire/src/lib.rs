//! The Asperitas wire protocol, device and host sides.
//!
//! Everything here is `no_std` arithmetic on byte slices, with no transport and no clock:
//!
//! - [`frame`] - the framed record codec and its streaming [`frame::Decoder`]
//! - [`console`] - the device-to-host record bodies (boot, status, capture and rig records)
//! - [`dump`] - the audio-dump grammar and its strict base64 codec
//! - [`capture`] - the capture-ring geometry the dump and the rig price themselves against
//! - [`excerpt`] - the excerpt slot layout, install grammar and the device-side installer
//! - [`preset`] - the control preset record and its place in QSPI flash
//! - [`control`] - the host-to-device `CTL` command and `CTLR` reply grammar
//! - [`inbound`] - the owned record a validated host-to-device frame becomes
//!
//! `docs/reference/protocol.md` is the one-page index from each grammar to the module that owns it.
//!
//! The device-side runtime that ships these bytes (USB, the log ring, counters in statics)
//! lives in `asperitas-logging`, which depends on this crate and not the other way round. The
//! host-only halves - block assembly, WAV parsing, the install stream - live in `asperitas-host`.

#![no_std]

// Lets the shared test helpers under `tests/common`, which name this crate, compile inside it too.
#[cfg(test)]
extern crate self as asperitas_wire;

pub use log::Level;

pub mod body;
pub mod capture;
pub mod console;
pub mod control;
pub mod counter;
pub mod dump;
pub mod excerpt;
pub mod frame;
pub mod inbound;
pub mod preset;
