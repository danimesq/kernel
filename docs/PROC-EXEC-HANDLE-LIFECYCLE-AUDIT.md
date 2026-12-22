# Proc exec-handle lifecycle and publication audit

Date: 2026-12-22
Repository: `danimesq/kernel`
Audit branch: `audit/exec-handle-lifecycle-20261222`
Parent: `armv7/kernel-exec-stack-20261221`
Parent commit: `2c0b9cce3be277568577410406aaf59689a2d56a`
Related PR: #17, "Build ARMv7 and exec initial stacks in the kernel"

## Scope and evidence boundary

This audit covers the new `current-addrspace-exec` ProcScheme handle, its relationship to `current-addrspace`, address-space ownership, publication of `AwaitingAddrSpaceChange`, and cleanup after partial or completed stack mapping.

No source-code change is made by this checkpoint. The race described below is a hypothesis requiring a deterministic regression, not yet a confirmed defect. Do not change the mapping/publication sequence until the test demonstrates an invalid externally visible state or incorrect cleanup.

## Lock map

### Global Proc handle table

`HANDLES` is a global `RwLock<L1, HashMap<usize, Handle>>`.

- Proc open/read/write/close paths use it to resolve and mutate handle state.
- `kopenat` snapshots a cloned `Handle` under a read guard, then releases the guard before `open_inner`; this avoids re-entry into `HANDLES` while creating a context.
- The exec writer snapshots the destination `AddrSpaceWrapper` Arc under a read guard, then releases the guard before mapping.
- Exec reservation and final publication each take the write guard separately.
- `close` removes the handle and releases the table guard before context stopping, address-space teardown, or other work that may acquire additional locks.
- `restore_exec_handle_reservation` reacquires the table write lock and restores only if the same handle ID still belongs to the same context and remains `CurrentAddrSpaceExecInProgress`. It does not recreate a closed handle.

### Destination address-space lock

`map_exec_stack` acquires the destination `AddrSpaceWrapper` write guard before installing stack pages.

- The full stack range is mapped page-by-page with `MAP_FIXED_NOREPLACE`.
- The successful prefix is tracked in `mapped_pages`.
- If mapping fails partway through, `munmap_locked` rolls back that prefix while the same address-space write guard is still held. This prevents another mapper from taking the range between failed installation and rollback.
- The guard is dropped before `map_exec_stack` returns successfully.
- If the later Proc-handle publication fails, `unmap_exec_stack` calls the ordinary `munmap` path and therefore acquires the address-space lock again.

### Context lock and publication

The final `AwaitingAddrSpaceChange` is consumed by Proc handle `close`. That path removes the handle first, then calls `try_stop_context`, writes the instruction/stack pointers, and calls `context.set_addr_space`.

The current implementation does not hold `HANDLES` while taking the destination address-space write lock in `map_exec_stack`. It also does not hold the address-space lock while publishing the new Proc handle state.

## Arc ownership map

- Every `Handle` owns an `Arc<ContextLock>`.
- `ContextHandle::AddrSpace` owns an `Arc<AddrSpaceWrapper>`.
- The exec writer clones the destination address-space Arc from the live AddrSpace handle before reserving the exec handle. This keeps the wrapper alive even if the corresponding Proc handle is closed during mapping.
- The exec writer's local context Arc keeps the target context alive during the operation.
- Successful publication stores cloned context and address-space Arcs in `AwaitingAddrSpaceChange`.
- Closing `AwaitingAddrSpaceChange` transfers its address-space Arc into `context.set_addr_space`; the old address space is dropped only when its final owner is released.
- Closing an in-progress exec handle removes the reservation. The writer's later publication check should then fail, and its cleanup path should unmap the stack it mapped.
- The legacy `CurrentAddrSpace` path continues to snapshot an address-space Arc and publish the same `AwaitingAddrSpaceChange` state using its existing three/four-word write ABI.

## Handle state machine

```text
open("current-addrspace-exec")
    -> CurrentAddrSpaceExec

write(exec request)
    -> validate payload and inherited capability FDs
    -> clone live destination AddrSpace Arc
    -> CurrentAddrSpaceExecInProgress
    -> map stack
       -> mapping error: restore to CurrentAddrSpaceExec if reservation still exists
       -> mapping success: attempt publication
          -> live exec reservation + live destination handle:
             AwaitingAddrSpaceChange
          -> reservation removed / destination handle removed / injected publish failure:
             restore reservation only if still present
             unmap mapped stack
             return error

close(AwaitingAddrSpaceChange)
    -> install new stack/IP/address space into Context

close(CurrentAddrSpaceExecInProgress)
    -> remove reservation; in-flight writer must not resurrect it
```

## Implementation checkpoint: scheduler-cooperative publication rendezvous

Commit `b9e0da417b64c7586c9f21d1255d8a9f8dd71f12` adds three
feature-gated Proc probe endpoints:

- `test-arm-exec-publish-pause`: arm a one-shot pause.
- `test-wait-exec-publish-pause`: a second worker yields through
  `context::switch` until the exec worker reaches the boundary.
- `test-release-exec-publish-pause`: release the exec worker.

The pause is placed after `map_exec_stack` succeeds and returns (therefore
after its address-space write guard is released) and before the writer
acquires `HANDLES` for final publication. It uses scheduler cooperation,
not sleep-based timing or an atomic busy-spin. This makes the interleaving
controllable on a single-core QEMU scheduler.

Commit `99013a06078efef59a8b3d10c59c8748248cf3cb` adds a dedicated
AArch32 compile gate with `armv7-forcekill-probe` enabled, so this cfg-gated
code is compiled in CI instead of silently remaining unbuilt.

