//! PSCI v0.2+ AArch32 calls. SMP boot is intentionally not enabled yet.

use core::sync::atomic::{AtomicU8, Ordering};

use crate::dtb::{fallible_global_dtb, fdt_string_equals, fdt_string_list_contains};

const PSCI_VERSION: u32 = 0x8400_0000;
const PSCI_SYSTEM_OFF: u32 = 0x8400_0008;
const PSCI_SYSTEM_RESET: u32 = 0x8400_0009;

const NONE: u8 = 0;
const HVC: u8 = 1;
const SMC: u8 = 2;

static CONDUIT: AtomicU8 = AtomicU8::new(NONE);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Conduit {
    Hvc,
    Smc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallError {
    Unavailable,
    Firmware(i32),
    UnexpectedReturn(i32),
}

/// Parse the PSCI conduit from a complete FDT string property.
fn parse_conduit(value: &[u8]) -> Option<Conduit> {
    if fdt_string_equals(value, b"hvc") {
        Some(Conduit::Hvc)
    } else if fdt_string_equals(value, b"smc") {
        Some(Conduit::Smc)
    } else {
        None
    }
}

/// Check the PSCI compatible string-list using the shared, bounded FDT decoder.
fn is_psci_compatible_list(value: &[u8]) -> Option<bool> {
    fdt_string_list_contains(value, &[b"arm,psci-1.0", b"arm,psci-0.2"])
}

fn invoke_with(conduit: Conduit, function: u32, a0: u32, a1: u32, a2: u32) -> i32 {
    let mut r0 = function;
    let mut r1 = a0;
    let mut r2 = a1;
    let mut r3 = a2;
    unsafe {
        match conduit {
            Conduit::Hvc => core::arch::asm!(
                ".inst 0xE1400070", // HVC #0, A32 encoding A1.
                inout("r0") r0,
                inout("r1") r1 => _,
                inout("r2") r2 => _,
                inout("r3") r3 => _,
                options(nostack)
            ),
            Conduit::Smc => core::arch::asm!(
                ".inst 0xE1600070", // SMC #0, encoded to avoid assembler feature-gating.
                inout("r0") r0,
                inout("r1") r1 => _,
                inout("r2") r2 => _,
                inout("r3") r3 => _,
                options(nostack)
            ),
        }
    }
    r0 as i32
}

fn invoke(function: u32, a0: u32, a1: u32, a2: u32) -> Result<i32, CallError> {
    let conduit = match CONDUIT.load(Ordering::Acquire) {
        HVC => Conduit::Hvc,
        SMC => Conduit::Smc,
        _ => return Err(CallError::Unavailable),
    };
    Ok(invoke_with(conduit, function, a0, a1, a2))
}

pub fn init() {
    let Some(Ok(fdt)) = fallible_global_dtb() else {
        warn!("PSCI cannot access a valid NoPanic FDT; reset and power-off unavailable");
        return;
    };

    let nodes = match fdt.all_nodes() {
        Ok(nodes) => nodes,
        Err(_) => {
            warn!("PSCI cannot walk a malformed FDT node tree");
            return;
        }
    };

    let mut psci_node = None;
    for entry in nodes {
        let (_, node) = match entry {
            Ok(entry) => entry,
            Err(_) => {
                warn!("PSCI discovery stopped at a malformed FDT node");
                return;
            }
        };

        let compatible = match node.raw_property("compatible") {
            Ok(Some(property)) => property.value,
            Ok(None) => continue,
            Err(_) => {
                warn!("PSCI discovery encountered a malformed compatible property");
                return;
            }
        };
        let is_psci = match is_psci_compatible_list(compatible) {
            Some(matches) => matches,
            None => {
                warn!("PSCI discovery encountered an invalid compatible string list");
                return;
            }
        };
        if !is_psci {
            continue;
        }

        if psci_node.is_some() {
            warn!("multiple PSCI nodes found; reset and power-off unavailable");
            return;
        }
        psci_node = Some(node);
    }

    let Some(node) = psci_node else {
        warn!("PSCI v0.2+ node not found; ARMv7 reset and power-off unavailable");
        return;
    };

    let method = match node.raw_property("method") {
        Ok(Some(property)) => property.value,
        Ok(None) => {
            warn!("PSCI node has no method property");
            return;
        }
        Err(_) => {
            warn!("PSCI node has a malformed method property");
            return;
        }
    };
    let Some(conduit) = parse_conduit(method) else {
        warn!("PSCI node has an unsupported or malformed method");
        return;
    };

    let version = invoke_with(conduit, PSCI_VERSION, 0, 0, 0);
    if version < 0 {
        warn!("PSCI_VERSION failed with {}", version);
        return;
    }
    CONDUIT.store(
        match conduit {
            Conduit::Hvc => HVC,
            Conduit::Smc => SMC,
        },
        Ordering::Release,
    );
    info!("PSCI {}.{} initialized", (version as u32) >> 16, version & 0xffff);
}

pub fn system_reset() -> Result<(), CallError> {
    let result = invoke(PSCI_SYSTEM_RESET, 0, 0, 0)?;
    Err(CallError::UnexpectedReturn(result))
}

pub fn system_off() -> Result<(), CallError> {
    let result = invoke(PSCI_SYSTEM_OFF, 0, 0, 0)?;
    Err(CallError::UnexpectedReturn(result))
}
