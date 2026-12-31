//! The QSPI flash handle, which offers the async calls and nothing else.
//!
//! daisy-embassy's `Flash<Async>` still carries the blocking `read` / `write` / `erase`, which wait on
//! the chip's WIP bit in an unbounded busy loop. Wrapping it in a type with a private field and only
//! async methods makes the blocking forms unreachable from a binary: nothing outside this module can
//! name the inner `Flash`, and the only constructor is `build`, which goes through `build_async`. See
//! rig's `install` module for why it wants the async calls only.
//!
//! Because this wrapper is the only way to erase or program the chip, it also tracks whether one of
//! those is in progress ([`busy`]). A core reset does not reset the flash chip, so whatever resets
//! the core must wait for [`busy`] to clear, or the next boot meets a chip mid-erase.

use core::sync::atomic::{AtomicBool, Ordering};

pub use daisy_embassy::flash::FlashTimeout;
use daisy_embassy::flash::{Flash, FlashBuilder};
use daisy_embassy::hal::qspi::{Instance, InterruptHandler, QuadDma};
use daisy_embassy::hal::{self, dma, mode::Async, peripherals::QUADSPI, Peri};

pub struct AsyncFlash(Flash<'static, Async>);

static BUSY: AtomicBool = AtomicBool::new(false);

/// Whether an erase or program is in progress. It clears when the call returns, including with
/// [`FlashTimeout`], in which case the chip itself may still be busy.
pub fn busy() -> bool {
    BUSY.load(Ordering::SeqCst)
}

/// Holds [`busy`] true for as long as it lives.
struct Busy;

impl Busy {
    fn set() -> Self {
        BUSY.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

impl AsyncFlash {
    /// Build the flash in async mode. Resets the chip with the driver's blocking status wait, so call
    /// it once at boot before audio starts.
    pub fn build<D, I>(builder: FlashBuilder<'static>, dma_ch: Peri<'static, D>, irq: I) -> Self
    where
        D: QuadDma<QUADSPI>,
        I: hal::interrupt::typelevel::Binding<D::Interrupt, dma::InterruptHandler<D>>
            + hal::interrupt::typelevel::Binding<
                <QUADSPI as Instance>::Interrupt,
                InterruptHandler<QUADSPI>,
            > + 'static,
    {
        Self(builder.build_async(dma_ch, irq))
    }

    pub async fn read_async(&mut self, address: u32, buffer: &mut [u8]) {
        self.0.read_async(address, buffer).await
    }

    /// Erases every sector `data` touches, then programs it.
    pub async fn write_async(&mut self, address: u32, data: &[u8]) -> Result<(), FlashTimeout> {
        let _busy = Busy::set();
        self.0.write_async(address, data).await
    }

    pub async fn erase_async(&mut self, address: u32, length: u32) -> Result<(), FlashTimeout> {
        let _busy = Busy::set();
        self.0.erase_async(address, length).await
    }
}
