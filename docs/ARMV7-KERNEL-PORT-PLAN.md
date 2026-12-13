# 🌈 ARMv7-A Redox Kernel Port Plan

> **Status:** implementation in progress. The AArch32 architecture backend builds as an ARM ELF, and the real kernel now reaches `startup::kmain`, scheduler entry, User mode and a real first `SVC SYS_WRITE` on single-core QEMU `virt`. This verifies the first userspace execution path, not a complete Redox userspace/runtime or an Allwinner H3 port.
>
> **Verified evidence (2026-12-13):** kernel HEAD `53a38f2948e8b1d833a2e00e3909a196a3e563fa` passed the [AArch32 build/ELF workflow 49125778435](https://github.com/danimesq/kernel/actions/runs/49125778435) and [toolchain audit 49125778439](https://github.com/danimesq/kernel/actions/runs/49125778439). The paired production handoff, official initfs builder and RedoxFS 0.8 path passed [bootloader CI run 49122407406, attempt 3](https://github.com/danimesq/bootloader/actions/runs/49122407406); serial evidence includes `ARMV7: USERSPACE ENTRY SVC WRITE PASSED`. This remains QEMU `virt` evidence.
>
> **H3 development track (2026-12-13):** the paired bootloader branch now contains an [Orange Pi PC / Allwinner H3 QEMU plan](https://github.com/danimesq/bootloader/blob/armv7-kernel-handoff-abi/docs/ARMV7-ORANGEPI-PC-QEMU.md), an SD-image builder and a dedicated CI workflow. [Bootloader CI run 49128287185](https://github.com/danimesq/bootloader/actions/runs/49128287185) passed: the emulated Allwinner BootROM loaded U-Boot SPL from the SD image, U-Boot identified the Orange Pi PC/H3, loaded the real kernel ELF and initfs from FAT32, and read the raw RedoxFS partition at LBA 139264. The SD image and serial log were uploaded as [CI artifacts](https://github.com/danimesq/bootloader/actions/runs/49128287185/artifacts/16681759627). This is an SD transport/firmware test only: it does **not** yet boot the Redox kernel on H3 and does **not** prove a native Redox sunxi-mmc driver. The Orange Pi One remains a later physical validation target.
>
> **Scope:** the Redox kernel in this repository, from a 32-bit ARMv7-A linkable image through a repeatable QEMU boot, kernel runtime, and Orange Pi One bring-up.
>
> **Companion documents:** [toolchain and ABI decisions](ARMV7-TOOLCHAIN-AND-ABI.md), [full Redox OS roadmap](ARMV7-REDOX-OS-PORT-ROADMAP.md), and the [documentation index](README.md).

## 🌈 1. Purpose

This document is the implementation roadmap for adding **ARMv7-A in AArch32 state** to the Redox kernel.

The development sequence is intentionally kernel-first:

1. Prove the Rust/LLVM target and project build path.
2. Produce a valid 32-bit kernel ELF.
3. Enter the kernel in QEMU and print a serial success message.
4. Establish memory management, exceptions, interrupts, timers, and context switching.
5. Run the kernel on the physical Orange Pi One / Allwinner H3.
6. Only then integrate the kernel with a complete ARMv7 Redox system.

A successful compile, a linked ELF, or QEMU opening a window is not a boot milestone. The first boot milestone requires execution at the intended kernel entry point and a visible, repeatable serial message.

## 🌈 2. Project decisions

| Topic | Current decision |
| --- | --- |
| ISA | ARMv7-A |
| Execution state | AArch32, initially ARM instruction state |
| Endianness | Little-endian |
| Pointer width | 32 bits |
| Initial kernel ABI | EABI soft-float, Rust target armv7a-none-eabi |
| First virtual platform | QEMU virt |
| First QEMU CPU | Cortex-A7, to match the physical CPU family |
| First boot output | QEMU serial console |
| Physical target | Orange Pi One |
| SoC / CPU | Allwinner H3 / quad-core Cortex-A7 |
| Physical boot chain | Board firmware and U-Boot |
| Memory description | FDT/DTB, validated before use |
| First physical success criterion | Reach the kernel and print the same serial marker |
| Initial CPU topology | One CPU; SMP comes later |
| Userspace | Deferred until kernel runtime milestones are stable |
| ARMv6 | Out of scope |
| Hard-float | A later ABI build, not a separate ISA port |

The target is ARMv7-A, not ARM Linux, ARMv6, Thumb-only Cortex-M, or AArch64. The Rust target and ABI details are specified in [ARMV7-TOOLCHAIN-AND-ABI.md](ARMV7-TOOLCHAIN-AND-ABI.md).

### 🌈 2.1 Why Cortex-A7 in QEMU

QEMU's virt machine supports 32-bit Cortex-A7 guests as well as Cortex-A15 guests. Cortex-A7 is the better default because it is the CPU family of the intended H3 board. This reduces the chance that early kernel code accidentally depends on a feature only exposed by the initial A15 configuration.

The QEMU machine and CPU model are separate choices:

- virt supplies a generic virtual board, including a PL011 UART, interrupt-controller options, and a generated device tree.
- cortex-a7 selects the emulated CPU model.
- Neither one emulates the Allwinner H3 peripheral map.

A second QEMU run on Cortex-A15 may be useful as a compatibility check, but it must not replace the Cortex-A7 baseline.

## 🌈 3. What exists today in this repository

This is a source-tree reconnaissance, not a claim that ARMv7 support already exists.

| Area | Current state | ARMv7 implication |
| --- | --- | --- |
| src/arch/mod.rs | Dispatch for AArch64, x86, x86_64, and RISC-V 64 | Add an explicit target_arch = arm path and exports |
| src/arch/aarch64 | Existing 64-bit ARM implementation | Useful design reference, not reusable AArch32 code |
| rmm/src/arch/mod.rs | Some architecture modules are selected by pointer width | The current 32-bit x86 gate must not select x86 for ARM |
| rmm/src/arch/aarch64.rs | AArch64 page-table and CPU-register implementation | ARMv7 needs its own page-table and control-register implementation |
| build.rs | Enables DTB cfg for AArch64 and RISC-V 64 | Add ARM to the DTB build path if it receives FDT |
| Makefile | Derives project ARCH, target-spec path, linker script, and GNU tool prefix from target naming | ARM Rust naming and project naming need an explicit mapping |
| targets | Custom kernel targets exist for AArch64, i586, RISC-V 64, and x86_64 | Evaluate built-in Rust ARM first; add a project spec only if required |
| linkers | No ARMv7 linker script | Add a dedicated 32-bit ARM linker script |
| src/context/arch | Context implementations are architecture-specific | Add and validate AArch32 register frames and switch code |
| FDT dependency and src/dtb | FDT support is already part of the kernel | Reuse parser code where it is architecture-independent |
| config.toml.example | Architecture-specific feature settings | Add ARMv7 feature policy without changing other defaults |

Two integration hazards deserve special attention:

1. **Pointer width is not architecture identity.** In rmm/src/arch/mod.rs, the 32-bit condition currently selects the x86 page-table module. ARM is also 32-bit, so dispatch must be redesigned around target_arch, not merely target_pointer_width.
2. **Rust names the architecture arm.** The project may call the port armv7, but compiler cfg checks use target_arch = "arm". The Makefile and config layout must not assume the first component of a Rust target triple equals the compiler's target_arch.

## 🌈 4. Architecture scope

This port is not just a new folder named armv7. It is a complete implementation of the architecture contracts used by the kernel and memory manager.

### 🌈 4.1 Rust/LLVM target versus Redox kernel architecture

The Rust compiler already has an ARM backend and built-in bare-metal ARMv7-A targets. We do **not** need to create an LLVM backend or teach Rust a new instruction set.

We do need to implement the Redox kernel's AArch32-specific mechanisms:

- startup and exception-entry assembly;
- CPU mode, status-register, and banked-register handling;
- virtual-memory and page-table operations;
- interrupt controller and timer support;
- context switching and syscall entry;
- CPU discovery and optional SMP startup;
- debug output and platform hand-off.

The Rust compiler target answers how to generate ARMv7 machine code. The kernel architecture answers how this operating system enters, controls, and safely schedules an ARMv7 CPU.

### 🌈 4.2 Proposed source layout

The expected architecture boundary is src/arch/armv7/. Exact filenames should follow existing conventions after implementation reconnaissance.

| Area | Responsibility |
| --- | --- |
| consts.rs | Virtual-address layout, page constants, CPU limits, architecture constants |
| debug.rs | Early and regular serial/debug output |
| device/ | CPU and platform-specific initialization |
| interrupt.rs | IRQ/FIQ masking, enabling, dispatch |
| ipi.rs | Inter-processor interrupts when SMP is introduced |
| misc.rs | CPU identification, barriers, cache/TLB helpers, initialization |
| paging.rs | MMU enablement and page-table initialization |
| start.rs | Entry stub, early state, transition into common Rust startup |
| stop.rs | CPU halt and power-state primitives |
| time.rs | Architected or platform timer interface |
| vectors/ | Exception vector table and exception-entry glue |
| context assembly | Register save/restore and context switching |

The implementation may choose a different internal decomposition. Architectural interfaces and testable behaviors matter more than copying these filenames exactly.

### 🌈 4.3 Register state and ABI

AArch32 has a different programmer-visible register set and exception model from AArch64. Do not translate AArch64 code mechanically by replacing x-registers with r-registers.

The port must define and test:

- general-purpose register save/restore;
- banked SP/LR and exception-mode behavior;
- CPSR/SPSR preservation;
- exception return semantics;
- ARM/Thumb state preservation, even if the first kernel is ARM-state only;
- stack alignment required by the selected procedure-call standard;
- syscall argument and return registers;
- user/kernel transition state;
- fault recovery for user-memory access;
- signal, ptrace, and process register snapshots.

One authoritative AArch32 register-frame definition should be shared by exception entry, context switching, ptrace, signal delivery, and userspace runtime code where appropriate. Duplicated layouts are a long-term ABI bug.

### 🌈 4.4 Memory-management design gate

The memory manager is likely to be one of the largest porting tasks.

Evaluate **ARMv7 LPAE first** because the Cortex-A7 family supports Large Physical Address Extensions and LPAE uses 4 KiB granules with 64-bit descriptors. This may fit the existing generic RMM abstractions better than the classic short-descriptor format.

This is a candidate, not an assumption that the current RMM can already use LPAE. Before committing, prove:

- the QEMU Cortex-A7 CPU exposes the required feature;
- the H3 implementation supports the selected mode;
- the translation regime and address widths are valid;
- the number and shape of translation-table levels fit the RMM mapper;
- TTBR0/TTBR1 split and the kernel/user virtual-address policy work with 32-bit pointers;
- descriptor attributes correctly represent user/kernel, read/write, executable, device, cacheable, and global mappings;
- TLB invalidation, barriers, and table-walk cache behavior are correct.

If generic RMM cannot represent the LPAE layout cleanly, decide whether to extend RMM or use a separate architecture-specific mapper. Do not force ARMv7 into AArch64's table code because both can use 64-bit descriptors.

Classic ARMv7 short-descriptor translation is the fallback design to investigate if LPAE is unavailable or unsuitable. It has materially different table geometry and descriptor semantics.

### 🌈 4.5 32-bit kernel-wide audit

An architecture folder alone will not make the kernel compile or behave correctly on 32-bit.

Audit architecture-independent code for:

- assumptions that usize or pointers are 64-bit;
- pointer-to-integer conversions and truncation;
- high-half virtual-address conventions;
- signed-address tests, including VirtualAddress::kind();
- shifts that become invalid at 32 bits;
- alignment and page-size assumptions;
- 64-bit atomics and lock-free assumptions;
- integer overflow in physical-memory sizing and allocator metadata;
- structure layouts crossing syscall or userspace boundaries;
- ELF class, program headers, relocations, and symbol handling;
- per-CPU data and stack-size assumptions;
- debug formatting that assumes 64-bit addresses.

Record the audit results in issues or follow-up commits. Fix real blockers and avoid unrelated cleanup.

## 🌈 5. Boot contract

The first boot must establish an explicit contract between QEMU/firmware and the kernel.

### 🌈 5.1 Required entry invariants

Before entering Rust, low-level entry code must establish or validate:

- execution is in AArch32 state;
- the CPU is in a privileged mode selected by the boot contract;
- IRQ and FIQ state is known and documented;
- MMU/cache state is known and documented;
- the stack pointer is valid and correctly aligned;
- the kernel image and entry address are executable;
- BSS is zeroed before Rust relies on zero-initialized statics;
- initialized data is available at its linked address;
- the FDT pointer is validated before dereference;
- generated code does not use uninitialized FPU/NEON state.

Do not assume QEMU, U-Boot, or a future bootloader hands off the same CPU state. Document each supported contract and keep transition code explicit.

### 🌈 5.2 FDT hand-off

The first platform interface should accept an FDT pointer from the boot environment and validate its header, total size, alignment, and memory bounds before parsing.

Use the device tree to discover memory, reserved regions, chosen console, interrupt controller, timer, and devices. Early boot may need a minimal pre-MMU mapping to read the FDT safely.

The FDT is platform input, not trusted kernel code. Validate every address/size pair before creating mappings or touching MMIO.

### 🌈 5.3 QEMU loading strategy

Do not assume the Linux -kernel boot protocol is automatically the right protocol for a Redox kernel ELF.

At M1/M2, test and document a deterministic loading path. Evaluate QEMU's generic loader for ELF/raw images and a small boot stub. Record the chosen load address, entry point, FDT location, UART, and QEMU version.

Only add the final command to a checked-in script or test target after it has been run successfully.

## 🌈 6. Platform plan

### 🌈 6.1 QEMU virt

| Component | First implementation |
| --- | --- |
| CPU | Cortex-A7 |
| Serial | PL011 UART, polling mode first |
| Device discovery | QEMU-generated FDT |
| Interrupt controller | GICv2-compatible configuration if selected by the machine |
| Timer | Select a timer exposed by the selected CPU/platform and described by FDT |
| RAM | Small fixed size for reproducibility |
| Storage/network | Not required for first kernel boot |

The UART should use the smallest possible code path and no interrupts. First boot must not depend on the scheduler, heap, filesystem, or device-driver framework.

### 🌈 6.2 Allwinner H3: QEMU Orange Pi PC first, Orange Pi One later

Use QEMU's `orangepi-pc` machine as the first H3-family development environment. Its BootROM/SPL/U-Boot SD-image path is CI-verified. It models an Allwinner H3 board and is distinct from generic QEMU `virt`. It is named Orange Pi PC, not Orange Pi One. QEMU does not synthesize the guest FDT for this Redox handoff path; the current CI captures the control FDT compiled by U-Boot's `orangepi_pc_defconfig`. That control FDT is useful for H3 discovery, but is not yet evidence of the final runtime FDT after U-Boot fixups or the blob passed to Redox.

QEMU documents an Allwinner BootROM path which loads a bootloader from an SD image passed with `-sd`. The H3 model includes Cortex-A7 SMP, GIC, timer, UART, SD/MMC, EMAC, USB 2.0, clock-control and TWI/I²C devices. Its model does not provide HDMI/GPU display output or audio. See the paired bootloader's [Orange Pi PC QEMU plan](https://github.com/danimesq/bootloader/blob/armv7-kernel-handoff-abi/docs/ARMV7-ORANGEPI-PC-QEMU.md).

The first CI gate is intentionally below the kernel-driver boundary:

1. build U-Boot SPL for `orangepi_pc_defconfig`;
2. place the integrated U-Boot image at the Allwinner BootROM SD offset;
3. generate a FAT32 boot partition containing the real ARMv7 kernel ELF and initfs;
4. add a raw RedoxFS partition to the same SD image;
5. boot QEMU's Allwinner BootROM and make U-Boot read the kernel, initfs and RedoxFS sectors.

That proves the emulated BootROM/U-Boot/SD-media path only. It does not prove that Redox has a native H3 MMC controller driver, that the Redox kernel boots on `orangepi-pc`, or that the two Orange Pi board layouts are interchangeable.

The H3 kernel platform must then be brought up in QEMU before physical-board testing. Expected platform work includes:

- a board/SoC-specific FDT path with validated RAM and reserved regions; first inspect the U-Boot control FDT, then capture the runtime tree at the eventual handoff;
- H3 UART0 discovery (`snps,dw-apb-uart`, `0x01c28000`, 32-bit registers with a 4-byte stride) and a safe console path;
- H3 CCU clock/reset and PIO pinctrl services. The kernel currently preserves U-Boot's configured H3 UART because the generic 16550 initializer programs divisor 1 for a legacy 1.8432 MHz input; do not re-enable that initializer until the effective CCU UART clock is decoded and the divisor is calculated;
- GICv2 CPU interface/distributor validation and the ARM architected `arm,armv7-timer` path. The current generic-timer code selects interrupt index 1 (the non-secure physical timer PPI); the SoC also has an optional Allwinner PIT at `0x01c20c00` (24 MHz oscillator, SPIs 18/19);
- a native sunxi-mmc host driver as a userspace daemon in `danimesq/base/drivers/storage/sunxi-mmc/`, not in the kernel or the archived standalone drivers repository; begin with PIO command/data transfers, response/error handling, bounded timeouts, block addressing and capacity;
- a Redox block-device adapter and read-only RedoxFS validation before writes or root mounting;
- EMAC and USB host support after console and storage are stable.

Linux/U-Boot H3 device-tree sources and Allwinner technical documentation are useful references, but Linux driver code must not be copied without checking its assumptions and license. For Orange Pi PC, the selected DTS routes UART0 to PA4/PA5 and the console alias uses `serial0:115200n8`; confirm the final runtime FDT and U-Boot clock/pinmux state before enabling or reconfiguring the UART. Do not assume every Orange Pi board revision exposes the same connector configuration.

### 🌈 6.3 Board hand-off requirements

Before physical boot:

- confirm the exact Orange Pi One revision and working boot medium;
- preserve a recoverable SD-card image;
- verify the existing U-Boot prompt and serial console;
- obtain the correct DTB for this board;
- record U-Boot version and environment;
- identify the actual kernel load address and available RAM;
- avoid overlaps between kernel, DTB, initramfs, firmware, and reserved memory;
- document CPU mode, MMU/cache state, and register hand-off;
- add a serial recovery path before changing boot defaults.

A failed kernel experiment must not leave the board in an unrecoverable state.

## 🌈 7. Implementation milestones

Milestones are ordered by dependencies. Some audit and documentation work can happen in parallel, but later runtime work must not be treated as complete before prerequisites pass.

### 🌈 M0 — Repository and toolchain audit

- [ ] Confirm the pinned nightly can build built-in armv7a-none-eabi with core and alloc.
- [ ] Check rustc --print target-list and the effective target specification.
- [ ] Inspect CPU features available to the pinned compiler.
- [ ] Determine whether the custom kernel-target convention can use the built-in target directly.
- [ ] Record whether a project-specific target JSON is actually needed.
- [ ] Map every architecture dispatch point in kernel and RMM.
- [ ] Audit pointer-width and address-space assumptions.
- [ ] Identify architecture assembly embedded in shared code.
- [ ] Define the initial boot contract and debug output path.

**Exit criteria:** reviewed implementation map, validated toolchain proposal, and explicit compile-blocker list.

### 🌈 M1 — Target wiring and linkable ELF

- [ ] Add ARMv7 project target naming without changing existing targets.
- [ ] Add or select the linker script.
- [ ] Add the ARM architecture module skeleton.
- [ ] Add the RMM ARM architecture boundary and fix target dispatch.
- [ ] Update Makefile target parsing and object-copy tool selection.
- [ ] Add ARM-specific configuration defaults.
- [ ] Compile far enough to expose genuine architecture blockers.
- [ ] Link a 32-bit ARM ELF and inspect its ELF class, machine, entry, sections, symbols, and relocations.

**Exit criteria:** reproducible build produces a valid AArch32 ELF. This is a compile/link milestone, not a boot milestone.

### 🌈 M2 — First QEMU boot

- [ ] Implement the minimal AArch32 entry stub.
- [ ] Establish a valid stack and clear BSS.
- [ ] Preserve and validate the FDT hand-off.
- [ ] Initialize QEMU PL011 UART in polling mode.
- [ ] Print Redox ARMv7 kernel: booted.
- [ ] Halt safely after the marker.
- [ ] Record exact QEMU version, machine, CPU, loader method, and command.
- [ ] Repeat from a clean build.

**Exit criteria:** the expected message appears on serial from the intended kernel entry point on repeated runs.

### 🌈 M3 — Exception vectors and fault diagnostics

- [ ] Define exception vector table and vector base.
- [ ] Implement a minimal exception-entry frame.
- [ ] Capture CPSR/SPSR, fault address/status, LR, and general-purpose registers.
- [ ] Add diagnostics for undefined instruction, prefetch abort, data abort, SVC, IRQ, and FIQ.
- [ ] Validate exception return and ARM/Thumb state handling.
- [ ] Make a deliberate panic/fault produce useful serial output.

**Exit criteria:** controlled exception tests produce correct diagnostics without corrupting saved context.

### 🌈 M4 — MMU and memory manager

- [ ] Select LPAE or short-descriptor format based on M0/M3 evidence.
- [ ] Implement translation-table creation and activation.
- [ ] Define physical/virtual address regions and kernel/user split.
- [ ] Implement mapping attributes and permission checks.
- [ ] Implement TLB invalidation and required barriers.
- [ ] Reserve kernel image, FDT, initramfs, firmware, and MMIO ranges.
- [ ] Connect ARM to RMM or document why a separate mapper is required.
- [ ] Test map, unmap, remap, permission faults, and address-space transitions.

**Exit criteria:** kernel runs with its intended MMU configuration and memory-manager tests pass.

### 🌈 M5 — Allocators and common kernel initialization

- [ ] Parse and validate available RAM from FDT.
- [ ] Exclude reserved ranges and loaded image.
- [ ] Initialize frame allocator without overflowing 32-bit metadata.
- [ ] Initialize kernel heap.
- [ ] Initialize per-CPU data for CPU 0.
- [ ] Verify zeroed/initialized sections and static data.
- [ ] Exercise common synchronization and atomic primitives.

**Exit criteria:** common initialization can allocate and free memory reliably under QEMU.

### 🌈 M6 — Interrupts and time

- [ ] Implement selected QEMU interrupt-controller path.
- [ ] Add interrupt registration, dispatch, masking, and acknowledgement.
- [ ] Implement selected timer and monotonic time source.
- [ ] Connect timer interrupts to existing kernel time abstractions.
- [ ] Validate interrupt nesting and exception-frame integrity.
- [ ] Add H3 GIC-400 and timer differences as platform-specific code.

**Exit criteria:** periodic timer interrupt fires reliably and drives kernel timekeeping under QEMU.

### 🌈 M7 — Execution contexts and processes

- [ ] Implement AArch32 kernel and user context layouts.
- [ ] Implement stack creation and context switching.
- [ ] Implement task entry/exit and return-to-user paths.
- [ ] Implement user-memory copy routines with fault recovery.
- [ ] Implement SVC-based syscall entry with a documented Redox-specific register convention.
- [ ] Integrate signal and ptrace register snapshots.
- [ ] Test preemption and switching between at least two kernel tasks.

**Exit criteria:** multiple kernel tasks run and switch without register, stack, or address-space corruption.

### 🌈 M8 — Core kernel runtime

- [ ] Connect existing scheduler and process abstractions.
- [ ] Validate process creation, teardown, and address-space lifecycle.
- [ ] Validate syscalls needed by the first userspace process.
- [ ] Validate IPC and scheme interactions.
- [ ] Verify ELF32 executable loading and required relocations.
- [ ] Run kernel tests and stress tests on QEMU.

**Exit criteria:** kernel can support the minimal userspace boot path in the full OS roadmap.

### 🌈 M9 — Orange Pi One first boot

- [ ] Boot board firmware and U-Boot reliably.
- [ ] Load ARMv7 kernel and H3 DTB into non-overlapping RAM.
- [ ] Confirm actual boot register and CPU state.
- [ ] Initialize correct early UART from the DTB.
- [ ] Print the same boot marker used by QEMU.
- [ ] Validate RAM reservations and MMIO mappings.
- [ ] Record board commands and recovery steps.

**Exit criteria:** repeatable physical boot to kernel marker, without requiring storage or userspace.

### 🌈 M10 — H3 runtime and SMP

- [ ] Implement H3-specific interrupt, timer, clock, and reset requirements.
- [ ] Bring up SD/MMC after memory and interrupt paths are stable.
- [ ] Identify secondary-core release mechanism from firmware/platform contract.
- [ ] Implement secondary-core startup and per-CPU initialization.
- [ ] Validate cache coherency, barriers, TLB shootdown, and IPI handling.
- [ ] Enable SMP only after single-core tests pass.
- [ ] Exercise four-core scheduling and synchronization.

**Exit criteria:** stable H3 runtime with verified multicore behavior. A four-core CPU does not imply SMP support.

### 🌈 M11 — Floating-point state and hard-float validation

- [ ] Keep first kernel/userspace baseline on soft-float until ABI and context rules are tested.
- [ ] Decide whether kernel itself needs VFP/NEON code generation.
- [ ] Implement eager or lazy VFP state save/restore before tasks use FPU concurrently.
- [ ] Verify H3 VFP/NEON feature set and control-register configuration.
- [ ] Build a separate armv7a-none-eabihf userspace/toolchain configuration.
- [ ] Verify ELF attributes and cross-object ABI compatibility.
- [ ] Run floating-point context-switch and signal tests.

**Exit criteria:** hard-float processes can be scheduled, interrupted, signalled, and resumed without FP-state corruption. Soft-float must continue to work.

## 🌈 8. Build-system integration checklist

The target must be integrated through the repository's real build path, not maintained as a one-off rustc command.

| File / area | Planned work |
| --- | --- |
| targets/ | Reuse built-in Rust ARMv7-A target initially; add custom kernel JSON only if required |
| linkers/ | Add armv7.ld with explicit entry, load address, section boundaries, and alignment |
| Makefile | Map project armv7 to Rust target_arch = arm, target spec, linker script, and valid objcopy |
| build.rs | Enable DTB cfg for ARM; leave unrelated architecture branches unchanged |
| src/arch/mod.rs | Add ARM module dispatch |
| rmm/src/arch/mod.rs | Select ARM by architecture, not pointer width alone |
| rmm/src/arch/ | Add ARMv7 page-table register and invalidation implementation |
| config.toml.example | Define safe ARM feature defaults |
| CI | Add compile/link checks first; QEMU boot smoke test when stable |

Keep new target support isolated. Do not rewrite existing x86, AArch64, or RISC-V paths to make the first ARM build convenient.

## 🌈 9. Testing and evidence

### 🌈 9.1 Build validation

For each target/ABI variant:

- build with the repository's pinned nightly;
- use the same build-std path as the kernel;
- inspect the ELF with readelf/LLVM tools;
- verify 32-bit little-endian ARM machine type and expected EABI attributes;
- verify entry symbol and loadable segments;
- inspect disassembly for unsupported instructions;
- check undefined symbols and compiler-builtins requirements.

### 🌈 9.2 Runtime validation

| Test | What it proves |
| --- | --- |
| Serial boot marker | Entry code, stack, image layout, UART |
| BSS/data test | Linker boundaries and early initialization |
| Undefined instruction | Vector routing and saved context |
| Memory abort | MMU permissions and abort diagnostics |
| Allocate/free stress | Frame and heap allocator correctness |
| Map/unmap test | Page-table format and TLB invalidation |
| Timer tick | Interrupt controller, timer, timekeeping |
| Two-task switch | Context switching and scheduler integration |
| User syscall smoke test | SVC path and userspace ABI |
| ELF32 launch | Executable loader and relocation support |
| FP task switch | VFP context preservation |
| Four-core stress | SMP, IPI, cache coherency, synchronization |

Every test needs a reproducible command, expected output, and failure signature. Label tests that were only run manually.

### 🌈 9.3 CI strategy

Add CI in layers:

1. host-side tests that do not require ARM execution;
2. ARM target compile checks;
3. ARM ELF link and metadata checks;
4. QEMU serial boot smoke test;
5. QEMU runtime tests as they become deterministic;
6. physical Orange Pi tests documented as manual until hardware is available to CI.

Do not make physical-board success a required CI job unless a reliable board runner exists.

## 🌈 10. Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| Rust target works but project build convention cannot address it | Validate built-in target and custom-target wrapper in M0 |
| 32-bit ARM accidentally selects x86 RMM code | Replace pointer-width architecture dispatch with explicit architecture cfgs |
| Shared code assumes 64-bit pointers | Audit and fix concrete 32-bit blockers |
| Page-table model does not match RMM | Evaluate LPAE early and keep short-descriptor fallback explicit |
| QEMU protocol is mistaken for Linux protocol | Define and test the Redox boot hand-off |
| FDT/reserved memory overlaps the kernel | Validate every FDT range and linker/load address |
| Unsupported FPU instructions appear in soft-float build | Inspect target features and disassembly |
| AArch64 assembly is copied into AArch32 | Keep ARMv7 assembly independent and document register contracts |
| Syscall ABI drifts between kernel and relibc | Define register convention once and test both sides |
| H3 requires undocumented clocks or pin setup | Use board DTB, U-Boot evidence, and SoC documentation |
| SMP exposes races before single-core is stable | Keep one CPU until context, interrupts, and MMU are proven |
| Hard-float corrupts tasks across preemption | Require VFP context save/restore before enabling task FPU use |

## 🌈 11. Definition of done

These are separate levels of completion, not one ambiguous “ARM support” label.

### Kernel booted

- [ ] 32-bit ARMv7-A ELF builds and links.
- [ ] QEMU Cortex-A7 reaches the intended entry point.
- [ ] Serial boot marker is visible and repeatable.

### Kernel runtime

- [ ] MMU and memory manager work.
- [ ] Exceptions, interrupts, and timer work.
- [ ] Context switching, processes, and syscalls work.
- [ ] Required ELF32 userspace ABI is defined and tested.

### Orange Pi One kernel support

- [ ] U-Boot hand-off and H3 DTB are documented.
- [ ] Physical boot marker is repeatable.
- [ ] H3 memory, UART, GIC, and timer work.
- [ ] SMP is explicitly tested before being advertised.

### ABI variants

- [ ] Soft-float remains supported.
- [ ] Hard-float builds are separate and metadata-verified.
- [ ] VFP/NEON state is preserved across scheduling when used.

### Complete Redox OS

Complete OS support is tracked in [ARMV7-REDOX-OS-PORT-ROADMAP.md](ARMV7-REDOX-OS-PORT-ROADMAP.md). Kernel boot alone does not imply Relibc, bootloader, package recipes, userspace, or board drivers are ready.

## 🌈 12. Reference material

- [Rust: ARMv7-A bare-metal targets](https://doc.rust-lang.org/nightly/rustc/platform-support/armv7a-none-eabi.html)
- [Rust: generic Arm bare-metal targets and float ABI](https://doc.rust-lang.org/rustc/platform-support/arm-none-eabi.html)
- [QEMU: Arm system emulator](https://www.qemu.org/docs/master/system/target-arm.html)
- [QEMU: virt machine](https://www.qemu.org/docs/master/system/arm/virt.html)
- [Arm Architecture Reference Manual, Armv7-A and Armv7-R](https://developer.arm.com/documentation/ddi0406/latest/)
- [Arm Cortex-A7 product information](https://www.arm.com/products/silicon-ip-cpu/cortex-a/cortex-a7)
- [U-Boot documentation](https://docs.u-boot.org/)
- [Linux device tree: Allwinner H3/H5](https://github.com/torvalds/linux/blob/master/arch/arm/boot/dts/allwinner/sunxi-h3-h5.dtsi)
- [Allwinner H3 technical documentation](https://linux-sunxi.org/H3)
- [Existing Redox AArch64 port outline](../ARM-AARCH64-PORT-OUTLINE.md)
- [Redox kernel source](https://github.com/redox-os/kernel)
- [Redox bootloader source](https://github.com/redox-os/bootloader)
