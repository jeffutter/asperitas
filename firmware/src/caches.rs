//! CPU caches. The reset state has both off, which is far too slow for the resonator: every
//! instruction fetch and constant load from AXI SRAM waits on the bus.
//!
//! The data cache is turned on only for an image linked for the bootloader (running from AXI SRAM).
//! There the SAI and MIDI DMA buffers (`.sram1_bss`) are alone in D2 SRAM, which an MPU region makes
//! non-cacheable. An internal-flash image keeps them in AXI SRAM beside ordinary data, and a
//! `log-defmt` image keeps its RTT block where the probe reads it, so both get the instruction
//! cache only.
//!
//! The other DMA user, rig's excerpt replay, cleans its staging after zeroing it at boot and
//! invalidates its own buffer after each read.

use cortex_m::peripheral::{CPUID, MPU, SCB};

/// D2 SRAM, rounded up to the power of two an MPU region needs.
const D2_BASE: u32 = 0x3000_0000;
const D2_REGION_LOG2: u32 = 19;
/// The highest-numbered region, so it wins over any other and daisy-embassy's region 0 is left alone.
const REGION: u32 = 7;
const SDRAM_REGION: u32 = 6;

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

/// Where the SDRAM answers, and its 64 MiB as a power of two.
pub const SDRAM_BASE: u32 = 0xC000_0000;
pub const SDRAM_REGION_LOG2: u32 = 26;

/// Make `1 << size_log2` bytes of the SDRAM at `base`, a multiple of that size, cacheable,
/// write-back. Without this the SDRAM is Device memory and every access goes out on the bus
/// (docs/reference/daisy-seed3.md, "External SDRAM").
///
/// Call it after `Sdram::init`: Normal memory may be read speculatively, so the controller must be
/// up first.
///
/// Only for a region no DMA touches, in an image that calls [`enable`] as well. `rig`'s capture ring
/// is not one: it is handed over on the understanding that it is uncached. One region per image.
pub fn cache_sdram(mpu: &mut MPU, base: u32, size_log2: u32) {
    const EXECUTE_NEVER: u32 = 1 << 28;
    const FULL_ACCESS: u32 = 0b011 << 24;
    // TEX=001, C=1, B=1: normal memory, write-back, write and read allocate.
    const WRITE_BACK: u32 = (0b001 << 19) | (0b11 << 16);
    const ENABLE: u32 = 1;
    const PRIVILEGED_DEFAULT_MAP: u32 = 1 << 2;

    // SAFETY: the MPU is disabled while its region is written, and the region covers SDRAM alone,
    // which stays readable and writable. By this function's contract no other bus master reads or
    // writes it, so there is nothing for the cache to be incoherent with.
    unsafe {
        cortex_m::asm::dmb();
        mpu.ctrl.write(0);
        mpu.rnr.write(SDRAM_REGION);
        mpu.rbar.write(base);
        mpu.rasr
            .write(EXECUTE_NEVER | FULL_ACCESS | WRITE_BACK | ((size_log2 - 1) << 1) | ENABLE);
        mpu.ctrl.write(PRIVILEGED_DEFAULT_MAP | ENABLE);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}
