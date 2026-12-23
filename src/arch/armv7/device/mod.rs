//! ARMv7 platform devices shared by Cortex-A7-class targets.

use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

pub mod cpu;
pub mod generic_timer;
pub mod irqchip;
pub mod psci;
pub mod serial;

use crate::dtb::{irqchip::IRQ_CHIP, Fdt};
use fdt::properties::PHandle;

pub static ROOT_IC_IDX: AtomicUsize = AtomicUsize::new(0);
pub static ROOT_IC_IDX_IS_SET: AtomicUsize = AtomicUsize::new(0);

pub struct ArchPercpuMisc {
    pub gic_target_mask: AtomicU8,
}

impl ArchPercpuMisc {
    pub const fn default() -> Self {
        Self {
            gic_target_mask: AtomicU8::new(0),
        }
    }
}

/// Initialize the root interrupt controller and the architected timer.
pub unsafe fn init_devicetree(fdt: &Fdt<'_>) {
    unsafe {
        crate::dtb::irqchip::init(fdt);

        let root = fdt.find_node("/").expect("device tree has no root node");
        let root_phandle = crate::dtb::raw_u32_property(&root, "interrupt-parent").map(PHandle::new);

        if let Some(phandle) = root_phandle {
            if let Some(index) = IRQ_CHIP.phandle_to_ic_idx(phandle) {
                ROOT_IC_IDX.store(index, Ordering::Release);
                ROOT_IC_IDX_IS_SET.store(1, Ordering::Release);
                info!(
                    "ARMV7: ROOT INTERRUPT PARENT RESOLVED phandle={:#010x} controller_index={}",
                    phandle.as_u32(),
                    index
                );
            } else {
                warn!("ARMv7 root interrupt-parent does not name a registered controller");
            }
        } else {
            warn!("ARMv7 device tree has no root interrupt-parent");
        }

        psci::init(fdt);
        generic_timer::init(fdt);
    }
}
