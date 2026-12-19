# UserScheme concurrency and teardown audit

Date: 2026-12-16 to 2026-12-17  
Parent: `audit/fd-transfer-error-cleanup-20261216`  
Scope branch: `audit/userscheme-concurrency-20261216`

## Findings

### 1. Deferred `UserInner` teardown leaked explicitly owned descriptors

`SchemeList::remove` calls `UserInner::into_drop` only when
`Arc::into_inner(user.inner)` succeeds. An in-flight operation can retain a
strong `Arc<UserInner>`, making `into_inner` return `None`. When that
operation later released the final `Arc`, the fields of `UserInner` were
previously dropped normally.

That was insufficient: `State::Waiting` and `State::Responded` hold
`Arc<LockedFileDescription>` values, but `FileDescriptor` has no automatic
`Drop` close. Dropping those references did not perform the explicit
scheme close/detach operation. The deferred final-drop path could therefore
leak descriptors.

**Fix:** `UserInner::inner_drop` now owns the shared, idempotent cleanup
routine. Explicit `into_drop` and `Drop::drop` both use it. The final
`Arc<UserInner>` now closes descriptors from waiting and responded states,
consumes the wait condition using the caller's clean token, and attempts to
release callee-owned spans while retaining the handler address-space owner.

The wait queue is held in `ManuallyDrop` because its condition must be
explicitly consumed with a `CleanLockToken`; `cleanup_done` prevents a
second take or second cleanup.

### 2. `Weak::upgrade` and duplicate response claims

`UserInner::respond` performs `Weak<ContextLock>::upgrade` while holding
the state-table lock. That strong reference, if obtained, keeps the caller
alive through the liveness decision and the subsequent unblock call. The
same lock serializes competing responses attempting to claim a `Waiting`
state.

Two host-thread tests now exercise the actual response method and state lock:

- `concurrent_duplicate_orphan_responses_close_every_descriptor_once`
  runs 16 rounds with two responders racing for one orphaned request. Exactly
  one response may claim the entry; the other must receive `EBADFD` and
  close the descriptor it supplied. The test checks that the slab entry is
  removed and that all descriptor references are explicitly closed.
- `caller_last_arc_drop_races_with_userscheme_response_upgrade` runs 8
  rounds, racing the caller's final strong-reference drop against the real
  `Weak::upgrade` in `respond`. Either legal result is accepted: a retained
  response or orphan cleanup. Both paths must leave no stale request state
  and close all descriptor ownership exactly once.

The caller fixture is marked `Dead` deliberately. These tests isolate the
reference-count/liveness race and do not pretend that a synthetic context is
registered with the kernel scheduler.

### 3. Scheme-handle removal while a response is in flight

`scheme_removal_during_inflight_response_cleans_on_final_arc_drop`
coordinates removal of the external owner with a response worker retaining
the final in-flight `Arc<UserInner>`. It verifies the `Arc::into_inner(None)`
case, the response's descriptor transfer, and final-drop cleanup.

`dropping_last_userscheme_arc_closes_waiting_and_responded_descriptors`
also checks final-drop cleanup directly with both `Waiting` and
`Responded` entries populated.

### 4. Host-test fixture exposed an independent `AlignedBox` bug

The new caller-liveness fixture needs a valid kernel `Context` without
allocating syscall frames from the kernel's physical-frame allocator.
`Context::new_test_context` provides that fixture with dummy syscall frames.

Using it exposed a pre-existing error in the `cfg(test)` implementation of
`AlignedBox::try_zeroed_slice`: it converted `Vec::with_capacity(len)`
directly to a boxed slice. Capacity is not length, so the resulting slice
could be empty even when the wrapper was reconstructed with a nonzero length.
`new_kfx` then wrote through an invalid slice and the host test process
segfaulted.

**Fix:** the test implementation now initializes exactly `len` zeroed
elements before leaking the boxed slice. Two regressions verify the requested
length, zero initialization, writable elements, and the zero-length case.

## Grant ownership and unmap errors

- `PageSpan` is a range descriptor, not an owner of mapped grants.
- `AddrSpaceWrapper` owns the grant registry; `munmap` delegates to
  `AddrSpace::munmap_inner`.
