//! Initial constants shared by the ARMv7-A bring-up path.

/// Baseline translation granule selected for the initial design investigation.
pub const PAGE_SHIFT: usize = 12;

/// Baseline 4 KiB page size. The RMM translation-table format is not selected yet.
pub const PAGE_SIZE: usize = 1 << PAGE_SHIFT;
