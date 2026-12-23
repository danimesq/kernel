//! Pure Allwinner H3 PIO interrupt mapping and dispatch policy.

use crate::dtb::irqchip::IrqCell;

pub(crate) const IRQ_PER_BANK: u32 = 32;
pub(crate) const EDGE_RISING: u8 = 0;
pub(crate) const EDGE_FALLING: u8 = 1;
pub(crate) const LEVEL_HIGH: u8 = 2;
pub(crate) const LEVEL_LOW: u8 = 3;
pub(crate) const EDGE_BOTH: u8 = 4;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum PioVariant {
    Main,
    Rtc,
}

impl PioVariant {
    pub(crate) fn compatible(self) -> &'static [u8] {
        match self {
            Self::Main => b"allwinner,sun8i-h3-pinctrl",
            Self::Rtc => b"allwinner,sun8i-h3-r-pinctrl",
        }
    }

    pub(crate) fn bank_count(self) -> usize {
        match self {
            Self::Main => 2,
            Self::Rtc => 1,
        }
    }

    pub(crate) fn eint_count(self) -> usize {
        match self {
            Self::Main => 36,
            Self::Rtc => 12,
        }
    }

    pub(crate) fn valid_mask(self, bank: usize) -> u32 {
        match (self, bank) {
            (Self::Main, 0) => (1 << 22) - 1,
            (Self::Main, 1) => (1 << 14) - 1,
            (Self::Rtc, 0) => (1 << 12) - 1,
            _ => 0,
        }
    }

    pub(crate) fn gpio_to_hwirq(self, gpio_bank: u32, pin: u32) -> Option<u32> {
        match self {
            Self::Main => match gpio_bank {
                // PA0..PA21 are EINT bank 0.
                0 if pin < 22 => Some(pin),
                // PG0..PG13 are EINT bank 1.
                6 if pin < 14 => Some(IRQ_PER_BANK + pin),
                _ => None,
            },
            // R_PIO's PL_BASE makes PL0..PL11 local GPIO bank 0.
            Self::Rtc => match gpio_bank {
                0 if pin < 12 => Some(pin),
                _ => None,
            },
        }
    }

    pub(crate) fn parent_bank(self, parent_interrupt: IrqCell) -> Option<usize> {
        match (self, parent_interrupt) {
            (Self::Main, IrqCell::L3(0, 11, _)) => Some(0),
            (Self::Main, IrqCell::L3(0, 17, _)) => Some(1),
            (Self::Rtc, IrqCell::L3(0, 45, _)) => Some(0),
            _ => None,
        }
    }
}

pub(crate) fn trigger_mode(flags: u32) -> Option<u8> {
    match flags & 0xF {
        1 => Some(EDGE_RISING),
        2 => Some(EDGE_FALLING),
        3 => Some(EDGE_BOTH),
        4 => Some(LEVEL_HIGH),
        8 => Some(LEVEL_LOW),
        _ => None,
    }
}

pub(crate) fn pending_mask(status: u32, enabled: u32, valid: u32) -> u32 {
    status & enabled & valid
}

pub(crate) fn w1c_mask(pending: u32, queued: u32) -> u32 {
    pending & queued
}

pub(crate) fn queue_pending(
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

#[cfg(test)]
mod tests {
    use super::{
        pending_mask, queue_pending, trigger_mode, w1c_mask, PioVariant, EDGE_RISING, LEVEL_HIGH,
    };
    use crate::dtb::irqchip::IrqCell;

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
        assert_eq!(PioVariant::Main.valid_mask(0).count_ones(), 22);
        assert_eq!(PioVariant::Main.valid_mask(1).count_ones(), 14);
        assert_eq!(PioVariant::Main.valid_mask(2), 0);
        assert_eq!(PioVariant::Main.eint_count(), 36);
        assert_eq!(PioVariant::Rtc.valid_mask(0).count_ones(), 12);
        assert_eq!(PioVariant::Rtc.valid_mask(1), 0);
        assert_eq!(PioVariant::Rtc.eint_count(), 12);
    }

    #[test]
    fn maps_each_controller_parent_line_to_its_eint_bank() {
        assert_eq!(PioVariant::Main.parent_bank(IrqCell::L3(0, 11, 4)), Some(0));
        assert_eq!(PioVariant::Main.parent_bank(IrqCell::L3(0, 17, 4)), Some(1));
        assert_eq!(PioVariant::Main.parent_bank(IrqCell::L3(0, 45, 4)), None);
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
    fn w1c_does_not_clear_a_pending_source_that_failed_to_queue() {
        let mut map = [None; 64];
        map[0] = Some(200);
        map[1] = Some(201);
        let modes = [EDGE_RISING; 64];
        let mut level_masked = [false; 64];
        let pending = 0b11;

        let (queued, _) = queue_pending(
            0,
            pending,
            &map,
            &modes,
            &mut level_masked,
            |virq| virq == 200,
        );

        assert_eq!(queued, 0b01);
        assert_eq!(w1c_mask(pending, queued), 0b01);
        assert_eq!(pending & !w1c_mask(pending, queued), 0b10);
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
