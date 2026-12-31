//! LED boot-stage indicator for the Daisy Pod.
//!
//! Controls one of the Pod's RGB LEDs as a status indicator, with states for
//! pre-init, running, and panicked conditions. Pin polarity and channel drive
//! live in `asperitas_pod::led::RgbLed`, which this module composes.
//!
//! Every state renders the moment it is set, without any task running.
//! [`blink_task`] only adds the pre-init *blink*; the underlying colour is
//! already on the pins. This matters because a boot hang has no executor to run
//! that task, and a dark LED cannot be told apart from a board that never
//! started.
//!
//! # Architecture
//!
//! A singleton [`BootLed`] is created once by [`init`], stored in static
//! storage via [`StaticCell`]. Both the async execution path (main/blinky)
//! and the synchronous panic handler access the same instance through the
//! `with_led` callback, which hands the LED to a closure instead of handing it out. An
//! [`AtomicU32`] coordinates state transitions between
//! the async [`blink_task`] and interrupt/panic context.

use core::sync::atomic::{AtomicU32, Ordering};

use asperitas_pod::led::RgbLed;
use embassy_stm32::{self as hal, Peri};
use embassy_time::Timer;
use static_cell::StaticCell;

/// Boot-stage states for the LED indicator.
#[derive(Copy, Clone, Eq, PartialEq)]
pub enum LedState {
    /// Red — firmware is starting up.
    ///
    /// Renders as *steady* red on its own; [`blink_task`] turns it into a ~1 Hz
    /// blink once it is being polled. During early boot — the interval this
    /// state exists to report — no executor is running yet, so steady red is
    /// what you actually see.
    PreInit,
    /// Steady green — audio pipeline active, system running normally.
    Running,
    /// Red on — unrecoverable error / panic.
    Panicked,
}

impl LedState {
    /// Convert from u32 atomic value. Defaults to `PreInit` on unknown values.
    fn from_u32(val: u32) -> Self {
        match val {
            0 => LedState::PreInit,
            1 => LedState::Running,
            _ => LedState::Panicked,
        }
    }

    /// Convert to u32 for atomic storage.
    fn to_u32(self) -> u32 {
        match self {
            LedState::PreInit => 0,
            LedState::Running => 1,
            LedState::Panicked => 2,
        }
    }
}

/// RGB LED driver for boot-stage indication.
///
/// Uses LED 1 on the Pod (D20/D19/D18 = PC1/PA6/PA7).
/// Simple GPIO output (not PWM) — on/off per color channel is sufficient
/// for visually distinct states.
pub struct BootLed {
    led: RgbLed,
}

// ---------------------------------------------------------------------------
// Singleton storage — initialized once by init(), accessed via with_led()
// ---------------------------------------------------------------------------

static BOOT_LED_STORAGE: StaticCell<BootLed> = StaticCell::new();

/// Cached pointer to the initialized BootLed. Set once by [`init`], read by [`with_led`].
/// Null until then, which is how a panic that early stays a diagnostic instead of a fault.
static mut BOOT_LED_REF: *mut BootLed = core::ptr::null_mut();

/// Global atomic state — read by blink_task, written by main() and panic_handler.
static LED_STATE: AtomicU32 = AtomicU32::new(0); // 0 = PreInit (default)

/// Channels [`LedState::Running`] shows, packed as red = bit 2, green = bit 1, blue = bit 0.
/// Steady green until a binary calls [`set_user_colour`].
static RUNNING_COLOUR: AtomicU32 = AtomicU32::new(0b010);

/// Replace the colour [`LedState::Running`] shows, for a binary that uses LED 1 as an indicator
/// once boot is over. Takes effect at once while the state is `Running`, and is what
/// `Running` shows from then on, including through [`blink_task`]. `PreInit` and `Panicked`
/// keep their red regardless, so a failed boot or a panic is never masked.
pub fn set_user_colour(red: bool, green: bool, blue: bool) {
    let packed = (u32::from(red) << 2) | (u32::from(green) << 1) | u32::from(blue);
    RUNNING_COLOUR.store(packed, Ordering::Release);
    drive_while(LedState::Running, |led| led.set_state(LedState::Running));
}

/// Initialize the singleton BootLed.
///
/// Consumes the three RGB LED pins and stores the driver in static storage,
/// then lights [`LedState::PreInit`] — steady red — immediately.
///
/// Lighting it here rather than leaving that to [`blink_task`] is what makes the
/// pre-init stage observable: a hang anywhere between this call and the end of
/// boot never reaches the executor, so a state that only a task renders would
/// stay dark and read as a dead board.
///
/// Call this once during boot, before spawning the blink_task or any panic
/// can occur. Both the async execution path and the panic handler share
/// this single instance.
///
/// # Arguments
///
/// * `red_pin` — Red channel pin (Pod D20 = PC1)
/// * `green_pin` — Green channel pin (Pod D19 = PA6)
/// * `blue_pin` — Blue channel pin (Pod D18 = PA7)
///
/// # Panics
///
/// Panics if called more than once.
pub fn init(
    red_pin: Peri<'static, hal::peripherals::PC1>,
    green_pin: Peri<'static, hal::peripherals::PA6>,
    blue_pin: Peri<'static, hal::peripherals::PA7>,
) {
    let led = BootLed {
        led: RgbLed::new(red_pin, green_pin, blue_pin),
    };

    let boot_led = BOOT_LED_STORAGE.init(led);
    // Safety: written once, here, before anything can read it back. `addr_of_mut!` rather
    // than assigning to the static directly so no reference to a `static mut` is ever
    // created — the form the `static_mut_refs` lint sanctions.
    unsafe {
        core::ptr::write(core::ptr::addr_of_mut!(BOOT_LED_REF), boot_led);
    }

    // Start in PreInit state, and drive the pins to match rather than only
    // recording the state. `set_global_state` does both.
    set_global_state(LedState::PreInit);
}

