//! Feature-gated in-kernel acceptance probe for the Allwinner H3 EINT path.
//!
//! The probe reserves real DTB-described PIO VIRQs and records each stage in
//! a fixed, exported structure. The QEMU TCG harness reads that structure
//! through the guest physical address space, avoiding logging from IRQ context.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU32, Ordering};

use fdt::properties::PHandle;

use crate::{
    cpu_set::LogicalCpuId,
    dtb::{
        irqchip::{set_reserved, try_register_irq, unregister_irq, InterruptHandler, IrqAck, IRQ_CHIP},
        Fdt,
    },
    sync::CleanLockToken,
};

const PROBE_MAGIC: u32 = 0x4833_4549; // "H3EI"

// Exactly one feature is selected by the trigger-matrix workflow. The default
// remains level-high for the existing single-mode acceptance configuration.
#[cfg(feature = "h3-nmi-trigger-level-low")]
const NMI_TRIGGER_FLAGS: u32 = 8;
#[cfg(feature = "h3-nmi-trigger-edge-falling")]
const NMI_TRIGGER_FLAGS: u32 = 2;
#[cfg(feature = "h3-nmi-trigger-level-high")]
const NMI_TRIGGER_FLAGS: u32 = 4;
#[cfg(feature = "h3-nmi-trigger-edge-rising")]
const NMI_TRIGGER_FLAGS: u32 = 1;
#[cfg(not(any(
    feature = "h3-nmi-trigger-level-low",
    feature = "h3-nmi-trigger-edge-falling",
    feature = "h3-nmi-trigger-level-high",
    feature = "h3-nmi-trigger-edge-rising"
)))]
const NMI_TRIGGER_FLAGS: u32 = 4;

/// Layout consumed by scripts/test-h3-eint-runtime-qemu.py.
/// Keep the fields as contiguous u32 atomics and preserve their order.
#[repr(C, align(64))]
pub struct H3EintProbeState {
    pub magic: AtomicU32,
    pub ready: AtomicU32,
    pub setup_errors: AtomicU32,
    pub root_spi11: AtomicU32,
    pub root_spi17: AtomicU32,
    pub root_spi45: AtomicU32,
    pub main_bank0: AtomicU32,
    pub main_bank1: AtomicU32,
    pub rtc_bank0: AtomicU32,
    pub w1c_writes: AtomicU32,
    pub w1c_main_bank0: AtomicU32,
    pub w1c_main_bank1: AtomicU32,
    pub w1c_rtc_bank0: AtomicU32,
    pub gic_eoi_total: AtomicU32,
    pub gic_eoi_spi11: AtomicU32,
    pub gic_eoi_spi17: AtomicU32,
    pub gic_eoi_spi45: AtomicU32,
    pub pa0: AtomicU32,
    pub pa5: AtomicU32,
    pub pg13: AtomicU32,
    pub pl11: AtomicU32,
    pub sequence: AtomicU32,
    pub last_w1c_sequence: AtomicU32,
    pub last_eoi_sequence: AtomicU32,
    pub root_spi32: AtomicU32,
    pub gic_eoi_spi32: AtomicU32,
    pub nmi: AtomicU32,
    pub nmi_ack: AtomicU32,
    pub nmi_parent_mask: AtomicU32,
    pub nmi_parent_unmask: AtomicU32,
    pub nmi_trigger_flags: AtomicU32,
}

