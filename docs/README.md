# 🌈 ARMv7 Port Documentation

This directory contains the engineering plan for bringing Redox OS to 32-bit ARMv7-A, with QEMU Cortex-A7 as the virtual development target and Orange Pi One / Allwinner H3 as the first physical board.

## 🌈 Documents

| Document | Scope |
| --- | --- |
| [M0: Repository and toolchain audit](ARMV7-M0-REPOSITORY-TOOLCHAIN-AUDIT.md) | Pinned nightly validation, built-in ARMv7-A target, compiler ABI, repository integration points, and verified blockers |
| [M1: Target and architecture integration](ARMV7-M1-ARCHITECTURE-INTEGRATION.md) | Makefile target mapping, linker layout, provisional AArch32 entry contract, and the RMM/context compile blockers |
| [Kernel implementation plan](ARMV7-KERNEL-PORT-PLAN.md) | Kernel architecture, target integration, boot contract, MMU, exceptions, interrupts, scheduler, QEMU, H3, testing, and kernel milestones |
| [Toolchain and ABI decisions](ARMV7-TOOLCHAIN-AND-ABI.md) | Rust targets, ARM compiler backend, 32-bit target naming, soft-float versus hard-float, VFP state, and ELF validation |
| [FDT dependency policy](FDT-DEPENDENCY.md) | Why the `fdt` crate is pinned to an exact Git revision, the ARMv7 inherited `interrupt-parent` compatibility path, and criteria for a safe future update |
| [FDT interrupt parsing security review](FDT-INTERRUPT-PARSING-SECURITY-REVIEW.md) | Defensive review of the interrupt-parent workaround, panic-mode parsing risk, malformed-DTB test gaps, and hardening requirements |
| [DMA cache-coherency contract](ARMV7-DMA-COHERENCY.md) | ARMv7 cacheable-alias maintenance, non-cacheable DMA ownership rules, and single-core/SMP validation boundary |
| [RedoxFS 0.9+ kernel integration plan](REDOXFS-0.9-KERNEL-INTEGRATION-PLAN.md) | Kernel/syscall/storage/scheme compatibility required by RedoxFS 0.9+, without embedding the filesystem library in the kernel |
| [Security hardening mindset](SECURITY-HARDENING-MINDSET.md) | Kernel threat model, security invariants, architecture-specific attack surfaces, review checklist, and evidence discipline |
| [Full Redox OS roadmap](ARMV7-REDOX-OS-PORT-ROADMAP.md) | End-to-end OS port across kernel, Relibc, bootloader, build system, cookbook, initfs, packages, drivers, and console/desktop milestones |
| [H3 / Orange Pi PC hardware inventory](ARMV7-H3-ORANGEPI-PC-HARDWARE-INVENTORY.md) | Pinned U-Boot H3 bindings, QEMU memory map, UART/CCU/PIO/GIC/timers/MMC/EMAC/USB/TWI resources, Redox implementation status, and staged bring-up gates |
| [FD transfer and partial-failure audit](FD-TRANSFER-PARTIAL-FAILURE-AUDIT.md) | Continuation checkpoint for Proc lifecycle failpoints, transferred-FD cleanup, scheme rejection paths, and regression-test requirements |
| [Proc exec-handle lifecycle audit](PROC-EXEC-HANDLE-LIFECYCLE-AUDIT.md) | Lock and Arc ownership map for `current-addrspace-exec`, publication/rollback race hypothesis, deterministic concurrency regression plan, and legacy `current-addrspace` / fork compatibility invariants |

The repository's original [AArch64 port outline](../ARM-AARCH64-PORT-OUTLINE.md) remains a useful architecture-port reference. ARMv7-A is a distinct AArch32 implementation and must not reuse AArch64 register, exception, or page-table code without an explicit compatibility layer.

## 🌈 Recommended reading order

1. Start with the [M0 repository and toolchain audit](ARMV7-M0-REPOSITORY-TOOLCHAIN-AUDIT.md) to see the pinned compiler probe and current blockers.
2. Read the [M1 target and architecture integration note](ARMV7-M1-ARCHITECTURE-INTEGRATION.md) for the current build wiring and the concrete RMM/context blockers.
3. Read the toolchain/ABI document to understand what Rust already provides and what the OS still needs to implement.
4. Follow the kernel plan for the first QEMU boot and subsequent kernel runtime.
5. Follow the full OS roadmap for Relibc, userspace, package/build integration, and Orange Pi One system support.

## 🌈 Scope and status

These files describe the engineering plan and implementation evidence at each milestone. They do not claim that ARMv7 support has been implemented or tested. Update the milestone checklists only when the corresponding build or runtime evidence exists.

The initial target is a headless serial-console system. Graphics, Wi-Fi, audio, accelerated video, and other peripherals are later projects, not prerequisites for the first usable Redox ARMv7 system.
