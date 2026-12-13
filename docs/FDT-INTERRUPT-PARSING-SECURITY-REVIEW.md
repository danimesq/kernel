# FDT interrupt parsing: security review

## Status

This document records a defensive review of the ARMv7 interrupt-parent workaround in `src/dtb/mod.rs`. It is a risk assessment, not a security certification and not evidence that the implementation has already been hardened.

The workaround was introduced to resolve the effective interrupt parent for the QEMU ARMv7 generic timer when the pinned `repnop/fdt` parser does not provide the expected ancestor lookup behavior. The current implementation decodes the legacy `interrupts` property using the resolved parent node's `#interrupt-cells`.

Functional validation and security validation are separate. A green QEMU handoff test demonstrates the exercised boot path; it does not establish safe behavior for malformed or adversarial DTBs.

## Current implementation observations

The manual decoder in `get_interrupt()` has several useful defensive properties:

- Uses checked multiplication for the specifier byte size and index offset.
- Rejects cell counts outside the currently supported range of 1 through 3.
- Rejects an `interrupts` byte length that is not an exact multiple of the specifier size.
- Uses checked range arithmetic and slice `.get()` before reading each cell.
- Converts big-endian cells explicitly.

These checks reduce the risk of an out-of-bounds read in this decoder. They do not make the complete parsing path safe by themselves.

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

The resolved node is currently trusted as an interrupt parent when it exposes `#interrupt-cells`. The path should also validate that the referenced node is a legitimate interrupt controller or interrupt nexus for the supported topology, rather than accepting any node with a matching property.

### 3. Legacy `interrupts` only

The manual path reads `interrupts`. Device Tree also defines `interrupts-extended`, which carries its own phandle/specifier tuples and takes precedence when present. The current helper does not decode that format. This is a compatibility and correctness limitation; it must not silently interpret an extended-only node as if it had a legacy property.

### 4. Supported cell-count range

The helper accepts only 1, 2, or 3 cells because those are the shapes represented by the current `IrqCell` enum. `#interrupt-cells` is controller-defined, so this is a deliberate implementation limit, not a universal Device Tree limit. Unsupported counts must fail closed and must never be truncated or partially decoded.

### 5. Missing malformed-input tests

The current tests do not yet comprehensively exercise this interrupt path with malformed input. Missing cases include invalid or unresolved phandles, truncated `interrupt-parent` and `#interrupt-cells` properties, malformed interrupt specifier lengths, out-of-range indices, and invalid interrupt-domain nodes.

### 6. DTB trust boundary

The threat model must state who supplies the DTB. A DTB supplied by trusted firmware and passed unchanged by the bootloader is a different exposure from a DTB supplied or modifiable by an untrusted party. Even with trusted firmware, malformed firmware data remains a robustness concern. The current review does not assume that a DTB is safe merely because it is a boot-time input.

## Required follow-up before calling this path hardened

1. Replace panic-mode parsing on this path with a non-panicking parser mode or validated raw-property decoding, after confirming the exact API and error semantics of the pinned `fdt` revision.
2. Validate phandle resolution, property lengths, cell counts, and that the resolved node is an appropriate interrupt controller/nexus before decoding.
3. Define and document the supported interrupt topology and whether `interrupts-extended` is required for any target. If unsupported, reject it explicitly and document the scope.
4. Add malformed-DTB unit tests for every failure case listed above. Tests must demonstrate graceful rejection rather than panic.
5. Run the relevant kernel tests and ARMv7 QEMU production handoff after changes. Consider fuzzing the parser and interrupt-property decoder with bounded DTB inputs.
6. Revisit the threat model for physical-board firmware and bootloader handoff before claiming security properties beyond the tested configuration.

## Current conclusion

No concrete out-of-bounds read has been identified in the manual cell-decoding operations reviewed here. That is a narrow observation, not a proof that the complete DTB parsing path is memory-safe or secure.

The most evident concern is early-boot denial of service through panic-mode parsing when malformed interrupt properties or phandles are encountered. The interrupt-parent workaround should therefore remain classified as functionally validated for its tested QEMU case, but not yet security-audited or hardened.

No source-code change, dependency update, or security certification is implied by this document.
