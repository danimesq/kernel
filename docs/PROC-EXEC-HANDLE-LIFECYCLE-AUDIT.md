# Proc exec-handle lifecycle and publication audit

Date: 2026-12-22
Repository: `danimesq/kernel`
Audit branch: `audit/exec-handle-lifecycle-20261222`
Parent: `armv7/kernel-exec-stack-20261221`
Parent commit: `2c0b9cce3be277568577410406aaf59689a2d56a`
Related PR: #17, "Build ARMv7 and exec initial stacks in the kernel"

## Scope and evidence boundary

This audit covers the new `current-addrspace-exec` ProcScheme handle, its relationship to `current-addrspace`, address-space ownership, publication of `AwaitingAddrSpaceChange`, and cleanup after partial or completed stack mapping.

This branch now contains feature-gated ARMv7 probes and a paired Relibc pthread harness. The production mapping/publication sequence remains unchanged. The race remains a hypothesis until the userspace harness runs on a booted Redox image and demonstrates whether rollback removes a replacement grant.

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

The standalone Relibc bridge and pthread-oriented C harness are present in `danimesq/relibc#4` on branch `audit/exec-stack-rollback-harness-20261222`; they are cross-compile coverage, not the full guest runtime test. The full guest regression is wired into `danimesq/bootloader#5` on branch `armv7/exec-stack-rollback-qemu-20261222`. It boots the production ARMv7 loader, RedoxFS, the real kernel and userspace on QEMU Cortex-A7 and uses two real scheduler-managed kernel Contexts:

- Context A builds the real `current-addrspace-exec` request and pauses after stack mapping.
- Context B shares A's filetable and source address space, waits at the kernel rendezvous, and obtains a test-only second handle to the same destination `Arc<AddrSpaceWrapper>` through `test-retain`.
- B unmaps the complete stack range, transfers a preallocated and dirtied source grant into the original stack base via `ADDRSPACE_OP_TRANSFER`, then releases A.
- A resumes into the forced publication failure and the unchanged production rollback path.
- A reads the kernel snapshot and asserts grant presence/base, provider type, source-vs-original frame identity, overlap count, Arc strong count, and free/used frame counter equality. It also uses `MAP_FIXED_NOREPLACE` to verify the replacement page is still occupied.
- A removes the replacement, ForceKills/reaps B, and continues the independent partial-frame failure, collision, and retry tests.

This uses two real kernel Contexts rather than claiming the full guest regression runs through `pthread_create`. The Contexts execute userspace instructions independently and synchronize through the kernel scheduler. The standalone C pthread harness remains a compile-only experiment until the separate `new-thread` path is available.

The replacement page originates in an already allocated live grant, so its physical frame cannot alias the original stack frame. The pre-rollback snapshot must contain 16 grants in the stack interval (15 original exec-owned pages plus the replacement). The post-rollback snapshot must contain exactly one grant, the replacement, and the global free/used frame counters must show exactly 15 original stack data frames released. If the cleanup leaves the original grants or removes the replacement, the grant count, mapping identity or frame delta assertions fail.

**The C harness and the feature-gated runtime bridge have passed cross-compilation in earlier checkpoints**, but the exact same-Arc `test-retain` change is being revalidated in the current workflows. Compilation is not runtime execution. The current kernel workflow's `scripts/test-armv7-qemu.sh` remains an isolated entry/FDT/PL011 smoke boot; it does not boot the full Redox userspace and does not execute this pthread harness. No production defect has yet been confirmed, and no production behavior has been changed.

## Current concurrent regression wiring

The harness now targets the same destination address-space object used by the paused exec writer. This is enforced by a kernel-only `test-retain` `kdup` selector guarded by `all(target_arch = "arm", feature = "armv7-forcekill-probe")`. It returns another Proc handle containing `Arc::clone(addrspace)`. The ordinary `empty` selector allocates a new wrapper and is deliberately not used. The `test-retain` selector is test instrumentation only and is not a production ABI.

The replacement operation deliberately uses a transferred grant rather than an anonymous mapping. Its source page is allocated and written before exec begins, then moved into the destination at `STACK_TOP - STACK_SIZE` while the exec writer is paused. This makes frame identity distinguishable from the old stack frames without relying on allocator reuse behavior.

