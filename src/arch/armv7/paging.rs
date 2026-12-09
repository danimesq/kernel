//! ARMv7-A LPAE translation-regime setup.

/// Configure the architectural registers required by the RMM ARMv7 LPAE
/// backend. The bootloader is responsible for the initial page tables and
/// entering the kernel with a valid identity/high-half map.
#[cold]
pub unsafe fn init() {
    unsafe {
        let ttbcr: u32 = 1 << 31; // EAE=1, T0SZ=0: 32-bit VA space via TTBR0.
        let mair0: u32 = 0x0044_04FF; // Attr0 Normal WB, Attr1 Device, Attr2 Normal NC.
        core::arch::asm!(
            "mcr p15, 0, {ttbcr}, c2, c0, 2",
            "mcr p15, 0, {mair0}, c10, c2, 0",
            "dsb sy",
            "isb",
            ttbcr = in(reg) ttbcr,
            mair0 = in(reg) mair0,
            options(nostack, preserves_flags)
        );
    }
}
