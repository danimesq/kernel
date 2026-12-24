//! Allwinner H3 main PIO external-interrupt controller.

use core::ptr::{read_volatile, write_volatile};

use crate::{
    dtb::{
        irqchip::{InterruptController, InterruptHandler, IrqCell, IrqDesc, IrqDispatch},
        sunxi_pio::{drain_pending, trigger_mode, PioVariant, EDGE_RISING, IRQ_PER_BANK},
        translate_mmio_address, Fdt,
    },
    sync::CleanLockToken,
};
use syscall::{
    error::{Error, EINVAL},
    Result,
};

const IRQ_REGS_OFFSET: u32 = 0x200;
const IRQ_CFG_REG_OFFSET: u32 = 0x00;
const IRQ_CTRL_REG_OFFSET: u32 = 0x10;
const IRQ_STATUS_REG_OFFSET: u32 = 0x14;
const IRQ_MEM_SIZE: u32 = 0x20;
const IRQ_CFG_BITS: u32 = 4;
const IRQ_CFG_PER_REG: u32 = 8;
const MAX_DRAIN_PASSES: usize = 8;

fn read32(base: usize, offset: u32) -> u32 {
    unsafe { read_volatile((base + offset as usize) as *const u32) }
}

fn write32(base: usize, offset: u32, value: u32) {
    unsafe { write_volatile((base + offset as usize) as *mut u32, value) }
}

fn irq_bank_base(bank: usize) -> u32 {
    IRQ_REGS_OFFSET + bank as u32 * IRQ_MEM_SIZE
}

fn config_offset(bank: usize, pin: u32) -> (u32, u32) {
    let offset = irq_bank_base(bank) + IRQ_CFG_REG_OFFSET + (pin / IRQ_CFG_PER_REG) * 4;
    let shift = (pin % IRQ_CFG_PER_REG) * IRQ_CFG_BITS;
    (offset, shift)
}

fn control_offset(bank: usize) -> u32 {
    irq_bank_base(bank) + IRQ_CTRL_REG_OFFSET
}

fn status_offset(bank: usize) -> u32 {
    irq_bank_base(bank) + IRQ_STATUS_REG_OFFSET
}

fn parse(fdt: &Fdt<'_>, variant: PioVariant) -> Result<(usize, usize)> {
    let node = fdt
        .all_nodes()
        .find_map(|(_, node)| {
            let compatible = crate::dtb::raw_property_value(&node, "compatible")?;
            (compatible.last() == Some(&0)
                && compatible
                    .split(|byte| *byte == 0)
                    .any(|entry| entry == variant.compatible()))
            .then_some(node)
        })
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
    let required = (IRQ_REGS_OFFSET + IRQ_MEM_SIZE + IRQ_STATUS_REG_OFFSET + 4) as usize;
    if region.len < required {
        return Err(Error::new(EINVAL));
    }
    let address = translate_mmio_address(fdt, &node, &region)
        .and_then(|address| crate::PHYS_OFFSET.checked_add(address))
        .ok_or_else(|| Error::new(EINVAL))?;
    Ok((address, region.len))
}

pub struct SunxiPio {
    variant: PioVariant,
    base: usize,
    size: usize,
    virq_map: [Option<usize>; 64],
    parent_virqs: [Option<usize>; 2],
    trigger_modes: [u8; 64],
    level_masked: [bool; 64],
    enabled: [bool; 64],
}

impl SunxiPio {
    pub const fn new() -> Self {
        Self::new_variant(PioVariant::Main)
    }

    pub(super) const fn new_variant(variant: PioVariant) -> Self {
        Self {
            variant,
            base: 0,
            size: 0,
            virq_map: [None; 64],
            parent_virqs: [None; 2],
            trigger_modes: [EDGE_RISING; 64],
            level_masked: [false; 64],
            enabled: [false; 64],
        }
    }

    fn set_config(&mut self, hwirq: u32, mode: u8) -> Result<()> {
        if self.base == 0 || hwirq >= 64 || self.virq_map[hwirq as usize].is_none() {
            return Err(Error::new(EINVAL));
        }
        let bank = (hwirq / IRQ_PER_BANK) as usize;
        let pin = hwirq % IRQ_PER_BANK;
        let (offset, shift) = config_offset(bank, pin);
        let mut value = read32(self.base, offset);
        value &= !(0xF << shift);
        value |= u32::from(mode) << shift;
        write32(self.base, offset, value);
        self.trigger_modes[hwirq as usize] = mode;
        Ok(())
    }

