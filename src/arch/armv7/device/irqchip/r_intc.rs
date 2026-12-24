//! Allwinner sun6i/sun8i RTC-domain interrupt controller.
//!
//! The R_INTC forwards its three-cell GIC_SPI child specifiers to the GIC.
//! Its legacy two-cell binding represents the local, latched external NMI.
//! That NMI is a real child VIRQ: edge sources are acknowledged before the
//! root GIC EOI, while level sources mask the parent until the leaf ACK.

use core::ptr::{read_volatile, write_volatile};

use crate::{
    dtb::{
        irqchip::{InterruptController, InterruptHandler, IrqCell, IrqDesc, IrqDispatch},
        sunxi_r_intc::{gic_hwirq, nmi_ctrl_value, nmi_is_edge},
        translate_mmio_address, Fdt, FdtNode,
    },
    sync::CleanLockToken,
};
use syscall::{
    error::{Error, EINVAL},
    Result,
};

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
            entry == b"allwinner,sun8i-h3-r-intc" || entry == b"allwinner,sun6i-a31-r-intc"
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

fn read32(base: usize, offset: u32) -> u32 {
    unsafe { read_volatile((base + offset as usize) as *const u32) }
}

fn write32(base: usize, offset: u32, value: u32) {
    unsafe { write_volatile((base + offset as usize) as *mut u32, value) }
}

