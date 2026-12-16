# FD Transfer and Partial-Failure Cleanup Audit

## Status at 2026-12-16 05:46 BRT

This document is a continuation checkpoint for the kernel partial-failure and orphaned-handle audit.

- Repository: `danimesq/kernel`
- Work branch: `audit/fd-transfer-error-cleanup-20261216`
- Starting commit: `efa581aa84abe6615b9f82524a5c97bc022e9fbe`
- Starting source branch: `armv7-m3-qemu-h3-kernel-boot`
- Implementation status: **no source-code changes have been made on this audit branch**.
- Only this checkpoint document and its documentation index entry are intended to be committed here. Do not treat any proposed fix below as implemented.

The audit branch was created from the then-current M3 branch head. A first attempt to prepare code replacements was abandoned before any GitHub file-write operation because one source-pattern did not match. Therefore, none of those attempted replacements reached the repository.

## Original objective

Continue the partial-failure work already present in the ARMv7 M3 branch, with three goals:

1. Exercise failures during Proc context creation and address-space configuration.
2. Audit every path that can leave a scheme handle or transferred file descriptor orphaned.
3. Repeat the failure scenarios and verify handle-table, context-registry, and allocator recovery.

The immediate continuation point is the descriptor-transfer audit below. Do not restart the earlier M3 bring-up or repeat fixes already present in the branch.

## Existing work that must be preserved

The starting commit already contains a substantial body of work from the preceding session:

- `armv7-forcekill-probe` is a feature-gated test/probe path in `Cargo.toml`.
- `src/scheme/proc.rs` has feature-gated failure switches:
  - `FAIL_NEXT_CONTEXT_PUBLISH`
  - `FAIL_NEXT_ADDRSPACE_CONFIG`
- Proc open paths expose test-only names:
  - `test-fail-context-after-init`
  - `test-fail-context-after-address-space`
  - `test-fail-context-after-registry`
  - `test-fail-context-handle-publish`
  - `test-fail-address-space-config`
- Context spawn failure stages are injected through `context::arm_spawn_failpoint(1..=3)`.
- Context-handle publication failure calls `context::remove_unstarted_context` and records context/handle counts and allocator counters.
- Address-space configuration failure explicitly drops the proposed address space and checks that the source handle's strong-reference count returns to its prior value.
- Earlier commits already hardened bulk FD insertion and Proc filetable operations, including:
  - validation of all bulk-insert destinations before moving descriptors;
  - returning ownership of descriptors on bulk-insert failure;
  - closing moved descriptors when Proc insertion fails;
  - closing surplus descriptors in Proc FD transfer;
  - closing descriptors displaced by filetable replacement/swap;
  - preserving dup/dup2 replacement semantics;
  - avoiding overlapping lock-token borrows in configuration paths.
- The paired M3 ForceKill acceptance previously recorded in PR #7 includes repeated non-self ForceKill/close cycles and final self-ForceKill, with allocator reclamation and address-space weak-reference evidence. This is single-core QEMU evidence, not SMP or physical-H3 validation.

Useful source locations:

- `src/scheme/proc.rs`: Proc lifecycle failpoints, address-space configuration, and Proc FD transfer.
- `src/context/context.rs`: spawn failpoint plumbing, `FdTbl`, checked insertion, and bulk insertion.
- `src/context/file.rs`: `FileDescriptor::close` and `FileDescription::try_close`.
- `src/syscall/fs.rs`: FD transfer syscall paths and generic `call` handling.
- `src/scheme/mod.rs`: `KernelScheme` trait and default syscall/FD-transfer behavior.
- `src/scheme/user.rs`: user-scheme FD transfer and queued move-FD handling.
- `src/scheme/pipe.rs`: pipe FD queue handling.
- `.github/workflows/armv7-kernel-compile-probe.yml`: host tests and ARMv7 build/smoke gates.

## Important lifetime rule

`FileDescriptor` is marked `#[must_use]`, but it has no `Drop` implementation that calls the scheme's close operation. Cleanup is explicit through `FileDescriptor::close(token)`.

