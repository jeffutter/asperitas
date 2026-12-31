//! Math the audio path needs that `libm` does not do in hardware on the device.

/// Square root, correctly rounded per IEEE 754 on every target.
///
/// `libm::sqrtf` has no ARM path and falls back to an integer routine of dozens of instructions, so
/// hard-float ARM uses the FPU's `vsqrt.f32` here. Everything else uses `libm`.
#[inline]
pub(crate) fn sqrtf(x: f32) -> f32 {
    #[cfg(all(target_arch = "arm", target_abi = "eabihf"))]
    {
        let y: f32;
        // SAFETY: the eabihf ABI guarantees a VFP unit. The instruction reads one register, writes
        // one register and touches no memory. It can set the cumulative exception flags in FPSCR,
        // so `preserves_flags` is deliberately absent.
        unsafe {
            core::arch::asm!(
                "vsqrt.f32 {y}, {x}",
                y = lateout(sreg) y,
                x = in(sreg) x,
                options(pure, nomem, nostack),
            );
        }
        y
    }
    #[cfg(not(all(target_arch = "arm", target_abi = "eabihf")))]
    libm::sqrtf(x)
}
