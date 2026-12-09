# 🌈 ARMv7 M3: full Redox kernel boot on QEMU

> Status: implementation in progress. The kernel-side ABI assertions are now in code and are paired with [bootloader PR #1](https://github.com/danimesq/bootloader/pull/1). A complete AArch32 Redox boot is not yet proven.

## 🌈 Context

PR #6 (AArch32 context, interrupts and per-CPU backend) was merged into `master` as `bdbfb27f4a71b0282f880fa3298625cb65b8bcf3`.

The current ARMv7 CI establishes that the kernel type-checks and links as an ELF32 little-endian ARM image with `kstart` as its entry symbol. The existing `scripts/test-armv7-qemu.sh` does **not** boot that kernel ELF: it builds and runs the separate `armv7-qemu-smoke` binary on QEMU's `virt` machine. Its serial markers validate AArch32 entry, BSS/`.data`, FDT discovery and PL011 output only.

M3 changes the subject: boot the actual `kernel` binary through the real Redox startup path on QEMU, without substituting the smoke image.

## 🌈 M3 goal and definition of done

Boot the complete Redox kernel ELF on an ARMv7-A virtual platform, execute the real `kstart` -> `start` -> `startup::kmain` path, and produce an unambiguous serial marker emitted by the real kernel after its architecture and memory initialization.

The milestone is not complete merely because the ELF links, QEMU starts, or a standalone probe prints successfully.

### Required evidence

- [ ] A documented, reproducible QEMU command and machine/CPU configuration.
- [ ] A boot hand-off matching the exact `startup::KernelArgs` ABI expected by this kernel.
- [ ] Valid kernel, stack, environment, hardware-description/DTB, memory-area and bootstrap/initfs ranges.
- [ ] A valid AArch32 SVC-mode entry with the required LPAE translation regime, TTBR configuration and mappings.
- [ ] The real kernel reaches its own serial success marker after `startup::kmain` begins.
- [ ] CI builds the real kernel ELF, launches it in QEMU, captures serial output, enforces the marker and uploads logs on failure.
- [ ] The existing standalone smoke test remains separately labelled as a smoke test; it must not be reported as a full-kernel boot.

A first M3 pass may use one CPU. PSCI secondary CPU release and complete SMP bring-up are explicitly not prerequisites for the first single-core full-kernel milestone, but their status and constraints must remain visible.

## 🌈 Investigation notes from the current tree

### 1. Real kernel entry contract

Relevant implementation: `src/arch/armv7/start.rs`.

- `kstart` expects a pointer to `startup::KernelArgs` in `r0`.
- It masks IRQ/FIQ, installs an aligned SVC stack and VBAR, enables VFP/NEON access, then branches to the Rust `start` function.
- The source comment explicitly requires the bootloader to enter AArch32 Supervisor mode with the MMU and kernel/bootstrap mappings enabled, and the ARMv7 LPAE regime configured for RMM.
- The entry path then reads the hand-off structure, initializes early graphical/serial debug, parses the DTB, validates/configures paging, builds the memory map and RMM mappings, initializes per-CPU state, allocator/logging and DTB devices, then calls `startup::kmain`.

Do not invent a convenient QEMU-only structure and assume it is compatible. Verify the exact `KernelArgs` layout and semantics against the bootloader implementation that is intended to launch this kernel.

### 2. KernelArgs and memory bootstrap

Relevant implementation: `src/startup/mod.rs` and `src/startup/memory.rs`.

The current `KernelArgs` is `#[repr(C, packed(8))]` and contains twelve 64-bit fields: kernel base/size, stack base/size, environment base/size, hardware-description base/size, memory-area array base/size, and bootstrap/initfs base/size.

Important constraints to resolve and test:

- `args.env()` and `args.dtb()` translate physical addresses through `RmmA::phys_to_virt`; the initial mapping/offset assumptions must be true before those slices are dereferenced.
- The memory-area array is consumed by `register_bootloader_areas`; its entry layout and `BootloaderMemoryKind` numeric values must match the bootloader ABI.
- Kernel, stack, environment, DTB, bootstrap/initfs and device ranges must be reserved correctly. The DTB is also used to register reserved-memory and device ranges.
- `startup::memory::init` builds the allocator's usable regions, creates initial mappings, and switches to the new page table. The kernel image and boot data must remain reachable throughout this transition.
- `KernelArgs::bootstrap` derives the bootstrap frame/page count from the supplied physical base and size. Check alignment and size semantics against the actual initfs image and downstream users.

Create a small, testable boot-handoff producer (boot shim or suitable bootloader path) rather than scattering hard-coded addresses through the QEMU shell script.

### 3. DTB/FDT and console discovery

Relevant implementation: `src/dtb/mod.rs`, `src/dtb/serial.rs`, and the DTB device initialization called by `start`.

The current path parses the hand-off DTB before the memory bootstrap, initializes an early serial console from it, and later initializes the normal DTB/device path. Audit the exact parser behavior and the properties used for:

- root address/size cell counts;
- `/chosen` boot arguments and stdout path, if needed;
- memory nodes and reserved-memory ranges;
- `/soc` bus address translation and `ranges`;
- UART `compatible`, `reg`, clock and interrupt properties;
- interrupt-controller phandles and interrupt-cell encodings.

Do not assume that a PL011 node exists on an H3 machine. Select and validate the UART actually exposed by the chosen QEMU board, and ensure its MMIO range remains mapped after the kernel replaces the initial page tables.

### 4. QEMU platform selection

The existing smoke script uses `virt,gic-version=2,secure=off,virtualization=off,highmem=off` with a Cortex-A7 CPU. That platform is useful for generic ARMv7 work, but it is not an Allwinner H3 board.

For M3, first choose the simplest QEMU platform that can exercise the real boot contract and supported devices. Keep the first full-kernel boot deterministic and single-core if necessary.

For the later H3 milestone, investigate QEMU's `orangepi-pc` machine. It models an Allwinner H3 family board and is much closer to Orange Pi One than `virt`, but it is **not** an exact Orange Pi One board model. Verify the QEMU version's actual device tree, UART, GIC/interrupt topology, timers, RAM layout and SD/MMC emulation before relying on it. If a required H3 peripheral is absent or incomplete, document the gap rather than silently treating the board model as hardware-equivalent.

## 🌈 Proposed implementation sequence for M3

### M3.1 — Freeze and verify the hand-off ABI

1. [Bootloader PR #1](https://github.com/danimesq/bootloader/pull/1) renames the architecture-neutral hardware-description fields and adds compile-time assertions matching the generic producer's 96-byte layout.
2. This PR adds matching assertions for all twelve `KernelArgs` field offsets, total size/alignment, the 24-byte memory-area record and shared enum values.
3. The AArch32 producer must still place the `KernelArgs*` and memory-area array where the initial identity mapping can reach them, and supply physical addresses for the regions consumed through the direct map.
4. Add the smallest maintainable AArch32 loader/boot-shim path and configure LPAE, TTBR0, MAIR, cache coherency and the required identity/physical-offset mappings.
5. Record the required SVC mode, CPSR state, translation regime and mapping lifetime.

### M3.2 — Build a real bootable QEMU image

#### ARMv7 high-half layout selected

The provisional M1 linker address `0x40000000` is not a valid kernel virtual
address for the current ARMv7 backend: `USER_END_OFFSET` is `0x80000000`,
so that location belongs to the userspace half. The real kernel must execute
above that boundary.

The current layout is now:

| Region | Virtual range | Purpose |
| --- | --- | --- |
| Userspace | `0x00000000–0x7FFFFFFF` | User address space |
| Direct physical map | `0x80000000–0xDFFFFFFF` for 512 MiB board RAM | `VA = PA + 0x80000000` |
| Kernel heap | starts at `0xE0000000` | Kernel heap |
| Kernel ELF | starts at `0xF0000000` | Executable kernel alias |

For QEMU M3 and the Orange Pi One memory profile, use 512 MiB RAM beginning
at physical `0x40000000`. That physical range maps to
`0xC0000000–0xDFFFFFFF`, leaving the heap and kernel-image windows free.
QEMU's `orangepi-pc` model defaults to 1 GiB, so its memory size must be
reduced when using it as an Orange Pi One memory-layout test.

The kernel ELF remains a contiguous file buffer in physical RAM. The boot
shim will reserve that buffer as `Kernel`, create its executable alias at
`0xF0000000`, and enter the ELF's `kstart` address through that mapping.
The regular physmap contains free areas, while the reserved kernel area is
mapped separately by `startup::memory::map_memory`; these mappings must not
be collapsed into one identity-map assumption.

This corrects the provisional linker layout. It does not yet prove that the
boot shim has created the required LPAE tables or that the kernel has booted.

#### QEMU loader strategy found during implementation

QEMU's generic loader can preload the kernel ELF as a raw byte buffer at a fixed guest physical address:

```sh
-device loader,file=kernel.elf,addr=<kernel-physical-base>,force-raw=on
```

When `cpu-num` is omitted, the generic loader writes into CPU 0's address space without changing the CPU's program counter. A separate boot-shim ELF can therefore be selected as the boot image, while the actual kernel ELF stays resident as data. Supplying `cpu-num` to a loader file also sets that CPU's PC to the executable entry point, so it should be reserved for the shim. See the [QEMU Generic Loader documentation](https://qemu.readthedocs.io/en/master/system/generic-loader.html).

This resembles the existing Redox bootloader strategy: `load_to_memory` stores the complete ELF file in a contiguous allocation, `elf_entry` reads its entry address, and the AArch64 paging path maps the kernel file buffer at the linker-provided `KERNEL_OFFSET`. The AArch32 shim can use the same contract instead of asking QEMU to interpret the kernel's PT_LOAD segments.

#### Address-layout constraint

The current QEMU smoke test observes the `virt` DTB at physical `0x40000000`; its separate smoke ELF is linked at `0x40200000`. The production kernel linker script still declares `KERNEL_OFFSET = 0x40000000`, which is provisional and cannot be reused blindly for this hand-off.

The ARMv7 RMM backend defines `PHYS_OFFSET = 0x80000000` and maps physical addresses below 2 GiB at `VA = PA + PHYS_OFFSET`. The kernel startup code reads the environment and DTB through this direct-map alias, while `startup::memory::init` maps the contiguous kernel ELF buffer at the linker symbol `KERNEL_OFFSET`. Consequently, the linker virtual base and the physical address where the ELF bytes are loaded must be chosen as one contract. For a raw load at `PA = 0x40200000`, the direct-map alias is `VA = 0xC0200000`; the executable kernel alias is separately mapped at `KERNEL_OFFSET = 0xF0000000`. The kernel linker script has now been updated to this high-half address, but the boot shim still needs to create both mappings before `kstart`.

There is also an identity-mapping requirement: `kstart` dereferences the `KernelArgs*` passed in `r0`, and `register_bootloader_areas` reads the memory-area array by casting `areas_base` directly to a pointer. The initial LPAE tables must therefore keep the hand-off structure and memory-area array identity-accessible until the startup memory-map code has consumed them, while also mapping kernel, environment and FDT through the expected high-half/direct-map addresses.

1. Decide whether QEMU should load the kernel directly or boot a small firmware/bootloader image that loads the kernel. Prefer the real Redox bootloader path if it can satisfy the contract.
2. Supply a valid DTB, memory map, environment, stack and bootstrap/initfs region.
3. Ensure the kernel image is loaded at a supported physical address and that the loader's mappings satisfy the kernel's LPAE assumptions.
4. Start with one Cortex-A7 CPU. Do not release secondary CPUs until the BSP has initialized the shared kernel state.
5. Make serial output available before and after the kernel installs its own page tables.

### M3.3 — Walk the real initialization path

Instrument meaningful milestones with concise serial messages, preserving normal logging behavior. Suggested checkpoints:

1. AArch32 `kstart` entered with non-null `r0`.
2. SVC stack and VBAR installed.
3. FDT validated and early UART selected.
4. LPAE/MAIR validation completed.
5. Bootloader memory map parsed and reservations applied.
6. RMM kernel page table created and activated.
7. Per-CPU state, allocator and logging initialized.
8. DTB device initialization completed.
9. `startup::kmain` entered.
10. A final M3 success marker emitted by the real kernel.

Each checkpoint should help localize a failure. Avoid printing success before the corresponding operation has actually completed.

### M3.4 — Turn it into a CI regression test

- Add a separate full-kernel QEMU script or a clearly distinct mode; keep `test-armv7-qemu.sh`'s smoke-test identity honest.
- Build `--bin kernel` with the production linker script and the exact features intended for the test.
- Boot through the real hand-off producer/bootloader.
- Capture serial output, use a timeout, reject unexpected QEMU exits, and require the final real-kernel marker.
- Upload the ELF, bootloader/shim image, DTB, command line, QEMU version, serial log and build logs as CI artifacts.
- Make the full-boot gate required for the M3 workflow once stable. A compile-only or smoke-only pass must never satisfy it.

## 🌈 Explicitly deferred work

The following are not reasons to block the first single-core full-kernel boot, but must be addressed before claiming a complete ARMv7 platform:

- PSCI `CPU_ON`, secondary CPU entry and full SMP topology/bring-up.
- Runtime validation of IRQ delivery, timer interrupts, exception/abort paths, context switching and VFP save/restore under the real kernel.
- Complete board-specific clock, reset, pinctrl and power-management support.
- Physical Orange Pi One boot and peripheral validation.

## 🌈 M4 / future PR #8 — H3 board boot (QEMU first, hardware later)

Goal: boot the real Redox kernel on an Allwinner H3 board model, preferably QEMU's `orangepi-pc` machine first, and only then move to a physical Orange Pi One when the virtual platform has been characterized.

Proposed scope:

1. Record the exact QEMU version and supported `orangepi-pc` devices; compare its generated DTB with the Orange Pi One's canonical DTB.
2. Validate H3 memory layout, UART, interrupt controller, architected timer, clocks/resets and relevant bus translations.
3. Add or complete H3-specific device-tree bindings/drivers needed for a stable serial boot.
4. Add a QEMU H3 boot test that runs the real kernel, not the standalone smoke binary.
5. Document the differences between Orange Pi PC emulation and Orange Pi One hardware; do not claim exact-board emulation.
6. After QEMU success, define the physical SD-card image, bootloader placement, UART wiring/console procedure, recovery path and hardware test checklist.

**M4 success criterion:** the real Redox kernel reaches its own serial success marker on the H3 QEMU board model. Physical Orange Pi One boot is a subsequent validation step, not silently implied by QEMU success.

## 🌈 M5 / future PR #9 — SD/MMC storage on Allwinner H3

Goal: make an SD card usable by the kernel on the H3 platform.

Proposed scope:

1. Confirm the H3 SD/MMC host controller IP, register layout, clocks, resets, pinmux and DMA constraints from authoritative SoC documentation and the board DTB.
2. Determine whether QEMU's H3 board model emulates the required MMC controller and removable media path. If not, use QEMU for driver-independent tests and reserve controller integration for physical hardware or a suitable device model.
3. Implement controller reset/initialization, card detection where available, command/response handling, data transfer, timeouts and error recovery.
4. Start with polling/block reads before adding interrupts or DMA complexity.
5. Integrate with the kernel's block-device interface and expose a stable device node.
6. Test card identification, capacity discovery, repeated block reads, boundary/error cases and a known image.
7. Only after reliable block I/O, add/validate partition parsing and the filesystem path needed by the Redox boot/userspace flow.

**M5 success criterion:** the kernel reliably discovers an SD card and reads verified sectors through the H3 controller. Filesystem mounting is a follow-up acceptance criterion if it is outside the controller driver boundary.

## 🌈 Continuation checklist for the next work session

- [ ] Read this document first and keep PR #7 scoped to M3.
- [x] Inspect the bootloader repository/source: the generic producer is present, but no AArch32 backend exists yet.
- [x] Freeze the `KernelArgs` ABI and memory-map layout with matching compile-time assertions in both PRs.
- [ ] Inspect the complete DTB parser and early UART selection path.
- [ ] Choose the first full-kernel QEMU machine and establish its boot method.
- [ ] Implement the smallest real boot path, then run it locally/CI.
- [ ] Keep M4/H3-QEMU and M5/SD-MMC planning documented here, without pulling those drivers into M3.

## 🌈 Current evidence boundary

At the time this plan was written, the merged #6 CI proves AArch32 compile/link/ELF validation and a separate Cortex-A7 smoke image. It does **not** prove that the real Redox kernel has booted, that the H3 QEMU board model boots it, that Orange Pi One hardware boots it, or that SD/MMC works.