    fn dispatch_bank(&mut self, bank: usize, dispatch: &mut IrqDispatch) {
        if self.base == 0 || bank >= self.variant.bank_count() {
            return;
        }

        let valid = self.variant.valid_mask(bank);
        let control = control_offset(bank);
        let status = status_offset(bank);
        let base = self.base;
        #[cfg(feature = "h3-eint-runtime-probe")]
        let rtc = matches!(self.variant, PioVariant::Rtc);
        let (virq_map, trigger_modes, level_masked) =
            (&self.virq_map, &self.trigger_modes, &mut self.level_masked);

        let remaining = drain_pending(
            bank,
            valid,
            MAX_DRAIN_PASSES,
            virq_map,
            trigger_modes,
            level_masked,
            || read32(base, control),
            || read32(base, status),
            |value| write32(base, control, value),
            |mask| {
                write32(base, status, mask);
                #[cfg(feature = "h3-eint-runtime-probe")]
                crate::arch::armv7::h3_eint_probe::record_pio_w1c(rtc, bank, mask);
            },
            |virq| dispatch.enqueue(virq as u32),
            || unsafe {
                core::arch::asm!("dsb sy", options(nostack, preserves_flags));
            },
        );

        if remaining != 0 {
            warn!(
                "H3 {:?} PIO bank {} left pending EINT mask {:#010x}",
                self.variant, bank, remaining
            );
        }
    }
}

impl InterruptHandler for SunxiPio {
    fn irq_handler(&mut self, _irq: u32, _token: &mut CleanLockToken) {
        // Cascaded dispatch uses irq_handler_with_dispatch below.
    }
}

impl InterruptController for SunxiPio {
    fn irq_handler_with_dispatch(
        &mut self,
        parent_virq: u32,
        _token: &mut CleanLockToken,
        dispatch: &mut IrqDispatch,
    ) {
        let Some(bank) = self
            .parent_virqs
            .iter()
            .position(|virq| *virq == Some(parent_virq as usize))
        else {
            error!("H3 PIO received unknown parent VIRQ {}", parent_virq);
            return;
        };

        #[cfg(feature = "h3-eint-runtime-probe")]
        crate::arch::armv7::h3_eint_probe::record_pio_parent(
            matches!(self.variant, PioVariant::Rtc),
            bank,
        );
        self.dispatch_bank(bank, dispatch);
    }

