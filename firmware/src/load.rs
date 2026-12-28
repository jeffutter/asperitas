//! What the load figures are measured from: the audio callback's time on DWT's cycle counter, and
//! the time the thread executor sleeps. The arithmetic is `asperitas_pod::load`.

use core::sync::atomic::{AtomicU32, Ordering};

use embassy_executor::raw::Executor;
use embassy_time::Instant;

/// Core cycles the last audio block's callback took. Zero while the cycle counter is stopped, as
/// it is before [`start_cycle_counter`] and after a probe detaches.
pub static LAST_BLOCK_CYCLES: AtomicU32 = AtomicU32::new(0);
/// The most cycles any callback has taken since this was last taken, which the control task does by
/// swapping in zero.
pub static WORST_BLOCK_CYCLES: AtomicU32 = AtomicU32::new(0);
/// Time the thread executor has slept, in `embassy_time` ticks. It wraps.
pub static IDLE_TICKS: AtomicU32 = AtomicU32::new(0);

/// The context [`run`]'s executor must be made with: the thread executor's pender, which answers it
/// with `SEV`. It mirrors the private `THREAD_PENDER` of embassy-executor 0.10.0
/// (`src/platform/cortex_m.rs`); check it when that version changes, because any other value is
/// taken for an interrupt number.
pub const THREAD_PENDER: *mut () = usize::MAX as *mut ();

/// `SCB.SCR.SEVONPEND`: an interrupt becoming pending is a wake-up event even while masked.
const SEVONPEND: u32 = 1 << 4;

/// Enable DWT's cycle counter, which the callback times are read from.
pub fn start_cycle_counter(cp: &mut cortex_m::Peripherals) {
    cp.DCB.enable_trace();
    cortex_m::peripheral::DWT::unlock(); // The H7 locks the DWT after power-on.
    cp.DWT.enable_cycle_counter();
}

/// Run `executor` in thread mode for ever, adding the time it sleeps to [`IDLE_TICKS`].
///
/// The sleep is timed with interrupts masked, so the interrupt that ends it runs after the second
/// reading and its time does not count as idle. `WFE` and not `WFI`: a task woken between the poll
/// and the sleep has already set the event register, which `WFI` ignores.
pub fn run(executor: &'static Executor) -> ! {
    // SAFETY: a single read-modify-write of one bit, before anything sleeps on it.
    unsafe {
        (*cortex_m::peripheral::SCB::PTR)
            .scr
            .modify(|v| v | SEVONPEND)
    };
    loop {
        // SAFETY: called only from this loop, never from the pender.
        unsafe { executor.poll() };
        cortex_m::interrupt::free(|_| {
            // Not the cycle counter, which may stop while the core sleeps.
            let before = Instant::now();
            cortex_m::asm::wfe();
            let slept = before.elapsed().as_ticks() as u32;
            IDLE_TICKS.fetch_add(slept, Ordering::Relaxed);
        });
    }
}
