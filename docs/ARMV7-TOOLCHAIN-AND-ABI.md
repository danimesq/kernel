# 🌈 ARMv7 Toolchain, Target, and ABI Decisions

> **Status:** initial direction selected; pinned-toolchain and project-build validation remain an M0 task.
>
> This document is the source of truth for terminology and target/ABI decisions used by the [kernel plan](ARMV7-KERNEL-PORT-PLAN.md) and [full OS roadmap](ARMV7-REDOX-OS-PORT-ROADMAP.md).

## 🌈 1. The important distinction

There are three separate layers:

1. **Instruction-set target:** the compiler knows how to generate AArch32 ARMv7-A machine code.
2. **Redox architecture port:** the kernel, memory manager, runtime, boot path, and platform code know how to use that CPU.
3. **Userspace ABI:** the compiler, Relibc, linker, executable loader, and every userspace library agree on function calling conventions, ELF details, and data layouts.

Only the first layer is already provided by Rust/LLVM. The operating-system port implements the second and third layers.

We do **not** need to create a new Rust compiler backend, LLVM architecture, or custom instruction-set implementation. We do need a new Redox kernel architecture implementation for AArch32.

## 🌈 2. Built-in Rust targets

The Rust compiler documents these bare-metal targets:

| Rust target | ABI | Intended use |
| --- | --- | --- |
| armv7a-none-eabi | Soft-float/base procedure-call ABI | Initial kernel bring-up |
| armv7a-none-eabihf | Hard-float/VFP procedure-call ABI | Later hard-float experiment and userspace build |
| thumbv7a-none-eabi | Soft-float, Thumb by default | Not the initial kernel target |
| thumbv7a-none-eabihf | Hard-float, Thumb by default | Not the initial kernel target |

The armv7a-none-eabi family targets processors executing the ARMv7-A architecture in AArch32 state. Rust's platform-support documentation lists core and alloc support for these bare-metal targets. The documented targets are Tier 2; this is compiler target support, not Redox OS support.

The first validation must use the repository's pinned nightly, not only the latest online Rust documentation. The repository currently pins nightly-2026-05-24 and includes rust-src. Confirm that the pinned compiler recognizes the target and can build core/alloc through the same build-std path used by the kernel.

### 🌈 2.1 Why not the Linux target?

A target such as armv7-unknown-linux-gnueabihf describes a Linux userspace environment and its system interface. It is not the right target for a bare-metal kernel image.

For kernel bring-up, start with the bare-metal Rust target. For Redox userspace, create or adapt a Redox-specific target specification and sysroot. Do not point a Redox build at a Linux sysroot merely because the CPU is ARMv7.

### 🌈 2.2 Built-in target or custom JSON?

The kernel Makefile currently expects project-specific target JSON files under targets/. That convention does not mean a custom target is automatically required.

Preferred order:

1. Prove the pinned compiler can compile a minimal ARMv7-A bare-metal crate.
2. Try the existing kernel build with the built-in target.
3. Compare the built-in target properties with the kernel's linker, relocation, panic, code-model, and build-std requirements.
4. Add a project-specific JSON only if the kernel genuinely needs different target properties or the Makefile cannot address the built-in target cleanly.

A custom JSON target is a configuration description consumed by an existing compiler backend. It is not a new backend and does not require a new LLVM port.

## 🌈 3. Architecture naming

Rust compiler cfg values use:

| Property | Expected value |
| --- | --- |
| target_arch | arm |
| target_pointer_width | 32 |
| target_endian | little |
| Execution state | AArch32 |
| Project architecture label | armv7 |

Use armv7 for human-facing project directory/build naming when helpful, but use target_arch = "arm" in Rust cfg gates.

Do not use target_pointer_width = "32" as a synonym for x86. ARM, x86, and other architectures can all be 32-bit. The current RMM architecture dispatch needs a concrete fix before an ARM build can be trusted.

## 🌈 4. Soft-float, softfp, and hard-float

These terms are easy to conflate.

### 🌈 4.1 Base/soft-float ABI

The Rust target ending in eabi uses the base procedure-call convention for floating-point arguments. Floating-point values passed to functions use the base convention rather than the VFP argument registers.

This does **not** mean that the CPU has no FPU, and it does **not** mean that all floating-point arithmetic must always be implemented in software. Compiler target features can permit hardware floating-point instructions even when the function-call ABI remains the base ABI.

For the first kernel milestone, choose the conservative policy:

- use armv7a-none-eabi;
- do not enable FPU/NEON code generation until the kernel has an explicit FPU policy;
- inspect generated assembly/disassembly;
- avoid relying on floating-point state before task context handling exists.

### 🌈 4.2 Hard-float ABI

The Rust target ending in eabihf uses the VFP procedure-call variant. Floating-point arguments can be passed in VFP registers. Rust's documented hard-float target assumes at least VFPv3-D16 support; additional features must be enabled only when the actual CPU supports them.

Hard-float is an ABI choice, not another CPU architecture. It does not require a different ARMv7 kernel implementation, but it does require ABI-compatible objects and runtime libraries.

### 🌈 4.3 What about softfp?

