//! Allwinner sun6i/sun8i RTC-domain interrupt controller.
//!
//! The R_INTC is a hierarchical interrupt domain. Its child SPI specifiers
//! are forwarded to the GIC (GIC hardware IRQ = SPI + 32); it is not a
//! pending-bit demultiplexer for the PIO controllers. Its local MMIO role
//! here is the latched NMI acknowledge path.

use core::ptr::write_volatile;

use crate::{
    dtb::{
        irqchip::{InterruptController, InterruptHandler, IrqCell, IrqDesc},
        translate_mmio_address, Fdt, FdtNode,
    },
    sync::CleanLockToken,
};
use syscall::{error::{Error, EINVAL}, Result};

const NMI_CTRL: u32 = 0x0C;
const NMI_PENDING: u32 = 0x10;
const IRQ_ENABLE0: u32 = 0x40;
const IRQ_ENABLE1: u32 = 0x44;
const NMI_BIT: u32 = 1;
const REGISTER_WINDOW_MINIMUM: usize = (IRQ_ENABLE1 + 4) as usize;

fn read_compatible(node: &FdtNode<'_>) -> bool {
    let Some(value) = crate::dtb::raw_property_value(node, "compatible") else {
        return false;
    };
    value.last() == Some(&0)
        && value.split(|byte| *byte == 0).any(|entry| {
            entry == b"allwinner,sun8i-h3-r-intc"
                || entry == b"allwinner,sun6i-a31-r-intc"
        })
}

fn parse(fdt: &Fdt<'_>) -> Result<(usize, usize)> {
    let node = fdt
        .all_nodes()
        .find_map(|(_, node)| read_compatible(&node).then_some(node))
        .ok_or_else(|| Error::new(EINVAL))?;
    let registers = node
        .fallible()
        .reg()
        .map_err(|_| Error::new(EINVAL))?
        .ok_or_else(|| Error::new(EINVAL))?;
    let region = registers
        .iter::<usize, usize>()
        .next()
        .and_then(|entry| entry.ok())
        .ok_or_else(|| Error::new(EINVAL))?;
    if region.len < REGISTER_WINDOW_MINIMUM {
        return Err(Error::new(EINVAL));
    }
    let address = translate_mmio_address(fdt, &node, &region)
        .and_then(|address| crate::PHYS_OFFSET.checked_add(address))
        .ok_or_else(|| Error::new(EINVAL))?;
    Ok((address, region.len))
}

fn write32(base: usize, offset: u32, value: u32) {
    unsafe { write_volatile((base + offset as usize) as *mut u32, value) }
}

/// Convert the R_INTC's GIC_SPI cell into the corresponding GIC hardware ID.
fn gic_hwirq(spi: u32) -> Option<u32> {
    spi.checked_add(32)
}

fn nmi_ctrl_value(flags: u32) -> Option<u32> {
    match flags & 0xF {
        8 => Some(0), // level low
        2 => Some(1), // falling edge
        4 => Some(2), // level high
        1 => Some(3), // rising edge
        _ => None,
    }
}

pub struct RIntc {
    base: usize,
    size: usize,
}

impl RIntc {
    pub const fn new() -> Self {
        Self { base: 0, size: 0 }
    }
}

impl InterruptHandler for RIntc {
    fn irq_handler(&mut self, _irq: u32, _token: &mut CleanLockToken) {
        if self.base != 0 {
            // The NMI input is latched inside R_INTC. Clear only that W1C bit;
            // the GIC parent interrupt is EOI'd once by the ARMv7 root path.
            write32(self.base, NMI_PENDING, NMI_BIT);
            unsafe {
                core::arch::asm!("dsb sy", options(nostack, preserves_flags));
            }
        }
    }
}