fn dsb() {
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

pub struct RIntc {
    base: usize,
    size: usize,
    nmi_virq: Option<usize>,
    nmi_parent_virq: Option<usize>,
    nmi_parent_spi: Option<u32>,
    nmi_parent_hwirq: Option<u32>,
    nmi_mode: u32,
    nmi_enabled: bool,
    nmi_level_masked: bool,
}

impl RIntc {
    pub const fn new() -> Self {
        Self {
            base: 0,
            size: 0,
            nmi_virq: None,
            nmi_parent_virq: None,
            nmi_parent_spi: None,
            nmi_parent_hwirq: None,
            nmi_mode: 0,
            nmi_enabled: false,
            nmi_level_masked: false,
        }
    }

    fn ack_nmi(&self) {
        if self.base != 0 {
            // IRQ_PENDING(0) is write-one-to-clear; touch only the NMI latch.
            write32(self.base, NMI_PENDING, NMI_BIT);
            dsb();
            #[cfg(feature = "h3-eint-runtime-probe")]
            if self.nmi_enabled {
                crate::arch::armv7::h3_eint_probe::record_r_intc_nmi_ack();
            }
        }
    }

    fn set_nmi_parent_enabled(&self, enabled: bool) -> Result<()> {
        let hwirq = self.nmi_parent_hwirq.ok_or_else(|| Error::new(EINVAL))?;
        let result = if enabled {
            super::gic::enable_local_irq(hwirq)
        } else {
            super::gic::disable_local_irq(hwirq)
        };
        if result.is_ok() {
            dsb();
        }
        result
    }
}

impl InterruptHandler for RIntc {
    fn irq_handler(&mut self, _irq: u32, _token: &mut CleanLockToken) {}
}

impl InterruptController for RIntc {
    fn irq_handler_with_dispatch(
        &mut self,
        parent_virq: u32,
        _token: &mut CleanLockToken,
        dispatch: &mut IrqDispatch,
    ) {
        if self.base == 0
            || !self.nmi_enabled
            || self.nmi_parent_virq != Some(parent_virq as usize)
            || read32(self.base, NMI_PENDING) & NMI_BIT == 0
        {
            return;
        }

        let Some(nmi_virq) = self.nmi_virq else {
            return;
        };

        let edge = nmi_is_edge(self.nmi_mode);
        if !edge {
            // A level NMI remains latched until the consumer ACKs it. Mask
            // the GIC parent while the leaf VIRQ is outstanding.
            if self.set_nmi_parent_enabled(false).is_err() {
                warn!("R_INTC could not mask the GIC NMI parent");
                return;
            }
            self.nmi_level_masked = true;
            #[cfg(feature = "h3-eint-runtime-probe")]
            crate::arch::armv7::h3_eint_probe::record_r_intc_nmi_parent_mask();
        }

        if !dispatch.enqueue(nmi_virq as u32) {
            // Keep an unqueued NMI pending and allow the root line to retry.
            if !edge && self.nmi_level_masked {
                self.nmi_level_masked = false;
                if self.nmi_enabled {
                    let _ = self.set_nmi_parent_enabled(true);
                }
            }
            return;
        }

        if edge {
            // Edge-triggered NMI is ACKed before the parent GIC EOI.
            self.ack_nmi();
        }
    }

    fn irq_init(
        &mut self,
        fdt_opt: Option<&Fdt>,
        irq_desc: &mut [IrqDesc; 1024],
        ic_idx: usize,
        irq_idx: &mut usize,
    ) -> Result<()> {
        let fdt = fdt_opt.ok_or_else(|| Error::new(EINVAL))?;
        let (base, size) = parse(fdt)?;
        self.base = base;
        self.size = size;

        // R_INTC has one locally handled child: the external NMI pad.
        let nmi_virq = *irq_idx;
        let next_irq = nmi_virq.checked_add(1).ok_or_else(|| Error::new(EINVAL))?;
        let descriptor = irq_desc
            .get_mut(nmi_virq)
            .ok_or_else(|| Error::new(EINVAL))?;
        descriptor.basic.ic_idx = ic_idx;
        descriptor.basic.ic_irq = 0;
        descriptor.basic.used = false;
        *irq_idx = next_irq;

        self.nmi_virq = Some(nmi_virq);
        self.nmi_parent_virq = None;
        self.nmi_parent_spi = None;
        self.nmi_parent_hwirq = None;
        self.nmi_mode = 0;
        self.nmi_enabled = false;
        self.nmi_level_masked = false;

        // Match Linux's normal-running policy: clear the NMI latch, enable
        // only NMI in the first bank, and leave the second bank masked.
        self.ack_nmi();
        write32(self.base, IRQ_ENABLE0, NMI_BIT);
        write32(self.base, IRQ_ENABLE1, 0);
        dsb();

        info!(
            "Allwinner R_INTC initialized: base={:#010x}, size={:#x}, NMI VIRQ {}",
            self.base, self.size, nmi_virq
        );
        Ok(())
    }

    fn irq_ack(&mut self) -> u32 {
        // R_INTC is a cascaded child, not the CPU-facing root controller.
        1023
    }

    fn irq_eoi(&mut self, hwirq: u32) {
        if hwirq != 0 || !self.nmi_level_masked {
            return;
        }

        // Level NMI ACK is deferred until the consumer acknowledges the leaf.
        self.ack_nmi();
        self.nmi_level_masked = false;
        if self.nmi_enabled {
            if self.set_nmi_parent_enabled(true).is_err() {
                warn!("R_INTC could not unmask the GIC NMI parent after ACK");
            } else {
                #[cfg(feature = "h3-eint-runtime-probe")]
                crate::arch::armv7::h3_eint_probe::record_r_intc_nmi_parent_unmask();
            }
        }
    }

    fn irq_enable(&mut self, hwirq: u32) {
        if hwirq == 0 {
            self.nmi_enabled = true;
            if !self.nmi_level_masked && self.set_nmi_parent_enabled(true).is_err() {
                warn!("R_INTC could not enable the GIC NMI parent");
            }
        } else if let Some(parent_hwirq) = gic_hwirq(hwirq) {
            let _ = super::gic::enable_local_irq(parent_hwirq);
        }
    }

    fn irq_disable(&mut self, hwirq: u32) {
        if hwirq == 0 {
            self.nmi_enabled = false;
            if self.nmi_level_masked {
                // Cancel an outstanding level delivery owned by the closing
                // descriptor. A later reservation will unmask a fresh source.
                self.ack_nmi();
                self.nmi_level_masked = false;
            }
            if self.set_nmi_parent_enabled(false).is_err() {
                warn!("R_INTC could not disable the GIC NMI parent");
            }
        } else if let Some(parent_hwirq) = gic_hwirq(hwirq) {
            let _ = super::gic::disable_local_irq(parent_hwirq);
        }
    }

    fn irq_configure(&mut self, irq_data: IrqCell) -> Result<()> {
        match irq_data {
            // Legacy two-cell binding is reserved for the local NMI input.
            // Its latched output to the GIC is always level-high.
            IrqCell::L2(0, flags) => {
                let mode = nmi_ctrl_value(flags).ok_or_else(|| Error::new(EINVAL))?;
                let spi = self.nmi_parent_spi.ok_or_else(|| Error::new(EINVAL))?;
                if self.base == 0 {
                    return Err(Error::new(EINVAL));
                }
                write32(self.base, NMI_CTRL, mode);
                dsb();
                self.nmi_mode = mode;
                super::gic::configure_spi(spi, 4)
            }
            // Three-cell specifiers pass through to the parent GIC SPI.
            IrqCell::L3(0, spi, flags) => super::gic::configure_spi(spi, flags),
            _ => Err(Error::new(EINVAL)),
        }
    }

    fn irq_xlate(&self, irq_data: IrqCell) -> Result<usize> {
        match irq_data {
            IrqCell::L2(0, _) => self.nmi_virq.ok_or_else(|| Error::new(EINVAL)),
            IrqCell::L3(0, spi, _) => {
                super::gic::virq_for_spi(spi).ok_or_else(|| Error::new(EINVAL))
            }
            _ => Err(Error::new(EINVAL)),
        }
    }

    fn irq_to_virq(&self, hwirq: u32) -> Option<usize> {
        if hwirq == 0 {
            self.nmi_virq
        } else {
            super::gic::virq_for_spi(hwirq)
        }
    }

    fn irq_parent_connected(&mut self, parent_interrupt: IrqCell, parent_virq: usize) {
        match parent_interrupt {
            IrqCell::L3(0, spi, flags) if flags & 0xF == 4 => {
                self.nmi_parent_spi = Some(spi);
                self.nmi_parent_hwirq = gic_hwirq(spi);
                self.nmi_parent_virq = Some(parent_virq);
            }
            other => {
                warn!(
                    "R_INTC expected a level-high GIC_SPI parent, got {:?}",
                    other
                );
            }
        }
    }
}
