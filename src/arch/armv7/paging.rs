//! ARMv7-A LPAE translation-regime validation and memory attributes.

/// Validate the bootloader's LPAE setup and install the MAIR attributes used
/// by the RMM ARMv7 backend.
///
/// We deliberately do not toggle TTBCR.EAE while the MMU is running: changing
/// the short-descriptor/long-descriptor regime underneath active translations
/// would invalidate the current translation tables. The boot protocol must
/// enter the kernel with EAE=1 and a 32-bit TTBR0 address space.
#[cold]
pub unsafe fn init() {
    unsafe {
        let ttbcr: u32;
        core::arch::asm!(
            "mrc p15, 0, {value}, c2, c0, 2",
            value = out(reg) ttbcr,
            options(nostack, preserves_flags)
        );

        assert_ne!(
            ttbcr & (1 << 31),
            0,
            "ARMv7 kernel requires the bootloader to enable LPAE (TTBCR.EAE=1)"
        );
        assert_eq!(
            ttbcr & 0b111,
            0,
            "ARMv7 kernel requires a 32-bit TTBR0 virtual address range (T0SZ=0)"
        );

        // Attr0: Normal WB/WA; Attr1: Device-nGnRE; Attr2: Normal non-cacheable.
        let mair0: u32 = 0x0044_04FF;
        core::arch::asm!(
            "mcr p15, 0, {value}, c10, c2, 0",
            "dsb sy",
            "isb",
            value = in(reg) mair0,
            options(nostack, preserves_flags)
        );
    }
}
