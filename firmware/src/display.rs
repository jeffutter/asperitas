//! The Pod's OLED: a 128x64 SSD1309 on SPI1, and the task that draws `asperitas-ui` on it.
//!
//! The control side signals a [`Snapshot`] through [`SNAPSHOT`]. [`display_task`] hands each one to
//! [`Ui`] and draws and sends a frame only when that gives a new `View`. The task belongs in thread
//! mode, below audio and the controls, and must start after audio: a panel reset busy-waits for about
//! 11 ms.
//!
//! # Bit rate
//!
//! 6 MHz, SPI mode 0, most significant bit first. SPI1's kernel clock is PLL1_Q, the reset value of
//! `SPI123SEL`, which `daisy_embassy::default_rcc` leaves alone: 16 MHz / 4 * 240 / 20 = 48 MHz.
//! Divided by 8 that is exactly 6 MHz. The SSD1309 takes a clock cycle of 100 ns or more, so 10 MHz at
//! most, with 50 ns each for low and high (datasheet v1.1, table 13-4). The next divider, 4, gives
//! 12 MHz.
//!
//! # Blocking writes
//!
//! In the bootloaded image statics and the stack are in DTCM, which DMA1 and DMA2 cannot read, so the
//! frame is written by the CPU. A full frame is 1024 bytes, about 1.4 ms on the bus, and whatever else
//! runs in thread mode waits for it.
//!
//! # Failures
//!
//! An error is logged once per outage. After [`RETRY_DELAY`] the SPI is built again and the panel is
//! reset and initialised. Building the SPI again is what clears a latched mode fault.
//!
//! Two faults cannot be reported. The link only transmits, so a missing panel looks like a working one.
//! And the driver waits for the end of a transfer with no timeout, so an SPI that stopped clocking
//! would hang thread mode (console, host control, LED blink), though not audio or the controls.

use asperitas_logging::error;
use asperitas_ui::{Power, Ui};
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::peripheral::DWT;
use daisy_embassy::hal::gpio::{Level, Output, Speed};
use daisy_embassy::hal::peripherals::SPI1;
use daisy_embassy::hal::spi::{Config, Spi};
use daisy_embassy::hal::time::Hertz;
use daisy_embassy::hal::Peri;
use daisy_embassy::pins::{SeedPin10, SeedPin11, SeedPin7, SeedPin8, SeedPin9};
use display_interface::DisplayError;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Delay, Duration, Instant, Timer};
use embedded_hal_bus::spi::ExclusiveDevice;
use ssd1306::prelude::*;
use ssd1306::Ssd1306;

/// What the screens are drawn from: the state of the effect this image runs.
#[cfg(feature = "drone")]
pub type Snapshot = asperitas_ui::DroneSnapshot;
#[cfg(not(feature = "drone"))]
pub type Snapshot = asperitas_ui::UiSnapshot;

/// What to show next; the latest one wins. The sender may preempt thread mode, hence the critical
/// section.
pub static SNAPSHOT: Signal<CriticalSectionRawMutex, Snapshot> = Signal::new();

const BIT_RATE: Hertz = Hertz(6_000_000);

/// Time between an error and the next attempt to start the panel.
const RETRY_DELAY: Duration = Duration::from_secs(1);

/// Time spent in one part of the frames, in core cycles.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cycles {
    pub sum: u32,
    pub max: u32,
}

/// What drawing and sending frames took.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTimes {
    pub frames: u32,
    /// Clearing the frame buffer and drawing the screen in it.
    pub draw: Cycles,
    /// Sending the buffer to the panel.
    pub flush: Cycles,
}

struct CycleStats {
    sum: AtomicU32,
    max: AtomicU32,
}

impl CycleStats {
    const fn new() -> Self {
        Self {
            sum: AtomicU32::new(0),
            max: AtomicU32::new(0),
        }
    }

    fn add(&self, cycles: u32) {
        self.sum.fetch_add(cycles, Ordering::Relaxed);
        self.max.fetch_max(cycles, Ordering::Relaxed);
    }

    fn take(&self) -> Cycles {
        Cycles {
            sum: self.sum.swap(0, Ordering::Relaxed),
            max: self.max.swap(0, Ordering::Relaxed),
        }
    }
}

static FRAMES: AtomicU32 = AtomicU32::new(0);
static DRAW: CycleStats = CycleStats::new();
static FLUSH: CycleStats = CycleStats::new();

