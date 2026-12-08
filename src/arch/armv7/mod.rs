//! ARMv7-A architecture boundary for AArch32.
//!
//! This module is intentionally only a skeleton in M1. AArch32 register,
//! exception, RMM, interrupt, and context-switch implementations must be
//! added before the kernel can build or boot on this target.

pub mod consts;
pub mod start;

/// RMM backend: ARMv7-A long-descriptor translation tables (LPAE).
pub use ::rmm::armv7::Armv7LpaeArch as CurrentRmmArch;
