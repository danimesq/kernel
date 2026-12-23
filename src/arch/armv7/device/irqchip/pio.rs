//! Allwinner H3 main PIO external-interrupt controller.

use core::ptr::{read_volatile, write_volatile};

use crate::{
    dtb::{
        irqchip::{
            InterruptController, InterruptHandler, IrqCell, IrqDesc, IrqDispatch,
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
const IRQ_PER_BANK: u32 = 32;
const MAX_DRAIN_PASSES: usize = 8;

const EDGE_RISING: u8 = 0;
const EDGE_FALLING: u8 = 1;
const LEVEL_HIGH: u8 = 2;
const LEVEL_LOW: u8 = 3;
const EDGE_BOTH: u8 = 4;

const MAIN_BANK0_MASK: u32 = (1 << 22) - 1;
const MAIN_BANK1_MASK: u32 = (1 << 14) - 1;

fn read32(base: usize, offset: u32) -> u32 {
    unsafe { read_volatile((base + offset as usize) as *const u32) }
}

fn write32(base: usize, offset: u32, value: u32) {
    unsafe { write_volatile((base + offset as usize) as *mut u32, value) }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum PioVariant {
    Main,
    Rtc,
}

impl PioVariant {
    fn compatible(self) -> &'static [u8] {
        match self {
            Self::Main => b"allwinner,sun8i-h3-pinctrl",
            Self::Rtc => b"allwinner,sun8i-h3-r-pinctrl",
        }
    }

    fn bank_count(self) -> usize {
        match self {
            Self::Main => 2,
            Self::Rtc => 1,
        }
    }

    fn eint_count(self) -> usize {
        match self {
            Self::Main => 36,
            Self::Rtc => 12,
        }
    }

    fn valid_mask(self, bank: usize) -> u32 {
        match (self, bank) {
            (Self::Main, 0) => (1 << 22) - 1,
            (Self::Main, 1) => (1 << 14) - 1,
            (Self::Rtc, 0) => (1 << 12) - 1,
            _ => 0,
        }
    }

    fn gpio_to_hwirq(self, gpio_bank: u32, pin: u32) -> Option<u32> {
        match self {
            // Main PIO: PA0..PA21 and PG0..PG13.
            Self::Main => match gpio_bank {
                0 if pin < 22 => Some(pin),
                6 if pin < 14 => Some(IRQ_PER_BANK + pin),
                _ => None,
            },
            // R_PIO has pin_base PL_BASE, so DT bank 0 maps PL0..PL11.
            Self::Rtc => match gpio_bank {
                0 if pin < 12 => Some(pin),
                _ => None,
            },
        }
    }

    fn parent_bank(self, parent_interrupt: IrqCell) -> Option<usize> {
        match (self, parent_interrupt) {
            (Self::Main, IrqCell::L3(0, 11, _)) => Some(0),
            (Self::Main, IrqCell::L3(0, 17, _)) => Some(1),
            (Self::Rtc, IrqCell::L3(0, 45, _)) => Some(0),
            _ => None,
        }
    }
}

fn trigger_mode(flags: u32) -> Option<u8> {
    match flags & 0xF {
        1 => Some(EDGE_RISING),
        2 => Some(EDGE_FALLING),
        3 => Some(EDGE_BOTH),
        4 => Some(LEVEL_HIGH),
        8 => Some(LEVEL_LOW),
        _ => None,
    }
}

fn valid_mask(variant: PioVariant, bank: usize) -> u32 {
    variant.valid_mask(bank)
}

fn pending_mask(status: u32, enabled: u32, valid: u32) -> u32 {
    status & enabled & valid
}

fn w1c_mask(pending: u32, queued: u32) -> u32 {
    pending & queued
}

fn queue_pending(
    bank: usize,
    pending: u32,
    virq_map: &[Option<usize>; 64],
    trigger_modes: &[u8; 64],
    level_masked: &mut [bool; 64],
    mut enqueue: impl FnMut(usize) -> bool,
) -> (u32, u32) {
    let mut queued = 0u32;
    let mut level_mask = 0u32;

    for pin in 0..IRQ_PER_BANK {
        let bit = 1u32 << pin;
        if pending & bit == 0 {
            continue;
        }

        let hwirq = bank as u32 * IRQ_PER_BANK + pin;
        let Some(virq) = virq_map[hwirq as usize] else {
            continue;
        };
        if !enqueue(virq) {
            continue;
        }

        queued |= bit;
        if matches!(trigger_modes[hwirq as usize], LEVEL_HIGH | LEVEL_LOW) {
            level_mask |= bit;
            level_masked[hwirq as usize] = true;
        }
    }

    (queued, level_mask)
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
        + (variant.bank_count() as u32 - 1) * IRQ_MEM_SIZE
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
    pub(super) const fn new(variant: PioVariant) -> Self {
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
            error!(
                "H3 main PIO received unknown parent VIRQ {}",
                parent_virq
            );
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
                "H3 main PIO rejected unexpected parent interrupt specifier: {:?}",
                parent_interrupt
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

        // Mask both EINT banks and clear only the H3 pins that actually have
        // EINT mappings. No status outside these masks is touched.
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

#[cfg(test)]
mod tests {
    use super::{
        pending_mask, queue_pending, trigger_mode, valid_mask, w1c_mask, PioVariant,
        EDGE_RISING, LEVEL_HIGH,
    };

    #[test]
    fn maps_only_h3_main_pio_eint_pins() {
        assert_eq!(PioVariant::Main.gpio_to_hwirq(0, 0), Some(0));
        assert_eq!(PioVariant::Main.gpio_to_hwirq(0, 21), Some(21));
        assert_eq!(PioVariant::Main.gpio_to_hwirq(6, 0), Some(32));
        assert_eq!(PioVariant::Main.gpio_to_hwirq(6, 13), Some(45));
        assert_eq!(PioVariant::Main.gpio_to_hwirq(0, 22), None);
        assert_eq!(PioVariant::Main.gpio_to_hwirq(1, 0), None);
        assert_eq!(PioVariant::Main.gpio_to_hwirq(6, 14), None);
        assert_eq!(PioVariant::Rtc.gpio_to_hwirq(0, 0), Some(0));
        assert_eq!(PioVariant::Rtc.gpio_to_hwirq(0, 11), Some(11));
        assert_eq!(PioVariant::Rtc.gpio_to_hwirq(0, 12), None);
        assert_eq!(PioVariant::Rtc.gpio_to_hwirq(6, 0), None);
    }

    #[test]
    fn valid_masks_cover_exactly_thirty_six_eints() {
        assert_eq!(valid_mask(PioVariant::Main, 0).count_ones(), 22);
        assert_eq!(valid_mask(PioVariant::Main, 1).count_ones(), 14);
        assert_eq!(valid_mask(PioVariant::Main, 2), 0);
        assert_eq!(valid_mask(PioVariant::Rtc, 0).count_ones(), 12);
        assert_eq!(valid_mask(PioVariant::Rtc, 1), 0);
        assert_eq!(PioVariant::Main.eint_count(), 36);
        assert_eq!(PioVariant::Rtc.eint_count(), 12);
    }

    #[test]
    fn maps_each_controller_parent_line_to_its_eint_bank() {
        assert_eq!(PioVariant::Main.parent_bank(IrqCell::L3(0, 11, 4)), Some(0));
        assert_eq!(PioVariant::Main.parent_bank(IrqCell::L3(0, 17, 4)), Some(1));
        assert_eq!(PioVariant::Rtc.parent_bank(IrqCell::L3(0, 45, 4)), Some(0));
        assert_eq!(PioVariant::Rtc.parent_bank(IrqCell::L3(0, 17, 4)), None);
    }

    #[test]
    fn decodes_linux_irq_trigger_types() {
        assert_eq!(trigger_mode(1), Some(0));
        assert_eq!(trigger_mode(2), Some(1));
        assert_eq!(trigger_mode(3), Some(4));
        assert_eq!(trigger_mode(4), Some(2));
        assert_eq!(trigger_mode(8), Some(3));
        assert_eq!(trigger_mode(5), None);
    }

    #[test]
    fn filters_disabled_and_unmapped_pending_bits() {
        assert_eq!(pending_mask(0b1111, 0b1101, 0b0111), 0b0101);
    }

    #[test]
    fn queues_multiple_eints_in_pin_order_and_clears_only_queued_bits() {
        let mut map = [None; 64];
        map[0] = Some(200);
        map[5] = Some(205);
        map[21] = Some(221);
        let modes = [EDGE_RISING; 64];
        let mut level_masked = [false; 64];
        let mut seen = [usize::MAX; 3];
        let mut seen_len = 0;
        let pending = (1 << 0) | (1 << 5) | (1 << 21);

        let (queued, level) = queue_pending(
            0,
            pending,
            &map,
            &modes,
            &mut level_masked,
            |virq| {
                seen[seen_len] = virq;
                seen_len += 1;
                true
            },
        );

        assert_eq!(queued, pending);
        assert_eq!(level, 0);
        assert_eq!(w1c_mask(pending, queued), pending);
        assert_eq!(&seen[..seen_len], &[200, 205, 221]);
    }

    #[test]
    fn dispatches_bank_one_eints_with_their_global_hwirq_ids() {
        let mut map = [None; 64];
        map[32] = Some(232);
        map[45] = Some(245);
        let modes = [EDGE_RISING; 64];
        let mut level_masked = [false; 64];
        let mut seen = [usize::MAX; 2];
        let mut seen_len = 0;
        let pending = (1 << 0) | (1 << 13);

        let (queued, _) = queue_pending(
            1,
            pending,
            &map,
            &modes,
            &mut level_masked,
            |virq| {
                seen[seen_len] = virq;
                seen_len += 1;
                true
            },
        );

        assert_eq!(queued, pending);
        assert_eq!(&seen[..seen_len], &[232, 245]);
    }

    #[test]
    fn leaves_unqueued_sources_pending_for_retry() {
        let mut map = [None; 64];
        map[0] = Some(200);
        let modes = [EDGE_RISING; 64];
        let mut level_masked = [false; 64];
        let pending = 1;

        let (queued, _) =
            queue_pending(0, pending, &map, &modes, &mut level_masked, |_| false);

        assert_eq!(queued, 0);
        assert_eq!(w1c_mask(pending, queued), 0);
    }

    #[test]
    fn observes_new_pending_bits_on_the_next_scan_pass() {
        let mut map = [None; 64];
        map[0] = Some(200);
        map[1] = Some(201);
        let modes = [EDGE_RISING; 64];
        let mut level_masked = [false; 64];
        let mut seen = [usize::MAX; 2];
        let mut seen_len = 0;

        let first = 1 << 0;
        let second = (1 << 0) | (1 << 1);
        let (first_queued, _) = queue_pending(
            0,
            first,
            &map,
            &modes,
            &mut level_masked,
            |virq| {
                seen[seen_len] = virq;
                seen_len += 1;
                true
            },
        );
        let (second_queued, _) = queue_pending(
            0,
            second & !first,
            &map,
            &modes,
            &mut level_masked,
            |virq| {
                seen[seen_len] = virq;
                seen_len += 1;
                true
            },
        );

        assert_eq!(first_queued, first);
        assert_eq!(second_queued, 1 << 1);
        assert_eq!(&seen[..seen_len], &[200, 201]);
    }

    #[test]
    fn masks_level_sources_until_their_acknowledgement() {
        let mut map = [None; 64];
        map[3] = Some(203);
        let mut modes = [EDGE_RISING; 64];
        modes[3] = LEVEL_HIGH;
        let mut level_masked = [false; 64];

        let (queued, level) = queue_pending(
            0,
            1 << 3,
            &map,
            &modes,
            &mut level_masked,
            |_| true,
        );

        assert_eq!(queued, 1 << 3);
        assert_eq!(level, 1 << 3);
        assert!(level_masked[3]);
    }
}
