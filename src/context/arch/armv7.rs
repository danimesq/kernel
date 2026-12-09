//! AArch32 context state and switch path for ARMv7-A.
//!
//! The exception frame uses the ARM EABI register layout from the syscall
//! crate. The scheduler context stores only AAPCS callee-saved registers;
//! user-visible registers are kept in the exception frame on the context's
//! kernel stack.

use core::{mem::{offset_of, size_of}, ptr};
use rmm::{Arch, VirtualAddress};
use spin::Once;
use syscall::{error::*, EnvRegisters, FloatRegisters, Result};

use crate::{
    arch::interrupt::InterruptStack,
    common::aligned_box::AlignedBox,
    context::context::Kstack,
    memory::RmmA,
    percpu::PercpuBlock,
};

/// VFPv3-D32 state: 32 64-bit registers plus FPSCR, rounded to 16-byte size.
pub const KFX_ALIGN: usize = 16;

pub fn new_kfx() -> Result<AlignedBox<[u8], { KFX_ALIGN }>> {
    AlignedBox::try_zeroed_slice(crate::arch::kfx_size())
}

#[derive(Clone, Debug, Default)]
#[repr(C)]
pub struct Context {
    /// AAPCS callee-saved registers.
    r4: usize,
    r5: usize,
    r6: usize,
    r7: usize,
    r8: usize,
    r9: usize,
    r10: usize,
    r11: usize,
    /// Stack pointer and link register saved at the switch boundary.
    sp: usize,
    lr: usize,
    /// User TLS pointer (CP15 TPIDRURW).
    pub(crate) tp: usize,
}

impl Context {
    pub fn new() -> Self {
        Self::default()
    }

    fn set_stack(&mut self, address: usize) {
        self.sp = address;
    }

    fn set_r4(&mut self, value: usize) {
        self.r4 = value;
    }

    fn set_lr(&mut self, value: usize) {
        self.lr = value;
    }

    pub(crate) fn setup_initial_call(
        &mut self,
        stack: &Kstack,
        func: extern "C" fn(),
        userspace_allowed: bool,
    ) {
        let mut stack_top = stack.initial_top();

        if userspace_allowed {
            // Keep the initial exception frame at the exact location expected
            // by Context::regs()/regs_mut(). The extra word in InterruptStack
            // preserves the AAPCS 8-byte stack alignment.
            const FRAME_SIZE: usize = size_of::<InterruptStack>();
            unsafe {
                stack_top = stack_top.sub(FRAME_SIZE);
                stack_top.write_bytes(0, FRAME_SIZE);
                let frame = &mut *stack_top.cast::<InterruptStack>();
                frame.init();
                frame.registers.cpsr = 0x10; // User mode, IRQ/FIQ initially enabled.
            }
        }

        self.set_lr(crate::arch::interrupt::syscall::enter_usermode as usize);
        self.set_r4(func as usize);
        self.set_stack(stack_top as usize);
    }

    #[allow(unused)]
    pub fn dump(&self) {
        println!("r4:  0x{:08x}", self.r4);
        println!("r5:  0x{:08x}", self.r5);
        println!("r6:  0x{:08x}", self.r6);
        println!("r7:  0x{:08x}", self.r7);
        println!("r8:  0x{:08x}", self.r8);
        println!("r9:  0x{:08x}", self.r9);
        println!("r10: 0x{:08x}", self.r10);
        println!("r11: 0x{:08x}", self.r11);
        println!("sp:  0x{:08x}", self.sp);
        println!("lr:  0x{:08x}", self.lr);
        println!("tp:  0x{:08x}", self.tp);
    }
}

impl super::Context {
    pub fn get_fx_regs(&self) -> FloatRegisters {
        unsafe { ptr::read_unaligned(self.kfx.as_ptr().cast::<FloatRegisters>()) }
    }

    pub fn set_fx_regs(&mut self, new: FloatRegisters) {
        unsafe {
            ptr::write_unaligned(self.kfx.as_mut_ptr().cast::<FloatRegisters>(), new);
        }
    }

    pub fn current_syscall(&self) -> Option<[usize; 7]> {
        if !self.inside_syscall {
            return None;
        }
        let regs = self.regs()?;
        let regs = &regs.registers;
        Some([
            regs.r7, regs.r0, regs.r1, regs.r2, regs.r3, regs.r4, regs.r5,
        ])
    }

    pub(crate) fn write_current_env_regs(&mut self, regs: EnvRegisters) -> Result<()> {
        self.write_env_regs(regs)?;
        unsafe {
            core::arch::asm!(
                "mcr p15, 0, {value}, c13, c0, 2",
                value = in(reg) regs.tp,
                options(nostack, preserves_flags)
            );
        }
        Ok(())
    }

    pub(crate) fn write_env_regs(&mut self, regs: EnvRegisters) -> Result<()> {
        if RmmA::virt_is_valid(VirtualAddress::new(regs.tp)) {
            self.arch.tp = regs.tp;
            Ok(())
        } else {
            Err(Error::new(EINVAL))
        }
    }

    pub(crate) fn read_current_env_regs(&self) -> Result<EnvRegisters> {
        let tp: usize;
        unsafe {
            core::arch::asm!(
                "mrc p15, 0, {value}, c13, c0, 2",
                value = out(reg) tp,
                options(nostack, preserves_flags)
            );
        }
        Ok(EnvRegisters { tp })
    }

