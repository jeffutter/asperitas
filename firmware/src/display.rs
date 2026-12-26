//! The Pod's OLED: a 128x64 SSD1309 on SPI1, and the task that draws `asperitas-ui` on it.
//!
//! The control side signals a [`UiSnapshot`] through [`SNAPSHOT`]. [`display_task`] hands each one to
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
use asperitas_ui::{Ui, UiSnapshot};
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

/// What to show next; the latest one wins. The sender may preempt thread mode, hence the critical
/// section.
pub static SNAPSHOT: Signal<CriticalSectionRawMutex, UiSnapshot> = Signal::new();

const BIT_RATE: Hertz = Hertz(6_000_000);

/// Time between an error and the next attempt to start the panel.
const RETRY_DELAY: Duration = Duration::from_secs(1);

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
    loop {
        let snapshot = SNAPSHOT.wait().await;
        if let Some(view) = ui.update(&snapshot, Instant::now().as_millis()) {
            panel.clear_buffer();
            asperitas_ui::draw(view, &mut panel)?;
            panel.flush()?;
            *failing = false;
        }
    }
}
