//! GICv2 driver for Cortex-A7/A15 class platforms.

use core::{
    ptr::{read_volatile, write_volatile},
    sync::atomic::{AtomicUsize, Ordering},
};

use crate::{
    dtb::{
        irqchip::{InterruptController, InterruptHandler, IrqCell, IrqDesc},
        translate_mmio_address, Fdt,
    },
    sync::CleanLockToken,
};

use syscall::{error::{Error, EINVAL}, Result};

const GICD_CTLR: u32 = 0x000;
const GICD_TYPER: u32 = 0x004;
const GICD_ISENABLER: u32 = 0x100;
const GICD_ICENABLER: u32 = 0x180;
const GICD_ICPENDR: u32 = 0x280;
const GICD_ICACTIVER: u32 = 0x380;
const GICD_IPRIORITYR: u32 = 0x400;
const GICD_ITARGETSR: u32 = 0x800;
const GICD_ICFGR: u32 = 0xC00;
const GICD_SGIR: u32 = 0xF00;

const GICC_CTLR: u32 = 0x000;
const GICC_PMR: u32 = 0x004;
const GICC_BPR: u32 = 0x008;
const GICC_IAR: u32 = 0x00C;
const GICC_EOIR: u32 = 0x010;

static GICD_BASE: AtomicUsize = AtomicUsize::new(0);
static GICC_BASE: AtomicUsize = AtomicUsize::new(0);
static IRQ_BASE: AtomicUsize = AtomicUsize::new(0);
static CPU_COUNT: AtomicUsize = AtomicUsize::new(0);
static IRQ_COUNT: AtomicUsize = AtomicUsize::new(0);

fn read32(base: usize, offset: u32) -> u32 {
    unsafe { read_volatile((base + offset as usize) as *const u32) }
}

fn write32(base: usize, offset: u32, value: u32) {
    unsafe { write_volatile((base + offset as usize) as *mut u32, value) }
}

fn cpu_target_mask(distributor: usize) -> u8 {
    for offset in (0..32).step_by(4) {
        let mut value = read32(distributor, GICD_ITARGETSR + offset);
        value |= value >> 16;
        value |= value >> 8;
        let mask = value as u8;
        if mask.is_power_of_two() {
            return mask;
        }
    }
    0
}

pub(crate) fn active() -> bool {
    GICD_BASE.load(Ordering::Acquire) != 0 && GICC_BASE.load(Ordering::Acquire) != 0
}

pub(crate) fn cpu_capacity() -> Option<usize> {
    let count = CPU_COUNT.load(Ordering::Acquire);
    (count != 0).then_some(count)
}

pub(crate) fn current_cpu_target_mask() -> Option<u8> {
    let mask = crate::percpu::PercpuBlock::current()
        .misc_arch_info
        .gic_target_mask
        .load(Ordering::Acquire);
    (mask != 0).then_some(mask)
}

pub(crate) fn init_current_cpu() -> Result<()> {
    let distributor = GICD_BASE.load(Ordering::Acquire);
    let interface = GICC_BASE.load(Ordering::Acquire);
    if distributor == 0 || interface == 0 {
        return Err(Error::new(EINVAL));
    }

    write32(interface, GICC_CTLR, 0);
    write32(interface, GICC_BPR, 0);

    // Reset banked SGI/PPI state left by firmware before enabling local IRQs.
    write32(distributor, GICD_ICENABLER, u32::MAX);
    write32(distributor, GICD_ICPENDR, u32::MAX);
    write32(distributor, GICD_ICACTIVER, u32::MAX);
    for irq in (0..32).step_by(4) {
        write32(distributor, GICD_IPRIORITYR + irq, 0xA0A0_A0A0);
    }

    write32(interface, GICC_PMR, 0xFF);
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
    write32(interface, GICC_CTLR, 1);

    // SGI 0 (scheduler wakeups) and SGI 1 (TLB shootdowns) are enabled only
    // after the banked private-interrupt state has been reset.
    write32(distributor, GICD_ISENABLER, (1 << 0) | (1 << 1));

    let mask = cpu_target_mask(distributor);
    crate::percpu::PercpuBlock::current()
        .misc_arch_info
        .gic_target_mask
        .store(mask, Ordering::Release);
    Ok(())
}

pub(crate) fn enable_local_irq(hwirq: u32) -> Result<()> {
    let distributor = GICD_BASE.load(Ordering::Acquire);
    if distributor == 0 || hwirq >= 1020 {
        return Err(Error::new(EINVAL));
    }
    write32(
        distributor,
        GICD_ISENABLER + 4 * (hwirq / 32),
        1 << (hwirq % 32),
    );
    Ok(())
}

pub(crate) fn disable_local_irq(hwirq: u32) -> Result<()> {
    let distributor = GICD_BASE.load(Ordering::Acquire);
    if distributor == 0 || hwirq >= 1020 {
        return Err(Error::new(EINVAL));
    }
    write32(
        distributor,
        GICD_ICENABLER + 4 * (hwirq / 32),
        1 << (hwirq % 32),
    );
    Ok(())
}

