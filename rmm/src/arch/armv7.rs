//! ARMv7-A AArch32 long-descriptor translation tables (LPAE).
//!
//! This backend describes 32-bit virtual addresses and 64-bit descriptors.
//! It does not enable the MMU; the boot path must program TTBCR/TTBR and
//! invalidate translations before using these tables.
//!
//! The selected regime is TTBR0 with TTBCR.EAE=1 and TTBCR.T0SZ=0: the L1 table therefore has
//! four entries and spans the complete 32-bit virtual address space.

use core::num::NonZeroU8;

use crate::{Arch, PhysicalAddress, TableKind, VirtualAddress};

// With TTBCR.EAE=1 and TTBCR.EAE=1 and TTBCR.T0SZ=0, TTBR0.BADDR occupies bits [39:5]. The ASID in
// [55:48] and all reserved/alignment bits must not be treated as an address.
const TTBR0_BASE_ADDRESS_MASK: u64 = 0x0000_00FF_FFFF_FFE0;

#[inline(always)]
const fn ttbr0_base_address(register: u64) -> PhysicalAddress {
    PhysicalAddress::new_u64(register & TTBR0_BASE_ADDRESS_MASK)
}

/// Write a temporary byte marker directly to the QEMU virt PL011 UART.
///
/// The kernel has already selected this UART from the FDT and registers its
/// MMIO range before replacing TTBR0. This bypasses COM1 locks and the logger,
/// so it can distinguish a TTBR/TLB transition fault from logger state.
#[cfg(target_arch = "arm")]
#[inline(never)]
unsafe fn early_uart_marker(bytes: &[u8]) {
    const UART_BASE: usize = 0x8900_0000;
    const UART_FR: *const u32 = (UART_BASE + 0x18) as *const u32;
    const UART_DR: *mut u32 = UART_BASE as *mut u32;

    for byte in bytes {
        while unsafe { core::ptr::read_volatile(UART_FR) } & (1 << 5) != 0 {
            core::hint::spin_loop();
        }
        unsafe { core::ptr::write_volatile(UART_DR, u32::from(*byte)) };
    }
}

/// Build the AArch32 TLBI-by-MVA operand. The MVA occupies [31:12],
/// [11:8] is SBZ, and the current backend uses ASID 0 because it does
/// not yet manage address-space identifiers.
#[inline(always)]
fn tlbi_mva_operand(address: VirtualAddress) -> u32 {
    u32::try_from(address.data() & !(Armv7LpaeArch::PAGE_SIZE - 1))
        .expect("AArch32 virtual address does not fit in a TLBI operand")
}

#[derive(Clone, Copy, Debug)]
pub struct Armv7LpaeArch;

impl Arch for Armv7LpaeArch {
    const KERNEL_SEPARATE_TABLE: bool = false;

    const PAGE_SHIFT: usize = 12;
    const PAGE_ENTRY_SHIFT: usize = 9;
    const PAGE_LEVELS: usize = 3; // L1 (4 entries), L2 (512), L3 (512)

    // LPAE output address [39:12], stored in a 64-bit descriptor.
    const ENTRY_ADDRESS_WIDTH: usize = 28;

    // Long-descriptor format: valid=1; table/page descriptors additionally
    // set bit 1. L1/L2 block descriptors leave bit 1 clear.
    const ENTRY_FLAG_PRESENT: usize = 1 << 0;
    const ENTRY_FLAG_DEFAULT_PAGE: usize =
        Self::ENTRY_FLAG_PRESENT | (1 << 1) | (1 << 10) | (0b11 << 8);
    const ENTRY_FLAG_DEFAULT_TABLE: usize = Self::ENTRY_FLAG_PRESENT | (1 << 1);
    const ENTRY_FLAG_READONLY: usize = 1 << 7; // AP[2]
    const ENTRY_FLAG_READWRITE: usize = 0; // AP[2]=0
    const ENTRY_FLAG_PAGE_USER: usize = 1 << 6; // AP[1]
    const ENTRY_FLAG_TABLE_USER: usize = 0;
    const ENTRY_FLAG_NO_EXEC: usize = 0; // NX is bit 54, supplied by U64 override.
    const ENTRY_FLAG_EXEC: usize = 0;
    const ENTRY_FLAG_GLOBAL: usize = 0; // nG=0
    const ENTRY_FLAG_NO_GLOBAL: usize = 1 << 11; // nG=1
    const ENTRY_FLAG_DEVICE_MEMORY: usize = 0b001 << 2; // AttrIndx=1
    const ENTRY_FLAG_UNCACHEABLE: usize = 0b010 << 2; // AttrIndx=2
    const ENTRY_FLAG_WRITE_COMBINING: usize = 0b010 << 2; // AttrIndx=2

