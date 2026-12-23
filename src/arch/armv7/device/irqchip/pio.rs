//! Allwinner H3 main PIO external-interrupt controller.

use core::ptr::{read_volatile, write_volatile};

use crate::{
    dtb::{
        irqchip::{InterruptController, InterruptHandler, IrqCell, IrqDesc, IrqDispatch},
        sunxi_pio::{
            pending_mask, queue_pending, trigger_mode, valid_mask, w1c_mask, PioVariant,
            EDGE_RISING, IRQ_PER_BANK,
        },
        translate_mmio_address, Fdt,
    },
    sync::CleanLockToken,
};
use syscall::{error::{Error, EINVAL}, Result};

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
    let required = (IRQ_REGS_OFFSET
        + IRQ_MEM_SIZE
        + IRQ_STATUS_REG_OFFSET
        + 4) as usize;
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

        let valid = valid_mask(self.variant, bank);
        let control = control_offset(bank);
        let status = status_offset(bank);

        for _ in 0..MAX_DRAIN_PASSES {
            let enabled = read32(self.base, control) & valid;
            let pending = pending_mask(read32(self.base, status), enabled, valid);
            if pending == 0 {
                break;
            }

            let (handled, level_mask) = queue_pending(
                bank,
                pending,
                &self.virq_map,
                &self.trigger_modes,
                &mut self.level_masked,
                |virq| dispatch.enqueue(virq as u32),
            );
            if handled == 0 {
                // Nothing could be queued; leave every source pending so the
                // asserted parent line retries after the current root EOI.
                warn!("H3 PIO dispatch queue full or no descriptor in bank {}", bank);
                break;
            }

            // Mask level-triggered sources until their consumer acknowledges
            // the VIRQ. This prevents a still-asserted level from spinning the
            // parent GIC while the event is being delivered.
            if level_mask != 0 {
                let current = read32(self.base, control);
                write32(self.base, control, current & !level_mask);
            }

            // W1C only the sources successfully queued. Unrelated bits and
            // queue-overflow sources remain pending for a later pass/entry.
            write32(self.base, status, w1c_mask(pending, handled));
            unsafe {
                core::arch::asm!("dsb sy", options(nostack, preserves_flags));
            }

            // Queue-full or unmapped sources remain pending. Return to the
            // root dispatcher instead of spinning on a queue that cannot drain
            // until this controller handler returns.
            if handled != pending {
                break;
            }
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

        self.dispatch_bank(bank, dispatch);
    }

    fn irq_parent_connected(&mut self, parent_interrupt: IrqCell, parent_virq: usize) {
        let bank = self.variant.parent_bank(parent_interrupt);
        if let Some(bank) = bank {
            self.parent_virqs[bank] = Some(parent_virq);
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

        // Mask every EINT bank and clear only this variant's mapped pins.
        for bank in 0..self.variant.bank_count() {
            write32(self.base, control_offset(bank), 0);
            write32(self.base, status_offset(bank), valid_mask(self.variant, bank));
        }

        let mut allocated = 0usize;
        for bank in 0..self.variant.bank_count() {
            let mask = valid_mask(self.variant, bank);
            for pin in 0..IRQ_PER_BANK {
                if mask & (1 << pin) == 0 {
                    continue;
                }

                let hwirq = bank as u32 * IRQ_PER_BANK + pin;
                let virq = *irq_idx;
                let descriptor = irq_desc.get_mut(virq).ok_or_else(|| Error::new(EINVAL))?;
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
        write32(self.base, status_offset(bank), bit);

        if self.level_masked[hwirq as usize] {
            let control = control_offset(bank);
            let current = read32(self.base, control);
            write32(self.base, control, current | bit);
            self.level_masked[hwirq as usize] = false;
        }
        unsafe {
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        }
    }

    fn irq_enable(&mut self, hwirq: u32) {
        if self.base == 0 || hwirq >= 64 || self.virq_map[hwirq as usize].is_none() {
            return;
        }
        let bank = (hwirq / IRQ_PER_BANK) as usize;
        let pin = hwirq % IRQ_PER_BANK;
        let control = control_offset(bank);
        let current = read32(self.base, control);
        write32(self.base, control, current | (1 << pin));
    }

    fn irq_disable(&mut self, hwirq: u32) {
        if self.base == 0 || hwirq >= 64 || self.virq_map[hwirq as usize].is_none() {
            return;
        }
        let bank = (hwirq / IRQ_PER_BANK) as usize;
        let pin = hwirq % IRQ_PER_BANK;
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
            IrqCell::L3(gpio_bank, pin, _) => {
                self.variant
                    .gpio_to_hwirq(gpio_bank, pin)
                    .ok_or_else(|| Error::new(EINVAL))?
            }
            _ => return Err(Error::new(EINVAL)),
        };
        self.virq_map[hwirq as usize].ok_or_else(|| Error::new(EINVAL))
    }

    fn irq_to_virq(&self, hwirq: u32) -> Option<usize> {
        self.virq_map.get(hwirq as usize).copied().flatten()
    }
}

