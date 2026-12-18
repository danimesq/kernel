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


## Execution update after the 2026-12-16 05:50 BRT checkpoint

The status and findings above preserve the exact state at the original checkpoint. The following source changes were subsequently committed to this same audit branch. They supersede the earlier statements that no source changes had been made; those statements remain historically accurate for the checkpoint itself.

### Implemented source changes

1. **Default and missing UserScheme targets**
   - The default KernelScheme FD-write rejection now explicitly closes the incoming descriptor batch before returning EOPNOTSUPP.
   - UserScheme now closes the batch before returning EBADF when its user-scheme instance no longer exists.

2. **Proc FD transfer**
   - Replaced the unchecked HANDLES lookup and unwrap with a checked lookup.
   - Missing handles and handles of the wrong kind now return EBADF and close the incoming descriptions.
   - Cleanup occurs after releasing the HANDLES read guard because scheme close can re-enter ProcScheme.

3. **UserScheme request lifecycle**
   - Failed request-ID conversion removes the Placeholder inserted into the state slab.
   - Failure to allocate a request ID closes the descriptor batch before returning.
   - Malformed MoveFd metadata, unknown verbs, invalid request IDs, missing request states, and non-Waiting states now close rejected incoming descriptions.
   - A successful MoveFd transfers the incoming batch into State::Waiting and closes any previous batch displaced by that replacement.
   - Respond paths now explicitly close request descriptors rather than relying on dropping Arc values. They also close a returned Response::Fd when the tag/state is invalid or the original caller has disappeared.
   - The orphaned response cleanup is performed after releasing the state lock, including when unmapping callee-owned memory fails.
   - UserInner teardown now drains residual Waiting and Responded states, explicitly closes their descriptors, and attempts to unmap callee-responsible spans from the handler context's address space. It does not assume that the process closing the final scheme handle is the handler. Unmap failures or an unavailable handler address space are logged.

4. **Pipe FD queue**
   - Wrong endpoints, missing pipes, oversized batches, dead readers, and interrupted waits now close descriptors that were not accepted.
   - FD queue insertion is now all-or-nothing. The writer waits until the entire batch fits instead of draining a prefix and silently dropping the tail. Oversized batches return EMFILE.
   - Added a focused unit test for exact-fit, over-capacity, and integer-overflow cases in the pure capacity predicate. This test has been added but has not yet been executed.

5. **Generic call and FD transfer syscalls**
   - call_normal now validates every FD and verifies that all descriptors refer to the same scheme before changing the caller's file table. With CONSUME, it removes the validated batch atomically and explicitly closes the consumed descriptors after dispatch, whether the scheme call succeeds or fails.
   - call_fdwrite now explicitly closes a moved/cloned batch rejected by the FD_EXCLUSIVE check before returning EBUSY. The syscall ABI defines ordinary sendfd as moving descriptors out of the sender's table; CLONE is the mode that preserves them. The chosen behavior is therefore consume-on-failed-exclusive, with explicit close/detach handling rather than silently dropping references or trying to restore moved descriptors.

### Commits created during this continuation

All commits below are on audit/fd-transfer-error-cleanup-20261216:

| Area | Commit |
| --- | --- |
| KernelScheme defaults and missing UserScheme target | 84295cee580f7d2da935369707d871f82ca489c6 |
| Proc checked handle lookup and rejection cleanup | 14f742d30fff4694befb26ff3b64fa4a7bafeb48 |
| UserScheme request-ID setup cleanup | f43c834a69712b898b72b5d597303386101d1ad1 |
| UserScheme response and descriptor cleanup | f55e7d5dd2cf5270f4108e7cf1c3bd3f6418060f |
| UserScheme malformed MoveFd metadata cleanup | ad7f88931bcd3f3e4d05f4fad5b33f07990400ae |
| UserScheme unsupported FD-write verb cleanup | 110de92905d32935941f265ab8986dc63e38d9a0 |
| UserScheme rejected/replaced MoveFd batch cleanup | 77a139262a9a00bcedc0fd56ba9c6f9635385ba7 |
| Pipe all-or-nothing FD queue insertion | 85901e226ca83d8217a36424aeb2d36f47c58f85 |
| Atomic CONSUME validation and cleanup | 14f2179eb12a7ea0da2cece82ac1430a524195d0 |
| FD_EXCLUSIVE rejection cleanup | ae36bceea00d6866002ac56cbdf92c320d4fce3b |
| Pipe FD batch-capacity unit test | 734a1a8b3c036da5e9e89d8ad037a45e4add729d |
| UserScheme stale-response FD cleanup | c5e29f5971cc933ed0b3dee376be2dc6a9eba3f3 |
| UserScheme orphaned-response cleanup on unmap error | 7fb751c4605e6aa4fb155d6ddec329d802f95ad8 |
| UserScheme unused import cleanup | 325d75ba5224f8a123bc9716f309f4d314a71d13 |
| UserInner state/FD teardown and handler address-space unmap | 2c7dd56455874ff2e1a69b09e956647587b4d9e3 |
| UserInner teardown unmap diagnostics | 7347237ba4e2431a7be2a39e7cd75245a770cc58 |

The original documentation-only checkpoint commits remain intact. No rebase or merge against main was performed.

### Validation boundary

- The changed files were re-fetched from the audit branch after updates for source-level review.
- No Rust formatter, compiler, host test, ARMv7 build, QEMU run, or runtime failpoint scenario has been executed in this continuation.
- The new pipe predicate test is present but is not test evidence until executed.
- No pull request was opened. The existing ARMv7 workflow is configured for pull_request and workflow_dispatch; the available GitHub actions in this session do not expose a workflow-dispatch operation.
- Therefore, none of these source changes should yet be described as compiling or passing tests.

### Remaining work before calling this audit complete

1. Run rustfmt and compile the kernel with the host configuration; fix any syntax, type, lifetime, or lint issues found.
2. Execute the kernel host tests, including the new pipe capacity test.
3. Add regression tests with scheme close/detach counters for the Proc, UserScheme, Pipe, FD_EXCLUSIVE, and CONSUME error paths. The current pipe test covers only the pure capacity predicate and does not prove descriptor cleanup.
4. Add focused tests for UserInner teardown and caller-death races. Teardown now drains residual Waiting/Responded states and attempts to unmap callee-owned spans through the handler's address space; verify the weak-context-unavailable and munmap-failure cases, and prove that descriptor close/detach notifications and page reclamation occur as intended.
5. Re-run the existing Proc creation/address-space configuration failpoints and record HANDLES counts, context registry counts, address-space Arc counts, and allocator counters before and after repeated failures.
6. Run ARMv7 syscall/RMM/kernel checks, ELF validation, and the paired QEMU acceptance path. Keep single-core QEMU evidence separate from SMP and physical-H3 claims.
7. Inspect the final complete diff and record the exact tested commit SHA and workflow evidence. Do not open a PR or claim validation until that evidence exists.

### Updated continuation prompt

Continue on danimesq/kernel branch audit/fd-transfer-error-cleanup-20261216. Read this document first, inspect the current branch HEAD and the full diff, then run formatting and compilation before adding more changes. Preserve the commits already on this branch. Fix any compiler findings, add descriptor close-count regression coverage for the remaining error paths, inspect UserInner state teardown/caller-death races, then resume the Proc creation/configuration failpoint campaign. Do not claim tests or runtime acceptance that have not actually been executed.


## Execution update after 2026-12-16 11:32 BRT

### Branch and diff verification