    const ENTRY_FLAG_NO_EXEC_U64: u64 = (1u64 << 54) | (1u64 << 53); // UXN | PXN
    const ENTRY_FLAG_EXEC_U64: u64 = 0;
    const ENTRY_FLAG_DEFAULT_PAGE_U64: u64 =
        Self::ENTRY_FLAG_DEFAULT_PAGE as u64 | Self::ENTRY_FLAG_NO_EXEC_U64;
    const ENTRY_FLAG_DEFAULT_TABLE_U64: u64 =
        Self::ENTRY_FLAG_DEFAULT_TABLE as u64 | Self::ENTRY_FLAG_TABLE_NO_EXEC_U64;
    // This kernel page-table subtree contains both executable .text leaves and
    // execute-never data leaves. Do not set XNTable/PXNTable on intermediate
    // descriptors; keep execute permissions at the leaf-page level.
    const ENTRY_FLAG_TABLE_NO_EXEC_U64: u64 = 0;
    const ENTRY_FLAG_TABLE_NO_GLOBAL_U64: u64 = 0;

    const PAGE_ADDRESS_SHIFT: usize = 32;
    const PAGE_ADDRESS_SIZE: u64 = 1u64 << 32;
    const PAGE_ADDRESS_MASK: usize = 0xFFFF_F000;
    const PAGE_NEGATIVE_MASK: usize = 0;

    // Match the kernel's high-half mapping convention: VA = PA + 0x8000_0000.
    // This offset must be reconciled with the final ARMv7 linker map before boot.
    const PHYS_OFFSET: usize = 0x8000_0000;

    fn page_entries(level: usize) -> usize {
        if level == 2 { 4 } else { 512 }
    }

    fn entry_flag_large(_level: NonZeroU8) -> Option<usize> {
        // LPAE block/page distinction is descriptor bit[1], not a set-only
        // huge-page flag. Use the u64 overrides below for the real operation.
        None
    }

    fn entry_flag_large_u64(_level: NonZeroU8) -> Option<u64> {
        Some(1 << 1)
    }

    fn entry_is_large(level: NonZeroU8, data: u64) -> bool {
        // Valid block descriptors have bit[1]=0 at L1/L2. L3 only permits pages.
        level.get() > 0 && data & 0b11 == 0b01
    }

    fn entry_set_large(level: NonZeroU8, data: u64) -> Option<u64> {
        if level.get() == 0 || level.get() >= 3 {
            return None;
        }
        Some(data & !(1 << 1))
    }

    #[inline(always)]
    fn invalidate(address: VirtualAddress) {
        #[cfg(target_arch = "arm")]
        unsafe {
            core::arch::asm!(
                "dsb ishst",
                "mcr p15, 0, {address}, c8, c7, 1",
                "dsb ish",
                "isb",
                address = in(reg) tlbi_mva_operand(address),
                options(nostack, preserves_flags)
            );
        }
        #[cfg(not(target_arch = "arm"))]
        let _ = address;
    }

    #[inline(always)]
    fn invalidate_all() {
        #[cfg(target_arch = "arm")]
        unsafe {
            let zero: u32 = 0;

            // Keep each stage separate while diagnosing the QEMU Cortex-A7
            // LPAE handoff. These markers bypass the logger and COM1 lock.
            early_uart_marker(b"TLBI:BEGIN\r\n");
            core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
            early_uart_marker(b"TLBI:DSB-ISHST-DONE\r\n");
            // ARMv7-A TLBIALL invalidates all unlocked unified-TLB entries
            // on this PE. The Rt operand is architecturally ignored.
            core::arch::asm!(
                "mcr p15, 0, {zero}, c8, c7, 0",
                zero = in(reg) zero,
                options(nostack, preserves_flags)
            );
            early_uart_marker(b"TLBI:MCR-DONE\r\n");
            core::arch::asm!("dsb ish", options(nostack, preserves_flags));
            early_uart_marker(b"TLBI:DSB-ISH-DONE\r\n");
            core::arch::asm!("isb", options(nostack, preserves_flags));
            early_uart_marker(b"TLBI:ISB-DONE\r\n");
        }
    }

