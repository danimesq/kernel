//! Per-CPU block installation using the AArch32 TPIDRPRW register.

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

/// Allocate and install the boot CPU's per-CPU block.
///
/// # Safety
/// Must be called after the frame allocator is initialized and before any
/// code uses PercpuBlock::current().
#[cold]
pub unsafe fn init(cpu_id: LogicalCpuId) {
    unsafe {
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
/// pointer must reference a live PercpuBlock for the current CPU.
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
