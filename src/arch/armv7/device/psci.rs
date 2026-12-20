//! PSCI v0.2+ AArch32 calls. SMP boot is intentionally not enabled yet.

use core::sync::atomic::{AtomicU8, Ordering};

use crate::dtb::fallible_global_dtb;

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

/// Parse the exact FDT string representation used by the PSCI `method` property.
/// Reject unterminated values and extra bytes rather than accepting a prefix.
fn parse_conduit(value: &[u8]) -> Option<Conduit> {
    match value {
        b"hvc\\0" => Some(Conduit::Hvc),
        b"smc\\0" => Some(Conduit::Smc),
        _ => None,
    }
}

/// Check a bounded, NUL-terminated FDT string list for a supported PSCI node.
fn is_psci_compatible_list(value: &[u8]) -> Option<bool> {
    let payload = value.strip_suffix(&[0])?;
    if payload.is_empty() {
        return None;
    }

    let mut found = false;
    for compatible in payload.split(|byte| *byte == 0) {
        if compatible.is_empty() {
            return None;
        }
        found |= compatible == b"arm,psci-1.0" || compatible == b"arm,psci-0.2";
    }
    Some(found)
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


#[cfg(test)]
mod tests {
    use super::{is_psci_compatible_list, parse_conduit, Conduit};

    #[test]
    fn parses_supported_psci_methods_only_as_complete_strings() {
        assert_eq!(parse_conduit(b"hvc\\0"), Some(Conduit::Hvc));
        assert_eq!(parse_conduit(b"smc\\0"), Some(Conduit::Smc));
        assert_eq!(parse_conduit(b"hvc"), None);
        assert_eq!(parse_conduit(b"smc\\0trailing"), None);
        assert_eq!(parse_conduit(b"invalid\\0"), None);
    }

    #[test]
    fn recognizes_psci_compatible_values_in_a_terminated_string_list() {
        assert_eq!(
            is_psci_compatible_list(b"vendor,platform\\0arm,psci-1.0\\0"),
            Some(true)
        );
        assert_eq!(
            is_psci_compatible_list(b"arm,psci-0.2\\0"),
            Some(true)
        );
        assert_eq!(
            is_psci_compatible_list(b"vendor,platform\\0"),
            Some(false)
        );
    }

    #[test]
    fn rejects_malformed_psci_compatible_string_lists() {
        assert_eq!(is_psci_compatible_list(b"arm,psci-1.0"), None);
        assert_eq!(is_psci_compatible_list(b"arm,psci-1.0\\0\\0"), None);
        assert_eq!(is_psci_compatible_list(b"\\0"), None);
    }
}
