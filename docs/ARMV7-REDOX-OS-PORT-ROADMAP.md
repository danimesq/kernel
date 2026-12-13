# 🌈 Full ARMv7-A Redox OS Port Roadmap

> **Status:** planning and repository reconnaissance; no ARMv7 OS implementation is claimed by this document.
>
> **Target system:** a headless, usable Redox OS on ARMv7-A, with the Orange Pi One / Allwinner H3 as the first physical board.
>
> **Companion documents:** [kernel implementation plan](ARMV7-KERNEL-PORT-PLAN.md), [toolchain and ABI decisions](ARMV7-TOOLCHAIN-AND-ABI.md), and [documentation index](README.md).

## 🌈 1. Vision and completion levels

The goal is not merely to make the kernel print a message. The goal is to bring up a coherent ARMv7-A Redox system, starting with a serial console and a small set of core services, then expanding toward storage, networking, and eventually graphical desktop support where hardware and driver maturity allow it.

The port will be delivered in distinct levels:

| Level | Meaning | Example acceptance test |
| --- | --- | --- |
| K0: Kernel boot | ARMv7 kernel enters and prints serial output | QEMU Cortex-A7 serial marker |
| K1: Kernel runtime | MMU, memory, exceptions, timer, scheduler, syscalls | Kernel tasks and syscall tests pass |
| U0: Minimal userspace | ELF32 process execution and basic Relibc runtime | A first userspace program runs |
| S0: Console Redox | init, core services, shell, and a usable serial terminal | Boot to a shell and run core commands |
| S1: Persistent system | SD/MMC, RedoxFS, package/initfs workflow | Boot a persistent root filesystem |
| S2: Networked system | Ethernet and network userspace stack | Obtain network connectivity |
| S3: Expanded hardware | USB and other needed peripherals | Enumerate and use supported devices |
| S4: Graphical system | Display/input/graphics stack and desktop | Only after a supported graphics path exists |

**Kernel milestone update (2026-12-13):** single-core QEMU `virt`/Cortex-A7 proves the real kernel's `startup::kmain`, scheduler entry, first User-mode ELF entry and a real `SVC SYS_WRITE`. This is not a complete K1/U0 runtime: Relibc, process/signal/thread coverage, broader syscall validation and SMP remain open. The separate QEMU `orangepi-pc` / Allwinner H3 track passed its first SD transport gate in [bootloader CI run 49128287185](https://github.com/danimesq/bootloader/actions/runs/49128287185): U-Boot loaded the real kernel and initfs from FAT32 and read 256 sectors from the raw RedoxFS partition. U-Boot performed those reads; the Redox kernel did not boot on H3 in that test. Follow-up work captures the U-Boot control FDT selected by `orangepi_pc_defconfig`; this is not a QEMU-generated or yet a runtime handoff DTB. The kernel now preserves the U-Boot-configured H3 DesignWare UART rather than applying the generic 16550 divisor. H3 clock/pinmux control, GIC/timer runtime validation, native userspace sunxi-mmc, H3 kernel handoff and Orange Pi One physical validation remain open.

The first end-to-end product target is **S0: a headless console Redox system**. Graphics, Wi-Fi, audio, accelerated video, and full desktop functionality are not prerequisites for calling the console port useful.

Kernel-only success, a console system, and full board support must never be reported as the same thing.

## 🌈 2. Target platform and ABI strategy

### 🌈 2.1 Primary architecture

- ARMv7-A, AArch32 state, little-endian.
- Allwinner H3 with quad-core Cortex-A7 on the Orange Pi One.
- QEMU virt with Cortex-A7 as the first virtual platform.
- Soft-float/base ABI first.
- A separate hard-float userspace variant later.

The Rust compiler's ARM backend already exists. The port does not require inventing a Rust/LLVM architecture backend. The work is in Redox kernel architecture code, user runtime, target specifications, build tooling, boot support, and hardware drivers.

See [ARMV7-TOOLCHAIN-AND-ABI.md](ARMV7-TOOLCHAIN-AND-ABI.md) for the precise distinction between compiler targets, base ABI, hard-float ABI, and project target names.

### 🌈 2.2 ABI variants are builds, not separate CPU ports

