//! Pure Allwinner R_INTC interrupt-number and NMI trigger translation.

pub(crate) fn gic_hwirq(spi: u32) -> Option<u32> {
    spi.checked_add(32)
}

pub(crate) fn nmi_is_edge(mode: u32) -> bool {
    matches!(mode, 1 | 3)
}

pub(crate) fn nmi_ctrl_value(flags: u32) -> Option<u32> {
    match flags & 0xF {
        8 => Some(0), // level low
        2 => Some(1), // falling edge
        4 => Some(2), // level high
        1 => Some(3), // rising edge
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{gic_hwirq, nmi_ctrl_value, nmi_is_edge};

    #[test]
    fn translates_r_intc_spi_cells_to_gic_hardware_ids() {
        assert_eq!(gic_hwirq(11), Some(43));
        assert_eq!(gic_hwirq(17), Some(49));
        assert_eq!(gic_hwirq(45), Some(77));
        assert_eq!(gic_hwirq(u32::MAX), None);
    }

    #[test]
    fn identifies_edge_and_level_nmi_modes() {
        assert!(!nmi_is_edge(0));
        assert!(nmi_is_edge(1));
        assert!(!nmi_is_edge(2));
        assert!(nmi_is_edge(3));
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