pub(crate) fn acknowledge_local() -> Option<u32> {
    let interface = GICC_BASE.load(Ordering::Acquire);
    (interface != 0).then(|| read32(interface, GICC_IAR))
}

pub(crate) fn end_local(raw_iar: u32) -> bool {
    let interface = GICC_BASE.load(Ordering::Acquire);
    if interface == 0 {
        return false;
    }
    if raw_iar & 0x3FF < 1020 {
        write32(interface, GICC_EOIR, raw_iar);
    }
    true
}

pub(crate) fn virq_for(raw_iar: u32) -> Option<usize> {
    let hwirq = raw_iar & 0x3FF;
    virq_for_hwirq(hwirq)
}

/// Translate a GIC SPI specifier to the kernel's descriptor index.
pub(crate) fn virq_for_spi(spi: u32) -> Option<usize> {
    virq_for_hwirq(spi.checked_add(32)?)
}

/// Translate a GIC hardware interrupt number to a descriptor index.
pub(crate) fn virq_for_hwirq(hwirq: u32) -> Option<usize> {
    if hwirq >= IRQ_COUNT.load(Ordering::Acquire) as u32 {
        None
    } else {
        Some(IRQ_BASE.load(Ordering::Acquire) + hwirq as usize)
    }
}

/// Configure a GIC SPI on behalf of a hierarchical interrupt domain.
pub(crate) fn configure_spi(spi: u32, flags: u32) -> Result<()> {
    let hwirq = spi.checked_add(32).ok_or_else(|| Error::new(EINVAL))?;
    if hwirq >= IRQ_COUNT.load(Ordering::Acquire) as u32 {
        return Err(Error::new(EINVAL));
    }

    let edge = match flags & 0xF {
        1 => true,
        4 => false,
        _ => return Err(Error::new(EINVAL)),
    };
    let distributor = GICD_BASE.load(Ordering::Acquire);
    if distributor == 0 {
        return Err(Error::new(EINVAL));
    }

    let offset = GICD_ICFGR + (hwirq / 16) * 4;
    let shift = (hwirq % 16) * 2;
    let mut value = read32(distributor, offset);
    value &= !(0b11 << shift);
    if edge {
        value |= 0b10 << shift;
    }
    write32(distributor, offset, value);
    Ok(())
}

pub(crate) fn send_sgi(sgi: u8, target_mask: Option<u8>) -> Result<()> {
    if sgi >= 16 {
        return Err(Error::new(EINVAL));
    }
    let distributor = GICD_BASE.load(Ordering::Acquire);
    if distributor == 0 {
        return Err(Error::new(EINVAL));
    }
    let target = match target_mask {
        Some(0) => return Err(Error::new(EINVAL)),
        Some(mask) => u32::from(mask) << 16,
        None => 1 << 24,
    };
    unsafe {
        core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
    }
    write32(distributor, GICD_SGIR, target | u32::from(sgi));
    Ok(())
}

pub struct GicV2 {
    irq_range: (usize, usize),
}

impl GicV2 {
    pub fn new() -> Self {
        Self { irq_range: (0, 0) }
    }

    fn parse(fdt: &Fdt<'_>) -> Result<(usize, usize)> {
        let node = fdt
            .all_nodes()
            .find_map(|(_, node)| {
                let compatible = crate::dtb::raw_property_value(&node, "compatible")?;
                if compatible.last() != Some(&0) {
                    return None;
                }

                compatible
                    .split(|byte| *byte == 0)
                    .any(|entry| {
                        entry == b"arm,cortex-a15-gic"
                            || entry == b"arm,gic-400"
                            || entry == b"arm,arm11mp-gic"
                    })
                    .then_some(node)
            })
            .ok_or_else(|| Error::new(EINVAL))?;
        let registers = node
            .fallible()
            .reg()
            .map_err(|_| Error::new(EINVAL))?
            .ok_or_else(|| Error::new(EINVAL))?;
        let mut registers = registers.iter::<usize, usize>();
        let distributor = registers
            .next()
            .and_then(|entry| entry.ok())
            .and_then(|entry| translate_mmio_address(fdt, &node, &entry))
            .ok_or_else(|| Error::new(EINVAL))?;
        let cpu_interface = registers
            .next()
            .and_then(|entry| entry.ok())
            .and_then(|entry| translate_mmio_address(fdt, &node, &entry))
            .ok_or_else(|| Error::new(EINVAL))?;
        Ok((
            crate::PHYS_OFFSET + distributor,
            crate::PHYS_OFFSET + cpu_interface,
        ))
    }
}

impl InterruptHandler for GicV2 {
    fn irq_handler(&mut self, _irq: u32, _token: &mut CleanLockToken) {}
}

