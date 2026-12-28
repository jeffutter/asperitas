//! Knob (potentiometer) driver for the Daisy Pod.
//!
//! Reads both Pod potentiometers via ADC1 and reports normalised f32 values
//! in [0.0, 1.0]. Knob 1 = PC4 (ADC1_INP4), Knob 2 = PC0 (ADC1_INP10).
//!
//! ## Jitter suppression
//!
//! embassy-stm32 ADC supports hardware averaging via `AdcConfig::averaging`.
//! We use `Averaging::Samples16`, which gives ~4x noise reduction (√16 = 4)
//! per ST AN2834, at ~310 µs latency per channel (measured on the board). The conversions
//! and the averaging run in hardware and arrive by DMA, so they cost the processor
//! nearly nothing. If residual jitter is visible on
//! hardware, the sample count may be increased to Samples32 or
//! an EMA filter layered on top.
//!
//! Note that `Averaging` sets the oversampling right-shift (OVSS) to match the
//! sample count, so the averaged result comes back on the same scale as a
//! single conversion. Averaging does not change the full-scale count.
//!
//! ## Normalisation
//!
//! The raw reading is divided by [`POT_FULL_SCALE_COUNTS`], which must equal
//! the full-scale count of the ADC resolution actually programmed into the
//! hardware. **These two are easy to let drift apart, and the failure is
//! silent**. The resolution note lives with the driver that programs it —
//! `Knobs::new` in the `pod-hw` hardware module below — where a compile-time
//! assertion ties this divisor to the resolution actually programmed.
//!
//! ## Curve shaping
//!
//! NOT included here. Log/exponential taper belongs in the parameter
//! mapping. This BSP reports physical position only — the DSP owns parameter
//! semantics, the host owns the knob-to-parameter mapping, and the BSP owns
//! neither.

// ---------------------------------------------------------------------------
// Normalisation — host-testable, no hardware feature needed
// ---------------------------------------------------------------------------

/// Full-scale ADC count that raw knob readings are normalised against.
///
/// The STM32H7 ADC1 runs at **16-bit** resolution — `Knobs::new` programs
/// `Resolution::BITS16` when the `pod-hw` feature is on — so a pot at its
/// electrical end stop reads 65535, not 4095.
pub const POT_FULL_SCALE_COUNTS: u32 = 65_535;

