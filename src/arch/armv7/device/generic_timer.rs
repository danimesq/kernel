//! ARMv7 architected physical timer integration.

use spin::Once;

use crate::{
    arch::{device::irqchip, time},
    context::{self, timeout},
    dtb::{
        fallible_global_dtb,
        irqchip::{interrupt_specifier_fallible, IRQ_CHIP},
        FallibleFdt, FallibleFdtNode,
    },
    scheme::irq::irq_trigger,
    sync::CleanLockToken,
};
use syscall::{Error, Result, EINVAL, ENODEV};

bitflags! {
    struct TimerCtrlFlags: u32 {
        const ENABLE = 1 << 0;
        const IMASK = 1 << 1;
        const ISTATUS = 1 << 2;
    }
}

#[derive(Clone, Copy)]
struct TimerConfig {
    frequency: u32,
    reload_count: u32,
    hwirq: u32,
    virq: u32,
}

static TIMER: Once<TimerConfig> = Once::new();

pub(crate) fn ready() -> bool {
    TIMER.get().is_some()
}

pub unsafe fn init() {
    let frequency = time::counter_frequency();
    if frequency == 0 {
        error!("ARM architected timer reports zero frequency");
        return;
    }

    let Some(Ok(fdt)) = fallible_global_dtb() else {
        error!("ARM architected timer cannot access a valid NoPanic FDT");
        return;
    };

    let Ok(nodes) = fdt.all_nodes() else {
        error!("ARM architected timer FDT node tree is malformed");
        return;
    };
    let mut timer_node: Option<FallibleFdtNode<'_>> = None;
    for entry in nodes {
        let Ok((_, node)) = entry else {
            error!("ARM architected timer FDT node tree is malformed");
            return;
        };
        let Ok(Some(compatible)) = node.raw_property("compatible") else {
            continue;
        };
        if compatible.value.last() != Some(&0) {
            continue;
        }
        let is_timer = compatible.value.split(|byte| *byte == 0).any(|entry| {
            entry == b"arm,armv7-timer" || entry == b"arm,armv8-timer"
        });
        if is_timer {
            timer_node = Some(node);
            break;
        }
    }
    let Some(node) = timer_node else {
        warn!("ARM architected timer not found in device tree");
        return;
    };

    // The non-secure physical timer is interrupt index 1 in the ARM timer
    // binding. Decode it with the same FallibleFdt rules as the IRQ graph.
    let Ok((parent_phandle, interrupt)) =
        interrupt_specifier_fallible(&fdt, node, 1)
    else {
        error!("ARM architected timer has no valid non-secure physical interrupt");
        return;
    };
    let Some(ic_index) = (unsafe { IRQ_CHIP.phandle_to_ic_idx(parent_phandle) }) else {
        error!("failed to find the ARM timer interrupt parent");
        return;
    };
    let virq_result = unsafe {
        IRQ_CHIP
            .irq_chip_list
            .chips
            .get(ic_index)
            .ok_or_else(|| Error::new(EINVAL))
            .and_then(|controller| controller.ic.irq_xlate(interrupt))
    };
    let Ok(virq) = virq_result else {
        error!("failed to translate ARM architected timer interrupt");
        return;
    };
    let Some(desc) = (unsafe { IRQ_CHIP.irq_desc.get(virq) }) else {
        error!("ARM architected timer virq {} is out of range", virq);
        return;
    };

    let reload_count = frequency / 100;
    if reload_count == 0 {
        error!("ARM architected timer frequency is too low");
        return;
    }

    let config = TimerConfig {
        frequency,
        reload_count,
        hwirq: desc.basic.ic_irq,
        virq: virq as u32,
    };
    let config = TIMER.call_once(|| config);
    info!(
        "ARM architected physical timer: {} Hz, HW IRQ {}, virtual IRQ {}",
        frequency, config.hwirq, config.virq
    );

    program_current(config);
    unsafe { IRQ_CHIP.irq_enable(config.virq) };
}

pub(crate) fn init_ap() -> Result<()> {
    let config = TIMER.get().ok_or_else(|| Error::new(ENODEV))?;
    if time::counter_frequency() != config.frequency {
        return Err(Error::new(EINVAL));
    }
    program_current(config);
    irqchip::enable_local_irq(config.hwirq)
}

fn read_ctrl() -> TimerCtrlFlags {
    let value: u32;
    unsafe {
        core::arch::asm!(
            "mrc p15, 0, {value}, c14, c2, 1",
            value = out(reg) value,
            options(nostack, preserves_flags)
        );
    }
    TimerCtrlFlags::from_bits_truncate(value)
}

fn write_ctrl(ctrl: TimerCtrlFlags) {
    unsafe {
        core::arch::asm!(
            "mcr p15, 0, {value}, c14, c2, 1",
            value = in(reg) ctrl.bits(),
            options(nostack, preserves_flags)
        );
    }
}

fn write_tval(value: u32) {
    unsafe {
        core::arch::asm!(
            "mcr p15, 0, {value}, c14, c2, 0",
            value = in(reg) value,
            options(nostack, preserves_flags)
        );
    }
}

fn program_current(config: &TimerConfig) {
    write_tval(config.reload_count);
    let mut ctrl = read_ctrl();
    ctrl.insert(TimerCtrlFlags::ENABLE);
    ctrl.remove(TimerCtrlFlags::IMASK);
    write_ctrl(ctrl);
}

pub(crate) fn handle(hwirq: u32, raw_iar: u32, token: &mut CleanLockToken) -> bool {
    let Some(config) = TIMER.get().filter(|config| config.hwirq == hwirq) else {
        return false;
    };

    let mut ctrl = read_ctrl();
    if ctrl.contains(TimerCtrlFlags::ISTATUS) {
        ctrl.insert(TimerCtrlFlags::IMASK);
        write_ctrl(ctrl);
    }

    if crate::cpu_id() == crate::cpu_set::LogicalCpuId::BSP {
        *crate::time::OFFSET.write(token.token()) += u128::from(config.frequency);
    }

    irqchip::end_root(raw_iar);
    program_current(config);

    if crate::cpu_id() == crate::cpu_set::LogicalCpuId::BSP {
        timeout::trigger(token);
        if let Ok(irq) = u8::try_from(config.virq) {
            irq_trigger(irq, token);
        }
    }

    context::switch::tick(token);
    true
}