The soft-float and hard-float variants use the same ARMv7-A instruction-set architecture. They differ in the procedure-call ABI and the expectations around floating-point code.

Plan the build system so that:

- the kernel's own ABI is explicit;
- every userspace image selects one coherent ABI;
- Relibc, crt objects, dynamic linker, compiler runtime, and third-party libraries match that userspace ABI;
- the kernel syscall ABI is documented independently from normal function-call ABI;
- any task that can execute VFP/NEON instructions has its floating-point state preserved by the kernel.

A first soft-float console system is the priority. A hard-float system is a separate compatibility/build target, not a requirement for the first working device.

## 🌈 3. Current ecosystem reconnaissance

The following observations come from the public GitHub mirrors of the Redox repositories examined while writing this plan. They are useful starting points, not proof of supported ARMv7 operation.

| Component | Existing ARM-related material | Remaining work |
| --- | --- | --- |
| Redox kernel | Real kernel reaches kmain/scheduler, enters a test ELF in User mode and completes one SVC SYS_WRITE on single-core QEMU virt; H3 DW-APB UART init is guarded by preserving U-Boot's configuration | Complete runtime/Relibc coverage, malformed-DTB hardening, SMP, H3 CCU/pinctrl integration, GIC/architected-timer validation and userspace sunxi-mmc |
| Rust toolchain | Built-in bare-metal ARMv7-A targets | Validate the pinned nightly and integrate project target naming |
| Redox bootloader | A production QEMU-virt handoff reaches the first userspace syscall; a separate Orange Pi PC/H3 SD-image and BootROM/U-Boot QEMU workflow is being introduced | Finish H3-specific kernel/loader platform handoff and native SD/MMC support; do not treat U-Boot reading the SD sectors as a Redox MMC driver |
| Relibc | ARM assembly exists for setjmp/longjmp | The Redox runtime still needs ARM process, signal, TLS, syscall, and context support |
| Redox build configuration | Config directories exist for AArch64, x86_64, i586, and RISC-V | Add ARMv7 target and board profiles |
| Cookbook/initfs | The base-initfs recipe already supports target-specific initialization files, with an AArch64 example | Add ARMv7 and Orange Pi One init/driver configuration |
| Kernel recipe | Kernel recipe invokes the kernel Makefile and installs kernel artifacts | Pass the chosen ARM target and ABI through cookbook build variables |
| Rust crates | Many dependencies are architecture-neutral Rust or no_std libraries | Audit cfg gates, atomics, inline assembly, target support, and 32-bit assumptions |
| C/C++ packages | Cookbook has cross-build machinery and per-target helpers | Add an ARM cross toolchain/sysroot and patch architecture-specific build recipes |

### 🌈 3.1 Existing bootloader ARM assembly is not a bootloader port

The current bootloader repository contains an ARM assembly startup file with a basic vector table, a stack reservation, stack setup, and a branch to kstart. That is valuable prior art, but it does not demonstrate:

- that the file is selected by the build;
- that the binary is linked for the intended Orange Pi or QEMU layout;
- that board firmware loads it;
- that the code configures clocks, memory, or serial;
- that it parses or passes an FDT;
- that it loads the Redox kernel or initfs;
- that the kernel receives a documented hand-off state.

Treat it as a reference to investigate, not as an already supported boot path.

### 🌈 3.2 Existing ARM setjmp assembly is not a Relibc port

Relibc contains ARM-specific setjmp/longjmp assembly. However, a complete Redox runtime architecture also needs process register layouts, signal entry/return, fork/exec integration, TLS, syscall entry, thread setup, and loader behavior. Existing setjmp assembly should be reviewed for the selected ARM mode and ABI, then integrated only with matching register definitions.

## 🌈 4. Component-by-component scope

### 🌈 4.1 Kernel

The kernel plan is tracked in [ARMV7-KERNEL-PORT-PLAN.md](ARMV7-KERNEL-PORT-PLAN.md). At OS level, its required outputs are:

- stable ARMv7 entry/boot contract;
- MMU and page-table implementation;
- memory allocator and FDT discovery;
- exception and interrupt handling;
- timer and monotonic time;
- context switching and process lifecycle;
- syscall entry/return ABI;
- ELF32 process loading;
- user-memory access and fault recovery;
- signals, ptrace, and process register state;
- platform drivers required to start userspace.

