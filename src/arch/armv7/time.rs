//! ARM generic physical counter access through CP15.

use crate::{sync::CleanLockToken, time::NANOS_PER_SEC};

#[inline]
pub fn counter_frequency() -> u32 {
    let frequency: u32;
    unsafe {
        core::arch::asm!(
            "mrc p15, 0, {frequency}, c14, c0, 0",
            frequency = out(reg) frequency,
            options(nostack, preserves_flags)
        );
    }
    frequency
}

#[inline]
pub fn counter() -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        core::arch::asm!(
            "mrrc p15, 0, {low}, {high}, c14",
            low = out(reg) low,
            high = out(reg) high,
            options(nostack, preserves_flags)
        );
    }
    (u64::from(high) << 32) | u64::from(low)
}

pub fn monotonic_absolute(_token: &mut CleanLockToken) -> u128 {
    let frequency = counter_frequency();
    if frequency == 0 {
        return 0;
    }
    u128::from(counter()) * NANOS_PER_SEC / u128::from(frequency)
}

pub fn monotonic_resolution() -> u128 {
    let frequency = counter_frequency();
    if frequency == 0 {
        return 0;
    }
    NANOS_PER_SEC / u128::from(frequency)
}