#[unsafe(no_mangle)]
pub static H3_EINT_PROBE_STATE: H3EintProbeState = H3EintProbeState {
    magic: AtomicU32::new(0),
    ready: AtomicU32::new(0),
    setup_errors: AtomicU32::new(0),
    root_spi11: AtomicU32::new(0),
    root_spi17: AtomicU32::new(0),
    root_spi45: AtomicU32::new(0),
    main_bank0: AtomicU32::new(0),
    main_bank1: AtomicU32::new(0),
    rtc_bank0: AtomicU32::new(0),
    w1c_writes: AtomicU32::new(0),
    w1c_main_bank0: AtomicU32::new(0),
    w1c_main_bank1: AtomicU32::new(0),
    w1c_rtc_bank0: AtomicU32::new(0),
    gic_eoi_total: AtomicU32::new(0),
    gic_eoi_spi11: AtomicU32::new(0),
    gic_eoi_spi17: AtomicU32::new(0),
    gic_eoi_spi45: AtomicU32::new(0),
    pa0: AtomicU32::new(0),
    pa5: AtomicU32::new(0),
    pg13: AtomicU32::new(0),
    pl11: AtomicU32::new(0),
    sequence: AtomicU32::new(0),
    last_w1c_sequence: AtomicU32::new(0),
    last_eoi_sequence: AtomicU32::new(0),
    root_spi32: AtomicU32::new(0),
    gic_eoi_spi32: AtomicU32::new(0),
    nmi: AtomicU32::new(0),
    nmi_ack: AtomicU32::new(0),
    nmi_parent_mask: AtomicU32::new(0),
    nmi_parent_unmask: AtomicU32::new(0),
    nmi_trigger_flags: AtomicU32::new(0),
};

struct EintCounter {
    counter: &'static AtomicU32,
}

impl InterruptHandler for EintCounter {
    fn irq_handler(&mut self, _irq: u32, _token: &mut CleanLockToken) {
        self.counter.fetch_add(1, Ordering::SeqCst);
    }
}

struct NmiCounter {
    counter: &'static AtomicU32,
}

impl InterruptHandler for NmiCounter {
    fn irq_handler(&mut self, _irq: u32, _token: &mut CleanLockToken) {
        self.counter.fetch_add(1, Ordering::SeqCst);
    }

    fn irq_handler_with_ack(
        &mut self,
        _irq: u32,
        _token: &mut CleanLockToken,
        ack: &mut IrqAck,
    ) {
        self.counter.fetch_add(1, Ordering::SeqCst);
        // The IRQ core performs R_INTC::irq_eoi after this handler returns.
        ack.acknowledge();
    }
}

fn compatible_phandle(fdt: &Fdt<'_>, compatible: &str) -> Option<u32> {
    let node = fdt
        .all_compatible(&[compatible])
        .next()?;
    crate::dtb::raw_u32_property(&node, "phandle")
}

fn controller_index(fdt: &Fdt<'_>, compatible: &str) -> Option<usize> {
    let phandle = compatible_phandle(fdt, compatible)?;
    unsafe { IRQ_CHIP.phandle_to_ic_idx(PHandle::new(phandle)) }
}

fn prepare_eint(
    ic_index: usize,
    gpio_bank: u32,
    pin: u32,
    trigger: u32,
) -> Option<u8> {
    let specifier = [gpio_bank, pin, trigger];
    let virq = unsafe { IRQ_CHIP.irq_xlate(ic_index, &specifier) }.ok()?;
    let virq_u8 = u8::try_from(virq).ok()?;

    // Configure every source before registering handlers or enabling any IRQ.
    // A later setup failure therefore cannot leave an earlier source live.
    unsafe { IRQ_CHIP.irq_configure(ic_index, &specifier) }.ok()?;
    Some(virq_u8)
}

fn rollback_handlers(virqs: &[u8], registered: usize) {
    // Disable in reverse registration order before releasing each handler.
    for virq in virqs[..registered].iter().rev().copied() {
        set_reserved(LogicalCpuId::BSP, virq, false);
        if !unregister_irq(u32::from(virq)) {
            error!("H3 EINT probe: failed to roll back VIRQ {}", virq);
        }
    }
}

