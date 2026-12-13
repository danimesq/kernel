//! ARMv7-A abort classification and generic page-fault integration.

use ::syscall::Exception;
use rmm::VirtualAddress;

use crate::{
    context::signal::excp_handler,
    memory::{ArchIntCtx, GenericPfFlags},
};

use super::InterruptStack;

const CPSR_MODE_MASK: usize = 0x1f;
const CPSR_USER_MODE: usize = 0x10;

fn fault_status(fsr: usize) -> usize {
    (fsr & 0x0f) | ((fsr >> 6) & 0x10)
}

unsafe fn data_fault_status() -> usize {
    let value: usize;
    unsafe {
        core::arch::asm!(
            "mrc p15, 0, {value}, c5, c0, 0",
            value = out(reg) value,
            options(nostack, preserves_flags)
        );
    }
    value
}

unsafe fn instruction_fault_status() -> usize {
    let value: usize;
    unsafe {
        core::arch::asm!(
            "mrc p15, 0, {value}, c5, c0, 1",
            value = out(reg) value,
            options(nostack, preserves_flags)
        );
    }
    value
}

unsafe fn data_fault_address() -> usize {
    let value: usize;
    unsafe {
        core::arch::asm!(
            "mrc p15, 0, {value}, c6, c0, 0",
            value = out(reg) value,
            options(nostack, preserves_flags)
        );
    }
    value
}

unsafe fn instruction_fault_address() -> usize {
    let value: usize;
    unsafe {
        core::arch::asm!(
            "mrc p15, 0, {value}, c6, c0, 2",
            value = out(reg) value,
            options(nostack, preserves_flags)
        );
    }
    value
}

fn translation_fault(status: usize) -> bool {
    matches!(status, 0b00101 | 0b00111)
}

unsafe fn handle_abort(
    stack: &mut InterruptStack,
    instruction: bool,
) -> bool {
    unsafe {
        let fsr = if instruction {
            instruction_fault_status()
        } else {
            data_fault_status()
        };
        let status = fault_status(fsr);
        let address = if instruction {
            instruction_fault_address()
        } else {
            data_fault_address()
        };
        let from_user = stack.registers.cpsr & CPSR_MODE_MASK == CPSR_USER_MODE;

        if from_user {
            warn!(
                "ARMV7 USER {} ABORT: pc={:#010x} far={:#010x} fsr={:#010x} status={:#x} cpsr={:#010x}",
                if instruction { "PREFETCH" } else { "DATA" },
                stack.registers.pc,
                address,
                fsr,
                status,
                stack.registers.cpsr,
            );
        }

        let mut flags = GenericPfFlags::empty();
        flags.set(GenericPfFlags::PRESENT, !translation_fault(status));
        flags.set(
            GenericPfFlags::INVOLVED_WRITE,
            !instruction && (fsr & (1 << 11) != 0),
        );
        flags.set(GenericPfFlags::INSTR_NOT_DATA, instruction);
        flags.set(GenericPfFlags::USER_NOT_SUPERVISOR, from_user);

        if crate::memory::page_fault_handler(stack, flags, VirtualAddress::new(address)).is_ok() {
            return true;
        }

        if from_user {
            excp_handler(Exception {
                address,
                code: if instruction { 2 } else { 1 },
            });
            return true;
        }
        false
    }
}

/// Data abort vector entry.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __armv7_data_abort_dispatch(stack: *mut InterruptStack) {
    let stack = unsafe { &mut *stack };
    if !unsafe { handle_abort(stack, false) } {
        error!("Unhandled ARMv7 data abort at {:#010x}", stack.registers.pc);
        stack.trace();
        loop {
            unsafe { crate::arch::interrupt::halt() };
        }
    }
}

/// Prefetch abort vector entry.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __armv7_prefetch_abort_dispatch(stack: *mut InterruptStack) {
    let stack = unsafe { &mut *stack };
    if !unsafe { handle_abort(stack, true) } {
        error!("Unhandled ARMv7 prefetch abort at {:#010x}", stack.registers.pc);
        stack.trace();
        loop {
            unsafe { crate::arch::interrupt::halt() };
        }
    }
}

impl ArchIntCtx for InterruptStack {
    fn ip(&self) -> usize {
        self.registers.pc
    }

    fn recover_and_efault(&mut self) {
        // Resume at the saved link register and return a nonzero copy error.
        self.registers.pc = self.registers.lr;
        self.registers.r0 = 1;
    }
}
