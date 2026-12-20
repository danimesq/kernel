# 🌈 FDT IRQ architecture migration audit

## 🌈 Checkpoint: 2026-12-20

This document records the source-level audit for architectures outside the ARMv7 work in [PR #15](https://github.com/danimesq/kernel/pull/15). It is an implementation map, not a claim that AArch64 or RISC-V is already migrated.

The shared fallible graph parser now lives in `src/dtb/irqgraph.rs`. It is independent of controller MMIO and can be exercised by host unit tests. `src/dtb/irqchip.rs` remains the controller-facing layer: it imports the shared parser, owns the runtime controller list and re-exports the compatibility surface used by existing ARMv7 callers.

The trait currently retains both callbacks:

- `irq_init(Option<&Fdt>, ...)` is the legacy panic-mode path.
- `irq_init_fallible(Option<&FallibleFdt>, ...)` defaults to an explicit error until a backend overrides it.

The dispatch change must remain architecture-scoped. Do not route an architecture through the fallible callback until every controller registered for that target has a correct implementation.

## 🌈 AArch64 audit

The current AArch64 interrupt-controller modules still contain legacy parser calls:

| Backend / file | Current input-dependent operations to migrate |
|---|---|
| GICv2, `src/arch/aarch64/device/irqchip/gic.rs` | `node.reg().unwrap()`; `translate_mmio_address(...).unwrap()`; legacy `irq_init` parses through `Fdt`. |
| GICv3, `src/arch/aarch64/device/irqchip/gicv3.rs` | `node.reg().unwrap()`; redistributor translation uses `unwrap()`; `#redistributor-regions` has a fallback-to-one path that should distinguish absence from malformed encoding. |
| BCM2835, `src/arch/aarch64/device/irqchip/irq_bcm2835.rs` | register iteration and MMIO translation unwrap; `interrupt-parent` decoding, `get_interrupt`, controller lookup and `irq_xlate` unwrap; legacy `irq_init` unwraps the optional FDT. |
| BCM2836, `src/arch/aarch64/device/irqchip/irq_bcm2836.rs` | register iteration, MMIO translation and the legacy optional-FDT path unwrap. |
| Shared discovery, `src/arch/aarch64/device/irqchip/mod.rs` | root-node lookup for inherited `interrupt-parent` uses `unwrap()`. |

### 🌈 AArch64 migration order

1. Add fallible node discovery and raw-property validation for the shared AArch64 controller-selection path.
2. Implement `irq_init_fallible` for the controller backends actually registered on the target: GICv2, GICv3, BCM2835 and BCM2836. Unsupported hardware must be rejected explicitly, not silently routed through a legacy parser.
3. Make `reg` entry count, cell geometry, full-span translation and redistributor-region counts explicit validation contracts.
4. Migrate inherited and extended interrupt-parent decoding to the shared `irqgraph` parser; check controller indices and translated virtual IRQ bounds before indexing descriptor tables.
5. Only after all registered backends compile and pass tests, switch AArch64 dispatch to the fallible callback.

Required evidence: malformed synthetic DTB tests for each register layout and parent relationship, AArch64 target check/link, and a QEMU `virt` boot using the relevant GIC model. QEMU success must be recorded separately from physical-board validation.

## 🌈 RISC-V audit

The RISC-V interrupt stack has a dependency that makes the migration order important: PLIC setup needs the HLIC mapping for the boot hart.

| Backend / file | Current input-dependent operations to migrate |
|---|---|
| PLIC, `src/arch/riscv64/device/irqchip/plic.rs` | `fdt_opt.unwrap()`; phandle resolution and `reg`/MMIO translation unwrap; `riscv,ndev` parsing unwrap; boot-hart HLIC lookup uses `expect()`; descriptor/register setup uses unchecked assumptions. |
| HLIC, `src/arch/riscv64/device/irqchip/hlic.rs` | optional FDT unwrap; `/cpus` lookup unwrap; CPU node resolution uses `expect()`; CPU `reg` parsing unwraps. |
| CLINT/timebase, `src/arch/riscv64/device/irqchip/mod.rs` | common timebase frequency, CLINT node lookup, register discovery and initialization include unwrap-based assumptions. |

### 🌈 RISC-V migration order

1. Migrate HLIC CPU-node discovery first. Validate the `/cpus` node, each hart's `reg` encoding, hart-to-controller association and duplicate handler registration before changing any per-hart vector.
2. Add a fallible HLIC initialization callback and tests for absent CPUs, malformed `reg`, unresolved hart references and duplicate mappings.
3. Migrate PLIC discovery after HLIC exposes a validated boot-hart context. Validate `riscv,ndev`, register windows, context selection, descriptor capacity and all index arithmetic before writing controller state.
4. Add malformed-DTB tests for missing/unresolved PLIC phandles, invalid register regions, malformed device counts and missing HLIC contexts.
5. Migrate CLINT/timebase discovery as a separate adjacent boot-time consumer, with malformed timebase and register tests.
6. Switch RISC-V dispatch only after every registered HLIC/PLIC backend has implemented the fallible contract.

The `panic!` in HLIC interrupt acknowledge is a separate runtime behavior from FDT parsing. It needs its own implementation/unsupported-interrupt decision and must not be hidden by a parser migration.

## 🌈 Shared test contract

Every backend migration should reuse the host-tested `irqgraph` parser and add controller-specific tests for:

- absent, malformed, duplicated, reserved and unresolved phandles;
- invalid compatible strings and interrupt-controller markers;
- zero, unsupported, truncated or inconsistent cell counts;
- incomplete `reg` and `ranges` entries and full-span address overflow;
- inherited and extended parent relationships, repeated edges, self-edges and cycles;
- descriptor bounds, translated virtual IRQ bounds and invalid controller indices.

The host parser tests do not replace target compilation or QEMU. Target boot tests do not replace malformed-input tests. Physical hardware tests are an additional evidence class.

## 🌈 Physical validation boundary

The current automation proves behavior on QEMU Cortex-A7 `virt`, not on an Orange Pi H3 board. No physical-board validation was performed in this audit. A physical run must record the exact board DTB/source, kernel and bootloader revisions, serial log, controller initialization result, timer delivery and at least one real interrupt dispatch. Keep that evidence distinct from QEMU results.

## 🌈 Completion rule

Until these independent workstreams are implemented and validated, the no-panic claim is limited to the migrated ARMv7 path. This audit does not certify AArch64, RISC-V, SMP interrupt routing or physical hardware.
