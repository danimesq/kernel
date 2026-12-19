# 🌈 ARMv7 IRQ no-panic audit

## 🌈 Audit checkpoint: 2026-12-19

This document separates three different guarantees:

1. FDT graph parsing rejects malformed input through fallible parsing and `Result`.
2. Runtime IRQ dispatch rejects invalid descriptor/controller indices rather than indexing vectors unchecked.
3. The entire controller-initialization path never invokes a panic-mode parser for untrusted FDT input.

The first guarantee was substantially implemented on 2026-12-13. This audit branch advances the second. The third is **not complete** and must remain an explicit blocker.

## 🌈 Work already present before this checkpoint

The current `src/dtb/irqchip.rs` graph-discovery code uses `FallibleFdt` / `FallibleFdtNode` and propagates errors for:

- interrupt-controller markers, compatible strings and phandles;
- duplicate, missing, malformed and unresolved controller phandles;
- `#interrupt-cells` validation;
- legacy `interrupts` and `interrupts-extended` decoding, including truncation;
- inherited `interrupt-parent` resolution;
- controller self-edges, invalid graph indices and cycles;
- controller translation failures and translated virtual IRQs outside the descriptor table.

Relevant changes from 2026-12-13 include:

- [2a4b653](https://github.com/danimesq/kernel/commit/2a4b65394abb74caf5365d4ff1ab2ef4dded424b) — controller graph validation.
- [064471d](https://github.com/danimesq/kernel/commit/064471def14278d2f0fd72e716bd3cf85b354509) — fallible FDT decoding for ARMv7 IRQ setup.
- [fc98ab2](https://github.com/danimesq/kernel/commit/fc98ab2f5ca11cbad4c5611e7b38dbb58c24fcf1) — NoPanic FDT traversal.
- [0ad1c88](https://github.com/danimesq/kernel/commit/0ad1c888c5baa03a8129757fa462ff0259930623) — preserve the FDT node lifetime while resolving IRQ providers.
- [76a1d83](https://github.com/danimesq/kernel/commit/76a1d83d6c3037d23e3c0888ae1620149a01f51a) — tie ARMv7 interrupt lookup to the FDT lifetime.

The graph builder itself no longer contains explicit `unwrap()`, `expect()` or `panic!()` calls. That fact alone does not make every backend or interrupt-dispatch path panic-free.

## 🌈 Changes in this audit branch

The following runtime boundaries now use checked access:

- `IrqChipCore::irq_eoi`, `irq_enable` and `irq_disable` reject out-of-range virtual IRQs and missing controller indices.
- `irq_to_virq` validates the controller index before calling the backend.
- `trigger_virq` checks the descriptor and child-controller index before dispatch.
- IRQ registration and reservation paths use checked descriptor access.
- ARMv7 root-controller acknowledge/EOI no longer index the controller vector directly. A missing or stale root index is treated as no valid acknowledge source.
- The architected timer validates the resolved controller index before translating its interrupt.
- GIC descriptor-range setup clips to the available descriptor table and uses checked arithmetic.

These changes make malformed or inconsistent runtime indices fail closed instead of becoming an out-of-bounds panic.

## 🌈 Remaining blockers before claiming complete no-panic initialization

The controller trait still exposes the legacy signature:

```rust
fn irq_init(
    &mut self,
    fdt_opt: Option<&Fdt>,
    irq_desc: &mut [IrqDesc; 1024],
    ic_idx: usize,
    irq_idx: &mut usize,
) -> Result<()>;
```

`Fdt` is the panic-mode parser alias. The graph scan uses `FallibleFdt`, but the backend callback still receives the legacy parser. In the ARMv7 path, GIC discovery still calls `Fdt::all_nodes()`, and generic-timer discovery still calls `Fdt::all_compatible()`. Root-node lookup also uses the legacy `Fdt` API. The controller hook must be migrated before the entire initialization path can be called non-panicking.

Other architectures have independent legacy IRQ backends with panic-prone parsing as well. Examples visible in the current tree include AArch64 GIC/BCM controller parsing and RISC-V PLIC/HLIC setup. A repository-wide claim requires auditing those paths too; ARMv7-only evidence must not be generalized to them.

## 🌈 Completion plan

### 🌈 1. Make the parser contract fallible end-to-end

- Change the controller initialization contract to receive `Option<&FallibleFdt>`.
- Keep the same FDT instance/lifetime for node lookup, parent resolution, register parsing and translation.
- Convert each controller backend to `FallibleFdtNode` operations and explicit `Result` propagation.
- Remove `unwrap()`, `expect()`, panic-mode typed property reads and unchecked indexes from every input-dependent initialization path.
- Make GIC register decoding, bus-range translation, root-controller discovery and generic-timer discovery fallible.
- Keep invariant panics, if any, clearly separate from failures caused by device-tree bytes.

### 🌈 2. Add adversarial FDT fixtures

Each malformed fixture must return a defined error and must not panic:

- malformed/truncated FDT node/property data;
- missing, duplicate, reserved or malformed phandles;
- missing, zero, greater-than-three or incorrectly encoded `#interrupt-cells`;
- truncated legacy `interrupts` specifiers;
- truncated `interrupts-extended` phandles/specifiers;
- unresolved parents, non-controller parents and malformed inherited parents;
- self-parent edges and multi-node graph cycles;
- absent or malformed GIC `reg` data;
- invalid `ranges` translations and out-of-window MMIO addresses;
- missing root interrupt-parent and invalid root-controller indices;
- virtual IRQ and controller indices at, below and above their valid boundaries.

Tests should assert the precise error class where practical, not merely that the parser returned some error. Host tests should also wrap malformed-input cases in `catch_unwind` where unwind support is available, so an accidental panic is reported distinctly from a returned error.

### 🌈 3. Make CI prove the contract

Require all of the following before closing this audit:

- host unit tests for valid and malformed FDT/IRQ graphs;
- AArch32 kernel compilation with the fallible controller API;
- target-gated tests for the ARMv7 GIC and generic timer decoder;
- full production-loader QEMU boot with the existing userspace syscall/Proc lifecycle smoke;
- a negative QEMU fixture proving that malformed IRQ metadata is rejected without reaching a kernel panic.

The QEMU tests remain single-core. SMP interrupt routing and physical-board validation are separate evidence gates.

## 🌈 Completion rule

Do not mark the whole IRQ path "panic-free" merely because `src/dtb/irqchip.rs` contains no explicit panic calls or because a normal QEMU boot passes. Close the audit only after the backend parser contract, all input-derived indices, adversarial fixtures and required CI jobs are covered.