    #[inline(always)]
    fn table(_table_kind: TableKind) -> PhysicalAddress {
        #[cfg(target_arch = "arm")]
        unsafe {
            let low: u32;
            let high: u32;
            core::arch::asm!(
                "mrrc p15, 0, {low}, {high}, c2", // TTBR0; TTBCR.EAE must be one and TTBCR.T0SZ must be zero.
                low = out(reg) low,
                high = out(reg) high,
                options(nostack, preserves_flags)
            );
            return ttbr0_base_address(u64::from(low) | (u64::from(high) << 32));
        }
        #[cfg(not(target_arch = "arm"))]
        {
            PhysicalAddress::new(0)
        }
    }

    #[inline(always)]
    unsafe fn set_table(_table_kind: TableKind, address: PhysicalAddress) {
        #[cfg(target_arch = "arm")]
        unsafe {
            #[cfg(target_arch = "arm")]
            early_uart_marker(b"\r\nRMM:SET-TTBR-BEGIN\r\n");

            let table_base = address.data_u64();
            assert_eq!(
                table_base & !TTBR0_BASE_ADDRESS_MASK,
                0,
                "TTBR0 base must be 32-byte aligned and fit in the 40-bit LPAE address field"
            );
            let low = table_base as u32;
            let high = (table_base >> 32) as u32;
            core::arch::asm!(
                "dsb ishst",
                "mcrr p15, 0, {low}, {high}, c2", // TTBR0; TTBCR.EAE must be one and TTBCR.T0SZ must be zero.
                "isb",
                low = in(reg) low,
                high = in(reg) high,
                options(nostack, preserves_flags)
            );
            #[cfg(target_arch = "arm")]
            early_uart_marker(b"RMM:TTBR-WRITTEN\r\n");

            Self::invalidate_all();
            #[cfg(target_arch = "arm")]
            early_uart_marker(b"RMM:TLBI-COMPLETE\r\n");
        }
        #[cfg(not(target_arch = "arm"))]
        let _ = address;
    }

    fn phys_to_virt(phys: PhysicalAddress) -> VirtualAddress {
        // PHYS_OFFSET maps PA [0, 2 GiB) into VA [0x80000000, 0xFFFFFFFF].
        // Reject addresses outside this direct-map window instead of allowing
        // AArch32 addition to wrap into the user half of the address space.
        let virtual_address = phys
            .data_u64()
            .checked_add(Self::PHYS_OFFSET as u64)
            .filter(|address| *address <= u64::from(u32::MAX))
            .expect("physical address is outside the ARMv7 direct-map window");
        VirtualAddress::new(
            usize::try_from(virtual_address)
                .expect("ARMv7 virtual address does not fit in usize"),
        )
    }

    fn virt_is_valid(_address: VirtualAddress) -> bool {
        true
    }
}

const _: () = {
    assert!(Armv7LpaeArch::PAGE_SIZE == 4096);
    assert!(Armv7LpaeArch::PAGE_ENTRY_SIZE == 8);
    assert!(Armv7LpaeArch::PAGE_LEVELS == 3);
    assert!(Armv7LpaeArch::PAGE_ADDRESS_SIZE == 0x1_0000_0000);
    assert!(Armv7LpaeArch::ENTRY_ADDRESS_MASK_U64 == 0x0FFF_FFFF);
};


#[cfg(test)]
mod tests {
    use crate::{Arch, PageEntry, PageFlags, PhysicalAddress, VirtualAddress};
    use super::{tlbi_mva_operand, ttbr0_base_address, Armv7LpaeArch};

    #[test]
    fn descriptor_preserves_40_bit_output_address() {
        let physical = 0xAB_1234_5000u64;
        let entry = PageEntry::<Armv7LpaeArch>::try_new_u64(
            physical,
            Armv7LpaeArch::ENTRY_FLAG_DEFAULT_PAGE_U64,
        ).expect("aligned 40-bit address must fit LPAE");
        assert_eq!(entry.address().unwrap().data_u64(), physical);
        assert_eq!(
            ((entry.data_u64()
                & (Armv7LpaeArch::ENTRY_ADDRESS_MASK_U64
                    << Armv7LpaeArch::ENTRY_ADDRESS_SHIFT))
                >> 32)
                & 0xFF,
            0xAB,
        );
    }

