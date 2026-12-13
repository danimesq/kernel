# FDT interrupt parsing: security review

## Status

This document records a defensive review of the ARMv7 interrupt-parent workaround in `src/dtb/mod.rs`. It is a risk assessment, not a security certification and not evidence that the implementation has already been hardened.

The workaround was introduced to resolve the effective interrupt parent for the QEMU ARMv7 generic timer when the pinned `repnop/fdt` parser does not provide the expected ancestor lookup behavior. The current implementation decodes the legacy `interrupts` property using the resolved parent node's `#interrupt-cells`.

Functional validation and security validation are separate. A green QEMU handoff test demonstrates the exercised boot path; it does not establish safe behavior for malformed or adversarial DTBs.

## Current implementation observations

The generic-timer path was partially hardened across commits `90419f7e6aa387364e4d4c1316e6062214dfe37e`, `1210e9b18f3b80f9a057e358ad0b955f696d9f3c`, `0d36300732b4d4589925aaecdbe582d39a73bb23`, `b02d6c20b68f867a673d3f2b5c5d9b41972bb1b8`, and `dde56f98d691a3d343eb7488106d18c67dcd6dc7`:

- `interrupt-parent`, `phandle`, `linux,phandle`, and `#interrupt-cells` are decoded from raw properties with exact four-byte length checks, avoiding the pinned parser's panic-mode typed-property decoder in this helper.
- Ancestor lookup follows the actual parent chain and resolves an explicit phandle only when exactly one node matches. Zero/all-ones phandles, conflicting `phandle`/`linux,phandle` values, duplicate references and malformed values fail closed.
- The ARMv7 `ic_for_chip()` lookup now consumes the same resolved inherited parent as the specifier decoder, instead of independently checking only a node-local or root-level property.
- The timer decoder requires an `interrupt-controller` marker, supports only 1–3 cells, rejects partial specifiers and out-of-range indices, uses checked arithmetic and slice `.get()`, and converts big-endian cells explicitly.
- `interrupts-extended` takes precedence and is explicitly rejected by this timer-only decoder rather than silently falling back to `interrupts`.
- Pure decoder tests cover 1-, 2-, and 3-cell values, unsupported cell counts, truncated properties and invalid indices.

This narrows the risk in the generic-timer helper. It does **not** make the complete interrupt-controller discovery and FDT parsing path safe.

## Risks and limitations identified

### 1. Panic-mode property parsing

The kernel parser alias currently uses `fdt::parsing::Panic`:

```rust
type FdtParser<'a> = (
    fdt::parsing::aligned::AlignedParser<'a>,
    fdt::parsing::Panic,
);
```

The workaround calls typed property parsers for `InterruptParent` and `InterruptCells`. Depending on the pinned parser's implementation, malformed property lengths, invalid phandles, or other parse failures can panic instead of returning a recoverable error.

If a malformed DTB can reach this code, a panic during early boot is a denial-of-service / availability risk. This review has not demonstrated arbitrary code execution or an out-of-bounds read through this path.

### 2. Interrupt-domain validation

The timer helper now requires the resolved node to contain the `interrupt-controller` marker as well as a well-formed `#interrupt-cells`. It still does not implement arbitrary interrupt nexuses or validate the complete controller graph. In particular, `src/dtb/irqchip.rs::IrqChipList::init_inner1` continues to use typed properties from the panic-mode parser, and `init_inner2` can panic when a referenced parent controller is missing.

### 3. Legacy `interrupts` only

The manual path reads `interrupts`. Device Tree also defines `interrupts-extended`, which carries its own phandle/specifier tuples and takes precedence when present. The current timer helper detects `interrupts-extended` and returns `None`; it does not decode that format. This is an explicit fail-closed limitation, not full Device Tree interrupt support.

### 4. Supported cell-count range

The helper accepts only 1, 2, or 3 cells because those are the shapes represented by the current `IrqCell` enum. `#interrupt-cells` is controller-defined, so this is a deliberate implementation limit, not a universal Device Tree limit. Unsupported counts must fail closed and must never be truncated or partially decoded.

### 5. Missing malformed-input tests

Current tests exercise the pure legacy specifier decoder, but do not yet exercise full DTB-level parent resolution or the IRQ-chip graph. Missing cases include invalid or duplicate phandles, truncated `interrupt-parent` and `#interrupt-cells` properties, malformed controller markers, unresolved controller nodes, `interrupts-extended`, missing parent controllers, and invalid interrupt-domain graphs.

### 6. DTB trust boundary

The threat model must state who supplies the DTB. A DTB supplied by trusted firmware and passed unchanged by the bootloader is a different exposure from a DTB supplied or modifiable by an untrusted party. Even with trusted firmware, malformed firmware data remains a robustness concern. The current review does not assume that a DTB is safe merely because it is a boot-time input.

## Required follow-up before calling this path hardened

1. Extend validated raw-property decoding into `src/dtb/irqchip.rs::IrqChipList::init_inner1` and `init_inner2`, removing panic-mode typed-property parsing and panic-based handling of missing parent controllers from the ARMv7 IRQ discovery path.
2. Validate phandle resolution, property lengths, cell counts, and that the resolved node is an appropriate interrupt controller/nexus before decoding.
3. Define and document the supported interrupt topology. Either implement `interrupts-extended` safely or reject it explicitly throughout the IRQ graph, not only in the timer helper.
4. Add DTB-level malformed-input tests for every failure case listed above. Tests must demonstrate graceful rejection rather than panic.
5. Run the relevant kernel tests and ARMv7 QEMU production handoff after changes. Consider fuzzing the parser and interrupt-property decoder with bounded DTB inputs.
6. Revisit the threat model for physical-board firmware and bootloader handoff before claiming security properties beyond the tested configuration.

## Current conclusion

No concrete out-of-bounds read has been identified in the manual cell-decoding operations reviewed here. That is a narrow observation, not a proof that the complete DTB parsing path is memory-safe or secure.

The most evident concern is early-boot denial of service through panic-mode parsing when malformed interrupt properties or phandles are encountered. The interrupt-parent workaround should therefore remain classified as functionally validated for its tested QEMU case, but not yet security-audited or hardened.

No source-code change, dependency update, or security certification is implied by this document.
