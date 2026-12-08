# 🌈 ARMv7 Redox Kernel Port Plan

## 🌈 Purpose and scope

This document describes an incremental port of the **Redox kernel** to 32-bit ARMv7-A.

The first objective is deliberately narrow: build a kernel image, boot it in QEMU, and verify that execution reaches a known kernel entry point and produces a reliable serial-console message. This effort is **kernel-first**. It does not initially target a complete Redox OS image, a userspace environment, a login shell, or general-purpose SBC support.

The work will take place in the `danimesq/kernel` repository, initially as an experimental architecture port. The existing AArch64 implementation is the primary in-tree reference for ARM-specific organization and concepts, but ARMv7 requires its own 32-bit entry code, exception model, register handling, memory translation setup, and linker configuration. Code should only be shared where the underlying interfaces and semantics genuinely match.

## 🌈 Initial decisions

| Area | Initial decision |
| --- | --- |
| Architecture | ARMv7-A, AArch32 execution state |
| Initial ABI/code generation | Soft-float |
| Initial execution environment | QEMU `virt` machine |
| Initial boot goal | Reach the kernel entry point and print a serial message |
| Physical development board | Orange Pi One |
| Physical board SoC | Allwinner H3, quad-core Cortex-A7 |
| Physical board boot chain | U-Boot |
| Initial implementation scope | Kernel only |
| Future ABI direction | Consider separate soft-float and hard-float builds after the first boot milestone |
| Future OS scope | Port the remaining Redox components only after kernel boot is demonstrated |

Soft-float is selected to keep the first ARMv7 bring-up independent of floating-point calling conventions and FPU context management. This is an ABI and code-generation choice; it does not mean that the Cortex-A7 lacks VFP/NEON hardware. The initial milestone should avoid depending on floating-point instructions or saving/restoring floating-point state.

The eventual Orange Pi H3 build may add a hard-float configuration or maintain both ABI variants. That decision is intentionally deferred until the basic kernel boots reliably.

## 🌈 Why QEMU first

QEMU provides a repeatable development and debugging environment without requiring an ARM64 board or risking the physical Orange Pi during early experiments.

The initial virtual target is QEMU's ARM `virt` machine with a Cortex-A15 CPU model. The exact machine options, memory layout, UART device, interrupt controller, and boot-loading mechanism must be verified against the QEMU version used by the project.

The first boot path should be as small and observable as possible. Evaluate QEMU's generic loader/direct ELF loading for a bare-metal kernel image rather than assuming that the Linux kernel boot protocol is automatically applicable. A bootloader can be introduced if it makes the hand-off more deterministic, but the first milestone should not be blocked on a full bootloader integration.

QEMU's generated Flattened Device Tree (FDT) should be used where practical to discover platform information. The kernel must not silently rely on hard-coded addresses that only happen to match one QEMU version.

## 🌈 Kernel-only milestones

### 🌈 M0: Repository and toolchain reconnaissance

- Map the existing AArch64 entry path, architecture module registration, linker script, target specification, build script, and serial/debug facilities.
- Identify assumptions in shared kernel code that currently depend on 64-bit pointers, registers, page-table formats, or architecture-specific constants.
- Confirm the available Rust/LLVM target support for a custom ARMv7-A bare-metal target.
- Add no userspace or full-OS porting work to this milestone.

**Exit criteria:** a written implementation map and a reproducible ARMv7 target/toolchain configuration proposal.

### 🌈 M1: ARMv7 target and linkable kernel image

- Add a custom 32-bit ARMv7-A kernel target specification, initially using soft-float.
- Add the ARMv7 linker script and architecture module skeleton.
- Wire the target into the build system without changing existing architecture builds.
- Implement only the minimum entry/assembly glue needed to produce a valid image.
- Keep the first image independent of userspace, filesystem, and Redox distribution packaging.

**Exit criteria:** the kernel builds and links for the ARMv7 target. A successful cross-build is not yet considered a successful boot.

### 🌈 M2: First QEMU boot and serial output

- Define and document the QEMU machine, CPU, RAM, serial device, and image-loading options.
- Establish the expected entry address and processor state at hand-off.
- Add a minimal ARM-state or Thumb-state entry stub as deliberately selected by the implementation; keep the choice consistent with the linker and target configuration.
- Establish a known-good stack and a minimal execution environment before entering Rust.
- Initialize the emulated UART in polling mode.
- Print a unique message such as `Redox ARMv7 kernel: booted`.
- Halt safely after the message; do not start scheduler or userspace code.

**Exit criteria:** QEMU reaches the intended kernel entry point and displays the expected serial message. Record the exact QEMU command and observed output.

### 🌈 M3: Minimal architectural foundations

Only after M2 succeeds:

- Establish a controlled exception/vector setup.
- Document the incoming CPU mode, interrupt mask, and privilege assumptions.
- Implement the minimum ARMv7-A memory translation setup required by the kernel.
- Define the physical/virtual address assumptions and memory map.
- Add basic exception diagnostics to make early faults observable.
- Keep interrupt-controller, timer, SMP, and floating-point context support out of scope until required by a later milestone.

**Exit criteria:** the kernel can establish its intended execution environment and continue running without relying on undocumented bootloader state.

