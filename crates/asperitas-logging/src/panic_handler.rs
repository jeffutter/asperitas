//! Custom panic handler with a steady red LED and, when a transport is compiled
//! in, a panic message on every transport that is.
//!
//! Replaces `panic-halt` with visible (LED) and — under either transport — serial feedback on
//! panic. The LED is set unconditionally — a synchronous GPIO write that works even with no
//! host attached. The same formatted text then goes out twice if both transports are on:
//! over USB it is framed as a console v1 record and pushed straight to the CDC endpoint by
//! `usb::emit_panic_record`, bounded by a processor-cycle budget; over RTT it is one `Error`
//! frame from `defmt_log::emit_panic`, which writes the ring synchronously. Neither route
//! goes through the log pipe, because the executor is halted by the time either runs.
//!
//! With `boot-led` on and both transports off this degrades to LED-then-halt, which is what a
//! board that dies before USB enumerates can still do: the colour is the whole diagnostic.
//!
//! # Usage
//!
//! In your binary crate's `main.rs`:
//!
//! ```ignore
//! #[panic_handler]
//! fn panic_handler(info: &core::panic::PanicInfo) -> ! {
//!     asperitas_logging::panic_handler::handle_panic(info)
//! }
//! ```
//!
//! Before any panic can occur, call [`crate::led::init`] to initialize the
//! shared BootLed instance. The panic handler drives it through
//! [`crate::led::set_global_state`], which needs no initialized singleton to be safe.

use core::panic::PanicInfo;

#[cfg(any(feature = "log-usb", feature = "log-defmt"))]
use crate::panic_record::{self, PANIC_MSG_BUF};

/// Handle a panic — called by the binary crate's `#[panic_handler]`.
///
/// This function:
/// 1. Sets the LED to red (panicked state) — always works, synchronous
/// 2. Under `log-usb`: writes the panic message over USB serial as one framed record,
///    driving the endpoint directly
/// 3. Under `log-defmt`: writes the same text as one defmt frame into the RTT ring
/// 4. Halts
pub fn handle_panic(info: &PanicInfo) -> ! {
    // 1. Set LED to panicked state via the shared BootLed — synchronous, always works
    crate::led::set_global_state(crate::led::LedState::Panicked);

    // 2. Send the panic message over USB serial.
    //
    // Deliberately NOT through the log pipe. The pipe is drained by a future
    // inside `Console::run()`, and by the time we get here the async executor is
    // halted for good — so a pipe write is not "best effort", it is guaranteed
    // to be discarded. `usb::emit_panic_record` frames the text as a console v1
    // record and then drives the CDC endpoint itself. That route assumes interrupts are
    // still live when it runs — the USB interrupt must still be firing for the driver to
    // advance — and it does not make them live; keeping every record-path panic outside the
    // record lock is what keeps the assumption true. The emit is time-bounded by processor
    // cycles rather than by the time driver — it needs no interrupt to know when to stop —
    // takes no lock, allocates nothing, and never panics.
    #[cfg(feature = "log-usb")]
    {
        let (msg, len) = format_panic_message(info);
        crate::usb::emit_panic_record(msg.get(..len).unwrap_or(&[][..]));
    }

    // Same text, second transport. Deliberately not through `log::`: the executor is halted, so a
    // record committed to any queue would be queued forever. `emit_panic` calls the defmt macro
    // directly, which writes the RTT ring synchronously — no task has to be alive for it to land.
    #[cfg(feature = "log-defmt")]
    {
        let (msg, len) = format_panic_message(info);
        crate::defmt_log::emit_panic(msg.get(..len).unwrap_or(&[][..]));
    }

    // Without a transport there is nothing left to deliver with the panic text: the colour
    // the LED was just driven to is the whole diagnostic, so `info` goes unread.
    #[cfg(not(any(feature = "log-usb", feature = "log-defmt")))]
    let _ = info;

    // 3. Halt.
    //
    // No `bkpt()` here. BKPT only halts when a debugger is attached; with none
    // present it escalates to a HardFault, whose default handler is its own
    // infinite loop. That would discard the red LED and whatever the transports
    // just wrote, the two things this handler exists to deliver, and leave a board
    // that looks simply dead. A probe can now be attached (`make probe-*`), and
    // halting the core still buys nothing: both emits above are synchronous and
    // have already returned, so no diagnostic is in flight for a halted core to
    // protect. The spin is what preserves them either way.
    loop {
        cortex_m::asm::nop();
    }
}

/// Format panic information into a fixed-size buffer.
///
/// Returns the buffer and the number of bytes actually written. The length
/// matters: the buffer is zero-filled, so writing all of it emits the message
/// followed by NUL padding, which shows up as garbage on a serial terminal.
#[cfg(any(feature = "log-usb", feature = "log-defmt"))]
fn format_panic_message(info: &PanicInfo) -> ([u8; PANIC_MSG_BUF], usize) {
    let mut buf = [0u8; PANIC_MSG_BUF];
    let location = info
        .location()
        .map(|loc| (loc.file(), loc.line(), loc.column()));
    let len = panic_record::render(&info.message(), location, &mut buf);
    (buf, len)
}