That method calls scheme detach/close only when the shared `Arc<LockedFileDescription>` can be unwrapped. A descriptor reference that is merely dropped can therefore skip the scheme-level close notification when it is the final owner. When descriptors are intentionally shared, dropping one reference must not close the still-shared description.

For vectors of transferred descriptions, the existing close pattern is to wrap each Arc in a `FileDescriptor` and call `close(token)`. Keep the shared-reference behavior intact.

## Findings from the current audit

The following are code-path findings from the starting branch. They have not yet been fixed or covered by new tests on this audit branch.

### 1. Default `KernelScheme::kfdwrite` drops transferred descriptors on rejection

In `src/scheme/mod.rs`, the default `kfdwrite` implementation returns `EOPNOTSUPP` while taking ownership of `Vec<Arc<LockedFileDescription>>`. It currently does not explicitly close that vector.

This is a generic error path: a scheme that does not implement FD transfer can reject a transfer after the caller has already removed the descriptors from its table. The default rejection path should dispose of descriptors it cannot accept.

### 2. `ProcScheme::kfdwrite` has an invalid-handle panic and a cleanup gap

In `src/scheme/proc.rs`, `kfdwrite` currently does:

- `HANDLES.get(&id).unwrap()`: an invalid/stale Proc handle can panic instead of returning an error.
- If the handle exists but is not `ContextHandle::Filetable` or `ContextHandle::NewFiletable`, it returns `EBADF` without explicitly closing the incoming descriptors.

Other later error paths in this function already close descriptors for invalid/missing metadata, surplus descriptors, failed old-file close, and failed insertion. Preserve that cleanup while replacing the unchecked lookup and covering the early wrong-kind path.

### 3. User-scheme FD transfer rejects without disposing of the vector

In `src/scheme/user.rs`:

- `UserScheme::kfdwrite` returns `EBADF` if `get_user_inner` cannot find the scheme, while the incoming descriptor vector is simply dropped.
- `UserInner::call_fdwrite` returns early for empty/invalid metadata, an unknown verb, an invalid metadata length, or an unsupported verb. Those paths do not explicitly close the incoming descriptors.
- `UserInner::handle_movefd` uses `? ` for an unknown request and returns `ENOENT` for a request that is not in `State::Waiting`. In either case, descriptors have not been accepted into the request state, but the current path does not explicitly close them.

The successful `State::Waiting` path transfers ownership into the pending request. Do not close descriptors after that ownership transfer. Also audit the later obtain-FD/bulk-insert path, which already has explicit cleanup helpers.

### 4. Pipe FD transfer can drop descriptors that were not accepted

In `src/scheme/pipe.rs`, `PipeScheme::kfdwrite`:

- returns `EBADF` for the wrong pipe endpoint;
- returns an error when the pipe cannot be found;
- returns `EPIPE` when the reader is gone;
- may return `EINTR` while waiting for queue capacity.

These failures occur while the descriptor vector is still owned by the function and currently do not explicitly close the unaccepted descriptors.

There is also a partial-acceptance issue to inspect carefully: the function iterates with `descs.drain(..)` and breaks when the FD queue reaches `CONTEXT_MAX_FILES`. Dropping a `Drain` drops its remaining elements. Thus the unaccepted tail can be discarded even when some descriptors were successfully queued, while the return value reports only `fds_written`. Confirm the intended partial-transfer contract and preserve the unaccepted tail until it is either retried or explicitly closed.

### 5. `call_fdwrite` removes descriptors before checking exclusivity

In `src/syscall/fs.rs`, `call_fdwrite` uses `bulk_remove_files` unless `FD_CLONE` is set. It then checks `Arc::strong_count` for `FD_EXCLUSIVE` and returns `EBUSY` on a shared description.

When this is a move rather than a clone, the descriptor-table entries have already been removed before `EBUSY` is returned. This is a potentially destructive failure path. Decide and document whether consume-on-failed-exclusive is intentional; if not, restore the descriptors to their original handles. Do not call this an orphaned scheme handle without checking remaining Arc owners: a strong count greater than one means another description reference still exists.

### 6. Normal `CONSUME` calls need a separate semantic pass

In `src/syscall/fs.rs`, `call_normal` removes descriptors as it validates them when `CallFlags::CONSUME` is present.

