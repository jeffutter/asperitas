//! What the control tasks of `main` share: the values they hand to the audio callback, and their
//! timing.

use core::sync::atomic::{AtomicU32, Ordering};

/// Poll interval for the control surface (~1 kHz).
pub const POLL_INTERVAL_MS: u64 = 1;

/// How often the LEDs are refreshed, in poll ticks (50 ms). The pod's LED patterns count in these
/// refreshes at `LED_REFRESH_HZ`.
pub const LED_TICKS: u32 = 50;

/// Shared control values - written by the control-surface task, read by the audio callback.
///
/// Each value is an `f32` stored as its bit pattern in an `AtomicU32`, so the audio interrupt
/// can preempt the poll task at any point and still read whole values. The values are
/// independent atomics: a read may pair a new value with the previous one of its neighbour,
/// which the per-block smoothing in the effect absorbs.
pub struct ControlState<const N: usize> {
    values: [AtomicU32; N],
}

impl<const N: usize> ControlState<N> {
    #[allow(clippy::new_without_default)] // A `static`'s initialiser, which `Default` cannot be.
    pub const fn new() -> Self {
        Self {
            values: [const { AtomicU32::new(0) }; N],
        }
    }

    /// Write new values from the polling task.
    pub fn write(&self, values: [f32; N]) {
        for (slot, v) in self.values.iter().zip(values) {
            slot.store(v.to_bits(), Ordering::Relaxed);
        }
    }

    /// Read current values from the audio callback.
    pub fn read(&self) -> [f32; N] {
        core::array::from_fn(|i| f32::from_bits(self.values[i].load(Ordering::Relaxed)))
    }
}
