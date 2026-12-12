# Kernel integration plan for RedoxFS 0.9+

**Status:** planning only. This document does not upgrade the kernel, syscall crate, storage drivers, or RedoxFS dependency.

**Planning baseline:** 2026-12-12.

## Important boundary: the kernel does not embed RedoxFS

The kernel's job is to provide architecture runtime, syscall behavior, device drivers, block-device access, and storage scheme interfaces. RedoxFS is a filesystem implementation and userspace process/library. The kernel should not acquire a direct dependency on the RedoxFS crate merely because the operating system uses that filesystem.

The integration boundary is:

`platform storage driver -> kernel block-device interface -> scheme/ring ABI -> RedoxFS userspace Disk backend -> filesystem operations`

The bootloader has a separate pre-kernel role and uses RedoxFS to locate/load the kernel from a disk image. Its migration is documented in the bootloader repository.

## Current repository observations

- The kernel's `syscall/Cargo.toml` declares the local syscall crate as version 0.10.0.
- The maintained RedoxFS 0.9.1 manifest declares a dependency on crates.io `redox_syscall = 0.9.5`.
- These version strings do not, by themselves, prove ABI incompatibility or compatibility. Compare the actual public syscall types, scheme interfaces, ring interfaces, flags, and runtime semantics used by RedoxFS with the kernel implementation.
- The kernel branches inspected for this plan do not declare a direct RedoxFS dependency.

Do not mechanically change the kernel's local syscall version to 0.9.5 or 0.9.x. The local package version, published userspace crate version, and kernel ABI compatibility are related but distinct release concerns.

## ARMv7 work required before filesystem integration

The ARMv7 port must first establish the kernel contracts RedoxFS userspace needs:

1. Complete the AArch32 boot handoff and reach the real kernel entry.
2. Complete exception handling, memory management, timer/interrupt support, context switching, and a stable single-core runtime.
3. Define and test the AArch32 syscall ABI, including argument/return registers, error values, preserved registers, and user/kernel transitions.
4. Implement device discovery and the platform storage transport. QEMU VirtIO-MMIO and the physical Allwinner H3 storage controller are not interchangeable.
5. Expose block devices through the intended kernel scheme/interface.
6. Validate the synchronous scheme handling and, where required by the maintained RedoxFS backend, the ring/async I/O facilities.

The first bootloader milestone at `kmain` does not mean these runtime and userspace contracts are complete.

## RedoxFS 0.9+ compatibility audit

Once the ARMv7 kernel runtime and storage path exist, audit the exact RedoxFS 0.9+ code revision and its target dependency graph.

### Syscall/API surface

Trace every RedoxFS Redox-target use of:

- `redox_syscall` types, constants, flags, errors, and syscalls;
- `libredox` calls used by the mount process;
- scheme registration and request/response handling;
- file descriptors, mappings, signals, and resource lifecycle;
- `redox-rings` and the `uring` interface, including the fallback path when ring support is unavailable.

For every interface, record the kernel implementation, expected semantics, architecture-specific behavior, tests, and any missing work. Do not treat successful compilation against a published syscall crate as evidence that the running kernel implements the corresponding operation correctly.

### Async I/O and ring support

RedoxFS 0.9.1 exposes an asynchronous `Disk` abstraction. Its Redox mount backend can use ring-based I/O and has a fallback path to ordinary file I/O. The kernel's responsibility is to implement the underlying ABI and storage behavior, not to implement Rust async itself.

Determine the minimum ring operations required by the selected RedoxFS build. Validate submission/completion ordering, wakeups, cancellation/close behavior, buffer ownership, partial I/O, and error propagation. If the synchronous fallback is sufficient for an initial ARMv7 milestone, document that limitation rather than claiming ring support.

### 32-bit AArch32 compatibility

Audit the entire path for 32-bit assumptions:

- syscall structure layouts and pointer-sized fields;
- pointer/address truncation and physical-memory ranges;
- user-memory mapping lengths and offsets;
- alignment and atomic operations;
- file offsets and block counts that remain 64-bit;
- ELF32 userspace loading and ABI agreement;
- ring descriptors and shared-memory layouts.

Keep architecture-neutral interfaces architecture-neutral. Add explicit AArch32 representations only where the ABI genuinely requires them.

## RISC-V and AArch64 follow-up

After ARMv7 is fully complete and the maintained RedoxFS line supports ARMv7, perform the same end-to-end compatibility audit for RISC-V and AArch64.

For each target, verify syscall ABI, storage transport, block-device exposure, scheme and ring semantics, pointer width, ELF format, userspace dependencies, and persistent filesystem tests. Existing kernel architecture support does not automatically prove that the current RedoxFS 0.9+ userspace stack is supported.

## Acceptance criteria

For each architecture, require:

- documented syscall/API compatibility between the actual kernel revision and RedoxFS/userspace dependency set;
- target builds of the kernel and RedoxFS userspace components;
- storage-driver and block-device tests;
- scheme tests for open/read/write/close and error paths;
- ring tests where ring support is claimed;
- filesystem create/mount/read/write/unmount/reboot tests;
- clear separation between compile evidence, emulator boot evidence, and physical-hardware evidence.

No direct RedoxFS kernel dependency is required for this plan. The target is a compatible, tested kernel/userspace storage boundary.