    #[test]
    fn block_descriptor_uses_lpae_type_bit() {
        let page_flags = Armv7LpaeArch::ENTRY_FLAG_DEFAULT_PAGE_U64;
        assert!(Armv7LpaeArch::entry_set_large(
            core::num::NonZeroU8::new(1).unwrap(),
            page_flags,
        ).is_some());
        assert!(Armv7LpaeArch::entry_set_large(
            core::num::NonZeroU8::new(2).unwrap(),
            page_flags,
        ).is_some());
        assert!(Armv7LpaeArch::entry_set_large(
            core::num::NonZeroU8::new(3).unwrap(),
            page_flags,
        ).is_none());

        let page = PageEntry::<Armv7LpaeArch>::try_new_u64(
            0x4000_0000,
            page_flags,
        ).unwrap();
        let block = unsafe {
            PageEntry::<Armv7LpaeArch>::from_data_u64(
                Armv7LpaeArch::entry_set_large(
                    core::num::NonZeroU8::new(2).unwrap(),
                    page.data_u64(),
                )
                .unwrap(),
            )
        };
        assert_eq!(block.data_u64() & 0b11, 0b01);
        assert!(Armv7LpaeArch::entry_is_large(core::num::NonZeroU8::new(2).unwrap(), block.data_u64()));
        assert!(!Armv7LpaeArch::entry_is_large(core::num::NonZeroU8::new(2).unwrap(), page.data_u64()));
    }

    #[test]
    fn descriptor_rejects_unaligned_and_over_40_bit_addresses() {
        assert!(PageEntry::<Armv7LpaeArch>::try_new_u64(0x1001, 0).is_none());
        assert!(PageEntry::<Armv7LpaeArch>::try_new_u64(1u64 << 40, 0).is_none());
    }

    #[test]
    fn page_flags_include_privileged_and_unprivileged_xn() {
        let flags = PageFlags::<Armv7LpaeArch>::new();
        assert_eq!(flags.data_u64() & ((1u64 << 53) | (1u64 << 54)), (1u64 << 53) | (1u64 << 54));
    }

    #[test]
    fn table_descriptors_leave_execute_policy_to_leaf_pages() {
        let xn_mask = (1u64 << 53) | (1u64 << 54);
        let table_flags = PageFlags::<Armv7LpaeArch>::new_table();
        let data_page_flags = PageFlags::<Armv7LpaeArch>::new();
        let executable_page_flags = PageFlags::<Armv7LpaeArch>::new().execute(true);

        assert_eq!(table_flags.data_u64() & xn_mask, 0);
        assert_eq!(data_page_flags.data_u64() & xn_mask, xn_mask);
        assert_eq!(executable_page_flags.data_u64() & xn_mask, 0);
    }

    #[test]
    fn physical_address_round_trips_full_width() {
        let address = PhysicalAddress::new_u64(0xFF_FFFF_F000);
        assert_eq!(address.data_u64(), 0xFF_FFFF_F000);
    }

    #[test]
    fn ttbr0_uses_only_the_lpae_base_address_field() {
        let base = 0xAB_CDEF_0120u64;
        let raw_ttbr0 =
            (0xEFu64 << 56) | (0xA5u64 << 48) | (0x5Au64 << 40) | (base | 0x7);
        assert_eq!(ttbr0_base_address(raw_ttbr0).data_u64(), base);
    }

    #[test]
    fn tlbi_operand_keeps_the_mva_in_bits_31_to_12_and_clears_asid() {
        assert_eq!(
            tlbi_mva_operand(VirtualAddress::new(0x8123_4567)),
            0x8123_4000,
        );
    }

    #[test]
    fn direct_map_accepts_the_last_address_in_its_2gib_window() {
        assert_eq!(
            Armv7LpaeArch::phys_to_virt(PhysicalAddress::new_u64(0x7FFF_FFFF)).data(),
            0xFFFF_FFFFusize,
        );
    }

    #[test]
    #[should_panic(expected = "physical address is outside the ARMv7 direct-map window")]
    fn direct_map_rejects_physical_addresses_outside_its_2gib_window() {
        Armv7LpaeArch::phys_to_virt(PhysicalAddress::new_u64(0x8000_0000));
    }

    #[test]
    fn pointer_sized_page_api_remains_compatible() {
        let entry = PageEntry::<Armv7LpaeArch>::try_new(
            0x4000usize,
            Armv7LpaeArch::ENTRY_FLAG_DEFAULT_PAGE,
        ).expect("the original usize API must remain usable");
        assert_eq!(entry.address().unwrap().data_u64(), 0x4000);

        let flags = unsafe { PageFlags::<Armv7LpaeArch>::from_data(1usize) }
            .custom_flag(1usize << 6, true);
        assert!(flags.has_flag(1usize << 6));
        assert_eq!(flags.data(), 1usize | (1usize << 6));
    }
}
