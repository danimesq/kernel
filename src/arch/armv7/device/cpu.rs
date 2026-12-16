//! Minimal ARMv7 CPU identification for diagnostics.

use core::fmt::{Result, Write};

pub fn cpu_info<W: Write>(writer: &mut W) -> Result {
    let midr: u32;
    let mpidr: u32;
    unsafe {
        core::arch::asm!(
            "mrc p15, 0, {midr}, c0, c0, 0",
            "mrc p15, 0, {mpidr}, c0, c0, 5",
            midr = out(reg) midr,
            mpidr = out(reg) mpidr,
            options(nostack, preserves_flags)
        );
    }
    let implementer = (midr >> 24) & 0xff;
    let part = (midr >> 4) & 0xfff;
    let variant = (midr >> 20) & 0xf;
    let revision = midr & 0xf;
    writeln!(writer, "MIDR: 0x{midr:08x}")?;
    writeln!(writer, "MPIDR: 0x{mpidr:08x}")?;
    writeln!(
        writer,
        "Implementer: 0x{implementer:02x}, part: 0x{part:03x}, variant: {variant}, revision: {revision}"
    )?;
    Ok(())
}
