//! SVC entry and return support for the ARM EABI.

use super::InterruptStack;

/// Called by the AArch32 exception vector after the user register frame has
/// been materialized on the current context's kernel stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __armv7_svc_dispatch(stack: *mut InterruptStack) {
    let stack = unsafe { &mut *stack };
    let regs = &stack.registers;
    let mut token = unsafe { crate::sync::CleanLockToken::new() };
    let result = crate::syscall::syscall(
        regs.r7,
        regs.r0,
        regs.r1,
        regs.r2,
        regs.r3,
        regs.r4,
        regs.r5,
        &mut token,
    );
    stack.registers.r0 = result;
}

/// First-entry trampoline for a newly scheduled user context.
///
/// r4 holds the kernel-side entry function. When it returns, the saved
/// InterruptStack is restored and the PE returns to User mode.
#[unsafe(naked)]
pub unsafe extern "C" fn enter_usermode() -> ! {
    core::arch::naked_asm!(
        "blx r4",
        "mov r12, sp",
        "ldr lr, [r12, #60]",
        "ldr r0, [r12, #64]",
        "msr spsr_cxsf, r0",
        "add r0, r12, #52",
        "ldmia r0, {{sp, lr}}^",
        "add sp, sp, #72",
        "ldmia r12, {{r0-r11}}",
        "ldr r12, [r12, #48]",
        "movs pc, lr",
    );
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn do_exception_unhandled() -> ! {
    loop {
        unsafe { crate::arch::interrupt::halt() };
    }
}