/// Initialize after the DTB interrupt graph and all PIO controllers are ready.
pub(crate) fn init(fdt: &Fdt<'_>) {
    let Some(main_ic) = controller_index(fdt, "allwinner,sun8i-h3-pinctrl") else {
        H3_EINT_PROBE_STATE.setup_errors.fetch_add(1, Ordering::Relaxed);
        error!("H3 EINT probe: main PIO controller was not found");
        return;
    };
    let Some(rtc_ic) = controller_index(fdt, "allwinner,sun8i-h3-r-pinctrl") else {
        H3_EINT_PROBE_STATE.setup_errors.fetch_add(1, Ordering::Relaxed);
        error!("H3 EINT probe: RTC PIO controller was not found");
        return;
    };

    let tests = [
        (
            main_ic,
            0,
            0,
            1,
            &H3_EINT_PROBE_STATE.pa0,
            "PA0",
        ),
        (
            main_ic,
            0,
            5,
            1,
            &H3_EINT_PROBE_STATE.pa5,
            "PA5",
        ),
        (
            main_ic,
            6,
            13,
            1,
            &H3_EINT_PROBE_STATE.pg13,
            "PG13",
        ),
        (
            rtc_ic,
            0,
            11,
            2,
            &H3_EINT_PROBE_STATE.pl11,
            "PL11",
        ),
    ];

    // Phase 1: resolve and configure all four descriptors without enabling
    // any source. Reject aliases so rollback can be exact and deterministic.
    let mut prepared = [None; 4];
    let mut failed = false;
    for (index, (ic_index, gpio_bank, pin, trigger, _, name)) in
        tests.iter().enumerate()
    {
        match prepare_eint(*ic_index, *gpio_bank, *pin, *trigger) {
            Some(virq) if !prepared[..index].contains(&Some(virq)) => {
                prepared[index] = Some(virq);
            }
            Some(virq) => {
                error!(
                    "H3 EINT probe: {} aliases already prepared VIRQ {}",
                    name, virq
                );
                failed = true;
            }
            None => {
                error!("H3 EINT probe: failed to prepare {}", name);
                failed = true;
            }
        }
    }

    if failed {
        H3_EINT_PROBE_STATE.setup_errors.fetch_add(1, Ordering::Relaxed);
        return;
    }

    // Phase 2: install every handler before enabling any interrupt source.
    let mut registered = [0u8; 4];
    let mut registered_count = 0usize;
    for (index, (_, _, _, _, counter, name)) in tests.iter().enumerate() {
        let virq = prepared[index].expect("all EINTs were prepared");
        if !try_register_irq(
            u32::from(virq),
            Box::new(EintCounter { counter: *counter }),
        ) {
            error!(
                "H3 EINT probe: VIRQ {} for {} already has a handler or reservation",
                virq, name
            );
            failed = true;
            break;
        }
        registered[registered_count] = virq;
        registered_count += 1;
    }

    if failed {
        rollback_handlers(&registered, registered_count);
        H3_EINT_PROBE_STATE.setup_errors.fetch_add(1, Ordering::Relaxed);
        return;
    }

    // Phase 3: publish all reservations only after the complete handler set
    // exists. set_reserved() is infallible and owns controller enablement.
    for virq in registered.iter().take(registered_count).copied() {
        set_reserved(LogicalCpuId::BSP, virq, true);
    }

    // The legacy two-cell R_INTC binding is the local NMI latch, not a GIC SPI.
    // Level-high exercises the deferred ACK and parent mask/unmask lifecycle.
    let Some(r_intc_ic) = controller_index(fdt, "allwinner,sun6i-a31-r-intc") else {
        rollback_handlers(&registered, registered_count);
        H3_EINT_PROBE_STATE.setup_errors.fetch_add(1, Ordering::Relaxed);
        error!("H3 EINT probe: R_INTC controller was not found");
        return;
    };
    let nmi_specifier = [0, NMI_TRIGGER_FLAGS];
    let nmi_virq = match unsafe { IRQ_CHIP.irq_xlate(r_intc_ic, &nmi_specifier) }
        .and_then(|virq| u8::try_from(virq).map_err(|_| syscall::Error::new(syscall::error::EINVAL)))
    {
        Ok(virq) => virq,
        Err(_) => {
            rollback_handlers(&registered, registered_count);
            H3_EINT_PROBE_STATE.setup_errors.fetch_add(1, Ordering::Relaxed);
            error!("H3 EINT probe: failed to translate local R_INTC NMI");
            return;
        }
    };
    if unsafe { IRQ_CHIP.irq_configure(r_intc_ic, &nmi_specifier) }.is_err()
        || !try_register_irq(
            u32::from(nmi_virq),
            Box::new(NmiCounter { counter: &H3_EINT_PROBE_STATE.nmi }),
        )
    {
        rollback_handlers(&registered, registered_count);
        H3_EINT_PROBE_STATE.setup_errors.fetch_add(1, Ordering::Relaxed);
        error!("H3 EINT probe: failed to configure/register local R_INTC NMI");
        return;
    }
    set_reserved(LogicalCpuId::BSP, nmi_virq, true);
    H3_EINT_PROBE_STATE
        .nmi_trigger_flags
        .store(NMI_TRIGGER_FLAGS, Ordering::Release);

    H3_EINT_PROBE_STATE.magic.store(PROBE_MAGIC, Ordering::Release);
    H3_EINT_PROBE_STATE.ready.store(1, Ordering::Release);
    info!(
        "ARMV7: H3 EINT PROBE READY pa0=reserved pa5=reserved pg13=reserved pl11=reserved nmi=level-high"
    );
}

