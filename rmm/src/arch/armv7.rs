//! ARMv7-A AArch32 long-descriptor translation tables (LPAE).
//!
//! This backend describes 32-bit virtual addresses and 64-bit descriptors.
//! It does not enable the MMU; the boot path must program TTBCR/TTBR and
//! invalidate translations before using these tables.

use core::num::NonZeroU8;

use crate::{Arch, PhysicalAddress, TableKind, VirtualAddress};

#[derive(Clone, Copy, Debug)]
pub struct Armv7LpaeArch;

impl Arch for Armv7LpaeArch {
    const KERNEL_SEPARATE_TABLE: bool = true;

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

    const ENTRY_FLAG_NO_EXEC_U64: u64 = 1u64 << 54; // UXN
    const ENTRY_FLAG_EXEC_U64: u64 = 0;
    const ENTRY_FLAG_TABLE_NO_EXEC_U64: u64 = (1u64 << 54) | (1u64 << 53); // UXNTable | PXNTable
    const ENTRY_FLAG_TABLE_NO_GLOBAL_U64: u64 = 0;

    const PAGE_ADDRESS_SHIFT: usize = 32;
    const PAGE_ADDRESS_SIZE: u64 = 1u64 << 32;
    const PAGE_ADDRESS_MASK: usize = 0xFFFF_F000;
    const PAGE_NEGATIVE_MASK: usize = 0;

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
                address = in(reg) address.data(),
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
            core::arch::asm!(
                "dsb ishst",
                "mcr p15, 0, {zero}, c8, c7, 0",
                "dsb ish",
                "isb",
                zero = in(reg) zero,
                options(nostack, preserves_flags)
            );
        }
    }

    #[inline(always)]
    fn table(_table_kind: TableKind) -> PhysicalAddress {
        #[cfg(target_arch = "arm")]
        unsafe {
            let value: u32;
            core::arch::asm!(
                "mrc p15, 0, {value}, c2, c0, 0",
                out(reg) value,
                options(nostack, preserves_flags)
            );
            return PhysicalAddress::new(value as usize);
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
            let value = u32::try_from(address.data_u64())
                .expect("AArch32 TTBR base must be addressable in 32 bits");
            core::arch::asm!(
                "dsb ishst",
                "mcr p15, 0, {value}, c2, c0, 0",
                "isb",
                value = in(reg) value,
                options(nostack, preserves_flags)
            );
            Self::invalidate_all();
        }
        #[cfg(not(target_arch = "arm"))]
        let _ = address;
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