    pub(crate) fn read_env_regs(&self) -> Result<EnvRegisters> {
        Ok(EnvRegisters { tp: self.arch.tp })
    }

    pub fn set_userspace_io_allowed(&mut self, _allowed: bool) {}
}

pub static EMPTY_CR3: Once<rmm::PhysicalAddress> = Once::new();

// SAFETY: EMPTY_CR3 must have been initialized by the memory bootstrap.
pub unsafe fn empty_cr3() -> rmm::PhysicalAddress {
    unsafe {
        debug_assert!(EMPTY_CR3.poll().is_some());
        *EMPTY_CR3.get_unchecked()
    }
}

#[inline]
unsafe fn fp_save(regs: &mut FloatRegisters) {
    let base = ptr::from_mut(regs).cast::<u8>();
    let scratch: usize;
    unsafe {
        // Cortex-A7 implements VFPv4-D32. Keep the VFP bank per context so
        // preemption cannot leak floating-point state between processes.
        core::arch::asm!(
            ".fpu neon",
            ".fpu neon",
            "vstmia {base}, {{d0-d15}}",
            "vmrs {scratch}, fpscr",
            "str {scratch}, [{base}, #256]",
            base = in(reg) base,
            scratch = lateout(reg) scratch,
            options(nostack, preserves_flags)
        );
        if crate::arch::misc::has_d32() {
            let high = base.add(128);
            core::arch::asm!(
                ".fpu neon",
                "vstmia {high}, {{d16-d31}}",
                high = in(reg) high,
                options(nostack, preserves_flags)
            );
        }
    }
}

#[inline]
unsafe fn fp_load(regs: &mut FloatRegisters) {
    let base = ptr::from_mut(regs).cast::<u8>();
    let scratch: usize;
    unsafe {
        core::arch::asm!(
            ".fpu neon",
            ".fpu neon",
            "ldr {scratch}, [{base}, #256]",
            "vmsr fpscr, {scratch}",
            "vldmia {base}, {{d0-d15}}",
            base = in(reg) base,
            scratch = lateout(reg) scratch,
            options(nostack, preserves_flags)
        );
        if crate::arch::misc::has_d32() {
            let high = base.add(128);
            core::arch::asm!(
                ".fpu neon",
                "vldmia {high}, {{d16-d31}}",
                high = in(reg) high,
                options(nostack, preserves_flags)
            );
        }
    }
}

/// Switches CPU state and transfers to the common switch-finish hook.
///
/// # Safety
/// The arguments must be the locked current and next contexts for this CPU.
pub unsafe fn switch_to(prev: &mut super::Context, next: &mut super::Context) {
    unsafe {
        let current_tp: usize;
        core::arch::asm!(
            "mrc p15, 0, {value}, c13, c0, 2",
            value = out(reg) current_tp,
            options(nostack, preserves_flags)
        );
        prev.arch.tp = current_tp;
        core::arch::asm!(
            "mcr p15, 0, {value}, c13, c0, 2",
            value = in(reg) next.arch.tp,
            options(nostack, preserves_flags)
        );

        fp_save(&mut *prev.kfx.as_mut_ptr().cast::<FloatRegisters>());
        fp_load(&mut *next.kfx.as_mut_ptr().cast::<FloatRegisters>());

        PercpuBlock::current()
            .new_addrsp_tmp
            .set(next.addr_space.clone());

        switch_to_inner(&mut prev.arch, &mut next.arch);
    }
}

#[unsafe(naked)]
unsafe extern "C" fn switch_to_inner(_prev: &mut Context, _next: &mut Context) {
    core::arch::naked_asm!(
        "str r4, [r0, #{off_r4}]",
        "str r5, [r0, #{off_r5}]",
        "str r6, [r0, #{off_r6}]",
        "str r7, [r0, #{off_r7}]",
        "str r8, [r0, #{off_r8}]",
        "str r9, [r0, #{off_r9}]",
        "str r10, [r0, #{off_r10}]",
        "str r11, [r0, #{off_r11}]",
        "str sp, [r0, #{off_sp}]",
        "str lr, [r0, #{off_lr}]",

        "ldr r4, [r1, #{off_r4}]",
        "ldr r5, [r1, #{off_r5}]",
        "ldr r6, [r1, #{off_r6}]",
        "ldr r7, [r1, #{off_r7}]",
        "ldr r8, [r1, #{off_r8}]",
        "ldr r9, [r1, #{off_r9}]",
        "ldr r10, [r1, #{off_r10}]",
        "ldr r11, [r1, #{off_r11}]",
        "ldr sp, [r1, #{off_sp}]",
        "ldr lr, [r1, #{off_lr}]",
        "b {switch_hook}",
        off_r4 = const(offset_of!(Context, r4)),
        off_r5 = const(offset_of!(Context, r5)),
        off_r6 = const(offset_of!(Context, r6)),
        off_r7 = const(offset_of!(Context, r7)),
        off_r8 = const(offset_of!(Context, r8)),
        off_r9 = const(offset_of!(Context, r9)),
        off_r10 = const(offset_of!(Context, r10)),
        off_r11 = const(offset_of!(Context, r11)),
        off_sp = const(offset_of!(Context, sp)),
        off_lr = const(offset_of!(Context, lr)),
        switch_hook = sym crate::context::switch_finish_hook,
    );
}