/// Drive the singleton LED, if [`init`] has run, returning what the closure produced.
///
/// The closure runs with interrupts masked, because callers sit at different priorities:
/// [`blink_task`] in thread mode, [`set_user_colour`] and [`set_global_state`] also from interrupt
/// executors. Without the mask one could preempt another between two channel writes, leaving two
/// live `&mut BootLed` and a mix of both colours on the pins. The section is a few GPIO writes
/// long, and it nests: leaving it restores the previous mask, so the panic handler may call this
/// from anywhere.
///
/// The borrow ends when the closure returns, so no `&mut BootLed` is ever held across an
/// `.await`. That is the reason this is a callback rather than `fn get_mut() ->
/// &'static mut BootLed`.
fn with_led<R>(f: impl FnOnce(&mut BootLed) -> R) -> Option<R> {
    cortex_m::interrupt::free(|_| {
        let led_ptr = unsafe { core::ptr::read_volatile(core::ptr::addr_of_mut!(BOOT_LED_REF)) };
        if led_ptr.is_null() {
            return None;
        }
        // Safety: non-null and pointing at BOOT_LED_STORAGE, which lives for 'static. Single
        // core with interrupts masked, so nothing else can reach the LED until the closure
        // returns, and its borrow cannot outlive this call. A HardFault ignores the mask, but a
        // handler that drives the LED never returns, so the borrow it cuts into is not used again.
        Some(f(unsafe { &mut *led_ptr }))
    })
}

/// Drive the LED only if the global state is still `expected`.
///
/// The check and the write share one critical section. Checked outside it, a failure that sets
/// `Panicked` from an interrupt in between would have its red overwritten.
fn drive_while(expected: LedState, f: impl FnOnce(&mut BootLed)) {
    with_led(|led| {
        if LedState::from_u32(LED_STATE.load(Ordering::Acquire)) == expected {
            f(led);
        }
    });
}

/// Set the global LED state atomically.
///
/// Updates both the atomic state (read by blink_task) and immediately drives the
/// pins, so the state is visible whether or not [`blink_task`] is running. Used
/// by main.rs/blinky.rs for explicit state transitions, and by the panic handler.
///
/// Does nothing to the pins if [`init`] has not run — a panic that early has no
/// LED to report through, and dereferencing the uninitialized singleton would
/// turn the diagnostic into a fault.
pub fn set_global_state(state: LedState) {
    // One section around both, so the pins always match the state that was stored last.
    cortex_m::interrupt::free(|_| {
        LED_STATE.store(state.to_u32(), Ordering::Release);
        let _ = with_led(|led| led.set_state(state));
    });
}

impl BootLed {
    /// Set the LED to a specific state synchronously.
    pub fn set_state(&mut self, state: LedState) {
        match state {
            LedState::PreInit => {
                // Red on, others off
                self.set_color_on(true, false, false);
            }
            LedState::Running => {
                // Steady green unless the binary set its own colour.
                let c = RUNNING_COLOUR.load(Ordering::Acquire);
                self.set_color_on(c & 0b100 != 0, c & 0b010 != 0, c & 0b001 != 0);
            }
            LedState::Panicked => {
                // Red on, others off
                self.set_color_on(true, false, false);
            }
        }
    }

    /// Set individual color channels.
    pub fn set_color_on(&mut self, red: bool, green: bool, blue: bool) {
        self.led.set_channels(red, green, blue);
    }

    /// Turn all LEDs off.
    pub fn off(&mut self) {
        self.led.off();
    }
}

/// Async blink task that reads the global atomic state each iteration.
///
/// Drives the singleton [`BootLed`] through `with_led`, so it takes no arguments, can be
/// freely selected alongside other futures without borrow-across-await issues, and never
/// holds the LED while [`set_global_state`] wants it.
///
/// Runs forever — does not return.
///
/// - `PreInit`: blink red at ~1 Hz
/// - `Running`: steady green, or the colour from [`set_user_colour`] (polls for state transitions)
///
/// - `Panicked`: steady red. The panic handler halts the executor after setting
///   it, but binaries may also set `Panicked` through [`set_global_state`]
///   without halting, so this task can still be polled in that state.
///
/// # Example
///
/// ```ignore
/// // In main():
/// asperitas_logging::led::init(board.pins.d20, board.pins.d19, board.pins.d18);
///
/// // Run alongside other futures via select:
/// let led_fut = asperitas_logging::led::blink_task();
/// embassy_futures::select!(led_fut, other_fut).await;
/// ```
pub async fn blink_task() {
    loop {
        let state = LedState::from_u32(LED_STATE.load(Ordering::Acquire));

        match state {
            LedState::Running => {
                // Steady green — yield periodically to stay responsive
                drive_while(state, |led| led.set_state(LedState::Running));
                Timer::after_millis(500).await;
            }
            LedState::PreInit => {
                // Red blink ~1 Hz
                drive_while(state, |led| led.set_color_on(true, false, false));
                Timer::after_millis(500).await;
                drive_while(state, |led| led.off());
                Timer::after_millis(500).await;
            }
            LedState::Panicked => {
                // Reachable when a binary sets Panicked without halting: steady red.
                drive_while(state, |led| led.set_state(LedState::Panicked));
                Timer::after_millis(1000).await;
            }
        }
    }
}
