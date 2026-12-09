use core::{num::NonZeroU8, ptr};

use crate::{PhysicalAddress, TableKind, VirtualAddress};

//TODO: Support having all page tables compile on all architectures
#[cfg(target_arch = "aarch64")]
pub mod aarch64;
#[cfg(any(target_arch = "arm", test))]
pub mod armv7;
#[cfg(all(feature = "std", target_pointer_width = "64"))]
pub mod emulate;
#[cfg(target_arch = "riscv64")]
pub mod riscv64;
#[cfg(target_arch = "x86")]
pub mod x86;
#[cfg(target_arch = "x86_64")]
pub mod x86_64;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86_shared;

// ARMv7 has its own AArch32 LPAE backend and is never routed through x86.

pub trait Arch: Clone + Copy {
    /// Does the architecture use a separate page table for the kernel.
    ///
    /// If false, the page table entries corresponding to the top half of the
    /// address space will be copied into the top level of every page table
    /// and will never be unmapped when unmapping pages.
    const KERNEL_SEPARATE_TABLE: bool;

    const PAGE_SHIFT: usize;
    const PAGE_ENTRY_SHIFT: usize;
    const PAGE_LEVELS: usize;

    const ENTRY_ADDRESS_WIDTH: usize; // Number of bits of physical address in PTE
    const ENTRY_ADDRESS_SHIFT: usize = Self::PAGE_SHIFT; // Offset of physical address in PTE
    const ENTRY_FLAG_DEFAULT_PAGE: usize;
    const ENTRY_FLAG_DEFAULT_TABLE: usize;
    const ENTRY_FLAG_PRESENT: usize;
    const ENTRY_FLAG_READONLY: usize;
    const ENTRY_FLAG_READWRITE: usize;
    const ENTRY_FLAG_PAGE_USER: usize; // Leaf table user page flag
    const ENTRY_FLAG_TABLE_USER: usize = Self::ENTRY_FLAG_PAGE_USER; // Directory user page table flag

    // TODO: rather than global constants, use an associated type that wraps the format of page
    // table entries
    const ENTRY_FLAG_NO_EXEC: usize;
    const ENTRY_FLAG_EXEC: usize;
    const ENTRY_FLAG_GLOBAL: usize;
    const ENTRY_FLAG_NO_GLOBAL: usize;
    const ENTRY_FLAG_DEVICE_MEMORY: usize;
    const ENTRY_FLAG_UNCACHEABLE: usize;
    const ENTRY_FLAG_WRITE_COMBINING: usize;

    // Keep descriptor values separate from usize so AArch32 can represent
    // 64-bit LPAE descriptors without truncating architectural flag bits.
    const ENTRY_FLAG_DEFAULT_PAGE_U64: u64 = Self::ENTRY_FLAG_DEFAULT_PAGE as u64;
    const ENTRY_FLAG_DEFAULT_TABLE_U64: u64 = Self::ENTRY_FLAG_DEFAULT_TABLE as u64;
    const ENTRY_FLAG_PRESENT_U64: u64 = Self::ENTRY_FLAG_PRESENT as u64;
    const ENTRY_FLAG_READONLY_U64: u64 = Self::ENTRY_FLAG_READONLY as u64;
    const ENTRY_FLAG_READWRITE_U64: u64 = Self::ENTRY_FLAG_READWRITE as u64;
    const ENTRY_FLAG_PAGE_USER_U64: u64 = Self::ENTRY_FLAG_PAGE_USER as u64;
    const ENTRY_FLAG_TABLE_USER_U64: u64 = Self::ENTRY_FLAG_TABLE_USER as u64;
    const ENTRY_FLAG_NO_EXEC_U64: u64 = Self::ENTRY_FLAG_NO_EXEC as u64;
    const ENTRY_FLAG_EXEC_U64: u64 = Self::ENTRY_FLAG_EXEC as u64;
    const ENTRY_FLAG_GLOBAL_U64: u64 = Self::ENTRY_FLAG_GLOBAL as u64;
    const ENTRY_FLAG_NO_GLOBAL_U64: u64 = Self::ENTRY_FLAG_NO_GLOBAL as u64;
    const ENTRY_FLAG_DEVICE_MEMORY_U64: u64 = Self::ENTRY_FLAG_DEVICE_MEMORY as u64;
    const ENTRY_FLAG_UNCACHEABLE_U64: u64 = Self::ENTRY_FLAG_UNCACHEABLE as u64;
    const ENTRY_FLAG_WRITE_COMBINING_U64: u64 = Self::ENTRY_FLAG_WRITE_COMBINING as u64;

    // Table descriptors may use different XN/global fields than leaf descriptors.
    const ENTRY_FLAG_TABLE_NO_EXEC_U64: u64 = Self::ENTRY_FLAG_NO_EXEC_U64;
    const ENTRY_FLAG_TABLE_NO_GLOBAL_U64: u64 = Self::ENTRY_FLAG_NO_GLOBAL_U64;

    /// Flag used to specify large/huge pages (such as 2MiB/1GiB on x86_64), not meaningful for
    /// leaf tables obviously.
    fn entry_flag_large(_level: NonZeroU8) -> Option<usize> {
        None
    }

