# 🌈 ARMv7 IRQ no-panic audit

## 🌈 Audit checkpoint: 2026-12-20

This audit is paired with [BOOT-FDT-NOPANIC-ROADMAP.md](BOOT-FDT-NOPANIC-ROADMAP.md), which tracks the broader boot-time FDT hardening sequence and separate AArch64/RISC-V migrations.

This audit separates three guarantees that must not be conflated:

1. Malformed FDT IRQ graph data is rejected through fallible parsing and `Result`.
2. ARMv7 controller discovery and initialization use the NoPanic FDT view end-to-end.
3. Runtime IRQ dispatch rejects invalid descriptor and controller indices rather than panicking on unchecked access.

The implementation for all three is now present on this audit branch. The remaining work is adversarial coverage and extending the audit beyond ARMv7. PR [#15](https://github.com/danimesq/kernel/pull/15) is still a draft and has not been merged into `main`.

## 🌈 Implemented on this branch

### 🌈 Fallible IRQ graph discovery

`src/dtb/irqchip.rs` uses `FallibleFdt` and `FallibleFdtNode` for:

- interrupt-controller markers, compatible strings and phandles;
- duplicate, missing, malformed, reserved and unresolved controller phandles;
- `#interrupt-cells` validation;
- legacy `interrupts` and `interrupts-extended` decoding, including truncation;
- inherited `interrupt-parent` resolution;
- controller self-edges, invalid graph indices and cycles;
- controller translation failures and translated virtual IRQs outside the descriptor table.

Relevant earlier changes from 2026-12-13:

- [2a4b653](https://github.com/danimesq/kernel/commit/2a4b65394abb74caf5365d4ff1ab2ef4dded424b) — controller graph validation.
- [064471d](https://github.com/danimesq/kernel/commit/064471def14278d2f0fd72e716bd3cf85b354509) — fallible FDT decoding for ARMv7 IRQ setup.
- [fc98ab2](https://github.com/danimesq/kernel/commit/fc98ab2f5ca11cbad4c5611e7b38dbb58c24fcf1) — NoPanic FDT traversal.
- [0ad1c88](https://github.com/danimesq/kernel/commit/0ad1c888c5baa03a8129757fa462ff0259930623) — preserve the FDT node lifetime while resolving IRQ providers.
- [76a1d83](https://github.com/danimesq/kernel/commit/76a1d83d6c3037d23e3c0888ae1620149a01f51a) — tie ARMv7 interrupt lookup to the FDT lifetime.

The graph builder itself contains no explicit `unwrap()`, `expect()` or `panic!()` calls.

### 🌈 Fallible ARMv7 controller initialization

The controller trait keeps the legacy `irq_init(Option<&Fdt>, ...)` method for non-ARM backends, and adds `irq_init_fallible(Option<&FallibleFdt>, ...)`.

- The ARMv7 `init_inner3` path calls `irq_init_fallible`.
- The non-ARM path retains the legacy callback until those architectures are migrated.
- GICv2 rejects its legacy callback on ARMv7 and initializes through `parse_fallible`.
- GIC node discovery, `reg` decoding, and register-window translation all use the fallible parser.
- Root `interrupt-parent` discovery in `src/arch/armv7/device/mod.rs` uses `FallibleFdt`.
- The architected generic timer discovers its node and interrupt specifier through the same global NoPanic FDT view, then validates the resolved controller and descriptor before use.

This closes the old audit document's specific ARMv7 GIC/timer/root-parser blockers. It does not make the legacy callbacks used by other architectures safe.

### 🌈 Generic fallible MMIO translation

`translate_mmio_address_fallible` walks the node tree from the CPU root to the target device and translates the complete `reg` span through each ancestor's `ranges` property.

Its contract is:

- missing `ranges`: no mapping is declared, so return `Ok(None)`;
- explicitly empty `ranges`: identity translation;
- malformed node/property/range data: return `Err(FdtError)`;
- a valid but non-covering range: return `Ok(None)`;
- zero-length or overflowing address spans: return `Err(FdtError::InvalidPropertyValue)`.

GICv2 uses this helper for both the distributor and CPU-interface register windows.

The 2026-12-20 follow-up commit [465b425](https://github.com/danimesq/kernel/commit/465b425a51ab3374ba884582e59cced3ffa95104) hardens zero-length and overflow handling and adds five fallible-translation regression tests: nested/identity ranges, exact boundary, boundary crossing, zero-sized regions and address-span overflow.

### 🌈 Adjacent ARMv7 boot-time FDT consumer: PSCI

PSCI discovery has also been migrated on this branch:

- `psci::init()` now uses `fallible_global_dtb()` and `FallibleFdt::all_nodes()`.
- `compatible` and `method` are inspected as raw bounded bytes, not through panic-mode typed properties.
- Unterminated string lists, malformed properties, missing/unsupported methods and duplicate PSCI nodes leave PSCI unavailable instead of panicking.
- The HVC/SMC firmware call and version negotiation logic is unchanged.
- Shared bounded string-decoding helpers live in `src/dtb/mod.rs`, allowing their tests to run in the host-tested DTB module.
- Two host unit tests cover complete string properties, supported PSCI compatible lists, unterminated values, suffix bytes and empty list entries.

The migration is present in commits [fb155d5](https://github.com/danimesq/kernel/commit/fb155d52000938d9025229e2f6ec00b4563b4392), [63c4a3d](https://github.com/danimesq/kernel/commit/63c4a3d92b20c756bb060991674a06b616305663), [f876591](https://github.com/danimesq/kernel/commit/f876591d01b289d4634c031e11714cc1b4635f86), [29f7880](https://github.com/danimesq/kernel/commit/29f7880d967aa90a782e3fe979934c9ce6c3c6c0) and [51a6573](https://github.com/danimesq/kernel/commit/51a65735d7a3f8bcc4ceda17a744d1c406184772). The PSCI source and shared string-decoder tests passed full kernel workflow [50579820467](https://github.com/danimesq/kernel/actions/runs/50579820467).

This is an adjacent boot-time parser hardening step, not part of the GIC adversarial fixture matrix and not proof that all ARMv7 boot-time FDT consumers are migrated.

### 🌈 GICv2 register-pair validation: initial adversarial slice

The GICv2 parser now uses `first_two_fallible_reg_entries` from the shared DTB module before translating or touching either register window.

The helper reads the first two `reg` entries through `FallibleFdtNode::reg()` and returns `FdtError::InvalidPropertyValue` if the property is missing or incomplete. It performs no MMIO reads or writes.

Host tests use the existing `mmio.dtb` fixture to verify:
- a valid pair of register regions;
- rejection when `reg` is absent;
- rejection when only one region is present.

Commits: [46758e6](https://github.com/danimesq/kernel/commit/46758e67dac9d6de002c865c27730e65a1439748) and [1d92bb8](https://github.com/danimesq/kernel/commit/1d92bb8aa2c227f8bedd5bf8536bef77f7c93c55).

This is intentionally partial. Host tests passed 59 cases with 0 failures (one pre-existing isolated test remains filtered), the full AArch32 kernel built and linked, ELF metadata validated, and the Cortex-A7 QEMU smoke passed in workflow [50580012980](https://github.com/danimesq/kernel/actions/runs/50580012980). Malformed/truncated property bytes, malformed ancestor `ranges`, non-covering ranges and `PHYS_OFFSET` overflow remain open.

### 🌈 Runtime IRQ bounds

The audit branch uses checked access in:

- `IrqChipCore::irq_eoi`, `irq_enable` and `irq_disable`;
- `irq_to_virq` and `trigger_virq`;
- IRQ registration and reservation;
- ARMv7 root-controller acknowledge/EOI;
- generic-timer controller and descriptor lookup;
- GIC descriptor allocation and virtual-IRQ arithmetic.

Invalid internal indices fail closed instead of indexing outside the relevant table or vector.

## 🌈 Validation evidence

- QEMU production userspace smoke: bootloader workflow [49550920303](https://github.com/danimesq/bootloader/actions/runs/49550920303), full-kernel job [152564667990](https://github.com/danimesq/bootloader/actions/runs/49550920303/job/152564667990), passed on 2026-12-15. The production loader and real ARMv7 kernel booted a dedicated userspace ELF fixture through RedoxFS. The serial trace confirms User Mode entry, `SYS_WRITE`, `SYS_FMAP`, writable userspace stack access, ProcScheme lifecycle operations, worker-context termination and allocator reclamation.
- This fixture is a targeted userspace test, not a normal Redox userspace distribution or proof of relibc/application compatibility. It is single-core QEMU `virt` evidence, not H3 hardware or SMP evidence.
- The code-bearing MMIO follow-up commit [465b425](https://github.com/danimesq/kernel/commit/465b425a51ab3374ba884582e59cced3ffa95104) passed the pinned ARMv7 toolchain audit [50578730383](https://github.com/danimesq/kernel/actions/runs/50578730383) and the full kernel workflow [50578730409](https://github.com/danimesq/kernel/actions/runs/50578730409). Every step succeeded, including host tests, complete AArch32 kernel check, ELF link/metadata validation and the Cortex-A7 QEMU smoke boot.
- PSCI NoPanic discovery and the shared host-tested FDT string decoders passed the full kernel workflow [50579820467](https://github.com/danimesq/kernel/actions/runs/50579820467).
- For GICv2 register-pair decoding, 59 host tests passed with 0 failures (one pre-existing isolated test filtered), the complete AArch32 kernel check passed, the ELF linked and validated, and Cortex-A7 QEMU smoke passed on source commit [1d92bb8](https://github.com/danimesq/kernel/commit/1d92bb8aa2c227f8bedd5bf8536bef77f7c93c55): workflow [50580012980](https://github.com/danimesq/kernel/actions/runs/50580012980).
- The exact current PR head at the time of this document refresh passed toolchain audit [50580058779](https://github.com/danimesq/kernel/actions/runs/50580058779); its full kernel workflow [50580058768](https://github.com/danimesq/kernel/actions/runs/50580058768) was being repeated for the documentation-only refresh.

## 🌈 Remaining blockers

1. **Adversarial FDT fixtures:** add malformed/truncated header, node and property fixtures; missing/duplicate/reserved phandles; malformed inherited parents; missing/zero/unsupported `#interrupt-cells`; truncated `interrupts` and `interrupts-extended`; and self/cyclic controller graphs. Assert explicit error outcomes. Use `catch_unwind` in host tests where unwind support is available to distinguish a returned error from an accidental panic.
2. **Remaining GIC/MMIO negative fixtures:** absent `reg` and a one-entry `reg` are now covered. Still add malformed/truncated property bytes, malformed `ranges`, overflowing child/parent windows, non-covering ranges and `PHYS_OFFSET` overflow.
3. **Negative QEMU gate:** boot a deliberately malformed IRQ-DTB fixture and require a controlled error/rejection without a kernel panic. A successful normal boot alone does not prove malformed input handling.
4. **Other architectures:** AArch64 GIC/BCM and RISC-V PLIC/HLIC still use legacy panic-mode FDT/controller paths. A repository-wide no-panic claim requires separate migrations and tests.
5. **Adjacent boot-time FDT consumers:** PSCI discovery is now migrated on this branch. Audit remaining ARMv7 boot-time consumers separately; do not infer a platform-wide guarantee from the PSCI change.

SMP interrupt routing and physical Orange Pi validation remain separate evidence gates.

## 🌈 Completion rule

The ARMv7 IRQ implementation may be described as using a fallible parser path once its exact-commit CI is green. Do not call the entire IRQ subsystem, every architecture, or all boot-time FDT parsing panic-free until the adversarial fixtures, malformed-DTB QEMU gate and non-ARM backend migrations are complete.
