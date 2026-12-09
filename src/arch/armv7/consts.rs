//! ARMv7-A virtual-memory layout.
//!
//! User mappings occupy the lower 2 GiB. The kernel direct map occupies the
//! upper 2 GiB, matching the LPAE backend's physical offset.

/// Translation granule shift.
pub const PAGE_SHIFT: usize = 12;
/// 4 KiB translation granule.
pub const PAGE_SIZE: usize = 1 << PAGE_SHIFT;

/// First address not available to userspace.
pub const USER_END_OFFSET: usize = 0x8000_0000;

/// Kernel heap placement within the high-half direct map.
#[inline(always)]
pub fn kernel_heap_offset() -> usize {
    0xE000_0000
}