A kernel that only boots to a serial marker is K0, not S0.

### 🌈 4.2 Relibc and C runtime

Relibc is a core dependency of the console system. Its ARM work should be separated into ABI primitives and Redox-specific runtime integration.

**Architecture/runtime tasks:**

- add an ARM AArch32 architecture module in redox-rt;
- define the architecture-specific integer register frame;
- implement fork/clone context handling;
- implement syscall entry using the kernel's Redox-specific SVC contract;
- implement signal entry, signal return, and sigcontext;
- implement TLS using the correct AArch32 thread-pointer mechanism;
- integrate ARM setjmp/longjmp and validate register preservation;
- implement process startup and exec register state;
- implement stack alignment and initial argument/environment layout;
- audit atomics, futex paths, synchronization, and thread support;
- validate floating-point state behavior for both ABI variants.

**C ABI and data layout audit:**

- pointer and size types;
- long and unsigned long widths;
- time_t and off_t;
- stat and directory-entry structures;
- signal structures and sigset_t;
- jmp_buf and ucontext;
- pthread structures and TLS;
- ioctl request values and structures;
- mmap flags and page alignment;
- ELF32 headers and relocation types;
- variadic functions and structure-return conventions.

Use the target's ABI headers and test programs as the source of truth. Do not copy AArch64 layouts and truncate fields.

**Validation:**

- compile and run Relibc unit tests for ARM;
- run the existing Redox syscall/runtime test suite where target support allows;
- test fork, exec, wait, signals, pipes, mmap, TLS, threads, and dynamic linking;
- test both soft-float and hard-float only in their matching build environments.

### 🌈 4.3 Syscall and protocol crates

The kernel syscall interface and userspace syscall wrapper must agree on:

- syscall number and exception instruction;
- input register assignment;
- output register and error encoding;
- registers preserved/clobbered;
- pointer width and alignment;
- structure layout;
- restart behavior and signal interaction.

Audit the syscall crate and all protocol crates for:

- compile-time architecture cfg;
- inline assembly and register names;
- pointer width assumptions;
- integer-sized constants and bitsets;
- atomic requirements;
- wire-format structures that must not vary with pointer width.

Prefer architecture-neutral protocol definitions with explicit-width integer fields. Keep process-local pointers and machine registers out of persistent or IPC wire formats.

### 🌈 4.4 Bootloader and firmware hand-off

There are two acceptable early strategies:

1. reuse and complete the existing Redox bootloader path if its ARM support can be made real and testable; or
2. use board firmware/U-Boot as the loader for the first kernel and initfs milestones, documenting a stable hand-off contract.

Do not write a new full bootloader before the kernel requires one. The bootloader is a separate subsystem with its own storage, image format, board initialization, and security concerns.

The eventual boot flow must document:

- reset/firmware stage and U-Boot version;
- kernel image format and load address;
- DTB source and address;
- optional initfs/initramfs format and address;
- memory reserved by firmware and bootloader;
- CPU mode, interrupt mask, MMU/cache state;
- entry registers and their meanings;
- transition to the kernel's early initialization.

The kernel must validate the supplied memory ranges and FDT before using them.

### 🌈 4.5 Build system and target specifications

The existing Redox build ecosystem has architecture-specific configuration directories, package target names, tool wrappers, target-specific initfs files, and kernel/cookbook recipes.

Add ARMv7 in one coordinated change set:

- define an agreed project target name;
- define a matching Rust target specification for Redox userspace;
- select a base ABI and document the hard-float variant;
- add ARM cross-toolchain and linker wrappers;
- add per-target Redox configuration;
- add board configuration for Orange Pi One;
- update kernel recipe variables and target selection;
- update Relibc and package build invocations;
- update cookbook target handling and initfs generation;
- update bootstrap/linker scripts;
- update redoxer and test configuration where required;
- add CI target build jobs.

The exact project-facing target names remain a design decision. They must be consistent across the kernel, Relibc, cookbook, redox build repository, compiler wrappers, and CI. Do not independently invent a different ARM name in each repository.

### 🌈 4.6 Cookbook, initfs, and core services

The first OS image should be minimal and serial-first.

A plausible first userspace set, adjusted to actual dependencies, includes:

- init;
- logd;
- ramfs;
- randd;
- zerod/nulld;
- hwd and only the device-discovery services needed by the platform;
- a shell, such as Ion or Dash;
- coreutils and basic user utilities;
- RedoxFS and initfs tooling once storage is available.

The cookbook's base-initfs recipe already builds a small set of programs and target-specific init configuration. The ARMv7 initfs must add only drivers/services that actually exist and are supported. Do not copy the AArch64 Raspberry Pi driver list onto H3.

First boot should be able to use a RAM-backed or otherwise controlled initfs before persistent SD storage is required. This separates userspace/runtime debugging from SD/MMC driver debugging.

### 🌈 4.7 Package ecosystem and Rust crates

The port does **not** require manually rewriting every Rust crate.

Classify dependencies into four groups:

| Group | Typical treatment |
| --- | --- |
| Pure Rust, architecture-neutral | Build and test for ARM; usually no source change |
| no_std Rust libraries | Verify target support, pointer width, atomics, and any compiler-builtins needs |
| Architecture-aware Rust | Add ARM cfgs and AArch32 assembly or a portable implementation |
| C/C++/assembly packages | Cross-compile with an ARM toolchain, audit configure tests and patches, verify the selected EABI |

For each crate, check:

- whether it supports 32-bit ARM;
- whether it has a Linux-only cfg where the Redox cfg is required;
- whether it assumes 64-bit atomics;
- whether it contains x86/AArch64 inline assembly;
- whether it ships prebuilt binaries or generated bindings;
- whether build.rs detects the build host instead of the target;
- whether it uses libc types that differ on ARM;
- whether it depends on a compiler runtime helper not yet packaged.

Prefer upstream portability fixes and generic code. Avoid maintaining a Redox-only fork for a problem that can be fixed with a small upstream architecture abstraction.

### 🌈 4.8 Device drivers

Driver work should follow the intended system milestones rather than trying to support every H3 peripheral immediately.

| Priority | Hardware/software path | Why |
| --- | --- | --- |
| P0 | Early UART | Debug output and recovery |
| P0 | FDT and RAM discovery | Safe startup |
| P1 | GIC-400 path | IRQ delivery |
| P1 | Timer | Scheduler and timekeeping |
| P1 | Clock/reset/pinctrl dependencies | Enable selected board peripherals |
| P2 | SD/MMC userspace driver | Persistent root filesystem and packages |
| P2 | RedoxFS/initfs integration | Bootable persistent system |
| P3 | Ethernet | Networking |
| P3 | USB host and devices | Keyboard, storage, and adapters |
| P3 | TWI/I²C | Board peripherals and device discovery |
| P4 | Display and input | Graphical interface |
| P4 | Audio, video, Wi-Fi, camera, acceleration | Expanded multimedia/hardware support |

This priority order is provisional. Confirm hardware blocks, clock/reset dependencies, pin routing, and DTB properties from the actual H3 board description.

#### 🌈 Redox driver placement: sunxi-mmc

The upstream `redox-os/drivers` repository is archived. The active project tree has its drivers inside **`danimesq/base`**, under `drivers/`, and its Cargo workspace already includes the storage, graphics, networking, and USB driver packages. Implement the native Allwinner H3 host driver there, at **`danimesq/base/drivers/storage/sunxi-mmc/`** (package/daemon name to follow the existing `*-sdhcid` / `*-blkd` conventions). Do not create or target a separate `drivers` repository.

- **`/kernel` (`danimesq/kernel`):** provide and validate only generic mechanisms the userspace daemon needs, such as FDT handoff/discovery, safe physical MMIO mapping, interrupt delivery, memory management, and any specifically required DMA/cache-maintenance primitives. Add a generic kernel capability only when the driver contract demonstrates that it is missing.
- **`/base` (`danimesq/base`):** own the actual `sunxi-mmc` userspace daemon, its block-device integration, Cargo workspace membership, ARMv7 build selection, initfs packaging, service startup, and required permissions/namespaces.
- **`/bootloader` (`danimesq/bootloader`):** keep firmware/loader responsibilities. U-Boot may load the kernel/initfs and perform early SD reads, but that is not the runtime Redox block driver.

