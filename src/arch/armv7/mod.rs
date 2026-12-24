//! ARMv7-A architecture backend for AArch32.
//!
//! The initial runnable target is ARMv7-A with the LPAE translation regime.
//! Cortex-A7 bring-up uses architectural VFP and generic timer interfaces
//! plus a GICv2-compatible interrupt controller.

pub mod consts;
pub mod debug;
pub mod device;
pub mod interrupt;
pub mod ipi;
#[cfg(feature = "h3-eint-runtime-probe")]
pub mod h3_eint_probe;
pub mod misc;
pub mod paging;
pub mod start;
pub mod stop;
pub mod time;
pub mod vectors;

pub use ::rmm::armv7::Armv7LpaeArch as CurrentRmmArch;
pub use arch_copy_to_user as arch_copy_from_user;

#[unsafe(naked)]
pub unsafe extern "C" fn arch_copy_to_user(dst: usize, src: usize, len: usize) -> u8 {
    core::arch::naked_asm!(
        ".global __usercopy_start",
        "__usercopy_start:",
        "mov r3, r0",
        "mov r0, #0",
        "2:",
        "cmp r2, #0",
        "beq 3f",
        "ldrb r12, [r1], #1",
        "strb r12, [r3], #1",
        "subs r2, r2, #1",
        "bne 2b",
        "3:",
        "bx lr",
        ".global __usercopy_end",
        "__usercopy_end:",
    );
}

/// Maximum VFPv3-D32 save area plus alignment slack.
pub const KFX_SIZE: usize = 1024;

pub fn kfx_size() -> usize {
    KFX_SIZE
}

#[inline]
pub fn current_stack_ptr() -> *mut u8 {
    let value: *mut u8;
    unsafe {
        core::arch::asm!(
            "mov {value}, sp",
            value = out(reg) value,
            options(nomem, preserves_flags, nostack)
        );
    }
    value
}