impl InterruptController for RIntc {
    fn irq_init(
        &mut self,
        fdt_opt: Option<&Fdt>,
        _irq_desc: &mut [IrqDesc; 1024],
        _ic_idx: usize,
        _irq_idx: &mut usize,
    ) -> Result<()> {
        let fdt = fdt_opt.ok_or_else(|| Error::new(EINVAL))?;
        let (base, size) = parse(fdt)?;
        self.base = base;
        self.size = size;

        // Match the normal-running Linux policy: clear the latched NMI,
        // enable only NMI in the first bank, and leave the second bank masked.
        write32(self.base, NMI_PENDING, NMI_BIT);
        write32(self.base, IRQ_ENABLE0, NMI_BIT);
        write32(self.base, IRQ_ENABLE1, 0);
        unsafe {
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        }
        info!(
            "Allwinner R_INTC initialized: base={:#010x}, size={:#x}, NMI parent acknowledged",
            self.base, self.size
        );
        Ok(())
    }

    fn irq_ack(&mut self) -> u32 {
        // R_INTC is not the root CPU-facing controller on H3.
        1023
    }

    fn irq_eoi(&mut self, _irq_num: u32) {
        // The GIC owns the acknowledge/EOI cycle for hierarchical child IRQs.
        // The R_INTC NMI latch is cleared by irq_handler before root GIC EOI.
    }

    fn irq_enable(&mut self, hwirq: u32) {
        if let Some(parent_hwirq) = gic_hwirq(hwirq) {
            let _ = super::gic::enable_local_irq(parent_hwirq);
        }
    }

    fn irq_disable(&mut self, hwirq: u32) {
        if let Some(parent_hwirq) = gic_hwirq(hwirq) {
            let _ = super::gic::disable_local_irq(parent_hwirq);
        }
    }

    fn irq_configure(&mut self, irq_data: IrqCell) -> Result<()> {
        match irq_data {
            // R_INTC hwirq 0 is the external NMI pad. Its input type is
            // programmed locally, while the latched output to the GIC is
            // always level-high.
            // The legacy two-cell binding is reserved for the external NMI
            // pad. Its local input type is programmable, but its latched GIC
            // output is always level-high.
            IrqCell::L2(0, flags) => {
                let mode = nmi_ctrl_value(flags).ok_or_else(|| Error::new(EINVAL))?;
                if self.base == 0 {
                    return Err(Error::new(EINVAL));
                }
                write32(self.base, NMI_CTRL, mode);
                super::gic::configure_spi(32, 4)
            }
            // Three-cell specifiers use the standard GIC_SPI cell and are
            // translated directly to the corresponding parent SPI.
            IrqCell::L3(0, spi, flags) => super::gic::configure_spi(spi, flags),
            _ => Err(Error::new(EINVAL)),
        }
    }

    fn irq_xlate(&self, irq_data: IrqCell) -> Result<usize> {
        let spi = match irq_data {
            IrqCell::L3(0, spi, _) => spi,
            // Legacy binding for the NMI only.
            IrqCell::L2(0, _) => 32,
            _ => return Err(Error::new(EINVAL)),
        };
        super::gic::virq_for_spi(spi).ok_or_else(|| Error::new(EINVAL))
    }

    fn irq_to_virq(&self, hwirq: u32) -> Option<usize> {
        super::gic::virq_for_spi(hwirq)
    }
}

#[cfg(test)]
mod tests {
    use super::{gic_hwirq, nmi_ctrl_value};

    #[test]
    fn translates_r_intc_spi_cells_to_gic_hardware_ids() {
        assert_eq!(gic_hwirq(11), Some(43));
        assert_eq!(gic_hwirq(17), Some(49));
        assert_eq!(gic_hwirq(45), Some(77));
        assert_eq!(gic_hwirq(u32::MAX), None);
    }

    #[test]
    fn decodes_r_intc_nmi_pad_trigger_modes() {
        assert_eq!(nmi_ctrl_value(8), Some(0));
        assert_eq!(nmi_ctrl_value(2), Some(1));
        assert_eq!(nmi_ctrl_value(4), Some(2));
        assert_eq!(nmi_ctrl_value(1), Some(3));
        assert_eq!(nmi_ctrl_value(3), None);
    }
}
