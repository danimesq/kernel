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
    #[cfg(feature = "h3-eint-runtime-probe")]
    crate::arch::armv7::h3_eint_probe::record_root_irq(hwirq);

    if ipi::handle(hwirq, raw_iar) {
        return;
    }

    let mut token = unsafe { CleanLockToken::new() };
    if crate::arch::device::generic_timer::handle(hwirq, raw_iar, &mut token) {
        return;
    }

    if let Some(virq) = virq.filter(|virq| *virq < 1024) {
        let cascaded = unsafe { IRQ_CHIP.trigger_virq(virq as u32, &mut token) };
        // Cascaded handlers have completed their local W1C/dispatch work, so
        // the parent GIC line must be EOI'd now. Leaf IRQs retain the existing
        // userspace/kernel-handler acknowledgement contract.
        if cascaded && hwirq < 1020 {
            irqchip::end_root(raw_iar);
        }
    } else if hwirq < 1020 {
        // IDs 1020..1023 are special/spurious GIC values and must not be EOI'd.
        irqchip::end_root(raw_iar);
    }
}

/// Called by the vector stub after its exception frame has been saved.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __armv7_irq_dispatch(_stack: *mut super::InterruptStack) {
    dispatch();
}