impl InterruptController for GicV2 {
    fn irq_init(
        &mut self,
        fdt_opt: Option<&Fdt>,
        irq_desc: &mut [IrqDesc; 1024],
        ic_idx: usize,
        irq_idx: &mut usize,
    ) -> Result<()> {
        let fdt = fdt_opt.ok_or_else(|| Error::new(EINVAL))?;
        let (distributor, cpu_interface) = Self::parse(fdt)?;

        GICD_BASE.store(distributor, Ordering::Release);
        GICC_BASE.store(cpu_interface, Ordering::Release);

        write32(distributor, GICD_CTLR, 0);
        let typer = read32(distributor, GICD_TYPER);
        let cpu_count = ((typer >> 5) & 0x7) + 1;
        let irq_count = (((typer & 0x1F) + 1) * 32).min(1020);
        CPU_COUNT.store(cpu_count as usize, Ordering::Release);
        IRQ_COUNT.store(irq_count as usize, Ordering::Release);

        let target_mask = cpu_target_mask(distributor);
        if target_mask == 0 && cpu_count > 1 {
            warn!("GICv2 target mask unavailable; directed SMP IPIs will be disabled");
        }

        for irq in (32..irq_count).step_by(32) {
            write32(distributor, GICD_ICENABLER + (irq / 32) * 4, u32::MAX);
        }
        for irq in (32..irq_count).step_by(4) {
            write32(distributor, GICD_IPRIORITYR + irq, 0xA0A0_A0A0);
            if target_mask != 0 {
                let targets = u32::from(target_mask) * 0x0101_0101;
                write32(distributor, GICD_ITARGETSR + irq, targets);
            }
        }
        write32(distributor, GICD_CTLR, 0x3);

        let start = *irq_idx;
        let count = irq_count as usize;
        for hwirq in 0..count {
            if start + hwirq >= irq_desc.len() {
                break;
            }
            irq_desc[start + hwirq].basic.ic_idx = ic_idx;
            irq_desc[start + hwirq].basic.ic_irq = hwirq as u32;
            irq_desc[start + hwirq].basic.used = true;
        }
        self.irq_range = (start, (start + count).min(irq_desc.len()));
        IRQ_BASE.store(start, Ordering::Release);
        *irq_idx = self.irq_range.1;

        init_current_cpu()?;
        info!(
            "GICv2 initialized: {} PEs, {} interrupts, target mask {:#04x}",
            cpu_count, irq_count, target_mask
        );
        Ok(())
    }

    fn irq_ack(&mut self) -> u32 {
        acknowledge_local().unwrap_or(1023)
    }

    fn irq_eoi(&mut self, irq_num: u32) {
        let _ = end_local(irq_num);
    }

    fn irq_enable(&mut self, hwirq: u32) {
        let distributor = GICD_BASE.load(Ordering::Acquire);
        if distributor != 0 && hwirq < 1020 {
            write32(
                distributor,
                GICD_ISENABLER + (hwirq / 32) * 4,
                1 << (hwirq % 32),
            );
        }
    }

    fn irq_disable(&mut self, hwirq: u32) {
        let distributor = GICD_BASE.load(Ordering::Acquire);
        if distributor != 0 && hwirq < 1020 {
            write32(
                distributor,
                GICD_ICENABLER + (hwirq / 32) * 4,
                1 << (hwirq % 32),
            );
        }
    }

    fn irq_configure(&mut self, irq_data: IrqCell) -> Result<()> {
        let (hwirq, flags) = match irq_data {
            IrqCell::L3(0, irq, flags) => (irq.checked_add(32), flags),
            // PPIs are level-sensitive in the H3 timer/CPU interrupt paths;
            // their local configuration remains at the GIC reset default.
            IrqCell::L3(1, _, flags) if matches!(flags & 0xF, 4 | 8) => return Ok(()),
            _ => return Err(Error::new(EINVAL)),
        };
        let hwirq = hwirq.ok_or_else(|| Error::new(EINVAL))?;
        if hwirq >= IRQ_COUNT.load(Ordering::Acquire) as u32 {
            return Err(Error::new(EINVAL));
        }
        let edge = match flags & 0xF {
            1 => true,
            4 => false,
            _ => return Err(Error::new(EINVAL)),
        };
        let distributor = GICD_BASE.load(Ordering::Acquire);
        let offset = GICD_ICFGR + (hwirq / 16) * 4;
        let shift = (hwirq % 16) * 2;
        let mut value = read32(distributor, offset);
        value &= !(0b11 << shift);
        if edge {
            value |= 0b10 << shift;
        }
        write32(distributor, offset, value);
        Ok(())
    }

    fn irq_xlate(&self, irq_data: IrqCell) -> Result<usize> {
        let hwirq = match irq_data {
            IrqCell::L3(0, irq, _) => irq.checked_add(32),
            IrqCell::L3(1, irq, _) => irq.checked_add(16),
            _ => None,
        }
        .ok_or_else(|| Error::new(EINVAL))?;
        if hwirq >= IRQ_COUNT.load(Ordering::Acquire) as u32 {
            return Err(Error::new(EINVAL));
        }
        Ok(self.irq_range.0 + hwirq as usize)
    }

    fn irq_to_virq(&self, hwirq: u32) -> Option<usize> {
        let hwirq = hwirq & 0x3FF;
        (hwirq < IRQ_COUNT.load(Ordering::Acquire) as u32)
            .then_some(self.irq_range.0 + hwirq as usize)
    }
}