The kernel's post-rollback snapshot contains:
1. Free and used frame counts captured immediately before stack mapping.
2. Free and used frame counts after the rollback operation.
3. `Arc::strong_count` for the exact destination `AddrSpaceWrapper`.
4. Whether a grant remains at the first stack page, its base, provider-contiguity property, and overlap count.
5. The current physical frame and whether it matches the original stack frame.

The expected successful selective-cleanup assertions are 16 overlapping grants immediately before rollback, then exactly one replacement grant at the original stack base afterward; the replacement frame differs from the original first stack frame, the destination Arc strong count remains exactly 3, and free/used frame counters change by exactly +15/-15 across cleanup. Comparing the immediate pre/post cleanup counts avoids conflating page-table allocation lifetime with the 15 data frames owned by the exec attempt.

The independent `test-fail-exec-stack-frame-after-one` probe is armed after the publication-race case is cleaned up. The harness expects `ENOMEM` for that partial allocation failure and then issues another exec to prove retry remains possible.

## Validation evidence boundary

- Kernel workflow run `51204380766`: formatting was the only failed gate. The AArch32 syscall check, RMM check/build/tests, Relibc harness C syntax compile, redox-rt AArch32 check, full Relibc static library build, focused FD ownership regressions, host kernel tests, ARMv7 kernel check/build, ELF metadata validation, and isolated QEMU smoke all completed successfully. The run is not a full pass because rustfmt failed.
- The formatting differences from that run have been corrected in this branch. A new run was triggered after the changes, and a further run is in progress after adding the exact same-Arc `test-retain` path.
- Relibc harness compile run `51205167545` passed the feature-gated bridge compile, AArch32 C harness syntax compile, and non-ARM skip-path compile. This run predates the `test-retain` correction. The current branch version is under revalidation.
- The latest kernel/Relibc workflows must be checked again before claiming any new pass. No workflow currently demonstrates execution of the pthread harness inside a booted Redox system.

## Full guest QEMU integration

The full-system fixture is under bootloader PR #5. The workflow checks out the exact probe-enabled kernel commit and boots the production ARMv7 loader plus RedoxFS/userspace on QEMU Cortex-A7. Its userspace assembly creates a second kernel Context sharing the active source address space and filetable. The worker waits at the exec writer's post-map/pre-publication rendezvous, retains the exact inactive target Arc via the gated `test-retain` selector, unmaps the stack span, and transfers an already-allocated source page into its base. This gives a legal, deterministic remap between the mapping lock release and the rollback lock reacquisition.

The baseline for frame assertions is captured after the replacement source page was allocated and dirtied, but before stack allocation. Therefore a preserved replacement should leave free/used counters equal to that baseline after rollback. The prior full-kernel guest run `51140387202` demonstrated that ordinary stack publication rollback without a replacement returns `free_before=85088/free_after=85088` and `used_before=668/used_after=668`; this is a baseline for interpreting the new one-frame delta.

The first full-kernel QEMU race run reproduced the production defect on 2026-12-23. The serial trace showed:

- `EXEC STACK ROLLBACK BEFORE`: `grant_present=true`, `grant_base=0x7ffe0000`, `phys_contiguous_grant=false`, `origin_frame_matches=false`, `overlapping_grants=1`.
- `EXEC STACK ROLLBACK AFTER`: `grant_present=false`, `overlapping_grants=0`, `free_frames` increased by 2, and `used_frames` decreased by 2.
- The guest then emitted `EXEC STACK REPLACEMENT ROLLBACK REGRESSION FAILED`.

This is direct evidence that the range-based rollback removed the concurrent replacement grant and returned its data frame plus a page-table frame to the allocator. It is no longer a hypothetical race.

Production fix: each multi-page mapping may now carry a `MappingOwner` identity in its `GrantInfo`. `Grant::extract` preserves the identity when a grant is split. Exec stack pages share one owner token, and deferred rollback calls `AddrSpaceWrapper::munmap_owned`, which preflights and unmaps only grants whose owner identity matches the exec attempt. Unrelated grants in the requested span are left intact. The fix is architecture-independent; only the rendezvous, failpoints, and stats remain ARMv7 test instrumentation.

The kernel's complete AArch32 workflow `51210716788` completed successfully, including formatting, harness/runtime cross-checks, host ownership/UserScheme tests, full ARMv7 kernel check, feature-gated probe compile, ELF link/metadata, QEMU smoke and final enforcement.

