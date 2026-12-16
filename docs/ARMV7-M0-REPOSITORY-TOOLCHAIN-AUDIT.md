# 🌈 ARMv7-A M0: Repository and Toolchain Audit

> **Status:** static audit recorded; the pinned-nightly ARMv7-A `core` + `alloc` probe passed in [GitHub Actions run #48155143629](https://github.com/danimesq/kernel/actions/runs/48155143629).
>
> **Baseline:** `master` at `2c59bc084c81497b4a7ddfb937023c7a10647cfc` (2026-12-08).
>
> **Scope:** establish whether the pinned Rust toolchain can target 32-bit ARMv7-A, identify the real integration points in this kernel, and list the blockers that must be addressed before the first ARMv7 kernel build.

## 🌈 1. Executive result

The first compiler target to validate is Rust's built-in **`armv7a-none-eabi`** target.

It is the correct starting point for the selected configuration:

| Property | Decision |
| --- | --- |
| Architecture | ARMv7-A |
| Execution state | AArch32 |
| Rust `target_arch` | `arm` |
| Pointer width | 32 bits |
| Endianness | Little-endian |
| Rust target | `armv7a-none-eabi` |
| Procedure-call ABI | EABI, soft-float |
| First CPU model | Cortex-A7 |
| Initial build scope | `no_std`, `core` + `alloc` |

The Rust platform documentation identifies `armv7a-none-eabi` as a Tier 2 bare-metal ARMv7-A target with `core` and `alloc` support. The `-eabi` variant uses the soft-float procedure-call ABI; `-eabihf` is the hard-float variant. See the [ARMv7-A target documentation](https://doc.rust-lang.org/nightly/rustc/platform-support/armv7a-none-eabi.html) and [common Arm bare-metal ABI notes](https://doc.rust-lang.org/nightly/rustc/platform-support/arm-none-eabi.html).

**No new Rust or LLVM architecture backend is required.** Rust already knows how to emit AArch32 ARMv7-A code. The missing work is Redox-specific: kernel architecture code, RMM implementation, boot entry, linker/build integration, and eventually platform support.

The repository pins `nightly-2026-05-24` and includes `rust-src`. Static inspection establishes the candidate target, but it does **not** establish that this exact pinned compiler can build the target through the repository's `build-std` path. The added CI job performs that exact check. M0 is not complete until that job is green.

## 🌈 2. Pinned toolchain and candidate target

### 🌈 2.1 Repository toolchain

Current `rust-toolchain.toml`:

```toml
[toolchain]
channel = "nightly-2026-05-24"
components = ["rust-src"]
```

The audit must use this channel, not an arbitrary installed stable compiler or the latest nightly. It must also use the same unstable standard-library build mechanism as the kernel Makefile:

```sh
-Z build-std=core,alloc
-Z build-std-features=compiler-builtins-mem
```

### 🌈 2.2 Why the built-in target comes first

The target name and the Rust architecture cfg are different concepts:

- The compiler target is named `armv7a-none-eabi`.
- Rust reports `target_arch = "arm"`.
- The project may call its architecture directory and build label `armv7`.

Do not use `armv7` as a Rust `target_arch` value. Do not infer the compiler architecture by checking whether the pointer width is 32 bits.

The built-in target is preferred over a custom JSON target until the actual kernel build demonstrates a need for different target properties. A custom JSON file would describe a target to the existing ARM compiler backend; it would not create a new backend.

### 🌈 2.3 ABI clarification

Soft-float describes the procedure-call convention for floating-point arguments. It does **not**, by itself, prove that generated code can never contain VFP instructions. Target CPU features and target-feature settings determine which instructions LLVM may emit.

For the first boot milestone, the kernel must not execute optional floating-point instructions before the CPU/FPU state is deliberately initialized. The compiler's target features and the final ELF/disassembly must be reviewed during the build-integration milestone. Hard-float remains a separate, later ABI variant.

## 🌈 3. Repository findings

The following findings are based on the baseline commit above.

| Area | Observed state | Consequence |
| --- | --- | --- |
| `rust-toolchain.toml` | Pins `nightly-2026-05-24`; includes `rust-src` | The exact pin and source component must be tested, not assumed |
| `targets/` | Contains AArch64, i586, RISC-V 64, and x86_64 JSON targets; no ARMv7 target file | Do not add a JSON file before testing the built-in target |
| `linkers/` | No ARMv7 linker script | A kernel image cannot yet be linked through the existing Makefile path |
| `Makefile` | Expects `targets/$(ARCH)-unknown-kernel.json` and `linkers/$(ARCH).ld` | Built-in Rust target naming does not plug into this interface directly |
| `build.rs` | Enables `dtb` for AArch64 and RISC-V 64; architecture matching has no ARM case | ARM's compiler cfg is `arm`; DTB support will need an explicit build-script path |
| `src/arch/mod.rs` | Dispatches AArch64, x86, x86_64, and RISC-V 64; no ARM module | The kernel has no AArch32 architecture implementation |
| `src/arch/aarch64/` | Has startup, paging, vectors, interrupt, timer, and device code | It is an architectural reference, not code that can be mechanically reused for AArch32 |
| `rmm/src/arch/mod.rs` | Selects `x86` when `target_pointer_width = "32"` | **Critical blocker:** a 32-bit ARM build would select x86 page-table operations |
| `rmm/src/arch/` | Has AArch64, x86, x86_64, and RISC-V implementations; no ARMv7 implementation | ARM needs an explicit RMM architecture type and paging/TLB operations |
| `src/dtb/` | Contains an FDT parser and device-tree helpers | Useful common infrastructure, subject to 32-bit and platform validation |
| `src/devices/uart_pl011.rs` | Contains a PL011 UART driver | Potentially reusable for QEMU virt early serial output; this is not yet proven on ARMv7 |
| `.gitlab-ci.yml` | Builds x86_64, AArch64, i586, and RISC-V jobs; no ARMv7 job | The new audit workflow provides a narrow compiler gate before kernel integration |

### 🌈 3.1 The most important blocker: RMM dispatch

The current RMM module selection includes:

```rust
#[cfg(target_pointer_width = "32")]
pub mod x86;
```

This is not an architecture test. Both 32-bit x86 and 32-bit ARM satisfy it. The selected `X86Arch` implementation contains x86-specific operations such as `invlpg` and reads/writes of `cr3`. Those operations cannot implement ARM page-table management.

The fix belongs in the architecture-integration milestone: select architecture modules using explicit `target_arch` cfgs and introduce an AArch32 RMM implementation. Do not solve this by changing the global pointer width or by routing ARM through the x86 module.

### 🌈 3.2 Build naming mismatch

The Makefile derives `ARCH` from the first dash-separated component of `TARGET`, then constructs both the linker-script path and the custom JSON target path from that value.

For the built-in Rust target, the first component is `armv7a`; the project plan uses `armv7` as its human-facing label. Neither `linkers/armv7a.ld` nor `targets/armv7a-unknown-kernel.json` exists, and the Makefile currently has no built-in-target route.

The next milestone must define one explicit mapping between:

1. project label (`armv7`);
2. Rust compiler target (`armv7a-none-eabi`);
3. Rust cfg architecture (`arm`);
4. Redox userspace target naming (a separate decision).

Avoid deriving one of these names from another by string slicing.

## 🌈 4. M0 executable validation

The new script `tools/armv7-toolchain-audit.sh` and workflow `.github/workflows/armv7-toolchain-audit.yml` provide the reproducible check.

The script:

1. Reads the channel from the repository's `rust-toolchain.toml`.
2. Installs that exact nightly with `rust-src`.
3. Confirms that `armv7a-none-eabi` appears in the compiler target list.
4. Confirms the compiler reports ARM, 32-bit pointers, little-endian, and `os = none`.
5. Prints and validates the compiler's target specification for the properties it explicitly emits (`arch`, pointer width, and LLVM `data-layout`). OS and endianness are verified through `rustc --print cfg`, because the serialized JSON may omit default/derived fields such as `os` or a separate `target-endian` key.
6. Creates a temporary, dependency-free `no_std` crate that references both `core` and `alloc`.
7. Runs `cargo check` with the same `build-std` and `compiler-builtins-mem` flags used by this kernel.

Run it locally from the repository root:

```sh
bash tools/armv7-toolchain-audit.sh
```

The GitHub Actions job runs for relevant pull requests, pushes to `master`, and manual dispatch. It has read-only repository permissions.

### 🌈 4.1 What a green result proves

A green result proves only that the pinned nightly recognizes the built-in target, reports the expected target shape, and can type-check a minimal `no_std` crate using `core` and `alloc` through the selected `build-std` path.

It does **not** prove that the Redox kernel compiles, links, boots, or runs on QEMU or physical hardware.

### 🌈 4.2 Recorded CI result

The pinned toolchain probe passed on 2026-12-08:

| Check | Observed result |
| --- | --- |
| Rust toolchain | `1.98.0-nightly (23a3312d9, 2026-05-23)` |
| LLVM | `22.1.6` |
| Built-in target | `armv7a-none-eabi` present in `rustc --print target-list` |
| Rust architecture cfg | `target_arch="arm"` |
| Pointer width | `target_pointer_width="32"` |
| Endianness / OS cfg | `target_endian="little"`, `target_os="none"` |
| ABI cfg | `target_abi="eabi"` |
| Target specification | `llvm-target=armv7a-none-eabi`, `arch=arm`, width 32 |
| LLVM data layout | `e-m:e-p:32:32-Fi8-i64:64-v128:64:128-a:0:32-n32-S64` |
| `build-std` | `compiler_builtins`, `core`, and `alloc` compiled successfully |
| Probe crate | `cargo check` passed for the temporary `no_std` crate |

The target cfg also advertises `soft-float`, alongside `fpregs`, `vfp2`, and `vfp3`. The selected target therefore confirms the EABI soft-float calling convention, but the presence of VFP target features means we must **not** infer that every possible kernel build is guaranteed to avoid VFP instructions. Before early startup can safely assume that VFP is unavailable or uninitialized, M1 must explicitly constrain target features or inspect generated code and establish the CPU's FP state.

The passing check is linked here: [ARMv7 toolchain audit, run #48155143629](https://github.com/danimesq/kernel/actions/runs/48155143629).

## 🌈 5. Explicitly out of scope for M0

The following are deliberately not implemented in this audit PR:

- `src/arch/armv7/` startup or exception assembly;
- ARMv7 RMM page tables, LPAE, short descriptors, or TLB invalidation;
- an ARMv7 linker script or custom target JSON;
- Makefile target integration;
- enabling ARM DTB cfg in `build.rs`;
- interrupt controller, timer, syscall, context-switch, or SMP support;
- QEMU boot image generation or a serial boot marker;
- Orange Pi One / Allwinner H3 hardware initialization.

These must be implemented and tested in their own architectural sequence. In particular, the first serial marker remains a runtime milestone, not a compiler-audit result.

## 🌈 6. Next milestone after M0

Once the audit workflow is green, M1 should:

1. Record the exact compiler version, target cfg output, and target-spec properties from CI.
2. Decide whether the kernel can use the built-in target directly or needs a carefully justified custom wrapper/specification.
3. Define the project `armv7` to Rust `armv7a-none-eabi` mapping in the Makefile.
4. Replace pointer-width-based architecture dispatch in RMM with explicit architecture selection.
5. Add compile-time architecture skeletons only after the shared-code and 32-bit blockers are enumerated.
6. Keep the first kernel ABI soft-float and single-core.

The complete implementation sequence and acceptance criteria remain in the [kernel port plan](ARMV7-KERNEL-PORT-PLAN.md). The full operating-system scope remains in the [Redox OS roadmap](ARMV7-REDOX-OS-PORT-ROADMAP.md).

## 🌈 7. References

- [Rust ARMv7-A bare-metal target](https://doc.rust-lang.org/nightly/rustc/platform-support/armv7a-none-eabi.html)
- [Rust Arm bare-metal target and ABI notes](https://doc.rust-lang.org/nightly/rustc/platform-support/arm-none-eabi.html)
- [Rust target support tiers](https://doc.rust-lang.org/nightly/rustc/platform-support.html)
- [Pinned Rust toolchain file](../rust-toolchain.toml)
- [Kernel Makefile](../Makefile)
- [Kernel build script](../build.rs)
- [Kernel architecture dispatch](../src/arch/mod.rs)
- [RMM architecture dispatch](../rmm/src/arch/mod.rs)
- [Existing ARMv7 kernel plan](ARMV7-KERNEL-PORT-PLAN.md)