**This is test instrumentation, not yet a completed regression.** The
userspace harness still needs to create two real workers, wait at this
rendezvous, perform a competing close/address-space operation through the
normal syscall paths, release the writer, and assert the handle, mapping,
frame-counter and retry outcomes. Do not claim the race has been reproduced
or fixed until that harness runs and produces the expected evidence.

## Candidate concurrency regression

There is a lock-release boundary between successful stack mapping and final Proc-handle publication:

1. `map_exec_stack` installs the complete range under the address-space write lock.
2. It drops that lock and returns `MappedExecStack`.
3. The writer then takes `HANDLES` and checks that both the exec reservation and destination AddrSpace handle are still live.
4. If publication is rejected, `unmap_exec_stack` reacquires the address-space lock and unmaps the recorded virtual range.

A concurrent operation using another live handle to the same address space can potentially mutate that range between steps 2 and 4. The cleanup currently identifies the mapping by virtual span, not by a retained grant identity/token. This is a race hypothesis only: the regression must establish whether a legal interleaving can replace or otherwise change the mapping before cleanup, and whether cleanup can then remove state not owned by this exec attempt.

### Required deterministic test shape

- Add a narrowly scoped test-only synchronization point after successful `map_exec_stack` completion and before publication/rollback.
- Use two real worker threads or kernel contexts operating through the production address-space mapping paths. Do not use sleeps as synchronization.
- Pause the exec writer at the boundary.
- In the second worker, exercise the exact competing operation that the API permits on the same destination address space. Record whether the stack range can be unmapped/replaced while the exec attempt is unpublished.
- Resume the writer with a specific publication failure or close race.
- Assert:
  - the exec handle is either still retryable or remains closed, according to the operation that won;
  - the destination handle and context Arcs have the expected strong/weak lifetime;
  - cleanup removes only grants owned by the exec attempt;
  - no replacement mapping is removed;
  - free/used frame counters return to the expected values;
  - retrying exec after a recoverable failure succeeds.
- If the second worker cannot legally mutate the range, record the synchronization/locking reason and test the permitted competing operation instead.

## Failpoints and existing coverage

The parent source already contains feature-gated ARMv7 probes:

- `FAIL_NEXT_EXEC_PUBLISH`
- `FAIL_NEXT_EXEC_STACK_FRAME_AFTER`
- `test-fail-exec-publish`
- `test-fail-exec-stack-frame-after-one`
- `test-mark-exec-handle-in-progress`
- `test-release-exec-handle-in-progress`

The partial-frame failpoint is scoped to stack data-frame allocation; page-table allocation uses the address-space mapper's separate allocator. The in-progress marker probes the handle state but is not, by itself, a real concurrent execution test.

The next audit must locate the paired userspace/QEMU probe that invokes these names and establish which of them actually execute in CI. A successful ordinary host test suite or Cortex-A7 entry smoke is not proof that ARMv7-only feature-gated probes ran.

## Compatibility invariants

1. `current-addrspace` remains available and retains its legacy three/four-word write ABI.
2. `current-addrspace-exec` is a separate handle with its own versioned request payload.
3. `fork` continues to use the legacy `current-addrspace` handoff. Do not route it through the new exec request.
4. `thread-0` remains an `OpenViaDup` handle tied to the exact context selected by the exec handle.
5. Existing `AwaitingAddrSpaceChange` close semantics remain unchanged unless a demonstrated defect requires a narrowly scoped correction.


## Cross-PR compatibility review

The paired Relibc PR is `danimesq/relibc#3`, head
`9d1708bf235f60dbeb167f86641b671fe17d13b2`.

Source inspection confirms the intended split:

- `redox-rt/src/proc.rs::fexec_impl` opens
  `current-addrspace-exec` and writes the serialized startup request.
- `redox-rt/src/proc.rs::fork_inner` still opens
  `current-addrspace` for the child's CoW address-space handoff.

Do not replace the fork call with the new exec handle. The two PRs are
coupled for normal exec, but the legacy fork path is still a separate ABI
consumer.

The Relibc workflow run `50927045678` completed successfully for the
current PR #3 head. It runs the AArch32 runtime cross-check and target
startup build; it is not an end-to-end QEMU process-exec test.

The kernel workflow run `51124096537` completed successfully for the
current PR #17 head. Its commit message says "verify exec handle rejects
concurrent writes", but inspecting that commit's complete diff shows it
only adds the feature-gated Proc open operations
`test-mark-exec-handle-in-progress` and
`test-release-exec-handle-in-progress`. Those operations manually change
the handle state. They do not create concurrent writers, synchronize two
workers, or prove a real concurrent-write interleaving. Treat the commit
message as broader than the implementation and add a genuine concurrency
regression before claiming that acceptance.

At the time of this audit, both PR heads have successful workflow runs,
but their latest commit status endpoints report no status entries. Use the
workflow run results themselves as the evidence, and rerun after any source
change.

## Validation gate

After regressions are added and any demonstrated defect is fixed:

- focused host regressions for state transitions and ownership;
- deterministic concurrency tests without sleep-based timing;
- feature-enabled ARMv7 failpoint/probe execution;
- full host kernel regressions;
- AArch32 syscall ABI and kernel checks/build;
- ELF link and metadata validation;
- QEMU Cortex-A7 kernel boot;
- production userspace integration through the first userspace syscall, including retry/rollback and the legacy fork path.

Record the exact source SHA and each workflow run. Do not infer that a gate ran from a workflow's green summary if the relevant feature or job was skipped.

## Review policy

Keep PR #17 open and unmerged. Keep the FD-transfer audit and this exec-lifecycle audit separate unless a shared source-level defect proves that combining them is necessary. Preserve all existing commits; no force-push, history rewrite, squash, or premature merge.