The full guest QEMU workflow `51210734628` booted the production ARMv7 loader, kernel, Relibc/CRT0 and RedoxFS. Its interleaving reached both rollback snapshots and showed the ownership-scoped fix behaving as intended:

- Before cleanup: 16 overlapping grants, destination Arc refs 3, free/used frames 19022/961. The replacement at `0x7ffe0000` had a different frame from the original exec stack.
- After cleanup: exactly one overlapping grant remained at `0x7ffe0000`, Arc refs remained 3, free/used frames were 19037/946.
- Delta: exactly 15 original exec-stack data frames were returned, and the replacement grant/frame survived.

The QEMU job nevertheless failed because the assembly harness emitted `EXEC STACK REPLACEMENT ROLLBACK REGRESSION FAILED` before the success markers. The logged kernel state is consistent with the expected selective rollback, so this is currently an unresolved guest assertion or stats-read/layout mismatch, not evidence that the production fix removed the replacement.

Bootloader commit `f83a9bddcc5817ab6397f58411f800fa388dc5ac` adds serial checkpoints after the snapshot read and each assertion. Workflow `51225261283` is queued to identify the exact failing comparison. Do not claim the full guest regression green until that run emits all success markers and completes the retry/cleanup checks.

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


## Final full-guest validation — 2026-12-23

The earlier validation sections above describe intermediate checkpoints and are superseded by the completed integration run below.

Bootloader full workflow [#51348183898](https://github.com/danimesq/bootloader/actions/runs/51348183898) completed successfully across all seven jobs. Its production guest job checked out this kernel commit exactly:

`6c77991522c553b716dfdacd89484e05a05e6bd2`

It also checked out Relibc commit `9d1708bf235f60dbeb167f86641b671fe17d13b2` and bootloader fixture commit `f9be88219440d2294d56a286c5c30fbf14e765e2`.

The full guest used two real scheduler-managed kernel Contexts on QEMU Cortex-A7. It did not claim that the separate pthread-oriented C harness ran in the guest.

### Ownership-scoped rollback proof

The exec writer mapped the 16-page stack and paused before publication. The competing Context retained the exact destination `AddrSpaceWrapper`, unmapped the first page, and transferred a preallocated source grant into `0x7ffe0000`. The writer then hit the publication failpoint and executed the production `munmap_owned` rollback.

Observed post-rollback snapshot:

- Before: 16 overlapping grants, Arc strong count 3, free/used frames 19016/963.
- After: exactly one overlapping grant remained at `0x7ffe0000`, Arc strong count 3, free/used frames 19031/948.
- Exactly 15 original exec-owned stack data frames were released. The replacement grant used a different frame from the original stack and remained mapped.

The guest passed replacement preservation, grant/frame/Arc accounting, and concurrent worker reaping.

### Integration acceptance

The same production guest passed the partial-frame allocation failpoint, publication rollback, mid-range collision, prefix rollback, retry-after-rollback, and every child startup stage for vectors, pointers, argc/argv, envp, auxv state, inherited capabilities and auxv terminator. It reached the production `current-addrspace-exec` startup stack and completed self-ForceKill.

Final lifecycle evidence:

`ARMV7: CONTEXT ADDRESS SPACE REF RELEASED id=2 remaining_strong_refs=0 FINAL`

The successful workflow also passed the standalone AArch32 entry/FDT/memory-map QEMU smoke, production loader and kernel builds, Relibc/CRT0 AArch32 build, RedoxFS 0.8 setup, x86_64/aarch64 UEFI builds, formatting, and controlled rejection of the malformed GIC DTB.

### Test-fixture corrections

The full integration exposed and resolved issues confined to the fixture:

- AArch32 snapshot reading now uses `SYS_READ2` with explicit offset zero and reads 60 bytes.
- The post-race assembly path now branches around its `.ltorg` literal pool.
- The self-ForceKill status capability lives at fd 19 because fd 5 is reused by the second Context through the shared filetable.

These changes did not modify the architecture-independent ownership algorithm or the legacy fork/current-addrspace ABI.

The complete evidence artifact is [`armv7-full-kernel-qemu-evidence` (ID 17669850827)](https://github.com/danimesq/bootloader/actions/runs/51348183898/artifacts/17669850827). It includes the serial logs/traces, negative-DTB logs, guest ELF, disassembly and symbol table.

PR #18 remains draft pending review; no merge was performed.