- The live branch ref was queried again before this documentation update. Its HEAD was `c9540df300eee8b4b928715101a4fcb4de0082bc`, matching the 08:02 BRT checkpoint SHA.
- GitHub compare against `efa581aa84abe6615b9f82524a5c97bc022e9fbe` reports **20 commits ahead, 0 behind**, with that exact base as the merge base.
- The complete compare response contains seven changed paths: this audit report, `docs/README.md`, and the five expected source files (`src/scheme/mod.rs`, `src/scheme/pipe.rs`, `src/scheme/proc.rs`, `src/scheme/user.rs`, and `src/syscall/fs.rs`). No unexpected path was present.
- The 20-commit sequence was enumerated. The 16 implementation commits and the two original documentation checkpoint commits remain intact; no history-changing operation was performed.

### Validation environment and evidence

- The available execution container has Git 2.47.3, but `cargo`, `rustc`, `rustfmt`, and `rustup` are unavailable.
- A clone of the branch was attempted, but the container could not resolve `github.com`. Consequently, there is no local checkout on which to run Rust tooling.
- GitHub Actions was queried for this exact HEAD with both `push` and `pull_request` events. Both queries returned no workflow runs. The commit status endpoint also returned no status entries.
- The checked-in ARMv7 workflow is configured for `pull_request` and `workflow_dispatch`; no workflow-dispatch action is exposed in the available GitHub tools. No PR was opened.
- **Not run in this continuation:** rustfmt, host compilation, host tests, ARMv7 syscall/RMM checks, ARMv7 kernel build, ELF validation, QEMU, or runtime failpoint scenarios. The existing pipe capacity test is present in source, but remains unexecuted. No compile or runtime acceptance claim is made.

### Additional source-review findings

1. **ARMv7 metadata conversion remains unchecked.** In `src/scheme/user.rs`, `UserInner::call_fdwrite` parses `metadata[0]` using `metadata[0] as usize`. The metadata element is `u64`; on a 32-bit target this truncates high bits before `SchemeSocketCall::try_from_raw`. The adjacent request-ID conversion already uses `usize::try_from`, but the verb conversion does not. A malformed value with nonzero high bits can therefore alias a valid low-width verb. Follow-up: use checked conversion, explicitly close the rejected descriptor batch, and add a 32-bit regression case.

2. **Handler-address-space cleanup needs failure-state coverage.** `UserInner::respond` takes `callee_responsible` out of `State::Waiting` and resolves the unmap target with `AddrSpace::current()`. If resolving the current address space fails, the response path returns an error after the waiting state has already been removed; the span is not retained in another state for retry. `UserInner::into_drop` similarly logs an unavailable handler address space or an unmap error while draining the state. This is not by itself proof of a leak when the handler address space is already being destroyed, but it is an unresolved ownership boundary when that address space may remain alive through other references. Add tests that distinguish handler-context death, a live handler with no address space, and an actual unmap failure; verify address-space weak-reference expiration and frame reclamation.

3. **The CONSUME batch helper is atomic with respect to validation.** The current `FdTbl::bulk_remove_files` calls `validate_handles` before removing anything; that validator rejects missing, out-of-range, and duplicate handles. The new `call_normal` validation therefore does not partially remove the first descriptor when a later descriptor is invalid or duplicated.

4. **The interrupted pipe wait releases its queue guard.** `WaitCondition::wait` transfers the guard into `wait_inner`; the guard is dropped on the early signal return as well as on the normal wait path. The `EINTR` branch's subsequent descriptor cleanup is therefore not performed while retaining the queue guard. The earlier preliminary suspicion of a queue-lock re-entry issue is withdrawn.

5. **Explicit descriptor cleanup retains the shared-reference rule.** `close_descriptions` wraps each Arc in a `FileDescriptor` and calls `close`; `FileDescriptor::close` performs detach notification when requested and only calls scheme close after the Arc becomes uniquely owned. Tests still need observable close/detach counts to prove this behavior for the rejection paths.

### Next actions

1. Obtain a Rust-enabled checkout of this exact branch and run formatting, host compilation, and host tests before further source edits.
2. Address compiler findings first. Then fix the unchecked FD-write verb conversion and add focused 32-bit coverage.
3. Add close/detach counters for rejected batches, including Proc stale/wrong-kind handles, UserScheme malformed and stale MoveFd requests, Pipe reader/endpoint/wait failures, FD_EXCLUSIVE, and CONSUME.
4. Add UserInner caller-death and teardown tests covering Waiting and Responded states, handler-context availability, callee-responsible spans, unmap outcomes, and allocator/weak-reference counters.
5. Repeat the existing Proc creation/configuration failpoint campaign, followed by ARMv7 checks, ELF validation, and the separately classified QEMU acceptance path.

No source code was changed during this continuation. This section records repository inspection and the local validation blocker only.


## Implementation update after 2026-12-16 11:42 BRT

### Implemented: checked metadata narrowing for 32-bit targets

Changed `src/scheme/user.rs`:

- Added `metadata_to_usize`, which rejects values above the target word maximum before conversion.
- Added `parse_scheme_socket_call` and replaced the direct `metadata[0] as usize` conversions in both `UserInner::call_fdwrite` and `UserInner::call_fdread`.
- Replaced the request-ID narrowing in both FD-transfer directions with the checked helper. The FDWRITE rejection path explicitly closes the incoming batch if conversion fails.
- Checked metadata narrowing when `UserScheme::kfdwrite` and `UserScheme::kfdread` forward FD operations to the userspace handler. The write path closes the owned incoming descriptor batch if forwarding metadata is not representable.
- Replaced the `u64 as u8` narrowing for `StdFsCallKind` with `u8::try_from`, preventing high bits from aliasing a valid kind on 32-bit systems.

Added three unit tests in `src/scheme/user.rs`:

- `armv7_metadata_values_do_not_truncate_into_valid_fd_verbs`
- `armv7_metadata_request_ids_are_range_checked`
- `native_metadata_conversion_accepts_the_native_word_maximum`

The ARMv7 boundary is simulated explicitly in the first two tests, so their assertions do not depend on the test host being 32-bit.

### Implemented: explicit handler address-space selection

- Added `UserInner::handler_addr_space` to resolve the address space from the scheme's registered handler context.
- `respond` now uses that address space for releasing `callee_responsible` spans instead of assuming that `AddrSpace::current()` always identifies the correct handler address space.
- `into_drop` now uses the same helper, keeping response cleanup and teardown aligned.
- If the registered handler context/address space is unavailable, the response cleanup reports `ESRCH`; the pending-response descriptor cleanup remains explicit.

### Commits created after the 11:32 BRT checkpoint

| Change | Commit |
| --- | --- |
| Checked FD metadata and request-ID narrowing; regression tests | `efa3ac6bc7a50d6f05751d8c87ae42c0423163ee` |
| Tighten metadata width assertions | `c41deb0c18a6f3a1209f2e82253a78c09e75be8c` |
| Correct test import path | `339683a2962d8acf03dff16c6df06d8a3ac06d4f` |
| Resolve response and teardown unmaps through registered handler address space | `ca8f765ab8fe14bc4cc2d5141d9e69c32dc261ba` |

### Validation status

- The updated `src/scheme/user.rs` was fetched again from the live branch after the commits.
- A source scan found no remaining direct `metadata as usize` / `metadata as u8` narrowing in this file; the only remaining `SchemeSocketCall::try_from_raw` is behind the checked conversion helper.
- The three new tests are **written but not executed**.
- `cargo`, `rustc`, `rustfmt`, and `rustup` remain unavailable in the execution environment. No formatting, compilation, host test, ARMv7 test, ELF validation, or QEMU result is claimed.
- GitHub Actions queries for the implementation HEAD returned no workflow runs or status checks. No PR was created.

### Remaining implementation and validation work

