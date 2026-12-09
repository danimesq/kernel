//! Safe stop fallbacks while PSCI power control is not yet wired into ARMv7.

use crate::sync::CleanLockToken;

pub unsafe fn kreset() -> ! {
    unsafe { emergency_reset() }
}

pub unsafe fn emergency_reset() -> ! {
    unsafe {
        crate::arch::interrupt::disable();
        loop {
            crate::arch::interrupt::halt();
        }
    }
}

pub unsafe fn kstop(_token: &mut CleanLockToken) -> ! {
    unsafe {
        crate::arch::interrupt::disable();
        loop {
            crate::arch::interrupt::halt();
        }
    }
}