/// Record an acknowledged root GIC interrupt before hierarchical dispatch.
pub(crate) fn record_root_irq(hwirq: u32) {
    let counter = match hwirq {
        43 => &H3_EINT_PROBE_STATE.root_spi11,
        49 => &H3_EINT_PROBE_STATE.root_spi17,
        77 => &H3_EINT_PROBE_STATE.root_spi45,
        64 => &H3_EINT_PROBE_STATE.root_spi32,
        _ => return,
    };
    counter.fetch_add(1, Ordering::Relaxed);
}

/// Record which local PIO cascade handler was entered.
pub(crate) fn record_pio_parent(rtc: bool, bank: usize) {
    let counter = match (rtc, bank) {
        (false, 0) => &H3_EINT_PROBE_STATE.main_bank0,
        (false, 1) => &H3_EINT_PROBE_STATE.main_bank1,
        (true, 0) => &H3_EINT_PROBE_STATE.rtc_bank0,
        _ => return,
    };
    counter.fetch_add(1, Ordering::Relaxed);
}

/// Record local W1C writes after the MMIO transaction has completed.
pub(crate) fn record_pio_w1c(rtc: bool, bank: usize, mask: u32) {
    let counter = match (rtc, bank) {
        (false, 0) => &H3_EINT_PROBE_STATE.w1c_main_bank0,
        (false, 1) => &H3_EINT_PROBE_STATE.w1c_main_bank1,
        (true, 0) => &H3_EINT_PROBE_STATE.w1c_rtc_bank0,
        _ => return,
    };
    counter.fetch_or(mask, Ordering::Relaxed);
    H3_EINT_PROBE_STATE.w1c_writes.fetch_add(1, Ordering::Relaxed);
    let sequence = H3_EINT_PROBE_STATE.sequence.fetch_add(1, Ordering::SeqCst) + 1;
    H3_EINT_PROBE_STATE
        .last_w1c_sequence
        .store(sequence, Ordering::SeqCst);
}

/// Record the GIC EOI only after the real GICv2 EOIR write has completed.
pub(crate) fn record_gic_eoi(hwirq: u32) {
    let counter = match hwirq {
        43 => &H3_EINT_PROBE_STATE.gic_eoi_spi11,
        49 => &H3_EINT_PROBE_STATE.gic_eoi_spi17,
        77 => &H3_EINT_PROBE_STATE.gic_eoi_spi45,
        64 => &H3_EINT_PROBE_STATE.gic_eoi_spi32,
        _ => return,
    };
    counter.fetch_add(1, Ordering::Relaxed);
    H3_EINT_PROBE_STATE.gic_eoi_total.fetch_add(1, Ordering::Relaxed);
    let sequence = H3_EINT_PROBE_STATE.sequence.fetch_add(1, Ordering::SeqCst) + 1;
    H3_EINT_PROBE_STATE
        .last_eoi_sequence
        .store(sequence, Ordering::SeqCst);
}

/// Record a local R_INTC NMI latch ACK after its W1C transaction.
pub(crate) fn record_r_intc_nmi_ack() {
    H3_EINT_PROBE_STATE.nmi_ack.fetch_add(1, Ordering::Relaxed);
}

/// Record that a level NMI delivery masked its GIC parent.
pub(crate) fn record_r_intc_nmi_parent_mask() {
    H3_EINT_PROBE_STATE.nmi_parent_mask.fetch_add(1, Ordering::Relaxed);
}

/// Record that the leaf ACK re-enabled the GIC NMI parent.
pub(crate) fn record_r_intc_nmi_parent_unmask() {
    H3_EINT_PROBE_STATE.nmi_parent_unmask.fetch_add(1, Ordering::Relaxed);
}