### 🌈 M4: QEMU kernel runtime foundations

After stable single-core boot:

- Add the architecture-specific exception and interrupt plumbing required by existing kernel abstractions.
- Add a basic timer implementation.
- Implement context switching and process/thread state only when the shared kernel integration requires it.
- Evaluate SMP separately; begin with one CPU and add multicore support only after single-core behavior is stable.
- Expand automated build and QEMU smoke tests.

**Exit criteria:** a documented, repeatable kernel runtime baseline. This still does not imply a complete Redox OS port.

## 🌈 Orange Pi One bring-up

The physical follow-up target is the Orange Pi One using the Allwinner H3 SoC and its quad-core Cortex-A7 CPU.

The board is an ARMv7-A target, not an AArch64 target. It provides a practical way to validate the same architecture port on real hardware after QEMU succeeds.

The board-specific phase will use U-Boot to load the kernel and pass the platform's FDT/DTB to it. The implementation must verify the exact U-Boot hand-off state and the board's memory map instead of assuming that the QEMU boot contract also applies to the H3.

Suggested bring-up order:

1. Confirm the board revision, serial header pinout, voltage level, and working U-Boot environment.
2. Obtain a 3.3 V USB-to-TTL serial adapter and verify the existing boot log.
3. Load the kernel from a medium supported by the existing U-Boot setup.
4. Pass the correct Orange Pi One/H3 DTB to the kernel.
5. Confirm the ARMv7 entry point and print the same unique boot message over UART.
6. Add H3-specific interrupt, timer, SD/MMC, and other drivers only as later requirements demand.

Do not assume that every peripheral is required to prove the first physical boot. UART output is the initial success criterion.

## 🌈 ARMv7 architecture work areas

The implementation is expected to require architecture-specific work in at least these areas:

- **Target and ABI:** 32-bit pointers, ARMv7-A CPU features, soft-float ABI, and compatible Rust/LLVM code generation.
- **Entry and boot:** AArch32 assembly entry, processor-mode assumptions, stack setup, and bootloader/QEMU hand-off.
- **Exceptions:** ARM exception vectors, exception modes, and register save/restore conventions.
- **Memory management:** ARMv7 short-descriptor translation tables initially, with LPAE considered only if a concrete target requirement justifies it.
- **Address-space integration:** adapt existing kernel abstractions to 32-bit address and page-table constraints.
- **Debug output:** early polling UART support for QEMU and later the H3 UART.
- **Interrupts and timers:** platform-appropriate interrupt-controller and timer drivers, introduced after first boot.
- **Context switching:** AArch32 register context and ABI-compliant stack handling.
- **Build integration:** target selection, linker script, architecture module selection, and CI/build checks.

The existing AArch64 code is a reference, not a source of drop-in 32-bit implementations. In particular, AArch64 exception levels, system registers, vector layout, translation tables, and register widths must not be copied into ARMv7 code.

## 🌈 Reuse strategy

Prefer reuse of architecture-independent kernel code and existing abstractions. Review the following before implementation:

- Architecture module dispatch and shared kernel interfaces.
- Existing FDT parsing and memory-map discovery.
- Existing serial/debug abstractions where they are not tied to AArch64 registers.
- Generic allocator, scheduler, synchronization, and process code, subject to 32-bit correctness.
- Existing linker/build conventions and target JSON specifications.

Keep ARMv7-specific mechanisms under a dedicated architecture module (for example, `src/arch/armv7/`) and use a separate linker script and target specification. Avoid broad refactors unrelated to making the kernel boot.

## 🌈 Explicitly out of scope for the first success criterion

- Porting the complete Redox OS distribution.
- Porting Relibc or building a userspace shell.
- Linux binary compatibility.
- ARMv6 / ARMhfv6 support.
- Hard-float as the initial ABI.
- FPU/NEON context switching.
- Graphics, desktop, audio, Wi-Fi, USB, and Ethernet.
- Full Orange Pi H3 peripheral support.
- SMP before stable single-core boot.

These may become follow-up projects, but they must not obscure the first measurable goal: a 32-bit ARMv7 Redox kernel image that boots in QEMU and reports success through the serial console.

## 🌈 Success definition

The initial port is considered to have achieved its first milestone only when all of the following are true:

1. The ARMv7 soft-float kernel target builds and links.
2. The resulting image is loaded by the documented QEMU setup.
3. Execution reaches the intended ARMv7 kernel entry point.
4. The kernel emits its unique boot-success message through the emulated serial console.
5. The procedure is repeatable and documented.

A successful compile, a linker output, or QEMU starting without an early crash is not sufficient evidence of a successful kernel boot.

## 🌈 References

- [Redox kernel AArch64 port outline](../ARM-AARCH64-PORT-OUTLINE.md)
- [QEMU Arm system emulator](https://www.qemu.org/docs/master/system/target-arm.html)
- [QEMU Arm `virt` machine](https://www.qemu.org/docs/master/system/arm/virt.html)
- [Arm Architecture Reference Manual for A-profile architecture](https://developer.arm.com/documentation/ddi0406/latest/)
- [U-Boot documentation](https://docs.u-boot.org/)
- [Allwinner H3 documentation and community resources](https://linux-sunxi.org/H3)