This follows Redox's userspace-driver architecture and keeps controller bugs outside the kernel. Do not put the complete Allwinner register driver in `src/arch/armv7` merely because the first H3 bring-up is happening in the kernel repository.

For the first implementation, use **PIO (programmed I/O)**, not DMA. Keep the first transport path small and observable: controller reset/initialization, command issue, response decoding, status/error reporting, bounded timeouts, data transfer, block addressing/capacity, and read-integrity checks. Validate single- and multi-block reads as supported by the controller contract. Add writes only after read-only operation is reliable. DMA is a later optimization after PIO correctness, cache coherency, alignment, and buffer ownership are independently understood.

The initial RedoxFS integration should be read-only. Verify known sectors and filesystem metadata through the userspace block interface before enabling writes or mounting a writable root filesystem.

### 🌈 4.9 Graphics and desktop

Graphics are intentionally not part of the first end-to-end console milestone, but graphics development and testing can proceed as a **separate ARMv7 QEMU track**. It must not be blocked by the fact that QEMU's `orangepi-pc` machine does not emulate the H3 display/GPU/audio path.

A later graphics port requires more than an ARM kernel:

- display controller and HDMI driver;
- framebuffer or supported GPU path;
- input devices;
- display-server/window-system support;
- graphics libraries and their ARM build dependencies;
- compositor and desktop application availability;
- acceleration strategy where supported.

Do not treat generic QEMU graphics as proof of H3 display support. In particular, a virtio-gpu test does not validate the H3 Mali GPU, DE2 display engine, TCON, HDMI controller, PHY, connector, or board pin routing.

#### 🌈 Separate QEMU graphics track

Use a different ARMv7-capable QEMU machine for generic graphics development, independently of the H3 `orangepi-pc` platform track. The first candidate is QEMU `virt` with an emulated `virtio-gpu` device, subject to confirming that the pinned QEMU build exposes the device (`-device help`) and that the selected ARM machine accepts it.

This track can validate the generic Redox graphics/userspace path and the virtio-gpu protocol/driver path where supported. A machine/device that exposes only a framebuffer can still validate framebuffer discovery, mapping, pixel formats, and scanout, but it does not validate a GPU command interface. Record the exact machine, device, QEMU version, display backend, and tested protocol for each CI gate.

HDMI-specific validation is a separate boundary: generic QEMU display output is not an HDMI PHY simulation. H3-specific display work must later be adapted to the actual Allwinner H3 display pipeline and board description, then validated on Orange Pi One/PC hardware. The absence of H3 HDMI/GPU emulation in `orangepi-pc` is a limitation of that machine model, not a reason to abandon the independent ARMv7 graphics track or to claim that the physical H3 path is already tested.

## 🌈 5. End-to-end implementation phases

### 🌈 Phase A — Kernel boot on QEMU (K0)

- [ ] Complete the target/toolchain audit.
- [ ] Add ARMv7 architecture and RMM boundaries.
- [ ] Build and inspect ELF32 kernel.
- [ ] Boot QEMU virt with Cortex-A7.
- [ ] Print the serial success marker.
- [ ] Make the test repeatable.

**Exit:** K0 is achieved.

### 🌈 Phase B — Kernel runtime on QEMU (K1)

- [ ] MMU, allocator, and memory map.
- [ ] Exception vectors and fault handling.
- [ ] Interrupt controller and timer.
- [ ] Context switch and scheduler.
- [ ] SVC syscall path.
- [ ] Process and address-space lifecycle.
- [ ] ELF32 loading and user-memory access.

**Exit:** kernel can load and run a minimal test process.

### 🌈 Phase C — Minimal userspace ABI (U0)

- [ ] Freeze the syscall register contract.
- [ ] Add Relibc ARM runtime support.
- [ ] Add ELF32 process startup and relocation support.
- [ ] Validate crt and TLS.
- [ ] Run basic C and Rust programs.
- [ ] Run process, signal, memory, and synchronization tests.

**Exit:** a userspace init process runs and can invoke the required syscalls.

### 🌈 Phase D — Console Redox image (S0)

- [ ] Add ARMv7 target configuration to the Redox build repository.
- [ ] Build kernel, Relibc, and minimum core packages with one coherent ABI.
- [ ] Add target-specific cookbook/initfs configuration.
- [ ] Build initfs and the first root filesystem.
- [ ] Start init and logging services.
- [ ] Start required device services.
- [ ] Start a serial shell.
- [ ] Run basic commands and process lifecycle tests.

