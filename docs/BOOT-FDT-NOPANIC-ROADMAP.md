# 🌈 Boot-Time FDT NoPanic Roadmap

## 🌈 Purpose

Track the remaining work required to make boot-time Device Tree (FDT) discovery reject malformed input through explicit errors instead of reaching panic-mode typed parsers.

This roadmap deliberately separates:

1. the ARMv7 IRQ path already migrated to `FallibleFdt` on the audit branch;
2. adjacent ARMv7 boot-time consumers such as PSCI;
3. adversarial malformed-DTB coverage and a negative QEMU gate;
4. independent AArch64 and RISC-V backend migrations.

A successful normal boot with a valid DTB is not proof that malformed DTB input is panic-safe.

## 🌈 Current baseline

- ARMv7 IRQ graph discovery uses `FallibleFdt` / `FallibleFdtNode`.
- ARMv7 GICv2 initialization uses the fallible controller callback and fallible `reg` / `ranges` translation.
- ARMv7 generic-timer and root interrupt-parent discovery use the NoPanic FDT view.
- Runtime IRQ descriptor/controller accesses use checked lookups on the audit branch.
- Generic `translate_mmio_address_fallible` has host regression coverage for nested and identity ranges, exact boundaries, out-of-range spans, zero-length regions and address-span overflow.
- Production QEMU userspace smoke passed on 2026-12-15; it verifies a dedicated ARM userspace fixture, not a full Redox distribution.

The code and scope boundary are recorded in [ARMV7-IRQ-NOPANIC-AUDIT.md](ARMV7-IRQ-NOPANIC-AUDIT.md).

## 🌈 Work sequence

### 🌈 0. Adjacent ARMv7 boot consumer: PSCI

**Status: PSCI source and host-tested string decoders validated; exact current branch-head recheck pending.**

The first increment is now implemented on this branch:

- `psci::init()` obtains the immutable boot DTB through `fallible_global_dtb()`.
- Node traversal and `compatible` / `method` property reads use the NoPanic parser and bounded raw bytes.
- Unterminated or malformed compatible lists, malformed/missing methods and duplicate PSCI nodes leave the conduit unavailable.
- Exact `hvc\0` and `smc\0` values are accepted; prefixes, trailing bytes and unsupported methods are rejected.
- The HVC/SMC firmware invocation and version negotiation are unchanged.
- The bounded string decoders are shared in `src/dtb/mod.rs`, so their unit tests are part of the host-tested DTB module rather than hidden behind the ARM-only architecture module.
- Two host unit tests cover complete NUL-terminated strings, valid compatible lists, unterminated values, extra suffix bytes and empty list entries.

