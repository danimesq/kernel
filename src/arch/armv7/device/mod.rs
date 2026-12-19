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
        ROOT_IC_IDX_IS_SET.store(0, Ordering::Release);
        crate::dtb::irqchip::init(fdt);

        let Some(Ok(fallible_fdt)) = crate::dtb::fallible_global_dtb() else {
            warn!("ARMv7 device tree is unavailable or has a malformed header");
            return;
        };
        let root = match fallible_fdt.find_node("/") {
            Ok(Some(root)) => root,
            Ok(None) | Err(_) => {
                warn!("ARMv7 device tree has no valid root node; skipping IRQ, PSCI and timer discovery");
                return;
            }
        };
        let root_phandle = root
            .raw_property("interrupt-parent")
            .ok()
            .flatten()
            .and_then(|property| property.as_value::<u32>().ok())
            .map(PHandle::new);

        if let Some(phandle) = root_phandle {
            if let Some(index) = IRQ_CHIP.phandle_to_ic_idx(phandle) {
                ROOT_IC_IDX.store(index, Ordering::Release);
                ROOT_IC_IDX_IS_SET.store(1, Ordering::Release);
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