**Exit:** the system boots to a usable serial shell on QEMU. This is the first complete OS milestone.

### 🌈 Phase E — Allwinner H3 platform development on QEMU

- [x] Build U-Boot SPL from the pinned `orangepi_pc_defconfig`.
- [x] Generate a Redox SD image with the BootROM SPL area, FAT32 boot staging partition and raw RedoxFS partition.
- [x] Boot the real Allwinner BootROM/U-Boot chain using QEMU `orangepi-pc` and `-sd`.
- [x] Require U-Boot to load the real ARMv7 kernel ELF and initfs and read sectors from the raw RedoxFS partition.
- [x] Preserve the SD image and serial log as CI artifacts.
- [ ] Discover and validate H3 FDT nodes, RAM ranges, reservations, and board-specific differences.
- [x] Preserve U-Boot's H3 DesignWare APB UART configuration during early kernel console setup; do not apply the legacy 16550 divisor before the CCU clock rate is known.
- [ ] Implement H3 CCU clock/reset and PIO pinctrl support; derive the UART bus clock/divisor and then replace the temporary preserve-U-Boot policy with explicit configuration.
- [ ] Validate H3 UART console continuity and the selected PA4/PA5 pinmux in QEMU.
- [ ] Validate GICv2 discovery and delivery on H3.
- [ ] Validate the ARM architected `arm,armv7-timer` non-secure physical PPI (interrupt index 1) on H3; the separate Allwinner PIT at `0x01c20c00` is optional follow-up, not a prerequisite for using the architected timer.
- [ ] Implement the native H3 `sunxi-mmc` userspace driver in `danimesq/base/drivers/storage/sunxi-mmc/`, starting with PIO.
- [ ] Expose the controller through the Redox block-device interface and validate read-only RedoxFS access/integrity.
- [ ] Add EMAC, USB 2.0 host, and TWI/I²C support after the console and storage foundations are stable.

