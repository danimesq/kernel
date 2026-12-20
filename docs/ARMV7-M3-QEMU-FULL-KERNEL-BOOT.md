# 🌈 ARMv7 M3: full Redox kernel boot on QEMU

> Status: the single-core QEMU production handoff and targeted ARMv7 userspace syscall/Proc lifecycle smoke are verified; a complete Redox userspace runtime, SMP and physical-board validation remain open.

> **Verified update (2026-12-15):** The production ARMv7 QEMU workflow [49550920303](https://github.com/danimesq/bootloader/actions/runs/49550920303) passed. Its full-kernel job [152564667990](https://github.com/danimesq/bootloader/actions/runs/49550920303/job/152564667990) built the production loader and real kernel ELF, assembled a dedicated ARM userspace fixture, packed it into an initfs, and booted it through RedoxFS on QEMU `virt`. The serial log confirms User Mode entry, `SYS_WRITE`, `SYS_FMAP`, writable userspace stack access, ProcScheme operations, three worker-context create/start/ForceKill/close cycles, final self-termination of the initial context, and physical allocator reclamation. This is a real, targeted userspace execution/lifecycle smoke, not merely a kernel marker.
>
> **Evidence boundary:** the userspace payload is the dedicated fixture in `tests/armv7-userspace-smoke.S`; it is not a normal Redox userspace distribution or a proof of relibc/application compatibility. The test is single-core QEMU only. H3/Orange Pi hardware, SMP-wide reclamation and physical-board support are not established. The 2026-12-13 paragraph below is historical and its statement that first userspace execution remained open was superseded by this 2026-12-15 result.

## 🌈 Context

PR #6 (AArch32 context, interrupts and per-CPU backend) was merged into `master` as `bdbfb27f4a71b0282f880fa3298625cb65b8bcf3`.

The current ARMv7 CI establishes that the kernel type-checks and links as an ELF32 little-endian ARM image with `kstart` as its entry symbol. The existing `scripts/test-armv7-qemu.sh` does **not** boot that kernel ELF: it builds and runs the separate `armv7-qemu-smoke` binary on QEMU's `virt` machine. Its serial markers validate AArch32 entry, BSS/`.data`, FDT discovery and PL011 output only.

M3 changes the subject: boot the actual `kernel` binary through the real Redox startup path on QEMU, without substituting the smoke image.

## 🌈 M3 goal and definition of done

Boot the complete Redox kernel ELF on an ARMv7-A virtual platform, execute the real `kstart` -> `start` -> `startup::kmain` path, and produce an unambiguous serial marker emitted by the real kernel after its architecture and memory initialization.

The milestone is not complete merely because the ELF links, QEMU starts, or a standalone probe prints successfully.

### Required evidence

- [x] A documented, reproducible QEMU command and machine/CPU configuration.
- [x] A boot hand-off matching the exact `startup::KernelArgs` ABI expected by this kernel, including the retained `KernelArgs*` direct-map address in r0.
- [x] Valid kernel, stack, environment, hardware-description/DTB, memory-area and bootstrap/initfs ranges are produced and preflight-validated.
- [x] The production loader creates the AArch32 SVC/LPAE translation regime and maps the kernel high-half image, RAM direct map and required MMIO.
- [x] The real kernel emits `ARMV7: KMAIN ENTERED`; serial evidence also confirms scheduler entry.
- [x] CI builds both real ELFs, creates a RedoxFS fixture, launches the production loader in QEMU, captures serial output, requires the real marker and uploads logs.
- [x] The existing standalone smoke test remains separately labelled as a smoke test; it is not used as full-kernel boot evidence.

A first M3 pass may use one CPU. PSCI secondary CPU release and complete SMP bring-up are explicitly not prerequisites for the first single-core full-kernel milestone, but their status and constraints must remain visible.

## 🌈 Investigation notes from the current tree

### 1. Real kernel entry contract

Relevant implementation: `src/arch/armv7/start.rs`.

- `kstart` expects a mapped kernel virtual pointer to `startup::KernelArgs` in `r0`. The paired producer stores the structure at physical `stack_base` and passes `stack_base + PHYS_OFFSET`; passing a raw pointer into the loader's private stack is invalid after the kernel's TTBR switch.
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

The production producer is implemented in `danimesq/bootloader` PR #1. Its QEMU integration job is kept with the producer so every bootloader change rebuilds the paired kernel branch and tests the real handoff.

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

For the later H3 milestone, investigate QEMU's `orangepi-pc` machine. It models an Allwinner H3 family board and is much closer to Orange Pi One than `virt`, but it is **not** an exact Orange Pi One board model. QEMU does not synthesize the guest FDT for this Redox handoff path; capture and inspect the control FDT compiled by the pinned U-Boot `orangepi_pc_defconfig`, then capture the runtime, post-fixup FDT when implementing the actual kernel handoff. Verify UART, GIC/interrupt topology, architected and SoC timers, RAM layout and SD/MMC emulation before relying on it. If a required H3 peripheral is absent or incomplete, document the gap rather than silently treating the board model as hardware-equivalent.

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

The ARMv7 RMM backend defines `PHYS_OFFSET = 0x80000000` and maps physical addresses below 2 GiB at `VA = PA + PHYS_OFFSET`. The kernel startup code reads the environment and DTB through this direct-map alias, while `startup::memory::init` maps the contiguous kernel ELF buffer at the linker symbol `KERNEL_OFFSET`. Consequently, the linker virtual base and the physical address where the ELF bytes are loaded must be chosen as one contract. For a raw load at `PA = 0x40200000`, the direct-map alias is `VA = 0xC0200000`; the executable kernel alias is separately mapped at `KERNEL_OFFSET = 0xF0000000`. The kernel linker script has now been updated to this high-half address, and the production loader now creates both mappings before `kstart`.

The two pointers have distinct lifetimes. `areas_base` is read before the kernel switches tables, so the transition tables identity-map the loader image that owns the static AREAS array. The `KernelArgs*` itself is stored at physical `stack_base` and passed in r0 as `stack_base + 0x80000000`. The kernel explicitly preserves the stack reservation in its new direct map, so it never depends on the loader's private stack after the TTBR switch.

1. Use the real Redox bootloader production path, which discovers the QEMU virt FDT and loads the actual kernel ELF and initfs from RedoxFS.
2. Preserve the DTB and all producer allocations in the emitted memory map.
3. Map the kernel high-half image, the direct physical map, the loader transition image and the VirtIO/PL011 MMIO ranges with the expected LPAE attributes.
4. Keep the first boot single-core. Secondary CPU release remains deferred until BSP state is stable.
5. Require serial markers before and after the kernel installs its own page tables.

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

- [x] Add a separate production full-kernel QEMU script; keep `test-armv7-qemu.sh` labelled as a standalone smoke test.
- [x] Build `--bin kernel` with the production linker script, and build the paired production bootloader.
- [x] Boot through the real RedoxFS + VirtIO-MMIO + LPAE handoff producer.
- [x] Capture serial output, use a timeout, and require both `ARMV7: PAGE TABLE ACTIVE` and `ARMV7: KMAIN ENTERED`.
- [x] Upload the serial log as a CI artifact.
- [ ] Confirm the first completed integration run is green. A compile-only or standalone smoke-only pass never satisfies this gate.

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
2. Validate H3 memory from the actual U-Boot handoff, DesignWare APB UART0 and its CCU clock/pinmux, GICv2, the architected non-secure physical timer PPI (index 1), Allwinner PIT, clocks/resets and bus translations. The kernel now preserves U-Boot's UART configuration until the CCU clock rate and baud divisor are explicitly managed.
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

## 🌈 Handoff note — 2026-12-09 18:13 BRT

This is the exact stopping point for the next implementation session. The code was intentionally left unchanged after the last investigation; this note records the findings and the next concrete work.

### What is already green

- Kernel PR #7 head at the time of this note: `d359f0b7d80099575210336b722fb5206287ac86`.
- `ARMv7 toolchain audit`: passed.
- `ARMv7 kernel build and ELF validation`: passed. The linked ELF is ELF32 little-endian ARM, its entry is `kstart = 0xF0001000`, and `KERNEL_OFFSET = 0xF0000000`.
- The separate Cortex-A7 QEMU smoke test remains a separate reset/FDT/PL011 test. It does not enter the production kernel.
- Paired bootloader PR: [danimesq/bootloader#1](https://github.com/danimesq/bootloader/pull/1), open and draft. It freezes the matching 96-byte `KernelArgs` ABI and 24-byte memory-map entry. Its scope is ABI only, not an AArch32 loader.

### Where the investigation stopped

The last active task was **instrumenting entry into `startup::kmain` on ARMv7**. Source inspection reached these concrete functions:

- `src/arch/armv7/start.rs::start`: after `kstart` sets up the SVC stack/VBAR and enables the required CPU features, `start` consumes `KernelArgs`, initializes early graphical debugging, parses the FDT, initializes the early serial console, validates/initializes paging, registers boot memory, sets up the allocator/per-CPU state and finally calls `startup::kmain(Bootstrap { ... }, kmain_kstack)`.
- `src/startup/mod.rs::kmain`: the first operations are `CleanLockToken::new()`, `context::init(...)`, and setting `BSP_READY`. It then initializes global schemes, records the bootstrap environment, publishes the `BOOTSTRAP` singleton, marks profiling ready, spawns `userspace_init`, makes the bootstrap context runnable and enters `run_userspace()`. It is a diverging function, so the success marker must be emitted at a precise milestone, not after it returns.
- `userspace_init` eventually calls `syscall::process::usermode_bootstrap`, which constructs the first userspace process from the bootstrap image. This is a later milestone than simply entering `kmain`.
- `src/log.rs::Writer::new` acquires the global log, graphical-debug display and architecture serial writer. The ARM writer uses `arch::device::serial::COM1`. Before adding early prints, verify that `COM1` has been initialized and that taking these locks is safe at that point. For milestones before normal logging is ready, prefer a small ARM early-console helper that writes directly to the already initialized serial device; do not accidentally deadlock by recursively entering the logger.
- The current `println!` macro routes through the global `log::Writer`; it is not automatically safe at every point in `start`.

The investigation and instrumentation described above have since progressed: the real kernel reaches `kmain`, enters User Mode and executes the dedicated userspace fixture in the paired production QEMU test. The earlier 8-byte initfs fixture did not contain a valid bootstrap executable; the 2026-12-15 test replaced it with a purpose-built ARM ELF fixture. A complete Redox userspace environment and ordinary application/runtime compatibility remain unproven.

### Exact next implementation steps

1. **Verify the serial lifetime first.** Read the complete ARM serial device initialization path and establish exactly when `COM1` becomes usable, what lock protects it, and whether early output can run before `log::init()`. Add no logging calls until this ordering is proven.
2. **Add a minimal early UART marker path.** Keep it ARM-local, bounded and allocation-free. It must not use the normal logger before the logger's dependencies are initialized. Reuse the selected FDT UART rather than silently assuming PL011 except in a QEMU-specific test fixture.
3. **Instrument `start` in order**, with markers immediately before and after: KernelArgs validation; FDT parsing; early UART initialization; LPAE/MAIR validation; memory-area registration; kernel page-table activation; allocator/per-CPU setup; normal logger initialization; device initialization; the call to `startup::kmain`. Every marker must follow the operation it claims succeeded.
4. **Instrument `startup::kmain`**, initially with markers at function entry, after `context::init`, after global scheme initialization, after `BOOTSTRAP.call_once`, after profiling readiness, after spawning and waking `userspace_init`, and immediately before entering `run_userspace`.
5. **Instrument the first userspace hand-off separately.** Add a marker at entry to `userspace_init` and immediately before/after the process bootstrap operation where control flow permits. Distinguish “kernel reached kmain” from “kernel created the bootstrap process” and “first userspace code ran”.
6. **Only then implement the AArch32 boot producer/shim.** It must load the production ELF as a contiguous buffer, reserve it in the memory map, map the executable alias at `0xF0000000`, map the direct physical alias (`PA + 0x80000000` for the selected 512 MiB RAM window), identity-map the hand-off structure and area array, provide FDT/env/bootstrap/stack reservations, configure LPAE/TTBR/MAIR, enter SVC mode and branch to `kstart` with the valid `KernelArgs*` in `r0`.
7. **Run one CPU first.** Keep secondary CPU startup disabled until the BSP's page tables, context and shared globals are stable. Confirm serial output survives the kernel's switch to its own translation tables.
8. **Add a separate full-kernel QEMU test.** It must boot the production `kernel.elf` through that hand-off, capture serial output and require a marker emitted from inside `kmain` (then a later marker for userspace). Do not change the existing smoke test's meaning or use its green result as full-boot evidence.

### Acceptance markers

Use distinct strings so CI can assert the exact progress boundary:

- `ARMV7: START ENTERED`
- `ARMV7: EARLY UART READY`
- `ARMV7: LPAE READY`
- `ARMV7: MEMORY READY`
- `ARMV7: LOGGER READY`
- `ARMV7: KMAIN ENTERED`
- `ARMV7: KMAIN CONTEXT READY`
- `ARMV7: BOOTSTRAP PROCESS RUNNABLE`
- `ARMV7: USERMODE BOOTSTRAP ENTERED`

A test that sees only the first few markers is useful diagnostic evidence, but it is not a successful M3 boot. The full-kernel criterion is the real kernel reaching `KMAIN ENTERED`; the stronger 2026-12-15 userspace smoke additionally verifies actual User Mode syscalls and Proc lifecycle behavior. A complete Redox userspace environment remains a subsequent milestone.

### Scope guard

Do not expand PR #7 into Rust compiler upstreaming, the `armv7-unknown-redox` userspace target, relibc, Orbital, COSMIC, H3 display drivers or SD/MMC. Those are separate workstreams after a reproducible kernel boot. Keep the paired bootloader PR focused on the hand-off ABI until the producer design is ready.

## 🌈 Current evidence boundary

Current evidence: the paired production QEMU test boots the real Redox kernel through `kstart`, `start`, `startup::kmain` and scheduler entry, then executes a dedicated userspace ELF fixture on single-core QEMU `virt`/Cortex-A7. It proves selected User Mode syscalls, ProcScheme context lifecycle and allocator reclamation. It does **not** prove a complete Redox userspace distribution, general application/runtime compatibility, H3 QEMU board support, Orange Pi One hardware boot, SMP, or SD/MMC operation.


## 🌈 H3 is a separate, not-yet-passed kernel handoff

The verified M3 result above is QEMU `virt` only. It must not be carried
forward as evidence that the same loader or kernel handoff works on
QEMU `orangepi-pc`.

The kernel already has useful H3-compatible building blocks:

- FDT-based DesignWare APB UART discovery. On an Allwinner H3 root compatible,
  early console initialization preserves the bootloader-configured UART
  instead of writing the generic 16550 divisor based on a legacy 1.8432 MHz
  clock.
- GICv2 discovery for the `arm,gic-400` compatible used by the H3 DTS.
- ARM architected timer discovery for `arm,armv7-timer`, selecting interrupt
  index 1 (the non-secure physical timer, PPI 14).

These are source-level compatibility facts, not proof of successful H3
execution. The H3 GIC and timer are initialized only after the production
handoff, FDT parsing and memory setup have succeeded. The kernel's early UART
also depends on the loader's initial page tables mapping the H3 UART0 range
at `0x01c28000`.

The current bootloader production adapter is still QEMU-virt-specific:
PL011 at `0x09000000`, VirtIO-MMIO block discovery and a VirtIO-backed
RedoxFS disk. It cannot be pointed at `orangepi-pc` unchanged. The H3
BootROM/SPL/U-Boot SD test currently proves only that U-Boot can load the
kernel/initfs files and read the raw RedoxFS partition. It does not enter the
production loader or the Redox kernel.

The next H3 work therefore belongs first in the bootloader platform boundary:
an explicit H3 entry/FDT ABI, a preserved DesignWare UART console, a
read-only RAM-disk adapter staged by U-Boot's existing MMC implementation,
and platform-supplied MMIO mappings. This staging route deliberately avoids
starting a Redox `sunxi-mmc` driver. The detailed producer-side gates are
tracked in [the bootloader H3 QEMU handoff plan](https://github.com/danimesq/bootloader/blob/armv7-kernel-handoff-abi/docs/ARMV7-ORANGEPI-PC-QEMU.md#h3-kernel-handoff-implementation-gate).

Do not add an H3 `KMAIN ENTERED` marker requirement to the existing
SD-transport workflow until the H3 loader is genuinely entering the kernel.
Keep QEMU `virt` as the passing control case. Do not use the Orange Pi One
physical board to debug this software handoff.


## AArch32 ForceKill lifecycle proof

The paired QEMU userspace smoke now validates self-termination at two independent kernel boundaries:

1. `exit_context()` changes the userspace context status to `Status::Dead` and emits `ARMV7: USERSPACE CONTEXT STATUS DEAD`.
2. The context is removed from the global scheduler registry, with `ARMV7: USERSPACE CONTEXT REMOVED FROM SCHEDULER REGISTRY` emitted only when removal succeeds.
3. `switch_to()` observes the dead userspace context as the previous context, marks it `running = false`, verifies that the next context is distinct, and emits `ARMV7: SCHEDULER SWITCHED AWAY FROM DEAD USER CONTEXT`.

The bootloader QEMU acceptance script requires all three markers and rejects the userspace `PROC EXIT RETURNED` marker. This proves the test context entered the kernel's dead state, was removed from the scheduler's context registry, and was switched off the CPU. It is a single-core QEMU lifecycle test, not an SMP-wide reclamation or physical-board proof.
