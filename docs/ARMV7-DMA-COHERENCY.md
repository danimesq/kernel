# ARMv7 DMA cache-coherency contract

**Status:** initial single-core ARMv7 bring-up contract. This document describes the current implementation in `src/context/memory.rs`; it is not an SMP or physical-board validation claim.

## Why a non-cacheable userspace mapping is not enough

The ARMv7 kernel maintains a cacheable direct-map alias for ordinary RAM. The frame allocator zeroes newly allocated frames through that alias. If dirty cache lines remain when the same physical frames are granted to a non-snooping device through a Normal non-cacheable userspace mapping, a later writeback from the kernel alias can overwrite data produced by the device.

The grant path must therefore clean and invalidate the kernel alias before publishing the non-cacheable mapping.

## Current grant-time maintenance

For `Grant::zeroed_phys_contiguous` on ARMv7, the kernel:

1. Reads `CTR` and extracts `DminLine` to derive the minimum data-cache line size in bytes (`4 << DminLine`).
2. Walks every cache line in every allocated page through the kernel's cacheable direct-map alias.
3. Executes `DCCIMVAC` (clean and invalidate by MVA to the point of coherency) for each line.
4. Uses `DSB SY` before the maintenance loop and another `DSB SY` after it, followed by `ISB`, before the non-cacheable userspace mapping is published.

The memory attribute for the userspace DMA mapping is **Normal non-cacheable**, not Device memory. The paired userspace implementation is in [danimesq/base#2](https://github.com/danimesq/base/pull/2).

## Ownership rules

While a DMA grant is owned by a driver:

- The driver must access the buffer only through the non-cacheable userspace mapping.
- The kernel must not access the cacheable direct-map alias.
- The driver must order CPU writes before handing the buffer to the device, and order CPU reads after it has observed device completion. The userspace `Dma::sync_for_device()` and `Dma::sync_for_cpu()` methods provide those ownership-ordering barriers (`DMB SY` on ARMv7); they do not perform cache maintenance or wait for device completion.

A future cacheable DMA mode requires a separate privileged, direction-aware cache-maintenance API, cache-line alignment rules, and explicit alias handling. It must not be enabled by changing the memory attribute alone.

## SMP boundary

This implementation is valid only for the current single-core ARMv7 bring-up. Before enabling SMP, grant-time cache maintenance must be coordinated with every online CPU that can hold or access the cacheable alias. A local maintenance sequence on the allocating CPU is not an SMP coherency protocol.

## Validation boundary

Kernel workflow [49246130075](https://github.com/danimesq/kernel/actions/runs/49246130075) passed the AArch32 syscall ABI checks, RMM target checks/build/tests, complete kernel check/build, ARM ELF validation, and a separate Cortex-A7 QEMU smoke ELF. That smoke test confirms basic AArch32 entry, FDT, PL011, BSS, and data initialization. It does **not** execute the DMA grant path, prove cache coherency under device traffic, validate H3 MMC/IDMA, or test physical hardware.

A DMA-specific runtime test must exercise the grant path and a device/agent that writes into the non-cacheable mapping, then verify the data remains intact while the cacheable alias is not reused. Physical board testing remains a separate acceptance gate.