/// The frame times since the last call. Call it from thread mode, where the display task runs, so it
/// never lands inside a frame.
///
/// The times are wall time: they include every interrupt that preempted the frame, audio above all.
/// They are zero unless the binary has started the DWT cycle counter, and the sums wrap after about
/// 9 s of drawing or sending.
pub fn take_frame_times() -> FrameTimes {
    FrameTimes {
        frames: FRAMES.swap(0, Ordering::Relaxed),
        draw: DRAW.take(),
        flush: FLUSH.take(),
    }
}

/// SPI1 and the Seed pins the panel is wired to, named by the panel's pins. The table with the Pod
/// header names is in `docs/reference/daisy-pod.md`.
pub struct Wiring {
    pub spi: Peri<'static, SPI1>,
    pub cs: SeedPin7<'static>,
    pub clock: SeedPin8<'static>,
    pub dc: SeedPin9<'static>,
    pub data: SeedPin10<'static>,
    pub reset: SeedPin11<'static>,
}

/// Show every [`SNAPSHOT`] on the panel, restarting the panel after an error. Never returns.
#[embassy_executor::task]
pub async fn display_task(wiring: Wiring) {
    let Wiring {
        mut spi,
        cs,
        mut clock,
        dc,
        mut data,
        reset,
    } = wiring;
    // Outside the loop, so they stay driven while the panel waits for a restart.
    let mut cs = Output::new(cs, Level::High, Speed::High);
    let mut dc = Output::new(dc, Level::Low, Speed::High);
    let mut reset = Output::new(reset, Level::High, Speed::Low);

    let mut failing = false;
    loop {
        let mut config = Config::default();
        config.frequency = BIT_RATE;
        let spi =
            Spi::new_blocking_txonly(spi.reborrow(), clock.reborrow(), data.reborrow(), config);
        let Err(e) = run_panel(spi, &mut cs, &mut dc, &mut reset, &mut failing).await;
        if !failing {
            failing = true;
            error!("Display: {:?}; restarting the panel until it works", e);
        }
        Timer::after(RETRY_DELAY).await;
    }
}

/// Start the panel and draw until something fails. `failing` is cleared once a screen has been sent:
/// a start alone does not end an outage.
async fn run_panel(
    spi: Spi<'_, daisy_embassy::hal::mode::Blocking, daisy_embassy::hal::spi::mode::Master>,
    cs: &mut Output<'static>,
    dc: &mut Output<'static>,
    reset: &mut Output<'static>,
    failing: &mut bool,
) -> Result<core::convert::Infallible, DisplayError> {
    let device = ExclusiveDevice::new_no_delay(spi, cs).map_err(|_| DisplayError::CSError)?;
    let mut panel = Ssd1306::new(
        SPIInterface::new(device, dc),
        DisplaySize128x64,
        DisplayRotation::Rotate0,
    )
    .into_buffered_graphics_mode();
    panel
        .reset(reset, &mut Delay)
        .map_err(|_| DisplayError::RSError)?;
    panel.init()?;
    // The panel's memory is random after power-up.
    panel.flush()?;

    // A new `Ui` has shown nothing, so the first snapshot after a restart always draws.
    let mut ui = Ui::default();
    // `init` leaves the panel on at normal brightness.
    let mut power = Power::On;
    loop {
        let snapshot = SNAPSHOT.wait().await;
        if let Some(view) = ui.update(&snapshot, Instant::now().as_millis()) {
            let start = DWT::cycle_count();
            panel.clear_buffer();
            asperitas_ui::draw(view, &mut panel)?;
            let drawn = DWT::cycle_count();
            panel.flush()?;
            let sent = DWT::cycle_count();
            DRAW.add(drawn.wrapping_sub(start));
            FLUSH.add(sent.wrapping_sub(drawn));
            FRAMES.fetch_add(1, Ordering::Relaxed);
            *failing = false;
        }
        // After the frame, so a panel that wakes shows the current screen.
        if ui.power() != power {
            power = ui.power();
            match power {
                Power::On => {
                    panel.set_brightness(Brightness::NORMAL)?;
                    panel.set_display_on(true)?;
                }
                Power::Dim => panel.set_brightness(Brightness::DIMMEST)?,
                Power::Off => panel.set_display_on(false)?,
            }
        }
    }
}