The first five checks passed in [bootloader CI run 49128287185](https://github.com/danimesq/bootloader/actions/runs/49128287185). The uploaded [SD image and serial log](https://github.com/danimesq/bootloader/actions/runs/49128287185/artifacts/16681759627) show U-Boot identifying the Orange Pi PC/H3, loading the kernel and initfs, and reading the RedoxFS partition. U-Boot performed the MMC operations; this does not validate a native Redox MMC driver or Redox kernel boot on H3.

Keep QEMU `orangepi-pc` as the H3 peripheral laboratory. The current CI captures the U-Boot control FDT compiled from `sun8i-h3-orangepi-pc.dts`; it is not a DTB synthesized by QEMU and not yet evidence of the final runtime FDT passed to Redox. Do not assume this control tree, memory size, or pinmux is identical to the Orange Pi One. Validate each board's own FDT and wiring before reusing board-specific configuration. Do not move to physical Orange Pi One testing merely because the U-Boot SD transport gate passed; first complete the H3 kernel platform and userspace storage gates in QEMU to the extent the model supports them.

**Exit:** the Redox kernel reaches a stable H3 serial-console/runtime state, and the native userspace SD/MMC driver exposes verified read-only block access to RedoxFS. This is distinct from U-Boot's already-passed SD reads.

### 🌈 Phase F — Orange Pi One physical validation

- [ ] Confirm the exact Orange Pi One revision, DRAM size and board DTB.
- [ ] Validate the matching U-Boot and SD image on the physical board.
- [ ] Boot the H3 kernel to the serial marker, then to the minimal initfs.
- [ ] Reach a serial shell using RAM-backed or controlled initfs.
- [ ] Confirm clocks, interrupts, timer, memory and SD/MMC behavior match QEMU within board-specific differences.
- [ ] Document SD-card recovery and update procedure.

**Exit:** the QEMU H3 bring-up is reproduced on Orange Pi One hardware without relying on unverified address or pinmux assumptions.

### 🌈 Phase G — Persistent storage (S1)

- [ ] Integrate RedoxFS and initfs with the native H3 SD/MMC block path.
- [ ] Build/install packages into a persistent image.
- [ ] Test clean shutdown/reboot and filesystem integrity.

**Exit:** system boots from persistent storage and survives repeated reboot tests.

### 🌈 Phase H — Networking and peripherals (S2/S3)

- [ ] Bring up Ethernet and required PHY/clock/reset support.
- [ ] Add network interface integration.
- [ ] Validate IP configuration and basic network tools.
- [ ] Add USB host support and selected devices.
- [ ] Add additional peripherals only when driver quality and testing permit.

**Exit:** networking and selected peripherals have repeatable hardware tests.

### 🌈 Phase I — Hard-float profile

- [ ] Complete the soft-float system first.
- [ ] Add the separate hard-float target/profile.
- [ ] Build Relibc, compiler runtime, and all packages consistently.
- [ ] Validate ELF ABI attributes and linker compatibility.
- [ ] Implement/test VFP state preservation.
- [ ] Run signal, fork, preemption, and floating-point correctness tests.

**Exit:** a separate hard-float image boots and passes the same core-system tests.

### 🌈 Phase J — SMP and graphical expansion

- [ ] Enable and stress-test all H3 CPU cores.
- [ ] Validate inter-processor interrupts, coherency, and TLB shootdown.
- [ ] Explore display/framebuffer support.
- [ ] Bring up input and graphics libraries.
- [ ] Add desktop services/applications only when the lower layers are stable.

**Exit:** feature-specific test suites pass. This phase is not required for S0/S1 support.

## 🌈 6. Cross-repository change map

The port spans several repositories. Keep each change reviewable and avoid one enormous cross-repository patch.

| Repository | Expected ARMv7 changes |
| --- | --- |
| redox-os/kernel | ARMv7 kernel architecture, RMM, target/linker/build integration, tests |
| redox-os/relibc | ARM redox-rt, syscall/runtime, signals, TLS, setjmp, ELF/process support |
| redox-os/bootloader | Complete/select ARM boot path or document U-Boot as the first-stage loader |
| redox-os/redox | ARM target configuration, toolchain integration, build profiles, CI, kernel/relibc recipes |
| redox-os/cookbook | ARM initfs configuration, target build support, board driver startup |
| shared syscall/protocol crates | ARM syscall stubs, 32-bit layouts, generic portability fixes |
| third-party packages | ARM cross-build patches, target feature fixes, ABI-consistent binaries |

Sequence changes by dependency:

1. kernel target and QEMU boot;
2. kernel runtime and syscall ABI;
3. Relibc runtime;
4. Redox target/build configuration;
5. cookbook/initfs and core packages;
6. QEMU console image;
7. H3 board boot and hardware drivers;
8. storage, network, hard-float, SMP, graphics.

The kernel can be developed independently first, but the complete operating system cannot be considered ported until the other repositories produce and boot a coherent image.

## 🌈 7. Test matrix

| Layer | Automated test | Hardware/manual test |
| --- | --- | --- |
| Toolchain | Target recognition, core/alloc build | Not required |
| Kernel image | ELF32 metadata and link check | Not required |
| Early boot | QEMU serial marker | Orange Pi serial marker |
| MMU | Map/unmap, permission, address-space tests | H3 mapping and fault tests |
| Exceptions | Controlled abort/undefined tests | H3 exception diagnostics |
| Interrupt/time | QEMU timer tick and IRQ tests | H3 GIC/timer tests |
| Scheduler | Context and process stress | H3 single-core then SMP stress |
| Userspace | ELF32, syscall, Relibc test suite | Board process smoke tests |
| Initfs | QEMU serial shell | Board serial shell |
| Storage | RedoxFS/image tests | SD/MMC read/write and reboot |
| ABI | ELF attributes and link checks | Runtime soft/hard-float tests |
| Networking | QEMU network tests where supported | H3 Ethernet test |
| Graphics | Unit/build tests | Board display/input tests |

Every green check must be backed by an actual test result. A source file existing, an architecture cfg compiling, or a linker accepting an ELF does not prove runtime support.

## 🌈 8. Risk register

| Risk | Impact | Mitigation |
| --- | --- | --- |
| 32-bit assumptions throughout kernel | Very high | Early pointer-width audit and explicit tests |
| RMM's pointer-width cfg selects x86 for ARM | Very high | Replace architecture selection with target_arch gates |
| User/kernel syscall conventions disagree | Very high | One ABI document and cross-component tests |
| Relibc ARM assembly incomplete | High | Separate runtime milestone and register-frame tests |
| Bootloader ARM stub is mistaken for full support | High | Verify linker/selection/handoff; use U-Boot until proven |
| C/C++ package toolchain unavailable | High | Build toolchain/bootstrap plan early |
| ABI-mixed objects in userspace | High | ELF attribute checks and one ABI per image |
| VFP state not saved | High | Keep FPU disabled until context handling passes |
| H3 memory or MMIO assumptions are wrong | High | Device-tree discovery and reserved-region validation |
| Board-specific clock/pin dependencies | High | Implement required dependencies incrementally |
| Large userspace package set delays first boot | Medium | Minimize initfs and use a serial-only MVP |
| GUI/GPU work consumes early effort | Medium | Defer until S0/S1 are stable |
| ARMv6 feature creep | Medium | Keep ARMv6 as a distinct future target |

## 🌈 9. Open decisions to resolve with evidence

The following decisions must be made during implementation, not guessed in this planning document:

- exact project-facing target names and JSON layout;
- which linker and objcopy binaries are available in the build environment;
- exact QEMU ELF loading mechanism and entry address;
- kernel/user virtual-address split and final LPAE table layout;
- exact H3 bootloader register state and memory reservations;
- actual UART alias/pins selected by the Orange Pi One DTB;
- timer source shared by QEMU and H3, if any;
- exact H3 secondary-core startup protocol;
- Redox ARM syscall register assignment and clobber set;
- initial userspace ABI and hard-float profile naming;
- which C/C++ packages are required for the console image;
- whether the existing Redox bootloader should be completed or U-Boot retained for the first board release.

Each decision should become a short ADR or a linked implementation issue once enough evidence exists.

## 🌈 10. Completion definitions

### ARMv7 kernel support

K0/K1 criteria in the [kernel plan](ARMV7-KERNEL-PORT-PLAN.md) pass.

### ARMv7 Redox console support

- [ ] QEMU boots to a serial shell.
- [ ] init, logging, and required core services work.
- [ ] Programs can be launched and terminated.
- [ ] Filesystem/IPC/scheme paths needed by the shell work.
- [ ] Soft-float ABI is consistent across the image.
- [ ] CI can reproduce the image build and at least one QEMU boot test.

### Orange Pi One console support

- [ ] Physical board boots to serial shell.
- [ ] UART, RAM, GIC, timer, and storage path are validated.
- [ ] Boot/update/recovery documentation is complete.
- [ ] Supported CPU count is documented and tested.

### ARMv7 persistent-system support

- [ ] SD/MMC and RedoxFS work.
- [ ] Packages can be installed into a persistent system.
- [ ] Reboot and filesystem integrity tests pass.

### ARMv7 hard-float support

- [ ] Separate hard-float image builds.
- [ ] All userspace objects are ABI-compatible.
- [ ] VFP state is preserved across scheduling and signals.
- [ ] Core-system tests pass on the hard-float image.

### Expanded hardware/desktop support

Document each driver and desktop feature individually. Do not use “fully supported” as a substitute for a published device/feature matrix.

## 🌈 11. Reference repositories and technical sources

- [Redox OS](https://github.com/redox-os/redox)
- [Redox kernel](https://github.com/redox-os/kernel)
- [Redox Relibc](https://github.com/redox-os/relibc)
- [Redox bootloader](https://github.com/redox-os/bootloader)
- [Redox cookbook](https://github.com/redox-os/cookbook)
- [Rust ARMv7-A bare-metal targets](https://doc.rust-lang.org/nightly/rustc/platform-support/armv7a-none-eabi.html)
- [Arm ABI specifications](https://github.com/ARM-software/abi-aa)
- [QEMU Arm virt machine](https://www.qemu.org/docs/master/system/arm/virt.html)
- [Linux Allwinner H3/H5 device tree](https://github.com/torvalds/linux/blob/master/arch/arm/boot/dts/allwinner/sunxi-h3-h5.dtsi)
- [Allwinner H3 documentation index](https://linux-sunxi.org/H3)