- `munmap_inner` validates the full requested span before extracting the
  first grant.
- `munmap_preflight_rejects_later_pinned_grant_before_mutating_any_grant`
  verifies that a rejected range leaves earlier and later grants registered.
- During `UserInner` cleanup, the handler address-space `Arc` is retained
  while callee-owned spans are unmapped. If unmap is rejected, the grant
  remains owned by the address-space registry; its final owner performs
  normal address-space reclamation.

The source-level ownership question is therefore narrower than the original
hypothesis: consuming a `PageSpan` does not consume grant ownership. The real
address-space lifecycle is now covered by
`live_addrspace_fmap_borrow_rejects_unmap_until_borrower_releases_frame`: it
uses real grants and `Grant::borrow`, observes the real pinned-grant `EBUSY`
failure, consumes the borrower's real external-unpin result, and retries the
callee unmap successfully. This host-emulated address-space test does not
exercise caller wakeup or a multi-CPU scheduler.

## Exclusive descriptor reception

The outbound syscall path already checked `CallFlags::FD_EXCLUSIVE`. The
receive side was asymmetric: legacy UserScheme `ObtainFd` translated the
flag into `FobtainFdFlags::EXCLUSIVE` but ignored it; UserScheme v2
`Recvfd` and Pipe `fdread` also inserted returned descriptors without a
kernel-side ownership check.

`context::context::accept_exclusive_fd_batch` now centralizes the predicate:
every description must have exactly one strong owner at the transfer boundary.
A shared batch is consumed, each transferred reference is closed, and the
operation returns `EBUSY`. The check is applied to legacy `ObtainFd`,
UserScheme v2 `Recvfd`, and Pipe `fdread` when inserting into the upper
descriptor table. Non-exclusive receive paths are unchanged.

The syscall-level regressions exercise this shared helper through its wrapper:
one verifies that a shared batch is rejected and all transferred references
are disposed of; another verifies that a uniquely owned descriptor is accepted.
These are helper/ownership tests, not full user-process protocol tests for each
scheme receive path.

The other legacy `FobtainFdFlags` (`MANUAL_FD`, `UPPER_TBL`, and
`CLOEXEC`) were not altered and still need a separate ABI/ownership review.

## Validation coverage

The CI workflow
`.github/workflows/armv7-kernel-compile-probe.yml` includes this branch and
runs:

- the focused descriptor, UserScheme, PipeScheme, `FD_EXCLUSIVE`, and
  `CONSUME` regressions;
- the kernel host test suite, excluding the separately isolated
  `context::switch::tests::test_work_stealing` crash;
- AArch32 syscall ABI and RMM checks/build;
- the complete AArch32 kernel check and ELF link/metadata validation;
- a separate ARMv7 Cortex-A7 QEMU smoke image.

Run `49952704776` (commit `30d261303200b8828db400ab137699a8e02aedc2`)
produced these results:

- UserScheme metadata/concurrency/teardown module: 10 passed, 0 failed.
- Kernel host test suite: 36 passed, 0 failed, 1 filtered out.
- PipeScheme focused tests: 5 passed, 0 failed.
- AArch32 RMM checks/build, kernel check, ELF link, and ELF metadata:
  passed.
- QEMU smoke image: reached the AArch32 entry marker and passed BSS/data,
  FDT, and PL011 serial checks.

The overall workflow gate on that run failed only because `rustfmt`
requested a line wrap in the new scheme-removal test. That formatting was
corrected in a subsequent commit, and `src/common/aligned_box.rs` was added
to the workflow's formatting file list.