1. Obtain a Rust-enabled checkout and run formatting, host compilation, and host tests first. Fix actual compiler findings before broadening the patch set.
2. Add observable close/detach counters and regression cases for all rejection paths. The current tests cover metadata-width conversion only; they do not yet prove scheme close/detach behavior.
3. Add UserInner tests for caller death, teardown with a missing handler context/address space, and `munmap` error behavior. Verify descriptor closure, span ownership, address-space weak-reference expiry, and frame reclamation.
4. Continue reviewing whether any failed `munmap` can leave a live handler address space retaining grants. Do not equate a logged error with successful reclamation.
5. Resume repeated Proc creation/configuration failpoint runs and then the ARMv7/QEMU validation campaign.

The source changes above are implemented and committed. Their compile and runtime status remains unverified.


## Checkpoint after close/detach observer implementation (2026-12-16 16:45 BRT)

### Code committed at the interruption

The work that had been in progress when the conversation stopped was already committed through the GitHub contents API. There is no uncommitted working-tree patch represented by that operation.

- Commit: `f96e9fe1edf1d18805b7d1556ddbfbaae7e5d0e9`
- Message: `test(fd): observe descriptor detach and final-close behavior`
- Changed file: `src/context/file.rs`
- Added `#[cfg(test)]` pointer-scoped close observer counters for descriptor-close attempts, detach calls, and entry into the unique-Arc final-close path.
- Added `shared_descriptor_close_detaches_without_closing_until_last_arc`, using the Time scheme to verify that closing a shared Arc detaches without final close, and that final close is reached only on the last Arc.
- The observer is test-only. It serializes its own observation window and filters events by the exact `LockedFileDescription` pointer.
- Test code is **committed but not executed**. Compilation, formatting and runtime behavior remain unverified in this continuation. The counter called `FINAL_CLOSES` records entry into `try_close` after successful `Arc::try_unwrap`; the test also asserts that the Time scheme close returns success.

### Current branch checkpoint

- Live branch: `audit/fd-transfer-error-cleanup-20261216`
- HEAD verified after the descriptor observer commit: `f96e9fe1edf1d18805b7d1556ddbfbaae7e5d0e9`
- Comparison against original audit base `efa581aa84abe6615b9f82524a5c97bc022e9fbe`: 27 commits ahead, 0 behind.
- The previous 26 commits and the historical audit report content are preserved.
- No source edit is pending outside a commit as far as the remote GitHub branch state is concerned. No local clone/worktree was available in this session to inspect a local Git status.

### Cross-repository PR triage snapshot (2026-12-16)

This is a readiness/dependency assessment, not an instruction to merge automatically. No PR was merged, closed, opened or retargeted in this continuation. The PR review API returned no submitted reviews or inline review threads for the five open PRs inspected.

| Repository / PR | Observed status | Dependency and recommendation |
| --- | --- | --- |
| `base#2` | Already merged 2026-12-14; DMA-policy workflow passed (2 tests). | No open `base` PR was found. This half of the DMA contract is already integrated. |
| `kernel#9` | Open, non-draft, GitHub reports mergeable; AArch32 workflow run `49440956687` passed all jobs, including LPAE regression, full host suite (15 passed), kernel build, ELF validation and QEMU smoke. | Best technically mature merge candidate among the open kernel PRs. Its LPAE fix is also described as present in the M3 `kernel#7` branch, so merge this first only with a follow-up reconciliation of the duplicate fix in `kernel#7`; do not merge the stale M3 branch blindly. |
| `kernel#8` | Open, draft, GitHub reports mergeable; workflow runs `49249191636` and `49249191643` passed the AArch32 toolchain/build/ELF/QEMU smoke gates. | Complements already-merged `base#2` by cleaning/invalidation of the kernel cacheable alias before publishing non-cacheable DMA mappings. It is not yet proven by a DMA device/runtime test and explicitly excludes SMP. Can be considered before H3 driver follow-ups after its draft state and scope are deliberately resolved; do not describe it as hardware DMA acceptance. |
| `kernel#7` | Open, draft, GitHub reports not mergeable. Compare against current `main` at the time of inspection showed 104 commits ahead and 7 behind. No workflow run/status was associated with the exact PR head SHA at the inspection time. | Foundational ARMv7 kernel port paired with `bootloader#1`. Requires branch reconciliation with current main, CI on the exact head, and resolution of the standalone `kernel#9` LPAE fix overlap before merge. |
| `bootloader#1` | Open, draft, GitHub reports mergeable. Runs `49452920388` and `49452920406` passed all jobs, including the first userspace syscall and H3 QEMU SD/handoff tracks at those tested revisions. | Stacked product milestone paired with `kernel#7`. Keep it draft until the kernel PR is reconciled/merged and the production handoff is rerun against the resulting kernel commit. |
| `bootloader#3` | Open, draft, GitHub reports mergeable. Its latest relevant push run `49696769700` failed the production full-kernel QEMU job; all other jobs in that run passed. | Stacked on `bootloader#1`; do not merge before `bootloader#1`. The new openat rollback gate is failing and must be diagnosed/fixed, then rerun before it can be considered. |

### Exact QEMU failure found in bootloader#3

Run `49696769700`, failed job `153083868490`, built both the production ARMv7 kernel and bootloader successfully and ran the QEMU fixture. The failure was not a compile failure and not one of the first four context-creation failpoints.

The serial log showed successful cleanup evidence for:

- context-creation failpoint after init;
- context-creation failpoint after address-space allocation;
- context-creation failpoint after registry insertion;
- context-handle publication failpoint;
- unscheduled-context removal and resource reclamation.

It then emitted:

`ARMV7: USERSPACE PROC CREATE OPENAT ROLLBACK FAILED`

The acceptance script had required:

`ARMV7: USERSPACE PROC CREATE OPENAT ROLLBACK PASSED`

The run ended before the remaining later failure-injection assertions. The next session should inspect the exact openat rollback sequence in `tests/armv7-userspace-smoke.S`, the expected error/FD-table invariants, and the corresponding ProcScheme/kernel code. Do not weaken or remove the marker to make CI green. Preserve the successful evidence from the earlier stages.

### Suggested merge order, subject to fresh checks at merge time

1. Reconfirm `kernel#9` is still green and mergeable; reconcile its LPAE fix with `kernel#7` before integrating the full M3 branch.
2. Resolve `kernel#8`'s draft state and review its cache-maintenance assumptions; because `base#2` is already merged, the kernel cache-alias half can land independently of future H3 MMC/IDMA work, but keep the single-core/SMP and no-hardware-DMA boundaries explicit.
3. Reconcile and validate `kernel#7` against current main, then rerun paired bootloader acceptance on the exact merged kernel commit.
4. Only then promote/merge `bootloader#1`.
5. Fix and rerun the failing openat rollback acceptance in stacked `bootloader#3`; retarget/reconcile it after `bootloader#1` lands.
6. There is currently no open `base` PR in the queried repository; `base#2` is already merged.

Freshly query each PR's state, head SHA, mergeability, checks and review state immediately before any merge decision. Branches and checks may have moved since this snapshot.

### Next implementation work in the kernel audit branch

1. Compile and format the branch as the first priority. The descriptor observer/test is only committed source until it passes.
2. Extend close/detach regression coverage to rejected descriptor batches in ProcScheme, UserScheme, PipeScheme, `FD_EXCLUSIVE` and `CONSUME`; ensure counters distinguish attempted close, detach notification, final Arc ownership and successful scheme close.
3. Test caller death while UserScheme requests are Waiting and Responded, including orphaned single-FD and multi-FD responses, invalid tags and teardown.
4. Exercise registered-handler context death/unavailability and `munmap` success/failure. Verify span ownership, pin references, address-space Weak expiry and allocator/frame counters. Do not discard a span merely because unmap returned an error.
5. Resume Proc creation/configuration failpoint coverage. Keep the successful earlier rollback/allocator evidence and add the missing openat rollback diagnosis as a separate case.
6. Rerun host, ARMv7, ELF and QEMU checks; keep single-core QEMU evidence separate from SMP and physical hardware results.