    fn irq_parent_connected(&mut self, parent_interrupt: IrqCell, parent_virq: usize) {
        let bank = self.variant.parent_bank(parent_interrupt);
        if let Some(bank) = bank {
            self.parent_virqs[bank] = Some(parent_virq);

            // GICv2 initialization masks every SPI. Enable each PIO cascade
            // parent once the R_INTC has translated/configured its SPI cell.
            if let IrqCell::L3(0, spi, _) = parent_interrupt {
                if let Some(parent_hwirq) = spi.checked_add(32) {
                    if super::gic::enable_local_irq(parent_hwirq).is_err() {
                        error!(
                            "H3 {:?} PIO could not enable parent GIC SPI {}",
                            self.variant, spi
                        );
                    }
                } else {
                    error!(
                        "H3 {:?} PIO parent SPI {} overflows GIC numbering",
                        self.variant, spi
                    );
                }
            }
        } else {
            error!(
                "H3 {:?} PIO rejected unexpected parent interrupt specifier: {:?}",
                self.variant, parent_interrupt
            );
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
        let (base, size) = parse(fdt, self.variant)?;
        self.base = base;
        self.size = size;

        // Reinitialization must not retain descriptor or parent links from a
        // previous device-tree graph.
        self.virq_map = [None; 64];
        self.parent_virqs = [None; 2];
        self.trigger_modes = [EDGE_RISING; 64];
        self.level_masked = [false; 64];
        self.enabled = [false; 64];

        // Mask every EINT bank and clear only this variant's mapped pins.
        for bank in 0..self.variant.bank_count() {
            write32(self.base, control_offset(bank), 0);
            write32(
                self.base,
                status_offset(bank),
                self.variant.valid_mask(bank),
            );
        }

        let mut allocated = 0usize;
        for bank in 0..self.variant.bank_count() {
            let mask = self.variant.valid_mask(bank);
            for pin in 0..IRQ_PER_BANK {
                if mask & (1 << pin) == 0 {
                    continue;
                }

                let hwirq = bank as u32 * IRQ_PER_BANK + pin;
                let virq = *irq_idx;
                let descriptor = irq_desc.get_mut(virq).ok_or_else(|| Error::new(EINVAL))?;
                // A freshly allocated EINT VIRQ starts unreserved even when
                // the global descriptor table is reused during DTB init.
                descriptor.basic.used = false;
                descriptor.basic.ic_idx = ic_idx;
                descriptor.basic.ic_irq = hwirq;
                self.virq_map[hwirq as usize] = Some(virq);
                *irq_idx = irq_idx.checked_add(1).ok_or_else(|| Error::new(EINVAL))?;
                allocated += 1;
            }
        }

        if allocated != self.variant.eint_count() {
            return Err(Error::new(EINVAL));
        }

        info!(
            "Allwinner H3 {:?} PIO initialized: base={:#010x}, size={:#x}, {} EINTs across {} banks",
            self.variant,
            self.base,
            self.size,
            allocated,
            self.variant.bank_count()
        );
        Ok(())
    }

    fn irq_ack(&mut self) -> u32 {
        1023
    }

    fn irq_eoi(&mut self, hwirq: u32) {
        if self.base == 0 || hwirq >= 64 || self.virq_map[hwirq as usize].is_none() {
            return;
        }

        let bank = (hwirq / IRQ_PER_BANK) as usize;
        let pin = hwirq % IRQ_PER_BANK;
        let bit = 1u32 << pin;
        let level_was_masked = self.level_masked[hwirq as usize];
        let ack_mask = crate::dtb::sunxi_pio::leaf_ack_w1c_mask(bit, level_was_masked);

        // Edge-triggered status was already cleared when the event was queued.
        // Do not W1C it again here: a new edge may have arrived meanwhile.
        if ack_mask != 0 {
            write32(self.base, status_offset(bank), ack_mask);
        }

        if level_was_masked {
            let control = control_offset(bank);
            let current = read32(self.base, control);
            let next = if self.enabled[hwirq as usize] {
                current | bit
            } else {
                current & !bit
            };
            write32(self.base, control, next);
            self.level_masked[hwirq as usize] = false;
        }
        if ack_mask != 0 {
            unsafe {
                core::arch::asm!("dsb sy", options(nostack, preserves_flags));
            }
        }
    }

    fn irq_enable(&mut self, hwirq: u32) {
        if self.base == 0 || hwirq >= 64 || self.virq_map[hwirq as usize].is_none() {
            return;
        }
        let bank = (hwirq / IRQ_PER_BANK) as usize;
        let pin = hwirq % IRQ_PER_BANK;
        self.enabled[hwirq as usize] = true;
        let control = control_offset(bank);
        if !self.level_masked[hwirq as usize] {
            let current = read32(self.base, control);
            write32(self.base, control, current | (1 << pin));
        }
    }

    fn irq_disable(&mut self, hwirq: u32) {
        if self.base == 0 || hwirq >= 64 || self.virq_map[hwirq as usize].is_none() {
            return;
        }
        let bank = (hwirq / IRQ_PER_BANK) as usize;
        let pin = hwirq % IRQ_PER_BANK;
        self.enabled[hwirq as usize] = false;
        // A handle may close while a level event is outstanding. Cancel the
        // old owner's mask state but keep the hardware source masked; a later
        // reservation can enable it and receive any still-pending level.
        self.level_masked[hwirq as usize] = false;
        let control = control_offset(bank);
        let current = read32(self.base, control);
        write32(self.base, control, current & !(1 << pin));
    }

    fn irq_configure(&mut self, irq_data: IrqCell) -> Result<()> {
        let (gpio_bank, pin, flags) = match irq_data {
            IrqCell::L3(gpio_bank, pin, flags) => (gpio_bank, pin, flags),
            _ => return Err(Error::new(EINVAL)),
        };
        let hwirq = self
            .variant
            .gpio_to_hwirq(gpio_bank, pin)
            .ok_or_else(|| Error::new(EINVAL))?;
        let mode = trigger_mode(flags).ok_or_else(|| Error::new(EINVAL))?;
        self.set_config(hwirq, mode)
    }

    fn irq_xlate(&self, irq_data: IrqCell) -> Result<usize> {
        let hwirq = match irq_data {
            IrqCell::L3(gpio_bank, pin, _) => self
                .variant
                .gpio_to_hwirq(gpio_bank, pin)
                .ok_or_else(|| Error::new(EINVAL))?,
            _ => return Err(Error::new(EINVAL)),
        };
        self.virq_map[hwirq as usize].ok_or_else(|| Error::new(EINVAL))
    }

    fn irq_to_virq(&self, hwirq: u32) -> Option<usize> {
        self.virq_map.get(hwirq as usize).copied().flatten()
    }
}
