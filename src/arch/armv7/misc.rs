//! Per-CPU block and VFP access through AArch32 CP15 state.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::{
    cpu_set::LogicalCpuId,
    memory::{Enomem, RaiiFrame, RmmA, RmmArch},
    percpu::PercpuBlock,
};

#[cfg(not(test))]
impl PercpuBlock {
    /// Returns the per-CPU block associated with the executing PE.
    #[inline(always)]
    pub fn current() -> &'static Self {
        let pointer: usize;
        unsafe {
            core::arch::asm!(
                "mrc p15, 0, {pointer}, c13, c0, 4",
                pointer = out(reg) pointer,
                options(nomem, nostack, preserves_flags)
            );
            assert_ne!(pointer, 0, "TPIDRPRW has not been initialized");
            &*(pointer as *const Self)
        }
    }
}

/// True when MVFR0 reports the optional high D16-D31 register bank.
static VFP_D32: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub fn has_d32() -> bool {
    VFP_D32.load(Ordering::Relaxed)
}

/// Enable the ARMv7 VFP/NEON coprocessor interface on the current PE.
#[inline(always)]
unsafe fn enable_vfp() {
    unsafe {
        let mut cpacr: u32;
        core::arch::asm!(
            "mrc p15, 0, {value}, c1, c0, 2",
            value = out(reg) cpacr,
            options(nostack, preserves_flags)
        );
        cpacr |= 0x00F0_0000; // CP10=CP11=0b11: full access.
        core::arch::asm!(
            "mcr p15, 0, {value}, c1, c0, 2",
            value = in(reg) cpacr,
            options(nostack, preserves_flags)
        );
        core::arch::asm!("isb", options(nostack, preserves_flags));

        let fpexc: u32 = 1 << 30; // FPEXC.EN
        core::arch::asm!(
            ".fpu neon",
            "vmsr fpexc, {value}",
            value = in(reg) fpexc,
            options(nostack, preserves_flags)
        );

        // MVFR0.A_SIMD registers: 0x1 means D0-D15; 0x2 means D0-D31.
        let mvfr0: u32;
        core::arch::asm!(
            ".fpu neon",
            "vmrs {value}, mvfr0",
            value = out(reg) mvfr0,
            options(nostack, preserves_flags)
        );
        VFP_D32.store((mvfr0 & 0xF) >= 2, Ordering::Relaxed);
        info!(
            "ARMv7 VFP enabled: {} D registers",
            if has_d32() { 32 } else { 16 }
        );

        // Kernel code starts with a clean user TLS register; context switches
        // install each process's TPIDRURW value.
        let zero: u32 = 0;
        core::arch::asm!(
            "mcr p15, 0, {zero}, c13, c0, 2",
            zero = in(reg) zero,
            options(nostack, preserves_flags)
        );
    }
}

/// Allocate and install the boot CPU's per-CPU block.
///
/// # Safety
/// Must be called after the frame allocator is initialized and before any
/// code uses PercpuBlock::current().
#[cold]
pub unsafe fn init(cpu_id: LogicalCpuId) {
    unsafe {
        enable_vfp();
        let frame = prepare(cpu_id).expect("failed to allocate ARMv7 per-CPU memory");
        install(&frame);
        // The boot CPU owns this allocation for its lifetime.
        let _ = frame.take();
    }
}

pub(crate) fn prepare(cpu_id: LogicalCpuId) -> Result<RaiiFrame, Enomem> {
    assert!(size_of::<PercpuBlock>() <= crate::memory::PAGE_SIZE);
    let frame = RaiiFrame::allocate()?;
    let virtual_address =
        RmmA::phys_to_virt(frame.get().base()).data() as *mut PercpuBlock;
    unsafe {
        virtual_address.write(PercpuBlock::init(cpu_id));
    }
    Ok(frame)
}

/// Installs a block prepared for the executing PE.
///
/// # Safety
/// The frame must be initialized for this CPU and remain allocated while the
/// CPU can execute kernel code.
pub(crate) unsafe fn install(frame: &RaiiFrame) {
    let virtual_address =
        RmmA::phys_to_virt(frame.get().base()).data() as *mut PercpuBlock;
    unsafe { install_address(virtual_address) };
}

/// Installs an initialized block in TPIDRPRW.
///
/// # Safety
/// pointer must reference a live PercpuBlock for the executing PE.
pub(crate) unsafe fn install_address(pointer: *mut PercpuBlock) {
    unsafe {
        core::arch::asm!(
            "mcr p15, 0, {pointer}, c13, c0, 4",
            pointer = in(reg) pointer as usize,
            options(nostack, preserves_flags)
        );
        crate::percpu::init_tlb_shootdown((*pointer).cpu_id, pointer);
    }
}