Implementation commits: [fb155d5](https://github.com/danimesq/kernel/commit/fb155d52000938d9025229e2f6ec00b4563b4392), [63c4a3d](https://github.com/danimesq/kernel/commit/63c4a3d92b20c756bb060991674a06b616305663), [f876591](https://github.com/danimesq/kernel/commit/f876591d01b289d4634c031e11714cc1b4635f86), [29f7880](https://github.com/danimesq/kernel/commit/29f7880d967aa90a782e3fe979934c9ce6c3c6c0) and [51a6573](https://github.com/danimesq/kernel/commit/51a65735d7a3f8bcc4ceda17a744d1c406184772).

The PSCI migration is included in the exact-head ARMv7 validation below. It migrates PSCI discovery only; it does not claim that every ARMv7 boot-time FDT consumer is migrated.

### 🌈 1. GICv2 MMIO and `reg` adversarial fixtures

**Synthetic fixture matrix added and exact-head host/AArch32 validation passed.** The GICv2 path calls the shared `first_two_fallible_reg_entries` helper before translating either MMIO window. The new fixture builder creates a real synthetic DTB with a complete `arm,gic-400` node, its two register windows and an ancestor bus `ranges` property.

The existing `mmio.dtb` coverage remains, and the synthetic GIC fixture now verifies:
- both valid distributor and CPU-interface windows decode and translate through the production helpers;
- truncated `reg` bytes, a single window and a partial trailing cell return an error;
- an ancestor `ranges` property with a valid record plus an incomplete trailing record is rejected;
- a complete, valid but non-covering range returns `Ok(None)`, distinct from malformed input;
- malformed cases return through `Result` under `catch_unwind`, with no panic.

The pinned `fdt` crate's `RangesIter` stops when it reaches an incomplete final record. The production `translate_mmio_address_fallible` now checks the raw `ranges` byte length against the child bus and parent address-cell geometry before invoking that iterator.

Implementation commits: [17294c0](https://github.com/danimesq/kernel/commit/17294c0a2efd7d785bad1d779b4198af6e753ba5) and [564acc1](https://github.com/danimesq/kernel/commit/564acc1b756702447b2fa01fedf5ed70cff76d25). At this checkpoint, exact-head kernel workflow [50581340398](https://github.com/danimesq/kernel/actions/runs/50581340398) had passed host tests, AArch32 check/link and ELF metadata validation; its standalone Cortex-A7 smoke was still in progress.

The `PHYS_OFFSET` item is now covered by `translate_armv7_mmio_address_fallible`, which composes the production FDT range translator with the ARMv7 direct-map offset and enforces the 32-bit virtual-address ceiling for the entire MMIO window. Synthetic GIC coverage accepts a window ending exactly at `0xFFFF_FFFF` and rejects both base-address addition overflow and a last-byte overflow. Exact-head validation passed on [4a08b0a](https://github.com/danimesq/kernel/commit/4a08b0a2b31f785c9737c9e1c1914cd7f92992d5): kernel workflow [50582762734](https://github.com/danimesq/kernel/actions/runs/50582762734) passed host regressions, the full AArch32 kernel check, ELF link/metadata validation and Cortex-A7 QEMU smoke; toolchain audit [50582762705](https://github.com/danimesq/kernel/actions/runs/50582762705) also passed.

### 🌈 2. FDT and IRQ graph adversarial fixtures

**Core IRQ graph and topology matrix implemented and passing on the host.** The production parser now lives in architecture-independent `src/dtb/irqgraph.rs`, while `src/dtb/irqchip.rs` retains controller integration and compatibility exports. CI runs the same production decoder without enabling an architecture-specific hardware backend.

The synthetic DTB matrix currently covers:
- valid inherited `interrupt-parent` with legacy `interrupts`;
- valid explicit provider through `interrupts-extended`;
- truncated, reserved and unresolved inherited parent references;
- missing, conflicting and duplicate phandles;
- missing, empty, zero, unsupported and malformed `#interrupt-cells`;
- missing/non-empty interrupt-controller marker;
- partial legacy and extended payloads;
- legacy one-, two- and three-cell decoding;
- malformed input returns `Err` without unwind, checked with `catch_unwind`.

The production topological-order algorithm is also tested for parent-before-child ordering, distinct multiple parents, disconnected roots, duplicate-edge de-duplication, invalid indices, self-edges and two-/three-node cycles.

Remaining parser-level work is explicit: malformed FDT headers/structure blocks, malformed property/string-table encodings, a broader compatible-string list matrix, and additional multi-provider/nexus cases. The current tests are not a blanket proof for every malformed DTB.


### 🌈 3. Prove errors are returned instead of panics

- Run malformed fixtures through the production fallible entry points.
- Use `catch_unwind` in host tests where unwind support is available, and assert both that execution did not unwind and that the expected error was returned.
- Keep parser errors separate from internal invariant failures.
- Audit the complete input-dependent call chain, including helpers called by the FDT crate and typed property decoders.
- Search for `unwrap()`, `expect()`, `panic!()`, unchecked indexing and panic-mode typed-property reads only as an audit aid; a text search is not itself proof.

### 🌈 4. Negative production QEMU gate

**Implemented and passing in bootloader PR [#3](https://github.com/danimesq/bootloader/pull/3).**

The new fixture generator dumps the QEMU `virt` device tree used by the production test, changes only the GICv2 node's `reg` property to retain a single register window, then recompiles the DTB for `-dtb`. This leaves the memory map, PL011, VirtIO and other QEMU-generated nodes intact.

The production kernel emits the stable serial marker `ARMV7: FDT IRQ CONTROLLER INIT REJECTED` only after the fallible IRQ initialization path returns an error. The full-kernel QEMU runner has a separate `negative-gic-reg` mode and requires:
- production-loader entry and handoff markers;
- real kernel `KMAIN` entry followed by the IRQ rejection marker;
- no `KERNEL PANIC`, unhandled ARMv7 data abort or successful `GICv2 initialized` marker;
- the QEMU process to remain alive until the bounded timeout, so an early silent exit is not accepted as a pass.

The valid-DTB production userspace smoke remains a separate required step in the same workflow. The initial run [50581460504](https://github.com/danimesq/bootloader/actions/runs/50581460504) exposed a test-harness ordering bug: the rejection marker was required after KMAIN even though GIC discovery correctly happens during device initialization. The gate now requires `DEVICES INIT < FDT IRQ CONTROLLER INIT REJECTED < DEVICES READY < KMAIN HANDOFF < KMAIN ENTERED`, rejects panic/data-abort/GIC-success markers, and requires QEMU to remain alive until its bounded timeout. Corrected workflow [50581727810](https://github.com/danimesq/bootloader/actions/runs/50581727810) passed all jobs, including the negative controlled-rejection step.

### 🌈 Exact-head ARMv7 validation

The expanded IRQ graph parser/topology fixtures, full ARMv7 kernel check, linked ELF and ELF metadata validation all passed on source head [fae5f76](https://github.com/danimesq/kernel/commit/fae5f766d02189fb59d76356bf6c051c86e2b598). Kernel workflow [50585747026](https://github.com/danimesq/kernel/actions/runs/50585747026) completed successfully, including the Cortex-A7 QEMU smoke, artifact upload and final gate enforcement. The pinned nightly/toolchain audit [50585747023](https://github.com/danimesq/kernel/actions/runs/50585747023) also passed.

The corrected production-loader malformed-GIC QEMU gate passed in bootloader workflow [50581727810](https://github.com/danimesq/bootloader/actions/runs/50581727810). This validates rejection and continued initialization on QEMU, not physical-board behavior.

### 🌈 5. Separate architecture migrations

These are explicit future workstreams, not implied by the ARMv7 result. The source-level inventory, exact legacy call sites and recommended implementation order are recorded in [FDT-IRQ-ARCHITECTURE-MIGRATIONS.md](FDT-IRQ-ARCHITECTURE-MIGRATIONS.md).


- **AArch64 GIC / BCM:** migrate GIC and BCM controller discovery, register parsing, interrupt-parent resolution and controller initialization from panic-mode `Fdt` APIs to `FallibleFdt`; add controller-specific malformed-DTB tests.
- **RISC-V PLIC / HLIC:** migrate PLIC/HLIC discovery, register/range parsing, interrupt-cell decoding and controller initialization to the fallible parser contract; add malformed-DTB and invalid-index tests.
- **Shared controller interface:** after each backend has migrated, consider removing or tightly isolating the legacy `irq_init(Option<&Fdt>, ...)` callback. Do not remove it before all users have been migrated.
- **Cross-architecture CI:** require the relevant target builds and host parser fixtures for each backend. ARMv7 evidence must not be generalized to AArch64 or RISC-V.

### 🌈 6. Closeout criteria

Do not declare boot-time FDT parsing or the whole IRQ subsystem panic-free until:

- ARMv7 PSCI and the targeted IRQ/GIC consumers use fallible discovery;
- the GIC/MMIO and currently implemented IRQ graph/topology adversarial matrices pass;
- malformed fixtures demonstrate returned errors rather than unwinds for the covered cases, while malformed FDT header/string-table and additional nexus cases remain open;
- positive and negative production QEMU gates pass;
- AArch64 GIC/BCM and RISC-V PLIC/HLIC have their own completed migrations and evidence;
- legacy panic-mode entry points are either removed or demonstrably unreachable for untrusted boot-time DTB data.

SMP interrupt delivery, physical Orange Pi validation and a complete Redox userspace distribution are separate milestones.

## 🌈 Scope discipline

Keep the ARMv7 adversarial work on the existing `audit/armv7-irq-no-panic-20261219` line. Handle AArch64 and RISC-V as separate, reviewable increments that preserve their existing behavior and history. Do not combine unrelated platform migrations merely to make a repository-wide checklist appear complete.
