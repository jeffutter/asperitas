//! CPU caches. The reset state has both off, which is far too slow for the resonator: every
//! instruction fetch and constant load from AXI SRAM waits on the bus.
//!
//! The data cache is turned on only for an image linked for the bootloader (running from AXI SRAM).
//! There the SAI DMA buffers (`.sram1_bss`) are alone in D2 SRAM, which an MPU region makes
//! non-cacheable. An internal-flash image keeps them in AXI SRAM beside ordinary data, and a
//! `log-defmt` image keeps its RTT block where the probe reads it, so both get the instruction
//! cache only.
//!
//! The other DMA user, rig's excerpt replay, invalidates its own buffer after each read.

use cortex_m::peripheral::{CPUID, MPU, SCB};

/// D2 SRAM, rounded up to the power of two an MPU region needs.
const D2_BASE: u32 = 0x3000_0000;
const D2_REGION_LOG2: u32 = 19;
/// The highest-numbered region, so it wins over any other and daisy-embassy's region 0 is left alone.
const REGION: u32 = 7;

/// Turn on the instruction cache and, where DMA buffers allow, the data cache.
///
/// Call after anything that rewrites the MPU (the SDRAM builder does) and before audio starts.
pub fn enable(mpu: &mut MPU, scb: &mut SCB, cpuid: &mut CPUID) {
    scb.enable_icache();

    let in_axi_sram = (enable as *const () as usize) >> 24 == 0x24;
    if !in_axi_sram || cfg!(feature = "log-defmt") {
        return;
    }

    const EXECUTE_NEVER: u32 = 1 << 28;
    const FULL_ACCESS: u32 = 0b011 << 24;
    // TEX=001, C=0, B=0: normal memory, not cacheable.
    const NON_CACHEABLE: u32 = 0b001 << 19;
    const SIZE: u32 = (D2_REGION_LOG2 - 1) << 1;
    const ENABLE: u32 = 1;
    const PRIVILEGED_DEFAULT_MAP: u32 = 1 << 2;

    // SAFETY: the MPU is disabled while its region is written, and the region only removes
    // cacheability from D2 SRAM, so every address stays accessible as it was.
    unsafe {
        cortex_m::asm::dmb();
        mpu.ctrl.write(0);
        mpu.rnr.write(REGION);
        mpu.rbar.write(D2_BASE);
        mpu.rasr
            .write(EXECUTE_NEVER | FULL_ACCESS | NON_CACHEABLE | SIZE | ENABLE);
        mpu.ctrl.write(PRIVILEGED_DEFAULT_MAP | ENABLE);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
    scb.enable_dcache(cpuid);
}
