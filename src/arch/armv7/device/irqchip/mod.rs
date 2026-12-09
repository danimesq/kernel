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

pub(crate) fn ic_for_chip(fdt: &Fdt<'_>, node: &FdtNode<'_>) -> Option<usize> {
    let property = node
        .raw_property("interrupt-parent")
        .or_else(|| fdt.find_node("/").and_then(|root| root.raw_property("interrupt-parent")))?;
    let phandle = property.as_value::<u32>().ok()?;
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
        let index = super::super::ROOT_IC_IDX.load(core::sync::atomic::Ordering::Acquire);
        let controller = &mut IRQ_CHIP.irq_chip_list.chips[index].ic;
        let raw = controller.irq_ack();
        (raw, raw, controller.irq_to_virq(raw))
    }
}

pub(crate) fn end_root(raw_iar: u32) {
    if gic::end_local(raw_iar) {
        return;
    }
    unsafe {
        let index = super::super::ROOT_IC_IDX.load(core::sync::atomic::Ordering::Acquire);
        IRQ_CHIP.irq_chip_list.chips[index].ic.irq_eoi(raw_iar);
    }
}

pub(crate) fn send_sgi(sgi: u8, target_mask: Option<u8>) -> syscall::Result<()> {
    gic::send_sgi(sgi, target_mask)
}
