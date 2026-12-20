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

The target build and test workflow must still pass on the resulting source head. This migrates PSCI discovery only; it does not claim that every ARMv7 boot-time FDT consumer is migrated.

### 🌈 1. GICv2 MMIO and `reg` adversarial fixtures

**Initial implementation added; host and AArch32 checks passed, QEMU smoke pending.** The GICv2 path now calls the shared `first_two_fallible_reg_entries` helper before translating either MMIO window. The helper returns a parsing error when `reg` is missing or has fewer than two entries, and performs no MMIO access. On code commit [1d92bb8](https://github.com/danimesq/kernel/commit/1d92bb8aa2c227f8bedd5bf8536bef77f7c93c55), host regression tests passed (59 passed, 0 failed, 1 pre-existing isolated test filtered), as did the complete AArch32 kernel check, ELF link/metadata validation and Cortex-A7 QEMU smoke. The full workflow [50580012980](https://github.com/danimesq/kernel/actions/runs/50580012980) completed successfully. A documentation-only refresh triggered another exact-head run; the latest toolchain audit [50580058779](https://github.com/danimesq/kernel/actions/runs/50580058779) passed, while the full kernel recheck [50580058768](https://github.com/danimesq/kernel/actions/runs/50580058768) was still in progress at this checkpoint.

The existing `mmio.dtb` fixture now exercises:
- a valid two-entry `reg` property at `/reserved-memory/buffers@3000`;
- a node with no `reg` property;
- a node with only one `reg` entry.

The implementation is recorded in [46758e6](https://github.com/danimesq/kernel/commit/46758e67dac9d6de002c865c27730e65a1439748) and [1d92bb8](https://github.com/danimesq/kernel/commit/1d92bb8aa2c227f8bedd5bf8536bef77f7c93c55). This is the first adversarial slice, not the complete matrix.

Next expand into malformed/truncated `reg` bytes, malformed ancestor `ranges`, non-covering windows and `PHYS_OFFSET` overflow.

Start with the remaining concrete register-decoding cases before expanding the entire IRQ graph:

- no GIC `reg` property;
- malformed or truncated `reg` property;
- no register entries;
- only one register entry when distributor and CPU interface are both required;
- malformed/truncated `ranges` at each ancestor;
- valid ranges that do not cover the complete register window;
- child and parent range-end arithmetic overflow;
- `PHYS_OFFSET` addition overflow;
- exact-end and one-byte-over boundary cases.

Tests must exercise the production parsing/translation helpers, not a test-only reimplementation. Keep MMIO register reads/writes out of host parser tests; malformed DTB input must be rejected before hardware access.

### 🌈 2. FDT and IRQ graph adversarial fixtures

Add synthetic DTB fixtures for:

- invalid/truncated FDT headers and structure blocks;
- malformed property headers, lengths and string-list termination;
- missing, duplicate, reserved, conflicting and unresolved phandles;
- absent, zero, greater-than-three and incorrectly encoded `#interrupt-cells`;
- truncated `interrupts` and `interrupts-extended` records;
- malformed or inherited `interrupt-parent` properties;
- a parent that is not an interrupt controller;
- self-parent edges, multi-node cycles and invalid graph references;
- invalid translated virtual IRQs and controller indices.

Assert the specific error/rejection outcome where practical. Do not merely assert that a generic error occurred when a more precise contract is available.

### 🌈 3. Prove errors are returned instead of panics

- Run malformed fixtures through the production fallible entry points.
- Use `catch_unwind` in host tests where unwind support is available, and assert both that execution did not unwind and that the expected error was returned.
- Keep parser errors separate from internal invariant failures.
- Audit the complete input-dependent call chain, including helpers called by the FDT crate and typed property decoders.
- Search for `unwrap()`, `expect()`, `panic!()`, unchecked indexing and panic-mode typed-property reads only as an audit aid; a text search is not itself proof.

### 🌈 4. Negative production QEMU gate

Add a test-only malformed DTB fixture to the production-loader QEMU path.

Acceptance criteria:

- the real loader passes the intentionally malformed DTB to the real kernel;
- the relevant FDT/IRQ initialization path emits a stable rejection marker;
- the path does not emit a kernel panic marker or enter a panic handler;
- initialization does not report the affected controller as successfully initialized;
- the test distinguishes controlled rejection from an early silent halt or a QEMU timeout;
- the existing valid-DTB production QEMU smoke remains a required independent positive gate.

The negative fixture must target a failure that can be injected without relying on arbitrary memory corruption. Prefer a malformed GIC `reg` or IRQ-controller property over an invalid top-level pointer.

### 🌈 5. Separate architecture migrations

These are explicit future workstreams, not implied by the ARMv7 result:

- **AArch64 GIC / BCM:** migrate GIC and BCM controller discovery, register parsing, interrupt-parent resolution and controller initialization from panic-mode `Fdt` APIs to `FallibleFdt`; add controller-specific malformed-DTB tests.
- **RISC-V PLIC / HLIC:** migrate PLIC/HLIC discovery, register/range parsing, interrupt-cell decoding and controller initialization to the fallible parser contract; add malformed-DTB and invalid-index tests.
- **Shared controller interface:** after each backend has migrated, consider removing or tightly isolating the legacy `irq_init(Option<&Fdt>, ...)` callback. Do not remove it before all users have been migrated.
- **Cross-architecture CI:** require the relevant target builds and host parser fixtures for each backend. ARMv7 evidence must not be generalized to AArch64 or RISC-V.

### 🌈 6. Closeout criteria

Do not declare boot-time FDT parsing or the whole IRQ subsystem panic-free until:

- ARMv7 PSCI and the targeted IRQ/GIC consumers use fallible discovery;
- the GIC/MMIO and IRQ graph adversarial matrices pass;
- malformed fixtures demonstrate returned errors rather than unwinds;
- positive and negative production QEMU gates pass;
- AArch64 GIC/BCM and RISC-V PLIC/HLIC have their own completed migrations and evidence;
- legacy panic-mode entry points are either removed or demonstrably unreachable for untrusted boot-time DTB data.

SMP interrupt delivery, physical Orange Pi validation and a complete Redox userspace distribution are separate milestones.

## 🌈 Scope discipline

Keep the ARMv7 adversarial work on the existing `audit/armv7-irq-no-panic-20261219` line. Handle AArch64 and RISC-V as separate, reviewable increments that preserve their existing behavior and history. Do not combine unrelated platform migrations merely to make a repository-wide checklist appear complete.
