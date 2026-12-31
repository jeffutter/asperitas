//! What the audio streams report while they run.
//!
//! Errors arrive on whatever thread the host picks, including the real-time one (CoreAudio's
//! overload notification), so recording only touches atomics. Text is built by
//! [`StreamErrors::message`], outside the callbacks.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use cpal::ErrorKind;

/// Which stream an error came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

/// The kinds that survive the round trip through an atomic. `ErrorKind` is non-exhaustive, so
/// one missing from this table reads back as `Other`.
const KINDS: [ErrorKind; 14] = [
    ErrorKind::Other,
    ErrorKind::DeviceBusy,
    ErrorKind::DeviceChanged,
    ErrorKind::DeviceNotAvailable,
    ErrorKind::HostUnavailable,
    ErrorKind::InvalidInput,
    ErrorKind::PermissionDenied,
    ErrorKind::RealtimeDenied,
    ErrorKind::ResourceExhausted,
    ErrorKind::StreamInvalidated,
    ErrorKind::UnsupportedConfig,
    ErrorKind::UnsupportedOperation,
    ErrorKind::Xrun,
    ErrorKind::BackendError,
];

/// Counts of stream events and the latest fatal one.
///
/// An xrun (a glitch) and a device change (the host rerouted the stream, which keeps running)
/// are counted only. Everything else is a stream error, which fails the run.
#[derive(Default)]
pub struct StreamErrors {
    xruns: AtomicU64,
    device_changes: AtomicU64,
    stream_errors: AtomicU64,
    /// The latest fatal error as `1 + 2 * index into KINDS + direction`; 0 is none.
    last: AtomicUsize,
    /// The host buffer that did not fit the line-in ring, and the ring's size; 0 frames is none.
    oversize_frames: AtomicUsize,
    oversize_capacity: AtomicUsize,
}

impl StreamErrors {
    /// Record one error a stream reported. Safe on a real-time thread.
    pub fn record(&self, direction: Direction, kind: ErrorKind) {
        let count = match kind {
            ErrorKind::Xrun => &self.xruns,
            ErrorKind::DeviceChanged => &self.device_changes,
            _ => {
                let index = KINDS.iter().position(|&k| k == kind).unwrap_or(0);
                let code = 1 + 2 * index + direction as usize;
                self.last.store(code, Ordering::Relaxed);
                &self.stream_errors
            }
        };
        count.fetch_add(1, Ordering::Relaxed);
    }

    /// Record that the output asks for more frames than the line-in ring can ever hold, so the
    /// stream stays silent. Fails the run. Safe on a real-time thread.
    pub fn oversize_buffer(&self, frames: usize, capacity: usize) {
        self.oversize_capacity.store(capacity, Ordering::Relaxed);
        self.oversize_frames.store(frames, Ordering::Release);
        self.stream_errors.fetch_add(1, Ordering::Relaxed);
    }

    /// The latest fatal error in words, or `None` if nothing fatal happened.
    pub fn message(&self) -> Option<String> {
        if let Some(code) = self.last.load(Ordering::Relaxed).checked_sub(1) {
            let direction = if code % 2 == Direction::Input as usize {
                "input"
            } else {
                "output"
            };
            return Some(format!("{direction} stream error: {}", KINDS[code / 2]));
        }
        let frames = self.oversize_frames.load(Ordering::Acquire);
        (frames > 0).then(|| {
            format!(
                "output host buffer {frames} frames exceeds line-in ring capacity {}, pass a \
                 smaller --buffer",
                self.oversize_capacity.load(Ordering::Relaxed)
            )
        })
    }

    /// Whether the run should exit non-zero.
    pub fn failed(&self) -> bool {
        self.stream_errors() > 0
    }

    pub fn stream_errors(&self) -> u64 {
        self.stream_errors.load(Ordering::Relaxed)
    }

    pub fn xruns(&self) -> u64 {
        self.xruns.load(Ordering::Relaxed)
    }

    pub fn device_changes(&self) -> u64 {
        self.device_changes.load(Ordering::Relaxed)
    }
}