In the wider Arm toolchain ecosystem, softfp often describes using hardware floating-point instructions while retaining the base calling convention. Do not invent a third Rust target name or treat softfp as equivalent to eabihf.

The initial Rust target choice is the documented eabi target. Exact feature flags and ELF attributes must be verified from the selected compiler and produced artifacts.

### 🌈 4.4 FPU state is a kernel scheduling concern

Even a soft-float ABI can use hardware FP instructions if code generation is configured to do so. Once user processes may execute VFP/NEON instructions, the kernel must preserve that architectural state across interrupts, context switches, signals, and process migration.

Before enabling that behavior, choose eager or lazy save/restore and test it. A hard-float executable that runs once is not evidence that preemptive hard-float scheduling works.

## 🌈 5. Kernel ABI and userspace ABI are related, but not identical

The kernel's own build ABI, its syscall entry convention, and the userspace C/Rust ABI are distinct boundaries.

A syscall is an architecture-defined exception transition with a register contract. It is not an ordinary C function call from userspace into the kernel. Redox must document its syscall number, argument, return, error, and clobbered-register convention for AArch32 rather than copying Linux's ARM syscall ABI by assumption.

A kernel built with the base ABI can, in principle, service a hard-float userspace process if the kernel/userspace boundary is entirely defined using integer registers and fixed data layouts. However:

- userland objects linked into one process must follow a compatible ABI;
- Relibc, crt objects, compiler runtime, dynamic linker, and all linked libraries must agree;
- kernel interfaces that expose floating-point state must define their layout and semantics;
- any in-process plugin or FFI boundary must use a compatible ABI.

For the first complete OS, the lowest-risk approach is to build a coherent soft-float userspace. Add a separate hard-float userspace configuration after the soft-float system boots. The kernel may remain soft-float if its own internal/runtime requirements allow it, but this must be validated rather than assumed.

## 🌈 6. Cortex-A7 feature policy

The Arm Cortex-A7 product specification lists ARMv7-A, Thumb-2, NEON, VFPv4 floating point, hardware virtualization, and LPAE among its capabilities. The specific Allwinner H3 integration and boot state still need to be checked against the board documentation and DTB.

Initial policy:

| Feature | Policy |
| --- | --- |
| AArch32 ARM state | Use for initial kernel entry |
| Thumb-2 | Support in userland where toolchain and runtime need it; preserve Thumb state in saved PC/status |
| VFP | Do not use until enabled and context-managed |
| NEON | Do not use until enabled and context-managed |
| LPAE | Evaluate first for the MMU/RMM design; verify on QEMU and H3 |
| Hardware virtualization | Not required for the initial Redox port |
| SMP | Disabled until single-core runtime is stable |

Do not set CPU features only to make compilation pass. A target-feature setting is a promise to the compiler that the processor and operating environment satisfy the feature contract.

## 🌈 7. Target naming proposal for the Redox build system

The kernel repository currently uses custom names such as aarch64-unknown-kernel.json and x86_64-unknown-kernel.json. The broader Redox build system uses target names such as aarch64-unknown-redox and x86_64-unknown-redox.

Proposed project-facing family:

| Variant | Proposed purpose |
| --- | --- |
| armv7-unknown-kernel | Kernel build identity for the base ABI |
| armv7-unknown-redox | Redox userspace base-ABI target |
| armv7-unknown-redox-eabihf | Separate hard-float userspace target |

These names are **proposals**, not already valid compiler targets. The implementation must determine the correct target-spec format and the target triple/LLVM target fields. Keep the Rust compiler's target_arch value (arm) separate from the project label (armv7).

If a better naming convention matches Redox's current build conventions, use it consistently across kernel, Relibc, cookbook, redoxer, and CI.

## 🌈 8. Artifact validation

For each target variant, record:

- Rust compiler version and target specification;
- compiler target features and CPU selection;
- ELF class, endianness, machine, and ABI attributes;
- whether the ELF marks the VFP argument convention;
- whether objects are using compatible ARM architecture attributes;
- undefined symbols and compiler-builtins dependencies;
- generated ARM/Thumb instructions;
- linker and runtime library versions.

Use readelf or LLVM equivalents to inspect ELF headers, program headers, sections, attributes, relocations, and symbols. A successful link does not prove that all linked objects use the same ABI.

Do not mix hard-float and base-ABI objects in a single userspace process unless an explicit, supported interoperability boundary exists.

## 🌈 9. References

- [Rust ARMv7-A bare-metal target documentation](https://doc.rust-lang.org/nightly/rustc/platform-support/armv7a-none-eabi.html)
- [Rust generic Arm bare-metal target documentation](https://doc.rust-lang.org/rustc/platform-support/arm-none-eabi.html)
- [Rust platform support index](https://doc.rust-lang.org/rustc/platform-support.html)
- [Arm ABI documentation](https://github.com/ARM-software/abi-aa)
- [Arm Cortex-A7 product information](https://www.arm.com/products/silicon-ip-cpu/cortex-a/cortex-a7)
- [Arm Architecture Reference Manual, Armv7-A and Armv7-R](https://developer.arm.com/documentation/ddi0406/latest/)
