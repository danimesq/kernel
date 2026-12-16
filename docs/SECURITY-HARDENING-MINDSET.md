# Redox kernel security hardening mindset

**Status:** Engineering policy and review checklist. This document does not certify the kernel or claim every listed protection is implemented.

## Threat model and trust boundaries

The kernel is the highest-privilege software boundary. It receives control from firmware and the bootloader, parses hardware descriptions and memory maps, manages physical and virtual memory, handles exceptions and interrupts, schedules contexts, exposes syscalls and schemes, and mediates device and userspace access.

Assume userspace is hostile, including base-system processes. Syscall arguments, pointers, lengths, descriptors, paths, device responses, firmware tables, DMA-visible memory, and shared-memory/ring contents may be malformed or malicious. Rust types and unsafe-code discipline reduce risk but do not eliminate ABI, concurrency, hardware, logic, or memory-safety vulnerabilities.

## Non-negotiable rules

1. **Never trust userspace memory.** Validate pointer ranges, lengths, alignment, permissions, address-space ownership, and overflow before access. Use established usercopy abstractions; do not retain raw user pointers beyond their validated lifetime.
2. **No unchecked assumptions in kernel paths.** Avoid panic-prone indexing, unwrap/expect, unchecked arithmetic, and unbounded loops on values influenced by userspace, hardware, or firmware. Return explicit errors or follow a documented fatal policy for unrecoverable invariants.
3. **Make privilege transitions explicit.** Validate syscall numbers, argument registers, return values, preserved registers, exception frames, privilege level, and user/kernel address separation for every architecture.
4. **Treat every device as hostile.** Validate MMIO ranges, register values, DMA descriptors, completion lengths, interrupt sources, and reset behavior. Define ownership, cache coherency, barriers, and IOMMU/physical isolation assumptions.
5. **Protect memory invariants.** Validate page-table descriptors, frame ownership, mapping permissions, W^X policy, user/kernel separation, address constraints, and mapping lifetime.
6. **Synchronize deliberately.** Document lock ordering, interrupt-context constraints, atomic memory ordering, object lifetime, and cancellation. Avoid holding locks across blocking operations or calling untrusted code while privileged locks are held.
7. **Fail safely and observably.** Malformed inputs must not corrupt global state. Fatal errors should preserve useful diagnostics without leaking secrets; recovery must not continue with partially updated state.
8. **Keep architecture contracts separate.** Do not infer AArch32 behavior from AArch64 or generic 32-bit pointer width. Specify register frames, exception vectors, page-table formats, barriers, cache maintenance, and ABI per architecture.

## Kernel-specific attack surfaces

### Syscalls, usercopy, and schemes
- Validate syscall arguments and conversions, including usize/u64, signed offsets, flags, enum discriminants, structure versions, and reserved fields.
- Use existing usercopy types and helpers. Validate the complete user range against the current address space and access mode; handle page faults and partial copies without exposing kernel memory.
- For schemes, validate path byte sequences, scheme identifiers, file handles, flags, request metadata, and resource lifetimes. Treat userspace scheme replies as untrusted.
- Prevent stale descriptor reuse, confused-deputy behavior, privilege escalation through proc/memory/irq/debug access, and races between close, detach, and active operations.
- Ensure error codes and partial-I/O semantics are consistent across syscall paths and architectures.

### Memory management and RMM
- Validate page-table descriptors and output addresses against architecture width, alignment, supported physical range, and reserved regions.
- Enforce least privilege for mappings. Review W^X, executable user mappings, writable kernel mappings, user/kernel split, guard pages, and permission transitions.
- Check frame allocator ownership, reference counts, zeroing policy, freeing order, and aliasing. Do not expose stale physical contents to userspace.
- Treat DTB/ACPI memory maps as untrusted. Reject overlaps, overflow, invalid types, impossible lengths, and excessive entry counts.
- On ARMv7 LPAE, keep 64-bit descriptor width, per-level geometry, 40-bit output-address checks, TTBR0 regime, direct-map window, and page-table allocation constraints explicit. Do not use the backend until the caller has configured the documented CPU translation regime.
- Host-side descriptor tests are not proof that MMU activation or hardware behavior works.

### Exceptions, context switching, and interrupts
- Validate exception origin, saved PC/status, stack selection, privilege transitions, and interrupt masking before returning to a context.
- Keep exception-frame layout consistent across syscall entry, context switching, ptrace, signals, and debugging.
- Define ownership and save/restore policy for FPU/VFP/NEON state; never execute optional instructions before CPU feature/state enablement.
- Bound interrupt work and defer lengthy processing. Validate interrupt IDs and acknowledge/EOI ordering. Prevent re-entrancy and lock misuse in interrupt context.
- Treat timer and scheduler state as security-sensitive; malformed deadlines and arithmetic overflow must not corrupt scheduling or enable denial of service.

### DMA, MMIO, and drivers
- Validate device-reported lengths and descriptor chains. DMA buffers must be pinned, aligned, mapped for the device, and alive until completion.
- Define cache maintenance and barriers for non-coherent platforms. Do not assume x86 ordering or cache coherence on ARM.
- Validate MMIO base/size against platform descriptions and reserved memory. Use volatile access only for intended register operations.
- Keep userspace drivers behind explicit kernel interfaces and least-privilege schemes. Respect repository ownership: userspace drivers live in base/drivers, not in this kernel repository.

### ARMv7 bring-up and ABI
- A compiler target or linkable entry symbol is not a working AArch32 kernel. Validate boot handoff, stack, BSS, FDT, exception vectors, SVC ABI, context frame, page tables, caches, interrupts, timer, and storage boundary.
- Keep LPAE constraints and direct-map limits visible. Reject addresses outside the mapped physical window; never allow phys_to_virt arithmetic to wrap into user space.
- Verify 32-bit ABI layouts and pointer-sized fields independently from 64-bit code. Test ELF32 loading, syscall register conventions, usercopy, and 64-bit file offsets.
- Report QEMU Cortex-A7 and physical Allwinner H3 results separately. QEMU success does not establish physical-board support.

## Review checklist

- [ ] Syscall inputs, user pointers, lengths, flags, and structure layouts are validated.
- [ ] Usercopy handles invalid mappings, page faults, partial copies, and overflow.
- [ ] Scheme and descriptor lifetimes are race-safe; privilege checks are explicit.
- [ ] Page-table descriptors, physical ranges, mapping permissions, and frame ownership are validated.
- [ ] W^X and user/kernel isolation are reviewed on every architecture.
- [ ] Interrupt, exception, context-switch, and FPU/VFP contracts are documented and tested.
- [ ] DMA/MMIO ownership, alignment, cache maintenance, and barriers are explicit.
- [ ] Attacker-controlled paths do not rely on unchecked indexing, arithmetic, or unbounded work.
- [ ] ARMv7 LPAE geometry, TTBR0 setup, direct-map constraints, and 32-bit ABI are independently tested.
- [ ] Host tests, emulator runtime, and physical hardware evidence are distinguished.
- [ ] Security-sensitive changes include regression tests and a documented threat/failure model.

## Evidence discipline

Use **implemented**, **unit-tested**, **QEMU-tested**, **physical-hardware-tested**, and **not yet validated** precisely. Compilation is not runtime validation; an architecture skeleton is not an operational port; a host test is not hardware evidence.

For each finding, document the input or race, violated invariant, privilege boundary crossed, impact, reproduction, mitigation, regression test, and residual risk. Fix shared invariants instead of adding isolated checks to one syscall or driver.
