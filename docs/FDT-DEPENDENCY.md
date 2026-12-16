# 🌈 FDT dependency: pinning and future update policy

## 🌈 Current dependency

The kernel currently declares `fdt` as a Git dependency in `Cargo.toml`, pinned to:

- Repository: https://github.com/repnop/fdt
- Revision: `8fa4388e056e48826e8898557a1c8600f9ee5d6a`
- Locked package version: `0.2.0-alpha3` (as recorded in `Cargo.lock`)
- Cargo feature: `pretty-printing`

The pin makes dependency resolution reproducible: builds use this exact upstream source revision rather than silently following a moving branch. `Cargo.lock` records the same revision. The available repository history identifies that commit as `Derive Copy and Clone for some interrupt related types (#61)`; it does not establish that the commit was selected to fix interrupt-parent inheritance. Do not infer a more specific historical reason for the original pin without evidence.

## 🌈 What the ARMv7 bring-up exposed

During the ARMv7 QEMU boot, the kernel encountered an inherited `interrupt-parent` case in the pinned parser. In the tested Device Tree, the timer node does not declare its own `interrupt-parent`; it inherits the controller phandle from an ancestor. The dependency's `InterruptParent` parsing path fell back to the immediate parent rather than resolving the explicit property in the ancestor chain.

The kernel now resolves an explicit inherited `interrupt-parent` by walking FDT ancestors and decodes the generic timer's raw `interrupts` property using the resolved controller's `#interrupt-cells`. This is a kernel-side compatibility path. It does not modify or fork the upstream `fdt` crate, and it does not establish that every interrupt-controller binding or interrupt-map topology is supported.

## 🌈 Can the dependency be updated later?

Yes. The Git revision is not a permanent architectural requirement. The dependency can be updated to another Git revision or, if a suitable stable release is published and meets the kernel's requirements, to a registry release. The update must be treated as a deliberate dependency migration, not as a version-number cleanup.

A future update should:

1. Inspect upstream commits and release notes for changes to interrupt-parent inheritance, interrupt specifier parsing, FDT node traversal, bounds checking, and no_std compatibility.
2. Confirm the candidate API can represent the kernel's required FDT operations without reintroducing assumptions about immediate-parent inheritance.
3. Add or retain regression fixtures for a child inheriting `interrupt-parent` from an ancestor, plus 1-, 2-, and 3-cell interrupt specifiers where applicable.
4. Test malformed and truncated DTB properties for safe failure. Kernel parsing must not rely on unchecked indexing or panic-prone paths for untrusted firmware data.
5. Run the complete kernel test/build matrix and the ARMv7 QEMU production handoff, checking that timer interrupt discovery and the real-kernel handoff still work.
6. Review the resulting `Cargo.toml` and `Cargo.lock` diff, record the exact selected source/version, and document any compatibility code that can safely be removed.

Do not update solely because upstream has newer commits, because a crate version looks old, or because the current dependency is Git-pinned. A newer revision is only an improvement if it is compatible, demonstrably fixes or improves a relevant behavior, and passes the kernel's regression tests.

## 🌈 Current decision

**Keep the existing pin for now.** The ARMv7 bring-up is validated with the current dependency plus the kernel-side inheritance resolver. No candidate upstream revision or stable registry release has yet been verified to remove that workaround safely. There is no need to change the dependency as part of the current ARMv7 handoff.

Revisit this decision as a separate maintenance task when upstream provides a relevant fix/release or when another kernel requirement justifies an update. If a future upstream version correctly resolves inherited `interrupt-parent`, test it against the regression fixture before considering removal of the local resolver.

## 🌈 References

- Upstream repository: https://github.com/repnop/fdt
- Pinned revision: https://github.com/repnop/fdt/commit/8fa4388e056e48826e8898557a1c8600f9ee5d6a
- Kernel dependency declaration: `Cargo.toml`
- Resolved dependency source: `Cargo.lock`
- Kernel implementation and regression context: `src/dtb/mod.rs`