The source commit above is the last completed code change in this checkpoint. No additional implementation has been made after it.


## Follow-up: ProcScheme OPENAT rollback diagnosis and implementation (2026-12-16 17:00 BRT)

### Root cause

The bootloader#3 QEMU run `49696769700` stopped at the OPENAT rollback assertion. Inspection of the exact assembly call and kernel dispatch established that the test's argument placement is consistent with `SYS_OPENAT_INTO2`: the path length is passed in the packed length argument, the open flags are zero, and destination FD 64 is passed as `new_fd`.

The actual missing implementation was in `ProcScheme`:

- `openat_into` dispatches to `KernelScheme::kopenat`.
- The trait's default `kopenat` returns `EOPNOTSUPP`.
- `ProcScheme` implemented `kdup` for `Authority` and `OpenViaDup`, but did not override `kopenat`.
- Consequently, the OPENAT test failed before creating a context or reaching the invalid destination-FD publication/rollback path. The expected `EEXIST` could not be returned.

This corrects the earlier suspicion that the test might have put FD 64 in the wrong ARM register. The syscall dispatch maps the userspace registers to the expected `openat_into` arguments.

### Implemented

Added `ProcScheme::kopenat`:

- Looks up and clones the existing Proc handle, then releases the HANDLES read guard before calling `open_inner`.
- Accepts only `Authority` and `OpenViaDup` handles, matching the existing `kdup` path model.
- Validates UTF-8 paths and rejects invalid bytes with `EINVAL`.
- Routes Authority paths through `OpenTy::Auth` and OpenViaDup paths through `OpenTy::Ctxt`.
- Returns the resulting scheme-local handle through `OpenResult`.

The guard is deliberately released before `open_inner`, because `new-context` inserts a new entry into HANDLES and must not re-enter the table while its read guard is held.

Commits:

- Audit branch implementation: `b1b0d0b3a44458868d58e7730386ca9bf5bd654c`.
- Paired QEMU kernel branch `fix/proc-kopenat-openat-rollback-paired-20261216`, based on the previously pinned kernel commit `004702786af6e34e7d6336e2b22c1c23262fd881`: `3053702388f279f90fe8197729c8d19ba78762c1`.

The bootloader#3 workflow pin was updated to the paired kernel commit in bootloader commit `29fa44cd10447a8891a1969d4e96492d830e1372`. The existing QEMU script already checks the OPENAT success marker and asserts context/handle decrements plus allocator reclamation for the expected unscheduled-context IDs.

### Validation status

- Source-level root cause confirmed from the syscall dispatch, `openat_into`, the default trait method, and the ProcScheme implementation.
- The bootloader workflow pin now selects the isolated paired kernel branch rather than the broader audit branch.
- No workflow run has yet been associated with the new bootloader commit.
- No `cargo fmt`, Rust compilation, host tests, ARMv7 build, or QEMU execution has yet been observed for the new method.
- Therefore the OPENAT rollback is **implemented but not yet validated**. Do not mark the regression as passing until the paired workflow emits the marker and the log proves handle-table, context-registry, address-space and allocator recovery.

### Integration state

At this checkpoint, kernel main has advanced through merged PR #8 at `458cc4358907a9e77687479d35fdb58ff0c859c1`. The audit branch at `6d9be6540b4ed91d75f4caee517d7eb936383a69` compared with that main is 132 commits ahead and 12 behind. No rebase, merge, or history rewrite has been performed.


## Follow-up: OPENAT rollback QEMU proof and FD close observer expansion (2026-12-16 17:05 BRT)

### OPENAT rollback: validated

