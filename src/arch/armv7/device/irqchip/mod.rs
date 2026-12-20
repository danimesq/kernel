//! GICv2 interrupt-controller discovery and dispatch helpers.

use alloc::boxed::Box;
use fdt::properties::PHandle;

use crate::dtb::{
    irqchip::{InterruptController, IRQ_CHIP},
    Fdt, FdtNode,
};

pub(crate) mod gic;

pub(crate) fn new_irqchip(compatible: &str) -> Option<Box<dyn InterruptController>> {
    if compatible.contains("arm,cortex-a15-gic")
        || compatible.contains("arm,gic-400")
        || compatible.contains("arm,arm11mp-gic")
    {
        Some(Box::new(gic::GicV2::new()))
    } else {
        warn!("no ARMv7 interrupt-controller driver for {:?}", compatible);
        Some(Box::new(gic::Null))
    }
}

pub(crate) fn ic_for_chip<'a>(fdt: &Fdt<'a>, node: &FdtNode<'a>) -> Option<usize> {
    let phandle = crate::dtb::interrupt_parent_phandle(fdt, *node)?;
    unsafe { IRQ_CHIP.phandle_to_ic_idx(PHandle::new(phandle)) }
}

pub(crate) fn init_ap() -> syscall::Result<()> {
    if gic::active() {
        gic::init_current_cpu()
    } else {
        Err(syscall::Error::new(syscall::error::ENODEV))
    }
}

pub(crate) fn cpu_capacity() -> Option<usize> {
    gic::cpu_capacity()
}

pub(crate) fn current_cpu_target_mask() -> Option<u8> {
    gic::current_cpu_target_mask()
}

pub(crate) fn enable_local_irq(hwirq: u32) -> syscall::Result<()> {
    gic::enable_local_irq(hwirq)
}

pub(crate) fn acknowledge_root() -> (u32, u32, Option<usize>) {
    if let Some(raw) = gic::acknowledge_local() {
        let hwirq = raw & 0x3ff;
        return (raw, hwirq, gic::virq_for(raw));
    }

    unsafe {
        use core::sync::atomic::Ordering;

        if super::ROOT_IC_IDX_IS_SET.load(Ordering::Acquire) == 0 {
            // Treat a missing root controller as a spurious interrupt. There
            // is no valid controller from which an acknowledge value can be read.
            return (1023, 1023, None);
        }

        let index = super::ROOT_IC_IDX.load(Ordering::Acquire);
        let Some(controller) = IRQ_CHIP.irq_chip_list.chips.get_mut(index) else {
            super::ROOT_IC_IDX_IS_SET.store(0, Ordering::Release);
            return (1023, 1023, None);
        };
        let raw = controller.ic.irq_ack();
        (raw, raw, controller.ic.irq_to_virq(raw))
    }
}

pub(crate) fn end_root(raw_iar: u32) {
    if gic::end_local(raw_iar) {
        return;
    }
    unsafe {
        use core::sync::atomic::Ordering;

        if super::ROOT_IC_IDX_IS_SET.load(Ordering::Acquire) == 0 {
            return;
        }

        let index = super::ROOT_IC_IDX.load(Ordering::Acquire);
        let Some(controller) = IRQ_CHIP.irq_chip_list.chips.get_mut(index) else {
            super::ROOT_IC_IDX_IS_SET.store(0, Ordering::Release);
            return;
        };
        controller.ic.irq_eoi(raw_iar);
    }
}

pub(crate) fn send_sgi(sgi: u8, target_mask: Option<u8>) -> syscall::Result<()> {
    gic::send_sgi(sgi, target_mask)
}