- The first descriptor is removed before scheme upgrade completes.
- A second descriptor can be removed before the same-scheme check returns `EXDEV`.
- A later lookup/upgrade error can occur after an earlier descriptor has already been removed.

The current function does not centralize cleanup or restoration for these partially completed paths. First verify the documented `CONSUME` contract for failures before dispatch and for a failing `kcall`. Then make validation/ownership transfer atomic or explicitly dispose of the removed descriptors according to that contract.

## Test coverage and evidence boundary

The ARMv7 workflow currently runs:

- RMM host unit tests;
- `cargo test --bin kernel --no-default-features -- --test-threads=1`;
- ARMv7 syscall/RMM/kernel checks and build;
- ELF metadata validation;
- the separate Cortex-A7 entry smoke script.

The workflow's kernel-host-test command does not enable `armv7-forcekill-probe`. The ARMv7 kernel build also passes an empty `--features=` value. The entry smoke script validates the isolated AArch32 entry/FDT/PL011 path; it does not itself run the complete Redox kernel's Proc failure-injection scenarios.

Therefore, do not present a green compile/entry-smoke workflow as proof that the feature-gated Proc lifecycle or FD-transfer failure scenarios ran. The paired bootloader workflow/probe must be checked separately when planning runtime acceptance.

At the time this checkpoint was prepared, the current M3 branch's latest commit was `efa581aa84abe6615b9f82524a5c97bc022e9fbe`. The directly queried status for that SHA had no status entries, and the branch-filtered Actions query did not associate a run with that exact SHA. Earlier PR #9 and PR #8 compile-probe runs were successful, but they are not evidence for this new FD-transfer audit.

## Recommended continuation sequence

1. Fetch this branch and verify its HEAD. Read this document before touching code.
2. Re-read the exact current versions of the seven source files listed above. Do not assume the snippets in this checkpoint are still current if the branch has advanced.
3. Add a single, carefully scoped descriptor-disposal helper in the scheme layer, or reuse an existing helper if one is now present. Make ownership-taking behavior obvious in signatures and comments.
4. Fix the confirmed early rejection paths in the default `KernelScheme::kfdwrite`, `ProcScheme::kfdwrite`, `UserScheme::kfdwrite` / `UserInner::call_fdwrite` / `handle_movefd`, and `PipeScheme::kfdwrite`.
5. Correct pipe queue partial acceptance so only accepted descriptors leave the local vector; close or retain the rest according to the API's return contract.
6. Decide the `FD_EXCLUSIVE` + move failure semantics. Add a test proving whether the sender's descriptor remains present or is intentionally consumed after `EBUSY`.
7. Review `call_normal`'s `CONSUME` behavior against syscall documentation and callers before changing it.
8. Add regression tests that verify both descriptor-table state and scheme-level close counts. Include missing Proc handle, wrong Proc handle kind, user scheme gone, malformed MoveFd metadata, nonexistent/non-waiting request, wrong pipe endpoint, missing pipe, reader closed, interrupted wait, full queue, partial queue capacity, mixed-scheme `call_normal`, and missing second FD.
9. Repeat the Proc context creation/configuration failpoints and record before/after:
   - Proc `HANDLES` size;
   - global context registry size;
   - source AddrSpace Arc strong count;
   - free and used frame counts;
   - context weak-reference expiration where applicable.
10. Run host tests, relevant feature-enabled tests, ARMv7 compile, and the paired runtime QEMU workflow. Record exact commit SHA and workflow run links. Do not claim physical H3 or SMP validation from a single-core QEMU run.

## Continuation prompt

For a fresh conversation, continue from branch `audit/fd-transfer-error-cleanup-20261216` in `danimesq/kernel`. Start by reading this document and inspecting the branch HEAD. The source tree must remain unchanged until the current ownership and error-path findings are revalidated. Continue the FD-transfer orphan-handle audit and the existing Proc creation/configuration failpoint work. Preserve the fixes already present in the M3 branch, add focused regression coverage, run the relevant host/feature/ARMv7/QEMU tests, and commit each verified change. Do not redo the ARMv7 port or claim any unverified test result.
