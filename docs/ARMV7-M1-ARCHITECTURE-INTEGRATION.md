# 🌈 ARMv7-A M1: Target and Architecture Integration

> **Status:** partial integration boundary. The Rust target and linker path are wired, but a kernel build is intentionally blocked until the AArch32 RMM and context contracts exist.
>
> **Baseline:** M0 merged on 2026-12-08. See [the M0 audit](ARMV7-M0-REPOSITORY-TOOLCHAIN-AUDIT.md) and [kernel port plan](ARMV7-KERNEL-PORT-PLAN.md).

## 🌈 1. Target mapping

The project uses `armv7` as its architecture label and directory name. Rust's built-in compiler target is `armv7a-none-eabi`, and Rust reports `target_arch = "arm"`.

The Makefile now maps both `ARCH=armv7` and a `TARGET` whose first component is `armv7a` to the built-in target:

| Project/build setting | Value |
| --- | --- |
| Project architecture | `armv7` |
| Rust target | `armv7a-none-eabi` |
| Rust `target_arch` | `arm` |
| ABI | EABI soft-float |
| Default object-copy tool | `arm-none-eabi-objcopy` |
| Linker script | `linkers/armv7.ld` |
| Custom Rust target JSON | Not used |

This intentionally avoids adding a custom target JSON or passing `-Z json-target-spec` for a target already provided by the pinned Rust compiler. All non-ARMv7 targets retain their existing custom-JSON build path.

Build entry points:

```sh
make ARCH=armv7 check
make ARCH=armv7
make TARGET=armv7a-none-eabi check
```

The Makefile mapping is build-system integration only. A green M0 probe proves that the pinned nightly can build `core` and `alloc` for the target; it does not prove that this kernel is ready for AArch32.

## 🌈 2. Linker and entry contract

The new linker script emits an ARM ELF with:

- ELF class: ELF32
- byte order: little-endian
- machine: ARM
- entry symbol: `kstart`
- provisional link base: `0x40000000`

The initial base matches the start of RAM on the planned QEMU `virt` machine. It is a link-layout choice for this milestone, not a verified physical-board load address. The Orange Pi One/U-Boot load address must be checked against its actual memory map and reserved regions before board testing.

### 🌈 2.1 Intended hand-off to the real startup routine

The first real M2 startup implementation is expected to enforce this contract before entering Rust:

| Item | Contract |
| --- | --- |
| Execution state | AArch32, ARM instruction state |
| Privilege | Supervisor mode |
| Endianness | Little-endian |
| Interrupts | IRQ and FIQ masked |
| MMU | Disabled at entry |
| Caches | State must be known; startup must perform any required maintenance before changing it |
| `r0` | Physical address of the validated FDT/DTB |
| `r1-r3` | Unspecified and not consumed |
| Stack | Not assumed valid on entry; startup must establish an 8-byte-aligned stack before calling Rust |
| BSS | Startup must clear it before Rust uses zero-initialized statics |
| Floating point | No VFP/NEON instruction may execute before its state is deliberately enabled and managed |

A platform adapter must translate the loader's native hand-off into this Redox entry contract. In particular, do not assume that QEMU's generic ELF loader and U-Boot provide identical register values.

### 🌈 2.2 M1 entry symbol limitation

`src/arch/armv7/start.rs` currently supplies a naked `kstart` symbol that executes a local `WFI` loop. It is deliberately a link-only placeholder. It does **not** implement the hand-off above and must not be treated as a bootable kernel entry.

M2 replaces this placeholder with AArch32 startup assembly, stack setup, BSS initialization, FDT validation, early UART output, and a Rust entry point.

## 🌈 3. Architecture dispatch changes

### 🌈 3.1 Kernel dispatch

`src/arch/mod.rs` now recognizes Rust's `target_arch = "arm"` and includes the new `src/arch/armv7/` skeleton. The skeleton currently contains only the initial constants and link-only entry symbol.

No AArch64 register, exception, paging, interrupt, timer, or context code is re-exported into this module. AArch32 is a distinct execution state and requires its own implementations.

### 🌈 3.2 RMM dispatch

RMM architecture selection now uses explicit `target_arch` cfgs:

- `x86` selects the 32-bit x86 backend.
- `x86_64` selects the 64-bit x86 backend.
- `aarch64` selects the AArch64 backend.
- `riscv64` selects the RISC-V backend.

The old `target_pointer_width = "32"` selection no longer routes every 32-bit target through x86. ARMv7 currently has an explicit compile-time diagnostic instead of an unsafe placeholder implementation.

### 🌈 3.3 Why the RMM blocker is real

The generic RMM implementation currently has two relevant constraints:

1. `PageEntry<A>` stores the raw page-table descriptor in `usize`. That is only 32 bits on AArch32, whereas ARMv7 LPAE descriptors are 64 bits.
2. `PageTable<A>` and `PageMapper<A, F>` derive one entry count and one index shift from architecture-wide constants. The classic ARM short-descriptor format has different first-level and second-level table geometries. LPAE also has a special top-level table shape for a 32-bit virtual address space.

