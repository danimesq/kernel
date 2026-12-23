//! Generic IRQ dispatch for the ARMv7-A interrupt entry.

use crate::{
    arch::{device::irqchip, ipi},
    dtb::irqchip::IRQ_CHIP,
    sync::CleanLockToken,
};

/// Dispatches one acknowledged interrupt. The raw acknowledge value is kept
/// intact because GICv2 EOI must receive the original IAR value.
pub(crate) fn dispatch() {
    let (raw_iar, hwirq, virq) = irqchip::acknowledge_root();

    let mut token = unsafe { CleanLockToken::new() };
    let handled = ipi::handle(hwirq, raw_iar)
        || crate::arch::device::generic_timer::handle(hwirq, raw_iar, &mut token);

    if !handled {
        if let Some(virq) = virq.filter(|virq| *virq < 1024) {
            unsafe { IRQ_CHIP.trigger_virq(virq as u32, &mut token) };
        }
    }

    // Every acknowledged, non-spurious root interrupt completes exactly once.
    // Preserve the raw IAR because GICv2 EOIR includes the source CPU field.
    if hwirq < 1020 {
        irqchip::end_root(raw_iar);
    }
}

/// Called by the vector stub after its exception frame has been saved.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __armv7_irq_dispatch(_stack: *mut super::InterruptStack) {
    dispatch();
}
