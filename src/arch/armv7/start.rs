//! Link-only AArch32 entry placeholder.
//!
//! M1 only reserves the kernel entry symbol and verifies that the ARM assembler
//! accepts an AArch32 instruction stream. This loop is not a boot implementation:
//! it does not establish a stack, clear BSS, validate the FDT, or enter Rust.
//! M2 must replace it with the startup sequence described in the ARMv7 M1/M2 notes.

#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kstart() {
    core::arch::naked_asm!(
        ".arm",
        "1:",
        "wfi",
        "b 1b",
    );
}