Consequently, neither ARM format can safely be enabled by assigning guessed values to the existing RMM constants. The next RMM task must introduce a descriptor representation and per-level table geometry capable of expressing the selected ARMv7 translation regime, or provide a separate mapper behind the same kernel-facing contract.

The architecture team must compare:

- **LPAE:** 64-bit descriptors and 4 KiB granules; likely a better long-term fit, but requires the generic RMM representation to stop assuming `usize` descriptors and uniform table geometry.
- **Short descriptors:** 32-bit descriptors, but different table sizes and descriptor formats by level; this also requires a per-level table model.

The choice must be validated against the Cortex-A7 configuration used by QEMU and the Allwinner H3. Do not infer hardware support solely from a compiler target.

## 🌈 4. Syscall ABI boundary

The local `redox_syscall` crate now has an AArch32 userspace-call veneer using the selected ARM EABI convention: `SVC #0`, syscall number in `r7`, arguments in `r0-r5`, and result in `r0`. The architecture module also defines the initial integer, floating-point, environment, and exception register records used by the syscall API.

This is the userspace-facing half of the ABI only. The kernel's AArch32 SVC/exception vector and saved-register frame must implement the exact same contract before syscall execution can work. Register-frame layout and VFP state ownership must be validated together with the future `src/context/arch/armv7.rs` implementation.

The compile probe also exposed a word-size bug in `NumaMemoryPolicy::try_from(&[u8])`: it sized the input buffer using the target's C enum representation but unconditionally decoded it as a four-byte integer. The conversion now normalizes the native-endian enum bytes into a `u64` buffer before decoding. This supports the target's one-byte enum representation without reading or assuming bytes that are not present.

## 🌈 4. Kernel context blocker

The kernel's `src/context/mod.rs` currently selects context implementations for AArch64, x86, x86_64, and RISC-V 64. There is no AArch32 context implementation.

AArch32 needs its own register frame and switch path, including the relevant general-purpose registers, CPSR/SPSR, banked stack/link registers, exception return state, user TLS convention, and VFP state policy. The AArch64 implementation cannot be reused by renaming registers.

The context implementation is a separate compile blocker after the RMM boundary is resolved. It should be introduced with the same register-frame layout shared by exception handling, switching, ptrace, and signal support.

## 🌈 5. Build attempt and current result

The kernel build entry points are now available through the repository's Makefile. The ARMv7 RMM branch intentionally emits a compile-time diagnostic rather than selecting x86 or pretending that an unimplemented page-table backend is functional.

The expected first command is:

```sh
make ARCH=armv7 check
```

The current source is **not claimed to pass this command or to link an ELF**. The explicit RMM stop is intentional, and the missing AArch32 context backend is independently documented. This keeps the architecture boundary honest while identifying the next code that must exist before a meaningful kernel compile can proceed.

### 🌈 5.1 First full compile attempt

GitHub Actions run [48163784635](https://github.com/danimesq/kernel/actions/runs/48163784635), on 2026-12-08, provides the first end-to-end compile evidence for this integration:

- The standalone `redox_syscall` crate check completed successfully for `armv7a-none-eabi`.
- The full `make ARCH=armv7 check` selected `armv7a-none-eabi`, compiled `redox_syscall`, and reached the RMM crate.
- The full kernel check then stopped at the intentional ARMv7 RMM `compile_error!`. No AArch32 RMM backend has been implemented yet.
- The kernel context module therefore has not yet been type-checked under ARMv7, and no linked ELF has been produced.

The diagnostic workflow is non-gating by design. Its job conclusion can be successful while the logged compile attempt is unsuccessful; inspect the individual step outcomes and attached logs rather than treating the overall workflow status as a successful kernel build.


After the RMM and context blockers are removed, the M1 validation must:

1. Run `make ARCH=armv7 check` with the repository-pinned nightly.
2. Run `make ARCH=armv7` using the ARM GNU `objcopy` tool.
3. Inspect the output with `readelf -h -l -S -s -r` (or equivalent LLVM tools).
4. Verify ELF32, little-endian, EM_ARM, EABI attributes, `kstart`, load segments, linker symbols, and relocations.
5. Keep the result labelled compile/link only; QEMU execution belongs to M2.

## 🌈 6. Next implementation sequence

1. Design and test the RMM descriptor/per-level geometry extension for the selected ARMv7 translation regime.
2. Add the concrete `rmm::Armv7Arch` implementation, including page-table register access, TLB invalidation, and required barriers.
3. Add `src/context/arch/armv7.rs` and its AArch32 register-frame/exception contracts.
4. Complete the architecture interfaces required by common kernel code: constants, interrupt control, CPU state, timer, stop/halt, and early serial.
5. Re-run the whole kernel check, resolve genuine 32-bit assumptions, then produce and inspect the ELF32 image.
6. Replace the link-only `kstart` loop during M2 and validate the QEMU hand-off before claiming a boot.

M1 is not complete until the kernel produces a verified AArch32 ELF. M2 is not complete until that image reaches the intended entry point and prints the serial boot marker on QEMU Cortex-A7.
