# ARMv7 M2: LPAE RMM implementation

## Implemented

The RMM now has an ARMv7-A AArch32 backend, `rmm::armv7::Armv7LpaeArch`, using 64-bit long descriptors and 4 KiB translation granules.

The translation geometry is:

| Level | Entries | Index | Mapping |
| --- | ---: | --- | --- |
| L1 | 4 | VA[31:30] | 1 GiB block or L2 table |
| L2 | 512 | VA[29:21] | 2 MiB block or L3 table |
| L3 | 512 | VA[20:12] | 4 KiB page |

The generic RMM now stores page descriptors and flags as `u64`, reads and writes entries according to the architecture's descriptor width, and asks the architecture for the entry count at each level. Existing architectures retain their previous descriptor widths through the default architecture hooks.

The ARMv7 backend implements:
- Long-descriptor valid/type handling, including the LPAE block-vs-table distinction.
- 40-bit output-address validation and extraction.
- AP permissions, access flag, inner-shareable normal memory attributes, AttrIndx presets, nG, UXN/PXN and table XN controls.
- L1/L2 block descriptor conversion.
- AArch32 TLBI and TTBR0 access using the 64-bit MRRC/MCRR interface.
- Host-testable descriptor and geometry tests.

## Translation regime contract

The initial backend uses **TTBR0 with TTBCR.EAE = 1 and TTBCR.T0SZ = 0**, so one four-entry L1 table covers the complete 32-bit virtual address space. Kernel and user mappings share this root; the existing RMM higher-half root-entry sharing policy is retained.

The backend does not program TTBCR, enable the MMU, configure MAIR-like memory attributes, or establish the initial translation tables. Those operations belong to the later ARMv7 MMU bring-up milestone. The caller must establish the documented TTBR0 regime before using the backend on hardware.

The TTBR0 base is read and written as a 64-bit value. Reads extract only `BADDR[39:5]`; the ASID and reserved bits are not part of the physical address. The root table base is checked for the 32-byte alignment and 40-bit range required by the selected `TTBCR.EAE = 1 and TTBCR.T0SZ = 0` regime. The current backend does not allocate ASIDs: it writes ASID 0 to TTBR0 and uses ASID 0 in targeted TLBI operands. Replacing the root table flushes the TLB globally, so address-space isolation does not depend on ASID reuse; this is a correctness baseline, not an ASID optimization.

The current direct-map convention is `VA = PA + 0x80000000`. In AArch32 this maps only physical addresses below 2 GiB into the kernel half (`0x80000000..=0xFFFFFFFF`). The ARMv7 `phys_to_virt` implementation now rejects addresses outside that window instead of allowing addition to wrap into the user half. LPAE descriptors can still describe 40-bit output addresses, but the generic mapper can dereference only page-table frames in the direct-map window. The frame allocator must keep page-table allocations below 2 GiB until a broader direct map or temporary mapping mechanism is implemented.

## Deliberate limitations

- Short-descriptor paging is not implemented.
- TTBR1 / split TTBR0-TTBR1 regimes are not selected by this backend.
- TTBCR programming and MMU activation are not implemented here.
- The linker currently has a provisional physical load address; `PHYS_OFFSET` must be reconciled with the final high-half mapping during boot integration.
- The RMM backend does not claim that the kernel boots on Cortex-A7.

## Tests

The backend includes tests for:
- Four-entry L1 and 512-entry L2/L3 geometry.
- 40-bit descriptor address round-tripping.
- LPAE block descriptor type-bit conversion.
- Rejection of unaligned and out-of-range output addresses.
- TTBR0 BADDR masking and TLBI MVA/ASID operand formatting.
- The ARMv7 direct-map boundary and the preserved pointer-sized API.
- Default privileged/unprivileged execute-never flags.

These tests are intended to run on the host without executing ARM system-register instructions.
