# 🌈 ARMv7 IRQ no-panic audit

## 🌈 Audit checkpoint: 2026-12-20

This audit is paired with [BOOT-FDT-NOPANIC-ROADMAP.md](BOOT-FDT-NOPANIC-ROADMAP.md), which tracks the broader boot-time FDT hardening sequence and separate AArch64/RISC-V migrations.

This audit separates three guarantees that must not be conflated:

1. Malformed FDT IRQ graph data is rejected through fallible parsing and `Result`.
2. ARMv7 controller discovery and initialization use the NoPanic FDT view end-to-end.
3. Runtime IRQ dispatch rejects invalid descriptor and controller indices rather than panicking on unchecked access.

The three ARMv7 implementation paths are present on this audit branch. The IRQ property/graph and topology matrices now run on the host, and exact-head CI has passed AArch32 check/link/ELF plus the Cortex-A7 smoke. AArch64, RISC-V and physical hardware remain separate work. PR [#15](https://github.com/danimesq/kernel/pull/15) is still a draft and has not been merged into `main`.

## 🌈 Implemented on this branch

### 🌈 Fallible IRQ graph discovery

`src/dtb/irqgraph.rs` contains the architecture-independent fallible parser used by `src/dtb/irqchip.rs`. The controller-facing module supplies the hardware adapter and retains compatibility exports. The shared parser covers:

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

The host adversarial matrix now drives the production parser through synthetic DTBs and verifies both successful decoding and explicit rejection without unwinding:

- inherited `interrupt-parent` plus legacy `interrupts`;
- explicit `interrupts-extended` provider resolution;
- truncated, reserved and unresolved parent references;
- missing, conflicting and duplicate phandles;
- missing, empty, zero, unsupported and malformed `#interrupt-cells`;
- absent/non-empty `interrupt-controller` markers;
- partial legacy and extended interrupt payloads;
- legacy one-, two- and three-cell decoding;
- topological order with multiple parents and disconnected roots, duplicate-edge de-duplication, invalid indices, self-edges and two-/three-node cycles.

Malformed parser cases use `catch_unwind` and assert that the production entry point returns an error rather than unwinding. The topological-order tests also run against the extracted production algorithm, not a duplicate test implementation.

The new architecture-independent module is enabled for host unit tests without forcing the hardware-specific `dtb` configuration. CI runs it with:

```bash
cargo test --bin kernel --no-default-features irqgraph -- --test-threads=1 --nocapture
```

Remaining parser-test gaps are malformed FDT headers/structure blocks, malformed property header/string-table encodings, a broader compatible-string matrix and additional multi-provider/nexus cases. The current matrix is substantial, but it is not a proof for every possible malformed FDT byte stream.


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

### 🌈 GICv2 register-pair and ancestor-ranges adversarial fixtures

The GICv2 parser uses `first_two_fallible_reg_entries` from the shared DTB module before translating or touching either register window. The helper reads the first two `reg` entries through `FallibleFdtNode::reg()`, returns `FdtError` for missing or incomplete data, and performs no MMIO reads or writes.

The existing `mmio.dtb` fixture continues to cover a valid pair, absent `reg` and a single region. A new synthetic FDT builder now creates a complete `/soc/interrupt-controller@8000000` node with `compatible = "arm,gic-400"`, the interrupt-controller properties, a two-window `reg`, and an ancestor `ranges` entry. The added tests exercise the production helpers, not a test-only decoder:

- valid distributor and CPU-interface windows both decode and translate;
- truncated `reg` bytes, a single register window and a partial trailing cell return `FdtError::InvalidPropertyValue`;
- a valid ancestor range followed by an incomplete trailing range record is rejected;
- a complete but non-covering ancestor range returns `Ok(None)`, keeping “no mapping” distinct from malformed input;
- malformed cases are wrapped in `catch_unwind` to assert that the helpers return instead of unwinding.

The pinned `fdt` crate's `RangesIter` can stop at an incomplete trailing record without reporting it. The production `translate_mmio_address_fallible` now validates the raw `ranges` byte length against the bus and parent cell geometry before iterating, closing that silent-truncation gap.

Implementation commits: [17294c0](https://github.com/danimesq/kernel/commit/17294c0a2efd7d785bad1d779b4198af6e753ba5) and [564acc1](https://github.com/danimesq/kernel/commit/564acc1b756702447b2fa01fedf5ed70cff76d25). Exact-head validation for the expanded parser/topology matrix and ARMv7 kernel passed at [fae5f76](https://github.com/danimesq/kernel/commit/fae5f766d02189fb59d76356bf6c051c86e2b598): [kernel workflow 50585747026](https://github.com/danimesq/kernel/actions/runs/50585747026) and pinned toolchain audit [50585747023](https://github.com/danimesq/kernel/actions/runs/50585747023) both completed successfully, including AArch32 check, ELF link/metadata and Cortex-A7 QEMU smoke.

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
- The new synthetic GIC fixture matrix and raw `ranges` alignment check are on source head [564acc1](https://github.com/danimesq/kernel/commit/564acc1b756702447b2fa01fedf5ed70cff76d25). Workflow [50581340398](https://github.com/danimesq/kernel/actions/runs/50581340398) had passed host tests, the AArch32 kernel check/link and ELF metadata validation; its Cortex-A7 smoke step was still running at the time of this document update.
- The separate production-loader negative test is implemented in bootloader PR [#3](https://github.com/danimesq/bootloader/pull/3). Its initial workflow [50581460504](https://github.com/danimesq/bootloader/actions/runs/50581460504) recorded the expected kernel trace but failed because the runner compared the rejection marker against `KMAIN ENTERED` in the wrong order. Device initialization correctly rejects the GIC before the KMAIN handoff. The gate was corrected to require `DEVICES INIT < FDT IRQ CONTROLLER INIT REJECTED < DEVICES READY < KMAIN HANDOFF < KMAIN ENTERED`, while rejecting panic/data-abort/GIC-success markers and requiring QEMU to remain alive until the bounded timeout. The corrected production-loader workflow [50581727810](https://github.com/danimesq/bootloader/actions/runs/50581727810) passed all jobs, including the controlled-rejection gate.
- The exact source head [fae5f76](https://github.com/danimesq/kernel/commit/fae5f766d02189fb59d76356bf6c051c86e2b598) passed the full ARMv7 pipeline: host IRQ graph/topology tests, host regressions, complete AArch32 check, kernel ELF link, ELF metadata validation, Cortex-A7 smoke, artifact upload and final gate enforcement in workflow [50585747026](https://github.com/danimesq/kernel/actions/runs/50585747026). The pinned nightly/toolchain audit also passed in [50585747023](https://github.com/danimesq/kernel/actions/runs/50585747023).

## 🌈 Remaining work and scope boundaries

1. **Additional FDT parser adversarial coverage:** malformed headers/structure blocks, property header/string-table encodings, compatible-string lists and more complex interrupt nexus/multi-provider arrangements remain to be added. The current IRQ graph and GIC/MMIO matrices do not cover every malformed FDT byte stream.
2. **Architecture migrations:** AArch64 GICv2/GICv3/BCM and RISC-V HLIC/PLIC/CLINT remain on their legacy parser paths. The concrete source inventory and dependency-aware order are documented in [FDT-IRQ-ARCHITECTURE-MIGRATIONS.md](FDT-IRQ-ARCHITECTURE-MIGRATIONS.md). They have not been migrated or validated by the ARMv7 run.
3. **Adjacent ARMv7 consumers:** PSCI discovery is migrated, but this audit does not claim every ARMv7 boot-time FDT consumer has been audited. Continue reviewing each input-dependent consumer separately.
4. **Physical hardware and SMP:** no Orange Pi H3 physical-board validation or SMP interrupt-routing validation was performed here. The successful boot evidence is QEMU Cortex-A7 `virt`, single-core smoke evidence.

The negative production QEMU GIC-rejection gate is no longer blocked; it passed in bootloader workflow [50581727810](https://github.com/danimesq/bootloader/actions/runs/50581727810). The ARMv7 full-kernel QEMU smoke and exact-head build gates passed in kernel workflow [50585747026](https://github.com/danimesq/kernel/actions/runs/50585747026).


## 🌈 Completion rule

The ARMv7 IRQ implementation may be described as using a fallible parser path once its exact-commit CI is green. Do not call the entire IRQ subsystem, every architecture, or all boot-time FDT parsing panic-free until the adversarial fixtures, malformed-DTB QEMU gate and non-ARM backend migrations are complete.