/// Normalise a raw ADC reading to [0.0, 1.0].
///
/// The clamp cannot trigger while [`POT_FULL_SCALE_COUNTS`] is `u16::MAX` — no
/// `u16` divided by 65535 exceeds 1.0. It is kept so that lowering the
/// resolution (and the constant with it) stays safe rather than becoming a
/// silent out-of-range bug.
pub fn normalize(raw: u16) -> f32 {
    (raw as f32 / POT_FULL_SCALE_COUNTS as f32).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------
// Hardware driver — requires embassy-stm32 (pod-hw feature)
// ---------------------------------------------------------------------------

#[cfg(feature = "pod-hw")]
mod hw {
    use core::mem::MaybeUninit;

    use embassy_stm32::{
        self as hal,
        adc::{
            resolution_to_max_count, Adc, AdcChannel, AdcConfig, AnyAdcChannel, Averaging,
            Resolution, SampleTime,
        },
        bind_interrupts, dma,
        interrupt::{self, InterruptExt, Priority},
        peripherals,
    };

    bind_interrupts!(struct Irqs {
        DMA2_STREAM0 => dma::InterruptHandler<peripherals::DMA2_CH0>;
    });

    /// Where the DMA writes a pair of conversions. `.sram1_bss` is RAM that DMA1 and DMA2 reach and
    /// that the data cache does not hold; the firmware's linker scripts place it.
    // Named only on the device: a host check of this module has another object format.
    #[cfg_attr(target_os = "none", link_section = ".sram1_bss")]
    static mut SAMPLES: MaybeUninit<[u16; 2]> = MaybeUninit::uninit();

    /// Default sample time for potentiometer inputs.
    ///
    /// CYCLES387_5 (387.5 ADC clock cycles) provides adequate settling time for
    /// high-impedance pot sources on STM32H7. Per RM0468, this is sufficient for
    /// external analog signals.
    const POT_SAMPLE_TIME: SampleTime = SampleTime::CYCLES387_5;

    /// ADC resolution programmed for the pot inputs.
    ///
    /// Set **explicitly**. `AdcConfig::resolution: None` makes embassy skip the
    /// `ADC_CFGR.RES` write entirely, leaving the register at its reset value —
    /// which on STM32H7 is `Res::BITS16` (RES == 0b000), not the 12 bits that
    /// "12-bit ADC" habit suggests. See the note on [`super::normalize`].
    const POT_RESOLUTION: Resolution = Resolution::BITS16;

    /// Tie the normalisation divisor to the resolution actually programmed.
    ///
    /// This is the invariant whose breakage produced the old knob bug:
    /// 16-bit conversions were divided by the 12-bit full scale (4095), so any
    /// reading past 6.25% of pot travel clamped to 1.0 and both knobs behaved
    /// as near-binary switches. A mismatch is now a build failure.
    const _: () = assert!(
        super::POT_FULL_SCALE_COUNTS == resolution_to_max_count(POT_RESOLUTION),
        "knob normalisation divisor must match the programmed ADC resolution"
    );

    /// Dual-knob controller — owns the ADC1 instance, both channels and DMA2 channel 0, whose
    /// interrupt it binds.
    ///
    /// Consumes ownership of the peripherals and both knob pins at construction
    /// time. Callers await `read()` from a task, never from the audio callback.
    pub struct Knobs {
        adc: Adc<'static, peripherals::ADC1>,
        dma: hal::Peri<'static, peripherals::DMA2_CH0>,
        knob1: AnyAdcChannel<'static, peripherals::ADC1>,
        knob2: AnyAdcChannel<'static, peripherals::ADC1>,
        samples: &'static mut [u16; 2],
    }

    impl Knobs {
        /// Create a new knobs driver from the ADC1 peripheral, both knob pins and DMA2 channel 0.
        ///
        /// Programs the ADC for 16-bit resolution (`Resolution::BITS16`, held
        /// in the private `POT_RESOLUTION` above) and hardware averaging
        /// (`Samples16`) for jitter suppression.
        ///
        /// `priority` is for the DMA's completion interrupt; keep it below any audio interrupt.
        pub fn new(
            adc: impl Into<hal::Peri<'static, peripherals::ADC1>>,
            knob1_pin: impl Into<hal::Peri<'static, peripherals::PC4>>,
            knob2_pin: impl Into<hal::Peri<'static, peripherals::PC0>>,
            dma: impl Into<hal::Peri<'static, peripherals::DMA2_CH0>>,
            priority: Priority,
        ) -> Self {
            interrupt::DMA2_STREAM0.set_priority(priority);
            let adc = Adc::new_with_config(
                adc.into(),
                AdcConfig {
                    resolution: Some(POT_RESOLUTION),
                    averaging: Some(Averaging::Samples16),
                },
            );

            // SAFETY: this is the only reference to `SAMPLES`, and only the owner of ADC1 gets
            // here. The write initialises it: the section is not zeroed at boot.
            let samples = unsafe { (*core::ptr::addr_of_mut!(SAMPLES)).write([0; 2]) };

            Self {
                adc,
                dma: dma.into(),
                knob1: knob1_pin.into().degrade_adc(),
                knob2: knob2_pin.into().degrade_adc(),
                samples,
            }
        }

        /// Read both knobs, one after the other.
        ///
        /// Returns `(knob1, knob2)` as normalised f32 values in [0.0, 1.0],
        /// **increasing clockwise** — verified on hardware, both
        /// knobs reaching exactly 0.0 and 1.0 at their physical stops. This is
        /// the conventional direction, so nothing is inverted here.
        ///
        /// The conversions take about 620 µs of wall time, measured on the board.
        /// The ADC and DMA do them, so the future is pending meanwhile and the
        /// processor is free. A task that must keep a faster cadence than that
        /// awaits this from a task of its own.
        pub async fn read(&mut self) -> (f32, f32) {
            let (raw1, raw2) = self.read_raw().await;
            (super::normalize(raw1), super::normalize(raw2))
        }

        /// Read both knobs as raw ADC counts, unnormalised.
        ///
        /// Full scale is [`super::POT_FULL_SCALE_COUNTS`], not 4095 — see the
        /// resolution note above before interpreting these.
        ///
        /// Exists for hardware bring-up and jitter measurement, where the
        /// normalised f32 loses the resolution that the measurement is about.
        /// Normal callers want [`Self::read`].
        pub async fn read_raw(&mut self) -> (u16, u16) {
            self.adc
                .read(
                    self.dma.reborrow(),
                    Irqs,
                    [
                        (&mut self.knob1, POT_SAMPLE_TIME),
                        (&mut self.knob2, POT_SAMPLE_TIME),
                    ]
                    .into_iter(),
                    self.samples,
                )
                .await;
            (self.samples[0], self.samples[1])
        }
    }
}

#[cfg(feature = "pod-hw")]
pub use hw::Knobs;

// ---------------------------------------------------------------------------
// Tests — host-testable normalisation (no hardware feature needed)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_full_range() {
        // Full-scale reading maps to 1.0
        assert!((normalize(65535) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn normalize_zero() {
        // Zero reading maps to 0.0
        assert!((normalize(0) - 0.0).abs() < f32::EPSILON);
    }

    #[test]
    fn normalize_midpoint() {
        // Midpoint maps to ~0.5
        assert!((normalize(32768) - 0.5).abs() < 0.01);
    }

    #[test]
    fn twelve_bit_full_scale_is_not_full_scale() {
        // Regression test for the old knob bug. Dividing a 16-bit
        // conversion by the 12-bit full scale clamped everything past 4095 —
        // 6.25% of pot travel — to 1.0. A pot 6% off its stop must read ~0.06,
        // not 1.0.
        let value = normalize(4095);
        assert!(
            (value - 0.0625).abs() < 0.001,
            "raw 4095 normalised to {value}, expected ~0.0625"
        );
    }

    #[test]
    fn monotonic_increase() {
        // Values increase monotonically with raw ADC reading
        let mut prev = 0.0_f32;
        for raw in 0..=u16::MAX {
            let value = normalize(raw);
            assert!(value >= prev, "not monotonic at raw={raw}");
            prev = value;
        }
    }

    #[test]
    fn spans_the_full_unit_interval() {
        // The endpoints are actually reachable — the property AC #1 of
        // The bench check is by hand at the physical stops.
        assert_eq!(normalize(0), 0.0);
        assert_eq!(normalize(u16::MAX), 1.0);
    }
}