    fn entry_flag_large_u64(level: NonZeroU8) -> Option<u64> {
        Self::entry_flag_large(level).map(|flag| flag as u64)
    }

    /// Test whether a descriptor at this level is a large/block mapping.
    fn entry_is_large(level: NonZeroU8, data: u64) -> bool {
        Self::entry_flag_large_u64(level).is_some_and(|flag| data & flag != 0)
    }

    /// Convert a leaf-style descriptor into a large/block descriptor.
    fn entry_set_large(level: NonZeroU8, data: u64) -> Option<u64> {
        Self::entry_flag_large_u64(level).map(|flag| data | flag)
    }

    /// Number of descriptors in a table at this level.
    /// Most architectures use uniform geometry; ARMv7 LPAE overrides this.
    fn page_entries(_level: usize) -> usize {
        Self::PAGE_ENTRIES
    }

    /// Read a descriptor while preserving its full architectural width.
    #[inline(always)]
    unsafe fn read_entry(address: VirtualAddress) -> u64 {
        unsafe {
            match Self::PAGE_ENTRY_SIZE {
                4 => Self::read::<u32>(address) as u64,
                8 => Self::read::<u64>(address),
                size => panic!("unsupported page-table entry size: {size}"),
            }
        }
    }

    /// Write a descriptor using the architecture's physical entry width.
    #[inline(always)]
    unsafe fn write_entry(address: VirtualAddress, value: u64) {
        unsafe {
            match Self::PAGE_ENTRY_SIZE {
                4 => {
                    let value = u32::try_from(value)
                        .expect("32-bit page-table descriptor overflow");
                    Self::write::<u32>(address, value);
                }
                8 => Self::write::<u64>(address, value),
                size => panic!("unsupported page-table entry size: {size}"),
            }
        }
    }

    const PHYS_OFFSET: usize;

    const PAGE_SIZE: usize = 1 << Self::PAGE_SHIFT;
    const PAGE_OFFSET_MASK: usize = Self::PAGE_SIZE - 1;
    const PAGE_ADDRESS_SHIFT: usize = Self::PAGE_LEVELS * Self::PAGE_ENTRY_SHIFT + Self::PAGE_SHIFT;
    const PAGE_ADDRESS_SIZE: u64 = 1 << (Self::PAGE_ADDRESS_SHIFT as u64);
    const PAGE_ADDRESS_MASK: usize = (Self::PAGE_ADDRESS_SIZE - (Self::PAGE_SIZE as u64)) as usize;
    const PAGE_ENTRY_SIZE: usize = 1 << (Self::PAGE_SHIFT - Self::PAGE_ENTRY_SHIFT);
    const PAGE_ENTRIES: usize = 1 << Self::PAGE_ENTRY_SHIFT;
    const PAGE_ENTRY_MASK: usize = Self::PAGE_ENTRIES - 1;
    const PAGE_NEGATIVE_MASK: usize = !(Self::PAGE_ADDRESS_SIZE - 1) as usize;

    const ENTRY_ADDRESS_SIZE: usize = 1 << Self::ENTRY_ADDRESS_WIDTH; // size of addressable physical memory, in pages
    const ENTRY_ADDRESS_MASK: usize = Self::ENTRY_ADDRESS_SIZE - 1; // Mask of physical address, starting at 0th bit
    const ENTRY_FLAGS_MASK: usize = !(Self::ENTRY_ADDRESS_MASK << Self::ENTRY_ADDRESS_SHIFT);

    const ENTRY_ADDRESS_SIZE_U64: u64 = 1u64 << Self::ENTRY_ADDRESS_WIDTH;
    const ENTRY_ADDRESS_MASK_U64: u64 = Self::ENTRY_ADDRESS_SIZE_U64 - 1;
    const ENTRY_FLAGS_MASK_U64: u64 =
        !(Self::ENTRY_ADDRESS_MASK_U64 << Self::ENTRY_ADDRESS_SHIFT);

    #[inline(always)]
    unsafe fn read<T>(address: VirtualAddress) -> T {
        unsafe { ptr::read(address.data() as *const T) }
    }

    #[inline(always)]
    unsafe fn write<T>(address: VirtualAddress, value: T) {
        unsafe { ptr::write(address.data() as *mut T, value) }
    }

    #[inline(always)]
    unsafe fn write_bytes(address: VirtualAddress, value: u8, count: usize) {
        unsafe { ptr::write_bytes(address.data() as *mut u8, value, count) }
    }

    fn invalidate(address: VirtualAddress);
    fn invalidate_all();

    fn table(table_kind: TableKind) -> PhysicalAddress;
    unsafe fn set_table(table_kind: TableKind, address: PhysicalAddress);

    #[inline(always)]
    fn phys_to_virt(phys: PhysicalAddress) -> VirtualAddress {
        #[cfg(not(target_pointer_width = "32"))]
        match phys.data().checked_add(Self::PHYS_OFFSET) {
            Some(some) => VirtualAddress::new(some),
            None => panic!("phys_to_virt({:#x}) overflow", phys.data()),
        }
        // FIXME: Overflow on purpose
        #[cfg(target_pointer_width = "32")]
        {
            VirtualAddress::new(phys.data() + Self::PHYS_OFFSET)
        }
    }

    fn virt_is_valid(address: VirtualAddress) -> bool;
}