The authoritative follow-up is run `50218689912` (CI #215), on commit
`95b467387bac713e38f04f21f1d099e320553ee5`. The complete workflow passed:

- RMM host suite: 15 passed, including
  `unmap_prunes_empty_tables_after_deep_mapping_failure`.
- Focused FD ownership regressions: 3 passed; PipeScheme focused tests: 5
  passed.
- Kernel host suite: 48 passed, 0 failed, 1 isolated work-stealing test
  filtered out. This includes the eager-borrow rollback and fmap pin
  regressions.
- Formatting, AArch32 syscall ABI, RMM target check/build, complete kernel
  check, ELF link/metadata, and the final AArch32 gate all passed.
- Cortex-A7 QEMU smoke observed both serial success markers, validated BSS
  and `.data`, FDT and PL011, and exited only through the expected timeout
  after remaining in WFI.

This run validates the exact source commit above. A later docs-only commit
must be checked separately if it changes the branch tip.

## Remaining integration limits

1. **Combined response/munmap/scheduler interleaving:**
   `userscheme_response_real_munmap_and_scheduler_handoff_share_one_interleaving`
   uses the shared `UserInner::respond_with_unmap` state machine. Its test-only
   wrapper maps a real handler-owned page through `AddrSpaceWrapper`, calls
   the real callee-side `munmap`, and pauses after the unmap commits but before
   response publication. At that boundary it asserts that the request remains
   `Responding` and the caller remains `Blocked`. It then allows the ordinary
   notification/publication path to continue, observes the real
   `unblock_context` wakeup, drains the production local wakeup list into the
   scheduler run queue, and selects the same caller through
   `select_next_context` while acquiring the caller's live `AddrSpaceWrapper`.
   Barriers make the interleaving deterministic without sleeps or a simulated
   scheduler. This is single-CPU host coverage; it does not execute the
   architecture context-switch assembly or claim multi-CPU hardware coverage.
2. **Transactional unmap failure and retry:** `failed_callee_unmap_preserves_request_for_retry`
   verifies the response state machine's injected `EBUSY` retry boundary.
   Separately, `live_addrspace_fmap_borrow_rejects_unmap_until_borrower_releases_frame`
   now creates real source, callee and borrower address spaces. It verifies
   that a live fmap pin makes the callee's real `munmap` return `EBUSY`
   without removing the grant, PTE or frame reference; releasing the borrower
   clears that pin once, after which the same callee unmap succeeds.
   The same test injects a real `PageMapper` allocation failure through
   `TheFrameAllocator` while `Grant::borrow` is installing page tables. It
   checks that the failed destination grant and PTE are absent, the acquired
   frame reference and fmap pin are released, and intermediate page-table
   frames return to the allocator. The successful retry then verifies
   exactly-once external-unpin and successful kfunmap callback delivery.
3. **Hardware concurrency:** the ownership races use host `std::thread`
   instances contending on the actual kernel state lock and response method.
   The combined response/unmap/scheduler test uses deterministic barriers and
   the real single-CPU host scheduler path. Neither test claims multi-CPU
   kernel scheduling or an architecture context switch.
4. **QEMU scope:** the ARMv7 run is a boot smoke test for entry, memory
   initialization, FDT, and serial output. It does not exercise UserScheme FD
   transfers in QEMU.

The host tests now cover real page-table rollback, response publication
after a real callee `munmap`, and the scheduler handoff in one deterministic
single-CPU interleaving. The architecture context-switch assembly and
multi-CPU hardware scheduling remain outside this test coverage.


## Deferred final-owner cleanup follow-up

The final-owner paths no longer manufacture a second `CleanLockToken` from
`UserInner::drop` or `AddrSpace::drop`. Those destructors transfer their
owned state into the lock-free deferred-cleanup queue in `src/deferred.rs`.
The queue is drained by `Drop for CleanLockToken`, while the caller's unique
root token is still alive and all token-derived lock guards have already left
scope.

The queue accepts only `Send + 'static` cleanup closures and distinguishes
context-independent work from context-affine work. `defer` is reserved for
callbacks that are safe in any current context. `defer_current` retains the
current `ContextLock`; a different context's token cannot execute that task.
This is required because descriptor close and address-space unmap can invoke
scheme callbacks that use `context::current()`. Explicit
`UserInner::into_drop` and `AddrSpaceWrapper::into_drop` remain synchronous
and continue to use the token already supplied by their caller.

A direct regression test now calls the actual `SchemeList::remove` path with
an in-flight strong reference, performs a real `UserInner::fevent` operation,
and observes cleanup once that final owner is released. The queue itself has
a nested-enqueue regression.

The `cfg(test)` `AlignedBox<[T], ALIGN]` allocator now uses a layout with the
requested alignment, matching production. Non-empty allocations are released
with the same layout; empty slices use a non-null aligned dangling pointer and
skip deallocation. Tests verify 64-, 128-, and 256-byte alignment, as well as
length, initialization, writes, and empty slices.

The response-state machine, real callee-side unmap, and scheduler
handoff are now exercised together by
`userscheme_response_real_munmap_and_scheduler_handoff_share_one_interleaving`.
The separate fmap pin/preflight and eager-borrow rollback tests continue to
cover real grant-registry and page-table reclamation behavior. The remaining
scheduler limitation is hardware-level coverage: this integration test uses
the real single-CPU host scheduler path, not a hardware context switch or SMP.

## Wakeup/unmap protocol correction

`respond` now transitions a request from `Waiting` to `Responding` before
releasing the state-table lock for callee-owned unmap. The caller's wait loop
re-blocks if it receives an unrelated wakeup while the request is in
`Responding`. Only after successful `munmap` does the handler publish
`Responded` and unblock the caller. On failure, the original `Waiting`
ownership (including its descriptor vector and `PageSpan`) is restored and
the rejected response's descriptors are closed.

A host regression covers the failure path with the real response-state
transition and verifies that the request remains retryable and the caller is
not made runnable. The combined
`userscheme_response_real_munmap_and_scheduler_handoff_share_one_interleaving`
test now closes the previous integration gap: it drives the shared
`respond_with_unmap` state machine, performs the real callee
`AddrSpaceWrapper::munmap`, pauses at the post-unmap/pre-publication boundary,
and then follows the actual wakeup queue, run queue, and scheduler selection
path. It remains a single-CPU host test, not a hardware context switch.


## Additional lifecycle boundaries found during implementation

`WaitCondition::Drop` now moves its waiter list into the deferred queue;
explicit `into_drop` remains synchronous. Its cleanup contains only weak
context references and wakeups, so it can run on the CPU that drains the
queue. A concurrent-producer regression exercises the MPSC publication path,
and the root-token destructor is tested as the normal drain point.

The response path upgrades and retains the caller's strong `Arc<ContextLock>`
when it claims `Waiting`, then carries that owner across the callee-side
unmap. This preserves the original liveness guarantee while delaying response
publication and wakeup until unmap succeeds.

The previous `unpin = true` predicate incorrectly treated every
pinned grant as releasable. `GrantInfo::can_extract` now limits that
override to temporary `External` and `AllocatedShared` UserScheme borrow
pins. A `FmapBorrowed` grant remains non-extractable while
`pin_refcount > 0` and returns `EBUSY`, even when `unpin = true`.
`munmap_cannot_force_unpin_a_fmap_grant_still_borrowed_elsewhere` verifies
that the grant and file reference remain registered until the external
borrower releases its pin.

`failed_callee_unmap_preserves_request_for_retry` injects `EBUSY`
through the response's unmap boundary and verifies that the original
`Waiting` state, descriptors and `PageSpan` survive without waking the
caller. It then retries the same request successfully. The separate
`failed_callee_unmap_does_not_publish_or_consume_the_response` regression
continues to cover the missing-handler `ESRCH` case.

`live_addrspace_fmap_borrow_rejects_unmap_until_borrower_releases_frame`
now observes real page-table installation/removal, frame refcounts
`One -> Shared(2) -> Shared(3) -> Shared(2) -> One -> reclaimed`, and
restoration of the free-frame count to its pre-test value. The real external
unpin result is consumed exactly once, and the callee's `UnmapResult` invokes
kfunmap exactly once. The test scheme used here returns success and records
the file number, offset, size and `NEEDS_SYNC` flag, so it covers the complete
callback path rather than only dispatch into the default `EOPNOTSUPP`
implementation. The address-space and page-table paths are real kernel code
backed by the host `EmulateArch` backend; scheduler selection is covered by
a separate single-CPU host test, not by a hardware context switch.

`CaptureGuard::Drop` and `BorrowedHtBuf::Drop` no longer manufacture
`CleanLockToken` instances. Both transfer their cleanup to
`defer_current`, so their tasks run only with the original current
`ContextLock`. `CaptureGuard` preserves the ordinary user-buffer copy-back
path; if copy-back fails, its deferred cleanup still attempts to unmap and
return the borrowed syscall frames. `BorrowedHtBuf` returns its frame to the
owning context's syscall head/tail slot with the supplied token. This removes
the remaining identified token-creation violations in these two destructors.

The cleanup is deferred until a root token for the same context is dropped.
This is safe only while the owning context remains schedulable through that
scope; the queue retains a strong reference to prevent premature destruction.
The context-ownership regression verifies that a different context cannot
execute these cleanup tasks.


## Reaper execution-context ownership

The deferred queue now distinguishes two classes of tasks. Context-independent
work uses `defer` and may be drained by any valid token. `UserInner` and
`AddrSpace` final-owner cleanup use `defer_current`, which retains the
originating `ContextLock`. A token dropped by a different context leaves
those tasks queued; only a token dropped while the originating context is
current can execute them. This matters because descriptor close and unmap
notifications can call back into UserScheme and use `context::current()`.

The new `context_owned_tasks_wait_for_their_originating_context` regression
verifies that another context cannot execute a context-owned task and that
the originating context can drain it. The MPSC producer tests continue to
cover the context-independent queue path.


## Fmap borrow pinning correction

The `munmap(unpin = true)` flag releases only temporary UserScheme pins on
`External` and `AllocatedShared` grants. It must not override a
`FmapBorrowed` pin: that count represents live references from other address
spaces, and those borrowers must release their external grants first. The
previous generic predicate could accept such a grant during preflight, after
which `Grant::extract` asserted that the same grant was still pinned. The
new predicate rejects this case with `EBUSY` before the grant registry is
mutated.

`Grant::borrow` validates the complete contiguous range,
permissions and pin-count overflow before acquiring fmap pins. It acquires
those pins before eager mapping, so the source cannot be unmapped while
destination PTEs are being installed. If a later eager map fails, the rollback
removes every earlier PTE installed by the borrow, queues release of the extra
frame references (including the reference acquired for the page that failed),
completes the destination TLB shootdown, and only then releases the source
fmap pins.

`eager_borrow_rollback_flushes_before_releasing_source_pins` verifies the
kernel cleanup ordering and covers skipped lazy source pages through injected
callbacks. The RMM test
`unmap_prunes_empty_tables_after_deep_mapping_failure` separately exercises
the real `PageMapper` using an emulated architecture and an allocator that
fails after creating intermediate tables; it verifies that the empty table
frames are reclaimed. The live address-space integration now drives this same failure through
`Grant::borrow` using a thread-local failure point in the kernel's actual
`TheFrameAllocator`. The test allows intermediate page-table allocations,
fails a later request, and verifies destination PTE/grant rollback, restored
source pin count, restored physical-frame reference count and reclaimed
page-table frames. The matching external-unmap path uses the same
`UserGrants` helper to release one pin per overlapping fmap grant. The
grant-registry regression verifies that a rejected unmap keeps the grant and
file reference registered until the borrower releases its pin.

## Response interleaving and retry coverage

`respond_with_unmap` is the shared implementation used by the production
`respond` entry point. Its injected operation seam lets host tests pause
between `Waiting -> Responding` and response publication without sleeps.
The barrier test observes the caller's real context status while unmap is
pending. The retry test injects a recoverable unmap error, checks that the
request's original ownership is restored without waking the caller, and then
completes the same request successfully.

 
## Live AddrSpace fmap-borrow and unmap integration

`live_addrspace_fmap_borrow_rejects_unmap_until_borrower_releases_frame`
constructs three real `AddrSpaceWrapper` instances using the kernel's
`AddrSpace::new`, `PageMapper`, grant registry, and `munmap` implementation.
The host-only x86_64 test backend is `rmm::emulate::EmulateArch`, with a
64 MiB emulated physical window and a stable host direct-map backing. The
test does not construct synthetic `GrantInfo` or `PageInfo` objects.

The exercised ownership sequence is:

1. The source address space maps a real zeroed physical grant. Its
   `PageInfo` starts at `RefCount::One`.
2. `Grant::borrow_fmap` installs a real `FmapBorrowed` grant in the callee.
   The source and callee page tables translate the corresponding virtual
   pages to the same physical frame; the frame count becomes `Shared(2)`.
3. Before installing a successful borrower, the test injects a page-table
   allocation failure through the kernel's real `TheFrameAllocator`, after
   intermediate tables have been allocated. The failed `Grant::borrow`
   leaves no destination grant or PTE, releases its acquired source frame
   reference and fmap pin, and returns the intermediate page-table frames.
   The original source frame count returns to `Shared(2)`.
4. A successful `Grant::borrow` then maps the same grant into the third
   address space and pins the callee's fmap grant. All three translations
   resolve to the same physical frame and its count becomes `Shared(3)`.
5. The callee attempts `munmap(..., unpin = true)` while the external
   borrower still holds the pin. The real preflight returns `EBUSY`; the
   callee grant remains registered and pinned, its PTE remains present, and
   the frame count remains `Shared(3)`.
6. The borrower unmaps its real `External` grant. Its real `UnmapResult`
   carries the external-unpin operation back to the callee. Consuming that
   result clears the pin exactly once and reduces the frame count to
   `Shared(2)`.
7. Retrying the callee unmap succeeds. Its PTE is removed, the borrower PTE
   is absent, the source mapping remains, and the frame count returns to
   `One`. The associated `UnmapResult` invokes a successful kfunmap callback
   exactly once and verifies its file number, byte offset, size and
   `NEEDS_SYNC` flag.
8. The source then unmaps its final grant. The frame's `PageInfo` disappears,
   all three address spaces are explicitly destroyed, and the allocator's
   free-frame count returns to the value observed before setup.

The scheduler regression separately uses a real waiting `ContextLock` and
`AddrSpaceWrapper`: `unblock_context` publishes it into the local wakeup list,
the production queue-drain code pushes it onto the scheduler run queue, and
`select_next_context` selects it while acquiring its address-space read
guard. The test does not call the architecture context-switch assembly.

CI run [#222](https://github.com/danimesq/kernel/actions/runs/50516799588)
validated implementation commit
`32e3a32b6c3c9a3694f403b0fc6c75c9b17eccbd`:

- Rustfmt, syscall ABI check, RMM AArch32 check/build, and all 15 RMM host
  tests passed.
- Focused FD ownership regressions passed.
- The new integrated test passed both as a focused test (1/1) and inside the
  complete kernel host suite (49 passed, 0 failed, 1 isolated
  work-stealing test filtered out).
- The complete AArch32 kernel check, ELF link, and ELF metadata validation
  passed.
- The Cortex-A7 QEMU smoke printed the AArch32 entry, FDT + PL011, and
  BSS + .data success markers.

The QEMU run is a separate boot smoke test; it does not run this host
`AddrSpace` test or exercise UserScheme transfers in the guest. CI #222
covers the implementation commit above. At that time, changes to this audit
document were not included in the workflow's path filters. The workflow has
since been updated so changes to
`docs/USER-SCHEME-CONCURRENCY-AUDIT.md` also trigger validation.

## CI #232 and incremental PR checkpoint

CI run [#232](https://github.com/danimesq/kernel/actions/runs/50550148327)
validated the pre-integration audit-branch tip
`7adc92301400e35e0f3620c4bd0aacb9d68da160` on 2026-12-19:

- Rustfmt, the AArch32 syscall ABI check, RMM AArch32 check/build, complete
  AArch32 kernel check, ELF link/metadata validation, and the Cortex-A7 QEMU
  smoke boot passed.
- RMM host tests: 15 passed.
- Focused UserScheme/FD ownership and PipeScheme regressions passed.
- The kernel host suite: 50 passed, 0 failed, with the known
  `context::switch::tests::test_work_stealing` crash isolated and filtered.
- The focused live-grant/unmap and scheduler wakeup/address-space tests passed.

CI #232 predates the combined response/munmap/scheduler interleaving below.
The later CI run for the integration commit must be used as the authoritative
validation of that new test and its workflow wiring.

CI run [#240](https://github.com/danimesq/kernel/actions/runs/50552575011)
validated implementation/test commit
`e774e2ab9d17152dfdedfc572469feb2b5585977` on 2026-12-19:

- Rustfmt, the AArch32 syscall ABI check, RMM AArch32 check/build, full
  AArch32 kernel check, ELF link/metadata validation, and Cortex-A7 QEMU smoke
  boot all passed; the final workflow gate passed.
- RMM host tests: 15 passed.
- The focused UserScheme/FD ownership group passed, including the new combined
  response + real callee munmap + scheduler handoff test (1 passed).
- Live UserScheme fmap borrow/unmap integration passed.
- PipeScheme focused tests: 5 passed.
- Kernel host suite: 50 passed, 0 failed, with only the known isolated
  `context::switch::tests::test_work_stealing` test filtered out.
- QEMU printed the AArch32 entry, FDT + PL011, and BSS + .data success markers.

CI #235 initially failed only because Rustfmt requested formatting changes in
the new integration test/helper. Those exact formatting changes were committed
in `a39bb9a0ddadde77b463d06f4181c50efa2f91ca` and
`e774e2ab9d17152dfdedfc572469feb2b5585977`; CI #240 then passed on the
corrected implementation commit above.

The integration test was subsequently strengthened so a second host thread
independently checks, while the responder is paused after real `munmap`, that
the caller is still blocked and the callee grant/PTE have already been removed.
The observer releases the publication barrier before asserting, preventing a
failed assertion from stranding the responder.

CI run [#243](https://github.com/danimesq/kernel/actions/runs/50552982645)
validated this strengthened test on commit
`9544e100a30763a370a08881725b84eea8a70ef4` on 2026-12-19:

- Rustfmt, focused descriptor/UserScheme/Pipe tests, live fmap borrow/unmap
  integration, and the combined response/munmap/scheduler test all passed.
- The combined integration test passed 1/1; the full kernel host suite passed
  50 tests, with the known isolated work-stealing test filtered out.
- RMM host tests (15), syscall ABI, RMM AArch32 check/build, complete kernel
  AArch32 check, ELF link/metadata, Cortex-A7 QEMU smoke, and the final gate
  all passed.
- QEMU emitted the AArch32 entry, FDT + PL011, and BSS + .data success markers.

CI #243 validates the implementation/test commit. The documentation update
recording this result is validated by the subsequent workflow run triggered
by the audit-document path filter.



**PR #13 is an incremental PR, not the final audit PR.** It merged the
`audit/grant-borrow-rollback-wakeup-20261219` work into
`audit/userscheme-concurrency-20261216` on 2026-12-19. It added real
`Grant::borrow` allocation-failure rollback, successful kfunmap callback
coverage, and the real scheduler wakeup/address-space selection regression.
It did **not** target `main` and did **not** conclude the full UserScheme
concurrency audit. The eventual final review PR is intended to use
`audit/userscheme-concurrency-20261216` as its head and `main` as its base,
only after this branch's final validation and diff review.

## Parallel-branch policy

This audit branch is an independent line of work. Do not rebase it onto,
merge from, or otherwise synchronize it with ongoing upstream/base-branch
development as a prerequisite for completing this audit. Preserve its commits
and history. Reconciling this parallel history with upstream is a separate
future task for the planned AI-assisted merge workflow; it is not part of this
audit's acceptance criteria.

## Main-branch comparison at this checkpoint

GitHub currently reports this parallel audit branch as 291 commits ahead of
`main` and 1 commit behind it, with merge-base
`458cc4358907a9e77687479d35fdb58ff0c859c1`. The comparison spans the
existing parallel development history, not only the UserScheme audit changes.
This is recorded for the eventual PR's scope; it is not an instruction to
rebase, merge, or otherwise synchronize this branch. Any final PR to `main`
must be reviewed as that full branch delta.
