# UserScheme concurrency audit

Date: 2026-12-16
Base commit: `314313d4608527c27f8110901f7d5038d3b0e335`
Base branch: `audit/fd-transfer-error-cleanup-20261216`

## Scope

This follow-up targets real interleavings in `UserInner::respond`, caller
teardown, and handler address-space unmapping. It does not treat the existing
deterministic ownership tests or the production ProcScheme/OPENAT QEMU run as
coverage for these races.

The current source was inspected at the base commit. No Rust source or test
was changed in this preparatory commit.

## Source-level observations

1. `respond` takes the state-table lock, replaces a state with
   `Placeholder`, and then either installs `Responded` and unblocks the
   upgraded caller, or removes the state when the caller's `Weak` cannot be
   upgraded.
2. The caller can become runnable after `unblock_context` while
   `respond` is still attempting to unmap `callee_responsible`. A test
   must therefore exercise the overlap, not merely call the operations in
   sequence.
3. If the handler address space cannot be upgraded, or `munmap` rejects the
   span, `respond` returns an error. The grant registry remains the owner;
   a `PageSpan` is only a range descriptor and is not itself ownership.
4. `into_drop` relies on the invariant that every in-flight call retains an
   `Arc<UserInner>`. It snapshots the handler address space before draining
   states and attempts to unmap callee-owned spans while retaining that
   address-space owner.
5. A deterministic test with an empty `Weak<ContextLock>` proves the
   orphan-response cleanup branch, but does not prove the race between a
   caller's final strong reference and `Weak::upgrade`.

## Required concurrency scenarios

### A. Caller death versus response

Arrange for a caller to own the final strong context reference while a
response is submitted. Use an explicit synchronization point immediately
before the response's `Weak::upgrade` decision, then release the caller
reference. Repeat both legal orderings:

- upgrade succeeds: the response is installed and the caller is unblocked;
- upgrade fails: the waiting state is removed and response-owned descriptors
  are closed.

Assertions: exactly one terminal state transition; no descriptor leak or
double close; no stale slab entry.

### B. Wakeup versus callee-owned unmap

Pause response processing after the caller has been unblocked but before
`munmap` completes. Let the caller resume while the unmap is pending.

Assertions: the caller cannot cause the grant to be freed twice; the
address-space grant registry remains authoritative until successful unmap or
final address-space teardown; failed unmap leaves the grant accounted for.

### C. Handler teardown versus an in-flight response

Hold a real in-flight `Arc<UserInner>`, begin teardown of the externally
visible scheme handle, and race response completion against the final
in-flight owner being released.

Assertions: `into_drop` cannot run while an in-flight call still owns the
inner object; once it runs, all remaining waiting/responded descriptors are
closed exactly once and callee-owned grants remain reachable by their owner.

### D. Duplicate/late responses

Submit two responses for one request while coordinating their attempts to
claim the same state.

Assertions: one response may claim the waiting state; the loser receives the
existing invalid-state error and closes all descriptors it brought. No
response descriptor is silently abandoned.

### E. Unmap failure under overlap

Inject a deterministic unmap failure while the caller is allowed to resume.
Then release the final handler/address-space references in a controlled order.

Assertions: failure does not erase grant ownership; final address-space
teardown reclaims the grant; no caller/handler path independently frees the
same grant.

## Harness requirements

- Use real kernel synchronization and real `UserInner` / context / address
  space objects. Do not model concurrency with sequential calls or a
  standalone imitation of the state machine.
- Add test-only rendezvous hooks at narrow transition boundaries. Keep them
  absent from non-test builds.
- Avoid holding the state-table lock while waiting at a rendezvous point.
- Make each schedule deterministic with barriers/conditions rather than
  sleeps or timing assumptions.
- Instrument descriptor close counts and grant registration/reclamation.
- Run each controlled schedule repeatedly, then run the relevant kernel test
  target and the production QEMU suite.
- Keep the existing formatting policy: check the files touched by this
  campaign rather than reformatting unrelated pre-existing files.

## Implementation order

1. Identify the kernel test target's supported way to create and schedule
   concurrent contexts/threads. Do not assume host `std::thread` is usable
   in this no-std kernel test environment.
2. Add test-only rendezvous support around the caller-upgrade decision and
   the post-unblock/pre-unmap boundary.
3. Implement scenario A and assert descriptor accounting.
4. Implement scenario B and assert grant ownership across failed and
   successful unmap.
5. Implement scenarios C-E.
6. Run targeted tests, touched-file formatting, and production QEMU.
7. Record exact commands, outcomes, and any unsupported schedules. Do not
   describe deterministic state tests as real race coverage.

## Current validation status

This document records source-level analysis only. No concurrency test was
added or executed in this preparatory step. No kernel build, QEMU run, or
formatting check was run here.