Bootloader Actions run `49892105881` (run #443), job `Production handoff reaches first ARMv7 userspace syscall`, completed successfully. Its log confirms checkout of bootloader commit `29fa44cd10447a8891a1969d4e96492d830e1372` and the exact paired kernel SHA `3053702388f279f90fe8197729c8d19ba78762c1`.

The serial log contains exactly one `ARMV7: USERSPACE PROC CREATE OPENAT ROLLBACK PASSED` marker. For unscheduled context id 8 it records:

- context registry: 3 → 2;
- handle table: 2 → 1;
- free frames: 19,738 → 19,757;
- used frames: 843 → 824;
- `ADDRESS SPACE FINAL OWNER RELEASED; GRANTS CLEANED`;
- `ADDRESS SPACE PAGE TABLE RETURNED TO ALLOCATOR`;
- `CONTEXT ADDRESS SPACE REF RELEASED id=8 remaining_strong_refs=0 FINAL`;
- `CONTEXT FIELDS RELEASED id=8`;
- `UNSCHEDULED CONTEXT HANDLE RELEASED`.

This validates the OPENAT rollback in the single-core QEMU Cortex-A7 job. It is not SMP or physical hardware evidence. The same job also emitted the earlier DUP_INTO rollback success marker.

### FD observer expansion

Extended the existing test-only, pointer-scoped close observer in `src/context/file.rs` to distinguish:

- descriptor close attempts;
- Arc strong references observed at descriptor-close entry;
- detach attempts;
- successful detach completion;
- final Arc close-path entry;
- successful completion of `scheme.close`.

The completion counters are also scoped to the observed description pointer, so unrelated descriptor activity in parallel tests cannot pollute the observed result. `FileDescription::try_close` receives the test-only description identity solely for this observation.

The shared Time-scheme regression now expects the first close to observe two strong Arc references, one detach attempt/completion and no final scheme close; the final close observes one strong reference, a second detach completion, entry into final close and one successful scheme close.

Commit: `17876be383f0931a8fb1a229d2867f53daea013c` (includes the preceding observer expansion commit `33305e1b638dd52d8cf30080bc582e5c7d5f9539)).

### Validation boundary

The observer changes are committed but not yet formatted, compiled, or executed. The kernel repository currently has no workflow run associated with this audit-branch commit. The QEMU result above validates the separate paired ProcScheme implementation, not this new test observer. Continue to distinguish those two evidence tracks.


## Follow-up: Pipe queued-FD teardown and orphaned UserScheme response tests (2026-12-16 17:10 BRT)

### PipeScheme ownership defect and fix

Inspection of `PipeScheme::close` found that a pipe's `fd_queue` held `Arc<LockedFileDescription>` values, but final pipe destruction previously dropped the queue without calling `close_descriptions`. Dropping those Arcs bypassed descriptor detach and scheme-close notifications.

A second lifetime issue mattered: waiting for `Arc::into_inner(pipe)` to succeed was insufficient. An in-flight operation may retain another `Arc<Pipe>` after the final endpoint is closed. The queue must be drained when the final endpoint is marked closed and removed from `PIPES`, independently of whether all external Pipe Arcs have disappeared.

The final-endpoint path now drains `fd_queue` under its mutex and explicitly calls `close_descriptions`. The reader-alive flag is cleared before acquiring the queue lock; a concurrent writer either finishes its enqueue before the drain or observes the closed reader and closes its rejected descriptors.

Added regressions:

- `final_pipe_endpoint_closes_queued_descriptors`: a descriptor queued by `kfdwrite` remains owned while the reader endpoint closes, then is detached and scheme-closed when the writer endpoint closes last.
- `fdwrite_to_closed_reader_closes_rejected_descriptors`: a rejected FDWRITE after reader closure explicitly closes the submitted descriptor.
- Existing batch-capacity boundary test remains intact.

Commits: `9bfc9a10714ba203b414e7f5bb00ad1cc2c07e98`, `83bf5b0d6feeb5afdc7ce9d358cd23e7244a34f3`, `9decbaa7bec2c3deadc64c4eb5b9ab2e776111c4`, `70b836bd4bd6a8bd31339650e67cd4d9130baacb`.

### UserScheme orphaned response ownership

Added direct regressions for the response cleanup primitive used by orphaned/invalid response paths:

- `Response::Fd` closes the transferred description through FileDescriptor::close.
- `Response::MultipleFds(Some(...))` closes every description in the transferred batch.

Both use the pointer-scoped observer and assert detach attempt/completion, final Arc close-path entry, and successful scheme close. Existing ARMv7 metadata truncation/request-ID tests remain unchanged.

Commits: `1c3a0a949b0c4092b20893ea7ce543197cad19c5`, `3b5d74cc89c32295a58bf4b85f58a6fb17931217`.

### Validation boundary

These new PipeScheme and UserScheme regressions are committed source only. No host test, formatting, compile, ARMv7 or QEMU run has yet been associated with these commits. Do not report them as passing until executed.

The broader UserScheme caller-death, munmap failure, handler-address-space and grant/frame lifetime matrix remains open. In particular, `into_drop` still logs an error when handler-side `munmap` fails; the ownership of the consumed `PageSpan` and any partially unmapped grants needs a dedicated transactional/retention design before changing that path.


## Branch-history reconciliation with main (2026-12-16 17:20 BRT)

The audit branch had diverged from `main`: 145 audit-side commits and 12 main-side commits after merge base `bdbfb27f4a71b0282f880fa3298625cb65b8bcf3`. The histories were reconciled with a real two-parent merge commit:

- Merge commit: `f7b995d1bf9c88c0b3db3c5e0bf455c656e13a21`
- First parent (audit branch before reconciliation): `b365bdf6ad2b09bf0adc95301cd8e68cf5851ec9`
- Second parent (main): `458cc4358907a9e77687479d35fdb58ff0c859c1`

No reset, rebase, squash, force-push, or deletion of either side's commits was performed. The branch's existing tree was retained as the merge base for content composition, and the main-side additions were incorporated:

- Added `AGENTS.md`, the ARMv7 DMA coherency contract, the RedoxFS 0.9+ integration plan, and the security-hardening policy.
- Merged the main README's repository-ownership and security-hardening guidance into the audit branch's existing README.
- Preserved the audit branch's ARMv7 and FD-audit document index while adding the main-side DMA, RedoxFS, and security entries.
- Merged the main-side ARMv7 DMA cache-alias maintenance function and grant-time call into the branch's newer `src/context/memory.rs`, retaining the branch-side memory-management changes.

Post-merge verification confirmed that the merge commit has both expected parents, `main` is an ancestor of the audit branch, the audit branch has no commits missing from `main`, the FD audit document and branch-side implementation remain present, and the merged files contain no conflict markers.

This is a history/content reconciliation only. It does not constitute a new formatting, compilation, unit-test, ARMv7 build, or QEMU validation run. All earlier validation boundaries remain in force.


## FD ownership cleanup and integrated validation (2026-12-16)

### Implementation follow-up

- `AddrSpace::munmap_inner` now preflights every overlapping grant before extracting or unmapping any part of the requested span. A rejected span therefore leaves the grant registry unchanged instead of partially mutating it.
- `UserInner::into_drop` upgrades the handler address space before tearing down the wait queue and keeps the resulting `Arc<AddrSpaceWrapper>` alive throughout cleanup. `PageSpan` is only a range descriptor; the address space owns the grants. If unmap is rejected, the preflight leaves those grants registered. If the handler context is already unavailable, another address-space owner retains them, or the final owner performs normal address-space reclamation.
- `WaitCondition::wait` and `wait_inner` no longer tie the borrow of a `LockToken` to the token's inner lock lifetime. This permits the interrupted Pipe write path to release the queue lock token before closing the rejected descriptor batch.
- `PipeScheme` drains its queued descriptors when the final endpoint closes, independently of whether an in-flight `Arc<Pipe>` prevents `Arc::into_inner` from succeeding. The regression retains an extra Pipe Arc while closing both endpoints.
- The Pipe tests cover an oversized FDWRITE batch and the interrupted-wait cleanup branch. The latter exercises the exact cleanup helper used by the interruption branch; it does not simulate a live scheduler interruption.
- `FD_EXCLUSIVE` now rejects the entire shared-reference batch and closes every submitted reference. `CONSUME` closes the consumed descriptor batch even when the scheme call returns an error.
- UserScheme teardown closes descriptors in `Waiting`, `Responded(Fd)`, and `Responded(MultipleFds)` states after the handler context becomes unavailable. Orphaned single- and multiple-FD responses also have direct cleanup regressions.
- The test-only close observer now installs a stable mock per-CPU block before scheme setup and retains it until the test thread exits, so `CleanLockToken` teardown cannot observe a dangling per-CPU pointer.
- The feature-gated ARMv7 debug probe was reconciled with the wrapped handle map by reading `.handles.len()`.

### Validation evidence

- Kernel workflow run **#153**, source commit `88b5a233e2ef163e3fcc1a0cae820ccca555f84a`: formatting checks for all eight Rust files touched by this follow-up, syscall ABI check, RMM AArch32 check/build/host tests, focused FD regressions, host kernel tests, complete AArch32 kernel check, ELF link/metadata, and Cortex-A7 QEMU smoke boot all passed.
- The broad host suite excludes `context::switch::tests::test_work_stealing`, which independently SIGSEGVs in this host harness. It is not counted as a passing test and remains a separate issue. All other host tests in the configured run passed.
- Focused FD regression groups passed: shared descriptor close observer; transactional munmap preflight; UserScheme response and handler teardown; `FD_EXCLUSIVE` and `CONSUME`; Pipe queue teardown, capacity rejection, and interrupted-write cleanup.
- Bootloader workflow run **#446** completed the production ARMv7 handoff on the formatted kernel predecessor `3369b3ad65036f2a4bda240e9ce64eca9f751bee`. It emitted `ARMV7: USERSPACE PROC CREATE OPENAT ROLLBACK PASSED` exactly once. For context id 8, the observed registry count changed 3 to 2, handle count 2 to 1, free frames 19290 to 19309, and used frames 843 to 824; the final address-space owner and page tables were reclaimed.
- Bootloader workflow run **#447** completed successfully against the exact final code commit `88b5a233e2ef163e3fcc1a0cae820ccca555f84a`. It emitted `ARMV7: USERSPACE PROC CREATE OPENAT ROLLBACK PASSED` exactly once. The final observer snapshot for context id 8 showed contexts 3 to 2, handles 2 to 1, free frames 19290 to 19309, used frames 843 to 824, grant cleanup, page-table return, and final address-space reference release.

### Validation boundaries and remaining gaps

- The `munmap_preflight` tests exercise the transactional validation helper, not a forced failure halfway through a live hardware unmap. The implementation's preflight is what prevents that partial mutation.
- The UserScheme dead-handler test exercises teardown with an unavailable handler context and populated Waiting/Responded states; it is not a concurrent live caller-death race test.
- The Pipe interruption regression exercises the cleanup helper called by the interrupted wait branch, not an actual asynchronous scheduler signal.
- The `FD_EXCLUSIVE` and `CONSUME` regressions exercise the extracted production cleanup helpers rather than invoking a complete userspace syscall through a live context.
- The production QEMU scenario validates the ARMv7 loader/kernel handoff and ProcScheme create/OPENAT rollback. It does not itself exercise UserScheme FD transfer, PipeScheme FDWRITE, or the FD_EXCLUSIVE/CONSUME syscall paths.
- The production QEMU target is the single-core Cortex-A7 environment; it is not SMP or physical-board validation.
- Repository-wide `cargo fmt --all -- --check` reports formatting drift in unrelated files already present on the merged tree. The CI formatting gate therefore checks the eight Rust files changed by this follow-up, and those checks pass.


## Initial CLOEXEC architecture audit (2026-12-18)

### Scope and pinned source versions

This is an initial source-level audit, not a completed CLOEXEC correctness review. No implementation change or runtime test is claimed here.

The kernel findings below refer to this audit branch at its pre-documentation HEAD:
- Kernel branch: `audit/fd-transfer-error-cleanup-20261216`
- Kernel source HEAD inspected: `314313d4608527c27f8110901f7d5038d3b0e335`
- Kernel `syscall/src/flag.rs` blob: `096de7ab64ad46fe37c82111af83a707dde412cd`
- Kernel `src/syscall/fs.rs` blob: `29154610a84fd51df59773bd29fbbe0bebd74200`
- Kernel `src/context/context.rs` blob: `09bffb250692044306e976302fee41c5e204582f`
- Kernel `src/scheme/proc.rs` blob: `d95fbb4fab6dcc3fc80ec6b515891766a88275d9`

The relibc/Redox-RT source was inspected at upstream `redox-os/relibc` commit:
- `b719574625daa894b4467a947c45fc4b3bd2d1f1` (master at inspection time, 2026-12-18)
- `redox-rt/src/sys.rs` blob: `eb7531e6b1405231d6ba0aa97947e058b32ee499`
- `redox-rt/src/proc.rs` blob: `3fb375f3e16e347479a88b5aa09153cf9b01ea17`
- `redox-rt/src/signal.rs` blob: `dec340a5c75a2102f1153799373b2eae7d4555c1`
- `src/platform/redox/exec.rs` blob: `6935405dc46ba63419e61376a0fda6fd14208b4a`
- `src/platform/redox/mod.rs` blob: `beb74a0e08cc10d2abbbc2e70d5712c118c52c80`

Re-fetch these sources before implementation. The relibc repository is separate from this kernel repository; this entry records observations and follow-up work, not changes to relibc.

### Confirmed architecture observations

#### 1. CLOEXEC is userspace descriptor metadata, not kernel FileDescription state

- Kernel `FileDescription` stores open/status `flags`; `openat_into` initializes those with `flags as u32`. A FileDescription can be shared by multiple descriptor entries, so this is not a suitable authoritative location for per-descriptor CLOEXEC.
- The kernel's `fcntl` implementation handles `F_GETFL`, `F_SETFL`, and `F_GET_SCHEMEID` locally after scheme delegation. `F_GETFD`, `F_SETFD`, and `F_DUPFD_CLOEXEC` are not implemented there as per-descriptor kernel operations.
- The kernel ABI defines `FobtainFdFlags::CLOEXEC`, `RecvFdFlags::CLOEXEC`, and `CallFlags::FD_CLOEXEC`. The source comment beside `FobtainFdFlags::CLOEXEC` explicitly says CLOEXEC is intended to remain outside the kernel when the stable ABI moves to relibc.
- Redox-RT owns a process-global `FILETABLE` (`static FILETABLE: FdTbl`). Its `FdTblInner` combines a POSIX descriptor table and an upper/internal descriptor table.
- POSIX entries store `OCCUPIED`, `CLOEXEC`, and `CLOFORK`; upper entries also carry flag bits. `get_fd_flags`, `set_fd_flags`, and iteration expose CLOEXEC for both tables.
- Redox-RT intercepts `F_GETFD`, `F_SETFD`, `F_DUPFD`, and `F_DUPFD_CLOEXEC` in its `fcntl` wrapper. The public relibc `FD_CLOEXEC` and `O_CLOEXEC` values are both `0x0100_0000` on this Redox target.

**Security implication:** a program that bypasses Redox-RT and directly issues descriptor syscalls does not participate in the CLOEXEC metadata protocol. The kernel's FileDescription flags may contain the open bit, but the inspected kernel has no independent per-FD flag or exec-time close mechanism to enforce it. This is an architectural gap for direct-syscall callers, not merely a libc API quirk. A dedicated syscall-level reproduction is still required.

#### 2. Open paths register metadata before the kernel open

- `openat_into_posix` disables signal delivery for the current thread, reserves a POSIX entry via `add_posix(flags, ...)`, then calls `syscall::openat_into`. If the syscall returns an error, it removes the reserved metadata entry.
- `openat_into_upper` follows the same reservation-then-syscall shape using `insert_upper(flags, ...)`.
- This makes ordinary relibc opens record O_CLOEXEC in Redox-RT. It is not one atomic operation spanning metadata reservation and kernel descriptor creation: the metadata lock is released before the syscall.
- The rollback handles a synchronous open error. It does not, by itself, prove safety against a sibling thread running exec/close while the slot is reserved.

#### 3. Descriptor transfer has distinct metadata paths

- In Redox-RT's `sys_call_ro`, incoming FDs are registered with `bulk_insert`; `CallFlags::FD_CLOEXEC` selects `O_CLOEXEC` for the new metadata entries. A failed raw call removes the provisional entries.
- In `sys_call_wo`, outgoing FDs are removed from the sender's Redox-RT metadata after a successful non-clone transfer.
- Kernel `ProcScheme::kfdwrite` currently names its CallFlags argument `_flags` and does not consume it when installing a descriptor into a target Proc file table. Consequently, do not assume `CallFlags::FD_CLOEXEC` is automatically preserved by every scheme-to-scheme transfer path. Trace the receive contract per scheme and test it.
- Kernel `FobtainFdFlags` and `RecvFdFlags` CLOEXEC bits must be examined separately from `CallFlags::FD_CLOEXEC`; these are distinct interfaces and must not be treated as interchangeable.

#### 4. A lower-to-upper Move appears to discard CLOEXEC metadata

In Redox-RT `fdcntl`:
- The target slot is installed via `override_at(target_fd, ...)`, which initializes the target entry with zero descriptor flags.
- The saved `old_flags` are the target slot's previous flags, for rollback; they are not the source descriptor's flags.
- On successful `FileTableVerb::Move`, the source entry is then removed.
- `FdGuard::to_upper` uses `FileTableVerb::Move` when converting a lower/POSIX FD to the upper table.
- Upper-table iteration does report stored CLOEXEC bits, and exec's close pass examines that iteration.

**Finding:** the observed successful lower-to-upper Move path does not transfer the source CLOEXEC bit to the upper entry. This is a concrete metadata-loss code path and a high-priority candidate bug. Confirm with a focused runtime regression before changing it. Do not conflate this internal Move with POSIX `dup2`, whose destination CLOEXEC behavior is different.

#### 5. The current exec close pass is a multi-step userspace transaction

In `redox-rt/src/proc.rs::fexec_impl`:
- The loader prepares the new image and writes the address-space selection before collecting descriptors to close.
- For same-process exec, it snapshots the current Redox-RT table and selects entries marked O_CLOEXEC, plus the image FD; it excludes the address-space-selection FD.
- It releases the Redox-RT table mutex, sends a separate Proc filetable `Close` request, ignores that request's result, then removes the same numeric FDs from the Redox-RT metadata table.
- Only afterward does it deactivate the TCB, take/drop the runtime's filetable handle, and drop the address-space-selection FD to trigger the switch.
- The source explicitly comments that this approach does not work in multithreaded scenarios and suggests switching the active file table as a possible alternative.

The Redox-RT filetable mutex does serialize individual metadata operations. However, `tmp_disable_signals()` is not a process-wide or cross-thread exclusion primitive: it inhibits signal delivery for the current thread, with depth in the current TCB. The table lock is released between snapshot, kernel close, and metadata removal.

**Risk requiring reproduction:** a sibling thread can change the shared process filetable during that gap. Numeric-slot reuse can make a stale close list refer to a different descriptor; an in-flight open can expose a reserved metadata slot before the kernel FD exists. The kernel Proc `FileTableVerb::Close` path uses `bulk_remove_files`, which validates the whole batch before removing entries. If any listed handle is already absent, the batch can fail before closing the remaining descriptors. Since the caller ignores the close result and still removes metadata for every listed slot, a failed batch can leave kernel descriptors open while their Redox-RT metadata is erased. This is a strong race hypothesis from the current code paths, not yet a runtime-proven exploit.

#### 6. POSIX spawn performs a separate CLOEXEC pass

- `posix_spawn` builds a new child filetable and applies file actions to that table.
- It then enumerates CLOEXEC descriptors from `redox_rt::current_filetable()` (the spawning process's metadata table), adds the executable and a temporary filetable handle, and sends a `FileTableVerb::Close` request to the child table.
- That close request's result is ignored.
- It passes `same_process: false` to `fexec_impl`, so the same-process CLOEXEC close block in `fexec_impl` is not used for this path.

**Open question / candidate bug:** file-action Open descriptors are first opened in the spawning process and then transferred into the child filetable. Successful `sys_call_wo` removes the sender-side metadata. The child close list is built by enumerating the sender's metadata afterward, while Proc `kfdwrite` ignores its CallFlags argument. Establish whether an `addopen` action using O_CLOEXEC is therefore omitted from the child close list. Also test interaction with file-action Dup2/Close and upper descriptors. Do not mark spawn CLOEXEC correct until the child-visible result is tested.

#### 7. Exec, fexecve, and shebang behavior remain incompletely specified

- The relibc exec path deliberately opens the image without O_CLOEXEC because it must read/parse/load the image before the close pass.
- The script/shebang parser reads the original file and may replace the image FD with an interpreter FD. This needs end-to-end coverage for both path-based exec and fexecve.
- The current same-process close list includes the image FD unconditionally, not only when that entry has CLOEXEC. Verify whether this is correct for caller-supplied fexecve descriptors and distinguish caller-owned descriptors from temporary image FDs created by path-based exec.
- The close pass occurs after substantial image preparation. Determine the exact commit point for exec and whether any fallible operation after descriptor closure can return an error while leaving the old image running. In particular, inspect `deactivate_tcb` and the address-space handoff failure semantics before making claims about failed-exec descriptor preservation.

### Initial severity and confidence classification

| Item | Initial status | Priority |
|---|---|---|
| Kernel does not provide authoritative per-FD CLOEXEC for direct syscalls | Confirmed architectural limitation from inspected paths | High |
| Lower-to-upper Move drops source CLOEXEC metadata | Concrete code-path finding; runtime test pending | High |
| Exec snapshot/close/remove sequence is not sibling-thread atomic | Explicitly acknowledged limitation; race consequences need deterministic reproduction | Critical |
| Ignored result from exec/spawn batch close | Confirmed error handling weakness; impact depends on failing close batch | High |
| POSIX spawn Open + O_CLOEXEC transfer/close-list behavior | Candidate bug; reproduce before classification | High |
| fexecve caller-FD lifetime and unconditional image-FD close | Semantic question; POSIX-facing test required | Medium |
| Shebang/interpreter descriptor lifetime and failed-exec rollback | Unverified edge cases | Medium |
| CLOEXEC propagation through every obtain/receive/scheme transfer API | Incomplete trace | High |

### Next steps, in required order

1. **Pin and trace the ABI contract.** Re-fetch current kernel and relibc sources. Trace every consumer of `FobtainFdFlags::CLOEXEC`, `RecvFdFlags::CLOEXEC`, and `CallFlags::FD_CLOEXEC`; map send, obtain, receive, clone, move, and scheme rejection separately.
2. **Reproduce Move flag loss.** Add a focused Redox-RT test for lower POSIX FD with CLOEXEC -> `to_upper` -> `F_GETFD`/iteration. Test both initially set and clear flags and failure rollback.
3. **Reproduce direct-syscall behavior.** Open a descriptor with O_CLOEXEC using raw syscall ABI, then exec a helper that reports whether it survived. Compare with the relibc open path. Also exercise raw `fcntl(F_GETFD/F_SETFD)`.
4. **Audit exec failure commit semantics.** Enumerate every fallible operation before and after the close pass. Inspect `deactivate_tcb`, filetable detach, address-space selection, and error propagation. Verify that failed exec leaves the prior process image and descriptor table intact, or document the exact irreversible point.
5. **Build deterministic multithread regressions.** Coordinate two threads around: open reservation vs exec snapshot; close vs slot reuse; descriptor transfer vs exec; and a stale/missing element in the batch passed to Proc `FileTableVerb::Close`. Assert both kernel-visible descriptors and Redox-RT metadata after each interleaving.
6. **Audit POSIX spawn after file actions.** Test `addopen(O_CLOEXEC)`, `addopen` without it, Dup2, Close, combinations, and upper/lower descriptors. Inspect the child filetable immediately before it starts and from the child image after start.
7. **Test fexecve and shebang separately.** Include caller descriptors with CLOEXEC set/clear, path-based exec, interpreter-open failures, malformed shebangs, and successful interpreter handoff. Check caller-visible FD identity and survival on both success and failure.
8. **Exercise transfer flags end to end.** Cover ProcScheme, UserScheme, PipeScheme, obtain-FD, receive-FD, FD_CLONE, FD_CLOEXEC, and explicit destination slots. Verify which side owns each descriptor after success and every rejection path.
9. **Only after evidence, design the smallest sound fix.** Evaluate atomic metadata+kernel operations, a kernel-assisted close-on-exec transition, or constructing/switching to a prepared child filetable. Do not add CLOEXEC to shared FileDescription flags. Do not treat signal inhibition as a lock.
10. **Commit tests and fixes separately, then update this report.** Preserve the distinction between host, ARMv7, QEMU single-core, SMP, and physical-board evidence.

### Current checkpoint after this first pass

- No source code was modified in kernel or relibc during this investigation.
- No CLOEXEC implementation or runtime regression has yet been added.
- The observations above are now documented as source-level findings, with unproven race and spawn behavior explicitly labeled.
- The immediate next action is step 1 followed by the Move regression; no fix should precede those reproductions.

## CLOEXEC audit execution checkpoint — 2026-12-18 13:08 BRT

This section makes the next work sequence explicit. It supplements the detailed findings and ten-step plan above; it does not mark any pending behavior as reproduced or fixed.

### Current guardrails

- Keep this work on `audit/fd-transfer-error-cleanup-20261216`.
- Do not modify kernel or Redox-RT implementation code until the relevant behavior has a focused, repeatable regression demonstrating it.
- Preserve the distinction between source-level observations, hypotheses, and runtime-confirmed results.
- Record exact test commands, target/configuration, commit SHA, and results. A compile or unrelated green workflow is not evidence for a CLOEXEC runtime property.
- Do not move CLOEXEC into shared `FileDescription` state: it is descriptor-local metadata.

### Ordered execution plan

1. **Revalidate transfer-flag contracts.** Inspect the current kernel and Redox-RT sources and trace `FobtainFdFlags::CLOEXEC`, `RecvFdFlags::CLOEXEC`, and `CallFlags::FD_CLOEXEC` independently. Map send, move, clone, obtain, receive, and rejection paths, including which component owns each descriptor after success and failure.
2. **Reproduce `FileTableVerb::Move` CLOEXEC loss.** This is the immediate task. Create the smallest focused regression for a lower/POSIX-table descriptor whose CLOEXEC bit is set, move it through `FdGuard::to_upper` / `FileTableVerb::Move`, and inspect the resulting upper-table flags using the appropriate iteration and `F_GETFD` interfaces. Include the initially-clear control case and verify failure rollback. Capture the observed before/after state and make the test fail against the current behavior before proposing a fix.
3. **Reproduce direct-syscall behavior.** Compare raw syscall opens using O_CLOEXEC with the ordinary relibc open path. Verify descriptor flags through raw `fcntl(F_GETFD/F_SETFD)` and an exec helper that reports whether the descriptor survived.
4. **Audit exec failure commit semantics.** Trace every fallible operation around the exec close pass, including image preparation, `deactivate_tcb`, filetable detach, address-space selection, and error propagation. Establish which failures must preserve the old image and descriptors.
5. **Reproduce multithreaded races deterministically.** Coordinate sibling threads around open-slot reservation versus exec snapshot, close versus numeric-slot reuse, transfer versus exec, and a stale/missing descriptor in the batch sent to `FileTableVerb::Close`. Check kernel-visible descriptors and Redox-RT metadata after each interleaving.
6. **Verify POSIX spawn file actions.** Test `addopen` with and without O_CLOEXEC, Dup2, Close, combinations, and upper/lower descriptors. Inspect the child filetable before start and descriptor survival from the child image.
7. **Verify fexecve and shebang independently.** Cover caller-provided descriptors with CLOEXEC set and clear, path-based exec, successful interpreter handoff, malformed shebangs, interpreter-open failures, and descriptor identity/survival on success and failure.
8. **Exercise transfer APIs end to end.** Cover ProcScheme, UserScheme, PipeScheme, obtain-FD, receive-FD, FD_CLONE, FD_CLOEXEC, and explicit destination slots. Assert ownership and CLOEXEC state after success and every rejection path.
9. **Only after reproductions, design the smallest sound correction.** Compare atomic metadata/kernel operations, a kernel-assisted close-on-exec transition, and prepared-filetable construction/switching. Do not treat signal inhibition as cross-thread synchronization, and do not conflate descriptor flags with shared open-file-description flags.
10. **Separate tests, fixes, and evidence.** Commit regression tests independently from implementation fixes. Update this report with the reproduction, chosen semantics, exact validation evidence, and remaining limitations. Keep host, ARMv7, single-core QEMU, SMP, and physical-board results distinct.

### Immediate next action

Work only on step 2 after completing the step-1 source revalidation: reproduce the lower-to-upper `FileTableVerb::Move` flag loss. No implementation patch is authorized by this checkpoint. If the behavior cannot be reproduced, revise the finding and document the evidence rather than forcing the test to match the hypothesis.

### Status at this checkpoint

- The architecture findings and ordered ten-step plan are documented.
- The lower-to-upper Move issue remains a source-level finding pending a focused runtime regression.
- No new CLOEXEC implementation change is authorized or recorded by this checkpoint.


## CLOEXEC Move metadata regression — first reproduction (2026-12-18)

### Revalidated source path

The current fork source was re-fetched from `danimesq/relibc` at base commit `b719574625daa894b4467a947c45fc4b3bd2d1f1`. The test-only branch is `audit/cloexec-move-regression-20261218`.

The relevant production path remains:

1. `FdGuard<false>::to_upper()` calls `fdcntl(fd, None, FileTableVerb::Move, UPPER_FDTBL_TAG)`.
2. `fdcntl()` validates the source entry and selects a free upper-table slot.
3. `override_at(target_fd, ...)` reserves that upper entry with flags zero.
4. After a successful kernel Move, `fdcntl()` removes the lower source entry.
5. No source flags are copied to the upper destination.

The upper-table flag lookup and iterator expose the destination's stored flag. The exec CLOEXEC enumeration uses that iterator. This makes a lost bit observable in both the metadata lookup used by F_GETFD and the enumeration used by the exec close pass.

### Focused test and CI evidence

The test-only work is isolated in:

- Repository: `danimesq/relibc`
- Branch: `audit/cloexec-move-regression-20261218`
- Regression/testability commit: `8d610c0294a3293a2a69cf69ff70a7fdd0bae387`
- CI workflow commit: `3a04ff7f52618dfdb0b1ff077af3d3ceb611df3d`
- Workflow run: [#50413140866](https://github.com/danimesq/relibc/actions/runs/50413140866)
- Workflow result: **success**, with the CLOEXEC-set test failing by design and the workflow verifying the exact expected assertion.

The workflow executed three focused tests:

| Case | Observed result |
|---|---|
| Source initially has CLOEXEC clear | Passed; upper destination remains clear |
| Simulated kernel Move rejection | Passed; source retains CLOEXEC and provisional destination is removed |
| Source initially has CLOEXEC set; simulated successful Move | Regression reproduced: assertion observed `left: 0`, `right: 16777216` (`O_CLOEXEC`) |

The third test is an expected-failure regression gate. The CI job only succeeds when the test fails specifically because the destination has `0` rather than `O_CLOEXEC`; unrelated compilation or test failures are not accepted as reproduction.

The tests run the same extracted metadata preparation, rollback, and commit helpers now called by production `fdcntl()`. They inspect `FdTblInner::get_fd_flags()` and `FdTblInner::iter()`. The kernel syscall result is simulated at the call boundary.

### Evidence boundary

This confirms the **Redox-RT metadata transition bug** for the lower-to-upper Move success path, with a clear-flag control and a failed-operation rollback control. It is stronger than source inspection alone.

It is **not yet an end-to-end runtime reproduction**: the host test does not instantiate a live `FdGuard`, invoke `FdGuard::to_upper()`, issue the real Proc filetable Move syscall, or call the public `fcntl(F_GETFD)` wrapper. The test-only host build exposes Redox-gated auxv constants using `RUSTFLAGS='-Aexplicit_builtin_cfgs_in_flags --cfg target_os="redox"'`; it is not a Redox OS execution environment.

No CLOEXEC fix has been made. Keep step 2 open until a Redox runtime/integration test exercises the real `FdGuard::to_upper()` and kernel `FileTableVerb::Move` path. Do not proceed to step 3 or implement a fix on the basis of this metadata-only result alone.


### Live Redox integration follow-up (2026-12-18)

The metadata-only host reproduction above is now accompanied by target-gated runtime tests in `danimesq/relibc`:

- Runtime-test source commit: `ca4020744b1261059397dacf2e68157b8b0bf851`.
- CI/Redoxer job commit: `66b3871c48b96e25467548aa6906f73186b6b857`.
- Branch: `audit/cloexec-move-regression-20261218`.
- Workflow run: [#50413606808](https://github.com/danimesq/relibc/actions/runs/50413606808).

These tests run only for the actual `x86_64-unknown-redox` target. They open `/scheme/sys/uname` as a lower/POSIX descriptor, exercise `F_SETFD` where applicable, invoke the real `FdGuard::to_upper()`, and inspect both `F_GETFD` and the live Redox-RT table iterator. The CI uses Redoxer to execute the test binary in a Redox VM. The host job in workflow run #50413606808 completed successfully: the clear-bit control and rollback unit test passed, and the set-bit metadata regression failed with the exact expected `0` versus `O_CLOEXEC` assertion.

The live Redox VM job in workflow run #50413606808 installed Redoxer successfully, but `redoxer toolchain` failed before any target test was compiled or executed: the first download from `https://static.redox-os.org/toolchain/x86_64-unknown-linux-gnu/x86_64-unknown-redox/SHA256SUM` returned HTTP 403. The clear-bit and set-bit live test steps were skipped. This is an infrastructure/toolchain-source blocker, not a CLOEXEC test result.

A later host workflow run [#50414056078](https://github.com/danimesq/relibc/actions/runs/50414056078), source commit `44a38b95e6f6202ed7dc02ef22968ad87557b913`, also compiled the two target-gated Redox runtime tests into the host test binary. They are marked ignored on the Linux host and therefore were type-checked but not executed. The host metadata regression and both controls completed with the expected results again.

Step 2 remains **partially reproduced at the Redox-RT metadata layer, not yet confirmed on a live kernel**. The Redox runtime test code is present, but its VM execution remains blocked until a usable target toolchain and Redox test image are available. No fix has been made and no later audit step has been started.
