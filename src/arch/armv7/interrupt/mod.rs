//! ARMv7-A exception and interrupt primitives.

use core::arch::asm;

pub mod exception;
pub mod handler;
pub mod irq;
pub mod syscall;
pub mod trace;

pub use handler::InterruptStack;

/// Disable IRQ delivery on the current PE.
#[inline(always)]
pub unsafe fn disable() {
    unsafe { asm!("cpsid i", options(nostack, preserves_flags)) };
}

/// Enable IRQ delivery and wait atomically for an interrupt.
#[inline(always)]
pub unsafe fn enable_and_halt() {
    unsafe {
        asm!(
            "cpsie i",
            "dsb sy",
            "wfi",
            options(nostack, preserves_flags)
        );
    }
}

/// Enable IRQ delivery and allow a pending interrupt to be observed.
#[inline(always)]
pub unsafe fn enable_and_nop() {
    unsafe {
        asm!("cpsie i", "nop", options(nostack, preserves_flags));
    }
}

/// Wait for an interrupt while leaving the current mask state unchanged.
#[inline(always)]
pub unsafe fn halt() {
    unsafe { asm!("wfi", options(nostack, preserves_flags)) };
}
