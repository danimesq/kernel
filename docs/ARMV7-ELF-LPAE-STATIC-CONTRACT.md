# 🌈 ARMv7 ELF and LPAE static load contract

## 🌈 Scope and status

This page records the kernel-side address and permission contract that the
paired bootloader must satisfy when loading the ARMv7 kernel ELF.

The current source review found no obvious contradiction between the kernel
linker script and the loader's documented high-half mapping. This is a
coverage improvement: preserve the contract as executable CI evidence before
the first QEMU/Orange Pi boot attempt. It is not a report of a confirmed
mapping defect.

The authoritative implementation points are:

- `linkers/armv7.ld` for the kernel ELF layout;
- `src/arch/armv7/start.rs` for the entry and incoming KernelArgs pointer;
- `src/arch/armv7/paging.rs` and `rmm/src/arch/armv7.rs` for LPAE
  translation-regime and page-attribute expectations;
- the paired bootloader's `src/armv7_elf.rs`,
  `src/armv7_lpae.rs` and `docs/ARMV7-KERNEL-HANDOFF.md` for ELF
  validation, loading and initial mappings.

## 🌈 Kernel virtual layout

The kernel linker script selects:

- ELF output format `elf32-littlearm`;
- ARM output architecture;
- `ENTRY(kstart)`;
- `KERNEL_OFFSET = 0xF0000000`;
- the initial section location `KERNEL_OFFSET + SIZEOF_HEADERS`.

The ELF header area is not itself a PT_LOAD segment. The first page-rounded
loadable text page currently begins at `0xF0001000`. Therefore:

- `0xF0000000` is the high-half window base;
- `0xF0001000` is the first PT_LOAD page in the current link layout;
- the physical kernel buffer must be mapped at the first page-rounded
  PT_LOAD virtual address, not blindly at `KERNEL_OFFSET`.

The page of ELF headers must not introduce a one-page shift between the
physical image and its virtual mapping. The entry point `kstart` must resolve
inside a PT_LOAD segment with execute permission.

The separate physical direct map uses:

```text
VA = PA + PHYS_OFFSET
PHYS_OFFSET = 0x80000000
```

It maps physical RAM only within the direct-map range supported by the
current AArch32 layout. It is not the high-half mapping rule for the kernel
image. Keep those two translations separate in code and tests.

## 🌈 LPAE regime and memory attributes

The bootloader must enter the kernel with the LPAE long-descriptor regime
already established:

- `TTBCR.EAE = 1`;
- `TTBCR.T0SZ = 0`, giving the full 32-bit TTBR0 virtual address space;
- a valid TTBR0 root and the required transition mappings;
- `MAIR0 = 0x004404FF`.

The current MAIR0 contract is:

| AttrIndx | Meaning |
|---:|---|
| 0 | Normal write-back / write-allocate |
| 1 | Device-nGnRE |
| 2 | Normal non-cacheable |

The kernel validates the LPAE regime before installing the same MAIR
definitions for its RMM. Do not change AttrIndx meaning in only one side of
the boot boundary.

## 🌈 PT_LOAD validation and page permissions

For the kernel ELF, retain `readelf -h`, `readelf -lW` and
`readelf -A` output as build artifacts.

The static contract should check:

1. ELF32, little-endian, ARM machine and the expected executable type.
2. Entry point equals the expected kernel entry symbol and lies inside an
   executable PT_LOAD segment.
3. At least one PT_LOAD exists; all segment file ranges fit inside the ELF.
4. `p_filesz <= p_memsz`; the BSS tail is represented by the memory-size
   portion and must be zero-filled by the loader.
5. `p_align` is valid, power-of-two where greater than one, and the file and
   virtual offsets satisfy the ELF alignment congruence.
6. Page-rounded virtual and physical/load ranges do not overflow their
   address spaces and do not overlap.
7. The first page-rounded load VMA matches the high-half contract described
   above, and each segment retains its own VMA-to-physical offset.
8. The effective LPAE leaf permissions correspond to the PT_LOAD flags.

The expected permission review should distinguish executable text, read-only
non-executable data/rodata, and writable non-executable data. Any PF_W+PF_X
segment must be reviewed and explicitly justified. Do not silently make
read-only segments writable or executable merely because the loader copied
them into one contiguous physical allocation.

The loader's preflight should expose the mapping it intends to build. A
host-side/static test can then compare each segment's page-rounded VMA,
physical interval, size and PF_R/PF_W/PF_X permissions with the actual mapping
records before the guest is started.

## 🌈 ELF architecture attributes and ABI separation

Capture `readelf -A` for the kernel and both production loader ELFs, and for
representative userspace artifacts from the same build. Preserve the raw
reports as CI artifacts.

Review at least:

- ARM CPU architecture and profile tags;
- ARM/Thumb instruction-state requirements;
- VFP/NEON usage and required CPU features;
- `Tag_ABI_VFP_args` and the selected floating-point calling convention;
- alignment and other ABI tags emitted by the selected toolchain.

Do not apply one hard-float expectation blindly to every artifact. The
kernel/loader bare-metal target and the Redox userspace process ABI are
distinct build contracts. What matters is that each artifact matches its
declared target and that objects linked into the same process agree on the
calling convention and runtime ABI. The CI should make the expected
attributes explicit per artifact class, then fail on an unexplained mismatch.

## 🌈 Pre-boot test matrix

| Artifact | Minimum static checks before runtime |
|---|---|
| `kernel.elf` | ELF32/LE/ARM, entry in executable PT_LOAD, PT_LOAD ranges and alignment, VMA/PA layout, segment permissions, ARM attributes |
| QEMU production loader | ELF32/LE/ARM, valid entry and executable PT_LOAD, loader-specific load intervals, segment permissions and ARM attributes |
| H3 production loader | Same checks as QEMU loader, plus H3 linker/load window and board RAM bounds |

The QEMU runtime test remains mandatory. Static validation does not prove
that the transition assembly, MMU state, FDT or UART works. It catches
malformed artifacts and incompatible mappings before a runtime timeout makes
the failure opaque.

For H3, use the actual H3 loader and linker configuration. A passing QEMU
`virt` handoff is not evidence that the Orange Pi One RAM map, board FDT,
UART, display or USB paths are correct.

## 🌈 Explicit non-defect assessment

The linker script's high-half layout and the bootloader's documented
page-rounded PT_LOAD mapping are presently consistent at the design level.
No confirmed one-page offset bug was established by the audit. The desired
reinforcement is to compare the produced ELF program headers with the loader's
actual mapping plan and permissions in CI on every change.

## 🌈 Related documents

- [ARMv7 LPAE RMM implementation](ARMV7-M2-LPAE-RMM.md)
- [ARMv7 full-kernel QEMU boot](ARMV7-M3-QEMU-FULL-KERNEL-BOOT.md)
- [ARMv7 toolchain and ABI](ARMV7-TOOLCHAIN-AND-ABI.md)
- [Kernel linker script](../linkers/armv7.ld)
- [Bootloader/kernel handoff contract](https://github.com/danimesq/bootloader/blob/armv7-kernel-handoff-abi/docs/ARMV7-KERNEL-HANDOFF.md)

This document specifies a validation contract. It does not claim that the
recommended report generation, permission comparison or physical H3
acceptance has already been implemented.
