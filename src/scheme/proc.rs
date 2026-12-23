use crate::{
    context::{
        self,
        context::{HardBlockedReason, LockedFdTbl, SignalState},
        file::InternalFlags,
        memory::{
            handle_notify_files, AddrSpace, AddrSpaceWrapper, Grant, MappingOwner, PageSpan,
            UnmapVec,
        },
        unblock_context, wakeup_context, Context, ContextLock, Status,
    },
    memory::{Page, RmmA, TheFrameAllocator, VirtualAddress, PAGE_SIZE},
    numa, ptrace,
    scheme::{
        memory::{MemoryScheme, MemoryType},
        FileHandle, KernelScheme,
    },
    sync::{CleanLockToken, LockToken, RwLock, L1, L4},
    syscall::{
        data::{
            ExecStackAuxv, ExecStackHeader, GrantDesc, Map, SetSighandlerData, Stat,
            EXEC_STACK_HAS_CWD, EXEC_STACK_MAGIC, EXEC_STACK_VERSION,
        },
        error::*,
        flag::*,
        usercopy::{UserSliceRo, UserSliceRw, UserSliceWo},
        EnvRegisters, FloatRegisters, IntRegisters,
    },
};

use super::{CallerCtx, KernelSchemes, OpenResult, StrOrBytes};
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
use crate::context::memory::Provider;
use ::syscall::{ProcSchemeAttrs, SigProcControl, Sigcontrol};
use alloc::{
    boxed::Box,
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
use core::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use core::{
    mem::size_of,
    num::NonZeroUsize,
    ops::DerefMut,
    slice, str,
    sync::atomic::{AtomicUsize, Ordering},
};
use hashbrown::{
    hash_map::{DefaultHashBuilder, Entry},
    HashMap,
};
use rmm::{Arch as _, FrameAllocator, FrameCount, FrameUsage, PhysicalAddress};
use syscall::{data::GlobalSchemes, CpuSet, Error, NumaMemoryPolicy};

fn restore_exec_handle_reservation(
    id: usize,
    context: &Arc<ContextLock>,
    token: &mut CleanLockToken,
) {
    let mut handles = HANDLES.write(token.token());
    if let Some(selection) = handles.get_mut(&id)
        && Arc::ptr_eq(&selection.context, context)
        && matches!(
            &selection.kind,
            ContextHandle::CurrentAddrSpaceExecInProgress
        )
    {
        selection.kind = ContextHandle::CurrentAddrSpaceExec;
    }
}

fn read_from(dst: UserSliceWo, src: &[u8], offset: u64) -> Result<usize> {
    let avail_src = usize::try_from(offset)
        .ok()
        .and_then(|o| src.get(o..))
        .unwrap_or(&[]);
    dst.copy_common_bytes_from_slice(avail_src)
}

fn try_stop_context<T>(
    context_ref: Arc<ContextLock>,
    token: &mut CleanLockToken,
    callback: impl FnOnce(&mut Context, LockToken<'_, L4>) -> Result<T>,
) -> Result<T> {
    if context::is_current(&context_ref) {
        let context = &mut context_ref.write(token.token());
        let (context, token) = context.token_split();
        return callback(context, token);
    }
    // Stop process
    let (prev_status, mut running) = {
        let mut context = context_ref.write(token.token());

        (
            core::mem::replace(
                &mut context.status,
                context::Status::HardBlocked {
                    reason: HardBlockedReason::NotYetStarted,
                },
            ),
            context.running,
        )
    };

    // Wait until stopped
    while running {
        context::switch(token);

        running = context_ref.read(token.token()).running;
    }

    let mut guard = context_ref.write(token.token());
    assert!(
        !guard.running,
        "process can't have been restarted, we stopped it!"
    );

    let (context, l4_token) = guard.token_split();
    let ret = callback(context, l4_token);

    context.status = prev_status;

    let cpu_id = context.cpu_id;

    let wake = context.status.is_runnable();
    drop(guard);
    if wake {
        wakeup_context(&context_ref, cpu_id, &mut token.downgrade());
    }

    ret
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RegsKind {
    Float,
    Int,
    Env,
}
#[derive(Clone)]
enum ContextHandle {
    // Opened by the process manager, after which it is locked. This capability is used to open
    // Attr handles, to set ens/euid/egid/pid.
    Authority,
    Attr,

    Status {
        privileged: bool,
    }, // can write ContextVerb

    Regs(RegsKind),
    Sighandler,
    Start,
    NewFiletable {
        filetable: Arc<LockedFdTbl>,
        binary_format: bool,
        data: Box<[u8]>,
    },
    Filetable {
        filetable: Weak<LockedFdTbl>,
        binary_format: bool,
        data: Box<[u8]>,
    },
    AddrSpace {
        addrspace: Arc<AddrSpaceWrapper>,
    },
    CurrentAddrSpace,
    /// Receives argv/envp/auxv data and asks the kernel to build the new process stack.
    CurrentAddrSpaceExec,
    /// An exec request owns this handle while it maps and publishes its new stack.
    CurrentAddrSpaceExecInProgress,

    AwaitingAddrSpaceChange {
        new: Arc<AddrSpaceWrapper>,
        new_sp: usize,
        new_ip: usize,
        arg1: Option<usize>,
    },

    CurrentFiletable,

    AwaitingFiletableChange {
        new_ft: Arc<LockedFdTbl>,
    },

    // TODO: Remove this once openat is implemented, or allow openat-via-dup via e.g. the top-level
    // directory.
    OpenViaDup,
    SchedAffinity,

    MmapMinAddr(Arc<AddrSpaceWrapper>),
    /// Snapshot of the latest feature-gated exec rollback observation.
    ExecRollbackStats {
        data: Box<[u8]>,
    },
}
#[derive(Clone)]
struct Handle {
    context: Arc<ContextLock>,
    kind: ContextHandle,
}
pub struct ProcScheme;

static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
static HANDLES: RwLock<L1, HashMap<usize, Handle>> =
    RwLock::new(HashMap::with_hasher(DefaultHashBuilder::new()));

#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static FAIL_NEXT_CONTEXT_PUBLISH: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static FAIL_NEXT_ADDRSPACE_CONFIG: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static FAIL_NEXT_EXEC_PUBLISH: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static FAIL_NEXT_EXEC_STACK_FRAME_AFTER: AtomicUsize = AtomicUsize::new(usize::MAX);
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static PAUSE_EXEC_BEFORE_PUBLISH: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static EXEC_PUBLISH_PAUSED: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static RELEASE_EXEC_PUBLISH: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static EXEC_PUBLISH_ABORTED: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static EXEC_ROLLBACK_STATS_READY: AtomicBool = AtomicBool::new(false);
#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
static EXEC_ROLLBACK_STATS: [AtomicUsize; 15] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
/// Owns the data-frame allocation stream for one exec stack mapping.
///
/// The optional failpoint is applied only to these stack data-frame requests;
/// page-table allocations continue through the address space's independent
/// PageMapper allocator.
struct ExecStackFrameAllocator {
    inner: TheFrameAllocator,
    fail_after: Option<usize>,
    failed: bool,
}

impl ExecStackFrameAllocator {
    fn new(fail_after: Option<usize>) -> Self {
        Self {
            inner: TheFrameAllocator(NumaMemoryPolicy::NodeLocalLeniant),
            fail_after,
            failed: false,
        }
    }
}

unsafe impl FrameAllocator for ExecStackFrameAllocator {
    fn allocate(&mut self, count: FrameCount) -> Option<PhysicalAddress> {
        if let Some(remaining) = self.fail_after {
            if remaining == 0 {
                self.fail_after = None;
                self.failed = true;
                return None;
            }
            self.fail_after = Some(remaining - 1);
        }

        self.inner.allocate(count)
    }

    unsafe fn free(&mut self, address: PhysicalAddress, count: FrameCount) {
        unsafe { self.inner.free(address, count) }
    }

    fn usage(&self) -> FrameUsage {
        self.inner.usage()
    }
}

struct MappedExecStack {
    sp: usize,
    base: usize,
    page_count: usize,
    owner: MappingOwner,
    free_frames_before: usize,
    used_frames_before: usize,
    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
    origin_first_frame: usize,
}

#[cfg(feature = "debugger")]
#[allow(dead_code)]
pub fn foreach_addrsp(
    token: &mut CleanLockToken,
    mut f: impl FnMut(&Arc<AddrSpaceWrapper>, LockToken<L1>),
) {
    let mut handles_guard = HANDLES.read(token.token());
    let (handles, mut token) = handles_guard.token_split();
    for (_, handle) in handles.iter() {
        let Handle {
            kind:
                ContextHandle::AddrSpace { addrspace, .. }
                | ContextHandle::AwaitingAddrSpaceChange { new: addrspace, .. }
                | ContextHandle::MmapMinAddr(addrspace),
            ..
        } = handle
        else {
            continue;
        };
        f(addrspace, token.token());
    }
}

#[cfg(test)]
mod exec_stack_tests {
    use super::*;
    use alloc::vec;

    fn request_payload(
        header: &ExecStackHeader,
        auxv: &[ExecStackAuxv],
        argv: &[u8],
        env: &[u8],
    ) -> Vec<u8> {
        let mut payload = Vec::new();
        let header_bytes = unsafe {
            core::slice::from_raw_parts(
                (header as *const ExecStackHeader).cast::<u8>(),
                size_of::<ExecStackHeader>(),
            )
        };
        payload.extend_from_slice(header_bytes);
        for entry in auxv {
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    (entry as *const ExecStackAuxv).cast::<u8>(),
                    size_of::<ExecStackAuxv>(),
                )
            };
            payload.extend_from_slice(bytes);
        }
        payload.extend_from_slice(argv);
        payload.extend_from_slice(env);
        payload
    }

    fn read_word(image: &[u8], stack_base: usize, address: usize) -> usize {
        let offset = address - stack_base;
        let bytes = image
            .get(offset..offset + size_of::<usize>())
            .expect("stack word must be in the image");
        usize::from_ne_bytes(bytes.try_into().expect("native word size"))
    }

    fn required_auxv() -> Vec<ExecStackAuxv> {
        vec![
            ExecStackAuxv {
                key: EXEC_AT_REDOX_INHERITED_SIGIGNMASK,
                value: 0,
            },
            ExecStackAuxv {
                key: EXEC_AT_REDOX_INHERITED_SIGPROCMASK,
                value: 0,
            },
            ExecStackAuxv {
                key: EXEC_AT_REDOX_UMASK,
                value: 0o022,
            },
            ExecStackAuxv {
                key: EXEC_AT_REDOX_PROC_FD,
                value: 3,
            },
            ExecStackAuxv {
                key: EXEC_AT_REDOX_THR_FD,
                value: 4,
            },
            ExecStackAuxv {
                key: EXEC_AT_REDOX_NS_FD,
                value: usize::MAX,
            },
            ExecStackAuxv {
                key: EXEC_AT_REDOX_CWD_FD,
                value: usize::MAX,
            },
            ExecStackAuxv {
                key: EXEC_AT_REDOX_FILETABLE_FD,
                value: usize::MAX,
            },
        ]
    }

    #[test]
    fn kernel_builds_aligned_arg_env_and_auxv_tables() {
        let argv = b"/bin/example\0--flag\0";
        let env = b"MODE=test\0";
        let auxv = required_auxv();
        let header = ExecStackHeader {
            magic: EXEC_STACK_MAGIC,
            version: EXEC_STACK_VERSION,
            flags: 0,
            reserved: 0,
            addrspace_fd: 5,
            entry: PAGE_SIZE * 2,
            stack_top: crate::USER_END_OFFSET,
            stack_size: 64 * 1024,
            argc: 2,
            argv_size: argv.len(),
            envc: 1,
            env_size: env.len(),
            auxc: auxv.len(),
            cwd_size: 0,
        };
        let payload = request_payload(&header, &auxv, argv, env);

        let (image, stack_base, sp) =
            build_exec_stack_image(&payload, &header).expect("valid exec stack request");
        assert_eq!(sp % 8, 0);
        assert_eq!(read_word(&image, stack_base, sp), 2);

        let argv0 = read_word(&image, stack_base, sp + size_of::<usize>());
        let argv1 = read_word(&image, stack_base, sp + size_of::<usize>() * 2);
        let argv_null = read_word(&image, stack_base, sp + size_of::<usize>() * 3);
        assert_ne!(argv0, 0);
        assert_ne!(argv1, 0);
        assert_eq!(argv_null, 0);

        let envp = sp + size_of::<usize>() * 4;
        let env0 = read_word(&image, stack_base, envp);
        let env_null = read_word(&image, stack_base, envp + size_of::<usize>());
        assert_ne!(env0, 0);
        assert_eq!(env_null, 0);

        let argv0_offset = argv0 - stack_base;
        assert_eq!(
            image.get(argv0_offset..argv0_offset + b"/bin/example".len()),
            Some(&b"/bin/example"[..])
        );
        let env0_offset = env0 - stack_base;
        assert_eq!(
            image.get(env0_offset..env0_offset + b"MODE=test".len()),
            Some(&b"MODE=test"[..])
        );

        let auxv_start = envp + size_of::<usize>() * 2;
        let mut cursor = auxv_start;
        let mut saw_page_size = false;
        loop {
            let key = read_word(&image, stack_base, cursor);
            let value = read_word(&image, stack_base, cursor + size_of::<usize>());
            cursor += size_of::<usize>() * 2;
            if key == EXEC_AT_NULL {
                assert_eq!(value, 0);
                break;
            }
            if key == EXEC_AT_PAGESZ {
                assert_eq!(value, PAGE_SIZE);
                saw_page_size = true;
            }
        }
        assert!(saw_page_size);
    }

    #[test]
    fn kernel_rejects_exec_stack_without_required_capabilities() {
        let argv = b"program\0";
        let env = b"";
        let mut auxv = required_auxv();
        auxv.retain(|entry| entry.key != EXEC_AT_REDOX_THR_FD);
        let header = ExecStackHeader {
            magic: EXEC_STACK_MAGIC,
            version: EXEC_STACK_VERSION,
            flags: 0,
            reserved: 0,
            addrspace_fd: 5,
            entry: PAGE_SIZE * 2,
            stack_top: crate::USER_END_OFFSET,
            stack_size: 64 * 1024,
            argc: 1,
            argv_size: argv.len(),
            envc: 0,
            env_size: env.len(),
            auxc: auxv.len(),
            cwd_size: 0,
        };
        let payload = request_payload(&header, &auxv, argv, env);
        assert!(build_exec_stack_image(&payload, &header).is_err());
    }

    #[test]
    fn kernel_rejects_duplicate_auxv_entries() {
        let argv = b"program\0";
        let env = b"";
        let mut auxv = required_auxv();
        auxv.push(auxv[0]);

        let header = ExecStackHeader {
            magic: EXEC_STACK_MAGIC,
            version: EXEC_STACK_VERSION,
            flags: 0,
            reserved: 0,
            addrspace_fd: 5,
            entry: PAGE_SIZE * 2,
            stack_top: crate::USER_END_OFFSET,
            stack_size: 64 * 1024,
            argc: 1,
            argv_size: argv.len(),
            envc: 0,
            env_size: env.len(),
            auxc: auxv.len(),
            cwd_size: 0,
        };
        let payload = request_payload(&header, &auxv, argv, env);

        assert!(build_exec_stack_image(&payload, &header).is_err());
    }

    #[test]
    fn kernel_rejects_caller_supplied_at_null() {
        let argv = b"program\0";
        let env = b"";
        let mut auxv = required_auxv();
        auxv.push(ExecStackAuxv {
            key: EXEC_AT_NULL,
            value: 0,
        });

        let header = ExecStackHeader {
            magic: EXEC_STACK_MAGIC,
            version: EXEC_STACK_VERSION,
            flags: 0,
            reserved: 0,
            addrspace_fd: 5,
            entry: PAGE_SIZE * 2,
            stack_top: crate::USER_END_OFFSET,
            stack_size: 64 * 1024,
            argc: 1,
            argv_size: argv.len(),
            envc: 0,
            env_size: env.len(),
            auxc: auxv.len(),
            cwd_size: 0,
        };
        let payload = request_payload(&header, &auxv, argv, env);

        assert!(build_exec_stack_image(&payload, &header).is_err());
    }

    #[test]
    fn kernel_rejects_missing_required_auxv_keys() {
        for missing_key in [
            EXEC_AT_REDOX_INHERITED_SIGIGNMASK,
            EXEC_AT_REDOX_INHERITED_SIGPROCMASK,
            EXEC_AT_REDOX_UMASK,
            EXEC_AT_REDOX_PROC_FD,
            EXEC_AT_REDOX_THR_FD,
            EXEC_AT_REDOX_NS_FD,
            EXEC_AT_REDOX_CWD_FD,
            EXEC_AT_REDOX_FILETABLE_FD,
        ] {
            let argv = b"program\0";
            let env = b"";
            let mut auxv = required_auxv();
            auxv.retain(|entry| entry.key != missing_key);
            let header = ExecStackHeader {
                magic: EXEC_STACK_MAGIC,
                version: EXEC_STACK_VERSION,
                flags: 0,
                reserved: 0,
                addrspace_fd: 5,
                entry: PAGE_SIZE * 2,
                stack_top: crate::USER_END_OFFSET,
                stack_size: 64 * 1024,
                argc: 1,
                argv_size: argv.len(),
                envc: 0,
                env_size: env.len(),
                auxc: auxv.len(),
                cwd_size: 0,
            };
            let payload = request_payload(&header, &auxv, argv, env);

            assert!(
                build_exec_stack_image(&payload, &header).is_err(),
                "missing auxv key {missing_key} must be rejected"
            );
        }
    }

    #[test]
    fn kernel_rejects_unset_mandatory_proc_and_thread_fds() {
        for invalid_key in [EXEC_AT_REDOX_PROC_FD, EXEC_AT_REDOX_THR_FD] {
            let argv = b"program\0";
            let env = b"";
            let mut auxv = required_auxv();
            auxv.iter_mut()
                .find(|entry| entry.key == invalid_key)
                .expect("required key exists")
                .value = usize::MAX;

            let header = ExecStackHeader {
                magic: EXEC_STACK_MAGIC,
                version: EXEC_STACK_VERSION,
                flags: 0,
                reserved: 0,
                addrspace_fd: 5,
                entry: PAGE_SIZE * 2,
                stack_top: crate::USER_END_OFFSET,
                stack_size: 64 * 1024,
                argc: 1,
                argv_size: argv.len(),
                envc: 0,
                env_size: env.len(),
                auxc: auxv.len(),
                cwd_size: 0,
            };
            let payload = request_payload(&header, &auxv, argv, env);

            assert!(
                build_exec_stack_image(&payload, &header).is_err(),
                "mandatory FD key {invalid_key} must reject usize::MAX"
            );
        }
    }

    #[test]
    fn kernel_rejects_unterminated_argv_and_malformed_env_entries() {
        let auxv = required_auxv();
        let argv = b"unterminated";
        let env = b"";
        let header = ExecStackHeader {
            magic: EXEC_STACK_MAGIC,
            version: EXEC_STACK_VERSION,
            flags: 0,
            reserved: 0,
            addrspace_fd: 5,
            entry: PAGE_SIZE * 2,
            stack_top: crate::USER_END_OFFSET,
            stack_size: 64 * 1024,
            argc: 1,
            argv_size: argv.len(),
            envc: 0,
            env_size: env.len(),
            auxc: auxv.len(),
            cwd_size: 0,
        };
        let payload = request_payload(&header, &auxv, argv, env);
        assert!(build_exec_stack_image(&payload, &header).is_err());

        let argv = b"program\0";
        let env = b"MISSING_EQUALS\0";
        let header = ExecStackHeader {
            magic: EXEC_STACK_MAGIC,
            version: EXEC_STACK_VERSION,
            flags: 0,
            reserved: 0,
            addrspace_fd: 5,
            entry: PAGE_SIZE * 2,
            stack_top: crate::USER_END_OFFSET,
            stack_size: 64 * 1024,
            argc: 1,
            argv_size: argv.len(),
            envc: 1,
            env_size: env.len(),
            auxc: auxv.len(),
            cwd_size: 0,
        };
        let payload = request_payload(&header, &auxv, argv, env);
        assert!(build_exec_stack_image(&payload, &header).is_err());
    }

    #[test]
    fn kernel_rejects_auxv_count_overflow() {
        let header = ExecStackHeader {
            magic: EXEC_STACK_MAGIC,
            version: EXEC_STACK_VERSION,
            flags: 0,
            reserved: 0,
            addrspace_fd: 5,
            entry: PAGE_SIZE * 2,
            stack_top: crate::USER_END_OFFSET,
            stack_size: 64 * 1024,
            argc: 0,
            argv_size: 0,
            envc: 0,
            env_size: 0,
            auxc: usize::MAX,
            cwd_size: 0,
        };

        assert!(exec_stack_payload_slices(&[], &header).is_err());
    }
}

fn new_handle(
    (handle, fl): (Handle, InternalFlags),
    token: &mut CleanLockToken,
) -> Result<(usize, InternalFlags)> {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let _ = HANDLES.write(token.token()).insert(id, handle);
    Ok((id, fl))
}

// ELF auxiliary-vector keys used by the Redox exec startup ABI.
const EXEC_AT_NULL: usize = 0;
const EXEC_AT_PAGESZ: usize = 6;
const EXEC_AT_REDOX_INITIAL_CWD_PTR: usize = 32;
const EXEC_AT_REDOX_INITIAL_CWD_LEN: usize = 33;
const EXEC_AT_REDOX_INHERITED_SIGIGNMASK: usize = 34;
const EXEC_AT_REDOX_INHERITED_SIGPROCMASK: usize = 36;
const EXEC_AT_REDOX_UMASK: usize = 40;
const EXEC_AT_REDOX_PROC_FD: usize = 41;
const EXEC_AT_REDOX_THR_FD: usize = 42;
const EXEC_AT_REDOX_NS_FD: usize = 43;
const EXEC_AT_REDOX_CWD_FD: usize = 44;
const EXEC_AT_REDOX_FILETABLE_FD: usize = 45;

const MAX_EXEC_STACK_REQUEST: usize = 2 * 1024 * 1024;
const MAX_EXEC_STACK_BYTES: usize = 16 * 1024 * 1024;
const MAX_EXEC_STACK_STRINGS: usize = 4096;
const MAX_EXEC_STACK_AUXV: usize = 128;

fn read_exec_stack_payload(buf: UserSliceRo) -> Result<Vec<u8>> {
    if buf.len() < size_of::<ExecStackHeader>() || buf.len() > MAX_EXEC_STACK_REQUEST {
        return Err(Error::new(E2BIG));
    }

    let mut payload = Vec::new();
    payload
        .try_reserve_exact(buf.len())
        .map_err(|_| Error::new(ENOMEM))?;
    payload.resize(buf.len(), 0);
    buf.copy_to_slice(&mut payload)?;
    Ok(payload)
}

fn parse_exec_stack_header(payload: &[u8]) -> Result<ExecStackHeader> {
    if payload.len() < size_of::<ExecStackHeader>() {
        return Err(Error::new(EINVAL));
    }

    // The request originates in userspace and need not be naturally aligned.
    let header = unsafe { core::ptr::read_unaligned(payload.as_ptr().cast::<ExecStackHeader>()) };

    if header.magic != EXEC_STACK_MAGIC
        || header.version != EXEC_STACK_VERSION
        || header.reserved != 0
        || header.flags & !EXEC_STACK_HAS_CWD != 0
    {
        return Err(Error::new(EINVAL));
    }
    if header.argc > MAX_EXEC_STACK_STRINGS
        || header.envc > MAX_EXEC_STACK_STRINGS
        || header.auxc > MAX_EXEC_STACK_AUXV
    {
        return Err(Error::new(E2BIG));
    }

    let auxv_bytes = header
        .auxc
        .checked_mul(size_of::<ExecStackAuxv>())
        .ok_or(Error::new(E2BIG))?;
    let expected_size = size_of::<ExecStackHeader>()
        .checked_add(auxv_bytes)
        .and_then(|size| size.checked_add(header.argv_size))
        .and_then(|size| size.checked_add(header.env_size))
        .and_then(|size| size.checked_add(header.cwd_size))
        .ok_or(Error::new(E2BIG))?;
    if expected_size != payload.len() {
        return Err(Error::new(EINVAL));
    }
    if (header.flags & EXEC_STACK_HAS_CWD == 0) != (header.cwd_size == 0) {
        return Err(Error::new(EINVAL));
    }
    if header.stack_size < PAGE_SIZE
        || header.stack_size > MAX_EXEC_STACK_BYTES
        || !header.stack_size.is_multiple_of(PAGE_SIZE)
        || !header.stack_top.is_multiple_of(PAGE_SIZE)
        || !header.stack_top.is_multiple_of(8)
        || header.stack_top > crate::USER_END_OFFSET
        || header.stack_top.checked_sub(header.stack_size).is_none()
        || header.stack_top - header.stack_size < PAGE_SIZE
        || header.entry == 0
        || header.entry >= crate::USER_END_OFFSET
    {
        return Err(Error::new(EINVAL));
    }

    Ok(header)
}

fn exec_stack_payload_slices<'a>(
    payload: &'a [u8],
    header: &ExecStackHeader,
) -> Result<(&'a [u8], &'a [u8], &'a [u8], Vec<ExecStackAuxv>)> {
    let auxv_bytes = header
        .auxc
        .checked_mul(size_of::<ExecStackAuxv>())
        .ok_or(Error::new(E2BIG))?;
    let auxv_start = size_of::<ExecStackHeader>();
    let argv_start = auxv_start
        .checked_add(auxv_bytes)
        .ok_or(Error::new(E2BIG))?;
    let env_start = argv_start
        .checked_add(header.argv_size)
        .ok_or(Error::new(E2BIG))?;
    let cwd_start = env_start
        .checked_add(header.env_size)
        .ok_or(Error::new(E2BIG))?;

    let argv = payload
        .get(argv_start..env_start)
        .ok_or(Error::new(EINVAL))?;
    let env = payload
        .get(env_start..cwd_start)
        .ok_or(Error::new(EINVAL))?;
    let cwd = payload.get(cwd_start..).ok_or(Error::new(EINVAL))?;

    let mut auxv = Vec::new();
    auxv.try_reserve_exact(header.auxc)
        .map_err(|_| Error::new(ENOMEM))?;
    for index in 0..header.auxc {
        let offset = auxv_start
            .checked_add(
                index
                    .checked_mul(size_of::<ExecStackAuxv>())
                    .ok_or(Error::new(E2BIG))?,
            )
            .ok_or(Error::new(E2BIG))?;
        let entry = unsafe {
            core::ptr::read_unaligned(
                payload
                    .get(offset..)
                    .ok_or(Error::new(EINVAL))?
                    .as_ptr()
                    .cast::<ExecStackAuxv>(),
            )
        };
        auxv.push(entry);
    }

    Ok((argv, env, cwd, auxv))
}

fn split_exec_stack_strings<'a>(blob: &'a [u8], count: usize) -> Result<Vec<&'a [u8]>> {
    let mut strings = Vec::new();
    strings
        .try_reserve_exact(count)
        .map_err(|_| Error::new(ENOMEM))?;

    let mut remaining = blob;
    for _ in 0..count {
        let nul = remaining
            .iter()
            .position(|byte| *byte == 0)
            .ok_or(Error::new(EINVAL))?;
        let (value, rest) = remaining.split_at(nul);
        strings.push(value);
        remaining = rest.get(1..).ok_or(Error::new(EINVAL))?;
    }
    if !remaining.is_empty() {
        return Err(Error::new(EINVAL));
    }
    Ok(strings)
}

fn push_exec_stack_word(image: &mut [u8], cursor: &mut usize, value: usize) -> Result<()> {
    let next = cursor
        .checked_sub(size_of::<usize>())
        .ok_or(Error::new(E2BIG))?;
    image
        .get_mut(next..*cursor)
        .ok_or(Error::new(E2BIG))?
        .copy_from_slice(&value.to_ne_bytes());
    *cursor = next;
    Ok(())
}

fn append_exec_stack_string(
    image: &mut [u8],
    cursor: &mut usize,
    stack_base: usize,
    value: &[u8],
) -> Result<usize> {
    let size = value.len().checked_add(1).ok_or(Error::new(E2BIG))?;
    let end = cursor.checked_add(size).ok_or(Error::new(E2BIG))?;
    if end > image.len() {
        return Err(Error::new(E2BIG));
    }
    let address = stack_base.checked_add(*cursor).ok_or(Error::new(E2BIG))?;
    let value_end = cursor.checked_add(value.len()).ok_or(Error::new(E2BIG))?;
    image
        .get_mut(*cursor..value_end)
        .ok_or(Error::new(E2BIG))?
        .copy_from_slice(value);
    *image.get_mut(value_end).ok_or(Error::new(E2BIG))? = 0;
    *cursor = end;
    Ok(address)
}

fn set_exec_auxv(auxv: &mut Vec<ExecStackAuxv>, key: usize, value: usize) -> Result<()> {
    if let Some(entry) = auxv.iter_mut().find(|entry| entry.key == key) {
        entry.value = value;
        return Ok(());
    }
    auxv.try_reserve(1).map_err(|_| Error::new(ENOMEM))?;
    auxv.push(ExecStackAuxv { key, value });
    Ok(())
}

fn build_exec_stack_image(
    payload: &[u8],
    header: &ExecStackHeader,
) -> Result<(Vec<u8>, usize, usize)> {
    let (argv_blob, env_blob, cwd_blob, mut auxv) = exec_stack_payload_slices(payload, header)?;
    let argv = split_exec_stack_strings(argv_blob, header.argc)?;
    let env = split_exec_stack_strings(env_blob, header.envc)?;

    for entry in &env {
        let equals = entry
            .iter()
            .position(|byte| *byte == b'=')
            .ok_or(Error::new(EINVAL))?;
        if equals == 0 {
            return Err(Error::new(EINVAL));
        }
    }
    if header.flags & EXEC_STACK_HAS_CWD != 0 && cwd_blob.contains(&0) {
        return Err(Error::new(EINVAL));
    }

    for (index, entry) in auxv.iter().enumerate() {
        if entry.key == EXEC_AT_NULL
            || auxv
                .get(index + 1..)
                .is_some_and(|rest| rest.iter().any(|other| other.key == entry.key))
        {
            return Err(Error::new(EINVAL));
        }
    }

    // These are the capabilities and inherited process state used by redox-rt.
    for required in [
        EXEC_AT_REDOX_INHERITED_SIGIGNMASK,
        EXEC_AT_REDOX_INHERITED_SIGPROCMASK,
        EXEC_AT_REDOX_UMASK,
        EXEC_AT_REDOX_PROC_FD,
        EXEC_AT_REDOX_THR_FD,
        EXEC_AT_REDOX_NS_FD,
        EXEC_AT_REDOX_CWD_FD,
        EXEC_AT_REDOX_FILETABLE_FD,
    ] {
        if !auxv.iter().any(|entry| entry.key == required) {
            return Err(Error::new(EINVAL));
        }
    }
    for required_fd in [EXEC_AT_REDOX_PROC_FD, EXEC_AT_REDOX_THR_FD] {
        if auxv
            .iter()
            .find(|entry| entry.key == required_fd)
            .is_none_or(|entry| entry.value == usize::MAX)
        {
            return Err(Error::new(EBADF));
        }
    }

    // The kernel owns the page-size value, not the requesting runtime.
    set_exec_auxv(&mut auxv, EXEC_AT_PAGESZ, PAGE_SIZE)?;

    let cwd_ptr_present = auxv
        .iter()
        .any(|entry| entry.key == EXEC_AT_REDOX_INITIAL_CWD_PTR);
    let cwd_len_present = auxv
        .iter()
        .any(|entry| entry.key == EXEC_AT_REDOX_INITIAL_CWD_LEN);
    if header.flags & EXEC_STACK_HAS_CWD != 0 {
        if cwd_ptr_present != cwd_len_present {
            return Err(Error::new(EINVAL));
        }
        set_exec_auxv(&mut auxv, EXEC_AT_REDOX_INITIAL_CWD_PTR, 0)?;
        set_exec_auxv(&mut auxv, EXEC_AT_REDOX_INITIAL_CWD_LEN, header.cwd_size)?;
    } else if cwd_ptr_present || cwd_len_present {
        return Err(Error::new(EINVAL));
    }

    let stack_base = header.stack_top - header.stack_size;
    let mut image = Vec::new();
    image
        .try_reserve_exact(header.stack_size)
        .map_err(|_| Error::new(ENOMEM))?;
    image.resize(header.stack_size, 0);

    // String pointees live at the low end of the stack mapping.
    let mut data_cursor = 0;
    let mut argv_ptrs = Vec::new();
    argv_ptrs
        .try_reserve_exact(argv.len())
        .map_err(|_| Error::new(ENOMEM))?;
    for arg in &argv {
        argv_ptrs.push(append_exec_stack_string(
            &mut image,
            &mut data_cursor,
            stack_base,
            arg,
        )?);
    }

    let mut env_ptrs = Vec::new();
    env_ptrs
        .try_reserve_exact(env.len())
        .map_err(|_| Error::new(ENOMEM))?;
    for value in &env {
        env_ptrs.push(append_exec_stack_string(
            &mut image,
            &mut data_cursor,
            stack_base,
            value,
        )?);
    }

    if header.flags & EXEC_STACK_HAS_CWD != 0 {
        let cwd_ptr = append_exec_stack_string(&mut image, &mut data_cursor, stack_base, cwd_blob)?;
        set_exec_auxv(&mut auxv, EXEC_AT_REDOX_INITIAL_CWD_PTR, cwd_ptr)?;
    }

    // Include the required ELF terminator and align the final AArch32 SP to AAPCS32.
    auxv.try_reserve(1).map_err(|_| Error::new(ENOMEM))?;
    auxv.push(ExecStackAuxv {
        key: EXEC_AT_NULL,
        value: 0,
    });

    let table_words = auxv
        .len()
        .checked_mul(2)
        .and_then(|words| words.checked_add(env_ptrs.len() + 1))
        .and_then(|words| words.checked_add(argv_ptrs.len() + 1))
        .and_then(|words| words.checked_add(1))
        .ok_or(Error::new(E2BIG))?;
    let table_bytes = table_words
        .checked_mul(size_of::<usize>())
        .ok_or(Error::new(E2BIG))?;
    if table_bytes > header.stack_size {
        return Err(Error::new(E2BIG));
    }

    let mut cursor = image.len();
    if (header.stack_top - table_bytes) % 8 != 0 {
        push_exec_stack_word(&mut image, &mut cursor, 0)?;
    }

    for entry in auxv.iter().rev() {
        push_exec_stack_word(&mut image, &mut cursor, entry.value)?;
        push_exec_stack_word(&mut image, &mut cursor, entry.key)?;
    }

    push_exec_stack_word(&mut image, &mut cursor, 0)?;
    for pointer in env_ptrs.iter().rev() {
        push_exec_stack_word(&mut image, &mut cursor, *pointer)?;
    }

    push_exec_stack_word(&mut image, &mut cursor, 0)?;
    for pointer in argv_ptrs.iter().rev() {
        push_exec_stack_word(&mut image, &mut cursor, *pointer)?;
    }
    push_exec_stack_word(&mut image, &mut cursor, header.argc)?;

    if cursor < data_cursor {
        return Err(Error::new(E2BIG));
    }
    let sp = stack_base.checked_add(cursor).ok_or(Error::new(E2BIG))?;
    if !sp.is_multiple_of(8) {
        return Err(Error::new(EINVAL));
    }

    Ok((image, stack_base, sp))
}

#[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
fn exec_stack_rollback_probe(
    addrspace: &Arc<AddrSpaceWrapper>,
    mapping: &MappedExecStack,
    phase: &str,
    token: &mut CleanLockToken,
) {
    let first_page = Page::containing_address(VirtualAddress::new(mapping.base));
    let span = PageSpan::new(first_page, mapping.page_count);
    let mut lock_token = token.token();
    let guard = addrspace.acquire_read(lock_token.downgrade());

    let (grant_present, grant_base, phys_contiguous_grant) =
        if let Some((base, info)) = guard.grants.contains(first_page) {
            (
                true,
                base.start_address().data() as usize,
                matches!(
                    &info.provider,
                    Provider::Allocated {
                        phys_contiguous: true,
                        ..
                    }
                ),
            )
        } else {
            (false, 0, false)
        };
    let current_frame = guard
        .table
        .utable
        .translate(VirtualAddress::new(mapping.base))
        .map_or(usize::MAX, |(physical, _)| physical.data() as usize);
    let origin_frame_matches = current_frame == mapping.origin_first_frame;
    let overlapping_grants = guard.grants.conflicts(span).count();
    let addrspace_refs = Arc::strong_count(addrspace);
    let free_frames = crate::memory::free_frames();
    let used_frames = crate::memory::used_frames();

    if phase == "BEFORE" {
        // The guest replaces only the first page; the remaining 15 exec-owned
        // pages must be removed by the owner-scoped rollback.
        EXEC_ROLLBACK_STATS[12].store(free_frames, AtomicOrdering::Release);
        EXEC_ROLLBACK_STATS[13].store(used_frames, AtomicOrdering::Release);
        EXEC_ROLLBACK_STATS[14].store(overlapping_grants, AtomicOrdering::Release);
    }

    if phase == "AFTER" {
        let values = [
            0x45585354usize, // "EXECSTAT"
            mapping.free_frames_before,
            mapping.used_frames_before,
            free_frames,
            used_frames,
            addrspace_refs,
            grant_present as usize,
            grant_base,
            phys_contiguous_grant as usize,
            origin_frame_matches as usize,
            overlapping_grants,
            current_frame,
        ];
        for (slot, value) in EXEC_ROLLBACK_STATS.iter().zip(values) {
            slot.store(value, AtomicOrdering::Release);
        }
        EXEC_ROLLBACK_STATS_READY.store(true, AtomicOrdering::Release);
    }

    println!(
        "ARMV7: EXEC STACK ROLLBACK {phase} base={:#x} pages={} grant_present={} grant_base={:#x} phys_contiguous_grant={} origin_frame={:#x} current_frame={:#x} origin_frame_matches={} changed_mapping={} overlapping_grants={} addrspace_refs={} free_frames={} used_frames={}",
        mapping.base,
        mapping.page_count,
        grant_present,
        grant_base,
        phys_contiguous_grant,
        mapping.origin_first_frame,
        current_frame,
        origin_frame_matches,
        grant_present && (!phys_contiguous_grant || !origin_frame_matches),
        overlapping_grants,
        addrspace_refs,
        free_frames,
        used_frames,
    );
}

fn unmap_exec_stack(
    addrspace: &Arc<AddrSpaceWrapper>,
    mapping: &MappedExecStack,
    token: &mut CleanLockToken,
) -> Result<()> {
    let first_page = Page::containing_address(VirtualAddress::new(mapping.base));
    let span = PageSpan::new(first_page, mapping.page_count);

    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
    exec_stack_rollback_probe(addrspace, mapping, "BEFORE", token);

    // The mapping may have been unmapped and replaced while publication was
    // pending. Roll back only the grants carrying this exec attempt's owner.
    let notify_files = addrspace.munmap_owned(span, &mapping.owner, token)?;
    handle_notify_files(notify_files, token);

    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
    exec_stack_rollback_probe(addrspace, mapping, "AFTER", token);

    Ok(())
}

fn map_exec_stack(
    addrspace: &Arc<AddrSpaceWrapper>,
    payload: &[u8],
    header: &ExecStackHeader,
    token: &mut CleanLockToken,
) -> Result<MappedExecStack> {
    let (image, stack_base, sp) = match build_exec_stack_image(payload, header) {
        Ok(image) => image,
        Err(error) => {
            #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
            {
                PAUSE_EXEC_BEFORE_PUBLISH.store(false, AtomicOrdering::Release);
                EXEC_PUBLISH_ABORTED.store(true, AtomicOrdering::Release);
            }
            return Err(error);
        }
    };
    let map_flags = MapFlags::MAP_FIXED_NOREPLACE | MapFlags::PROT_READ | MapFlags::PROT_WRITE;

    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
    let fail_after = match FAIL_NEXT_EXEC_STACK_FRAME_AFTER.swap(usize::MAX, AtomicOrdering::AcqRel)
    {
        usize::MAX => None,
        count => Some(count),
    };
    #[cfg(not(all(target_arch = "arm", feature = "armv7-forcekill-probe")))]
    let fail_after = None;

    let mut frame_allocator = ExecStackFrameAllocator::new(fail_after);
    let owner = MappingOwner::new();
    let free_before = crate::memory::free_frames();
    let used_before = crate::memory::used_frames();
    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
    EXEC_ROLLBACK_STATS_READY.store(false, AtomicOrdering::Release);

    let mut lock_token = token.token();
    let mut addrspace_guard = addrspace.acquire_write(lock_token.downgrade());

    // The stack image is copied through the inactive address space's physical
    // mappings below. Do not use Grant::zeroed here: it maps every untouched
    // page to the shared read-only zero frame for copy-on-write. Writing the
    // image through the direct map would bypass COW and alias every stack page
    // to the same physical frame. Allocate one private writable frame per page.
    //
    // Keep track of the successfully installed prefix. A later MAP_FIXED_NOREPLACE
    // collision or allocation failure must not leave that prefix behind and poison
    // a retry of exec on the same destination address space.
    let mut mapped_pages = 0;
    let map_result = (|| -> Result<()> {
        for page_offset in (0..header.stack_size).step_by(PAGE_SIZE) {
            let page = Page::containing_address(VirtualAddress::new(stack_base + page_offset));
            addrspace_guard.mmap(
                addrspace,
                Some(page),
                NonZeroUsize::new(1).ok_or(Error::new(EINVAL))?,
                map_flags,
                None,
                |page, flags, mapper, flusher| {
                    let mut grant = Grant::zeroed_phys_contiguous_with_allocator(
                        PageSpan::new(page, 1),
                        flags,
                        mapper,
                        flusher,
                        &mut frame_allocator,
                    )?;
                    grant.info.mapping_owner = Some(owner.clone());
                    Ok(grant)
                },
            )?;
            mapped_pages += 1;
        }

        // The destination address space is inactive. Copy through its page-table
        // translation and the kernel's physical direct map, never through the
        // caller's current user mapping.
        for page_offset in (0..header.stack_size).step_by(PAGE_SIZE) {
            let virtual_address = VirtualAddress::new(stack_base + page_offset);
            let (physical_address, _) = addrspace_guard
                .table
                .utable
                .translate(virtual_address)
                .ok_or(Error::new(EFAULT))?;
            let destination = RmmA::phys_to_virt(physical_address).data() as *mut u8;
            let source = image
                .get(page_offset..page_offset + PAGE_SIZE)
                .ok_or(Error::new(EFAULT))?;
            unsafe {
                core::ptr::copy_nonoverlapping(source.as_ptr(), destination, PAGE_SIZE);
            }
        }

        Ok(())
    })();

    if let Err(error) = map_result {
        // Roll back only pages installed by this invocation. The address-space
        // write lock remains held, so the range cannot be reused between the
        // failed mapping and its cleanup.
        let cleanup = if mapped_pages != 0 {
            let first_page = Page::containing_address(VirtualAddress::new(stack_base));
            Some(addrspace.munmap_locked(
                &mut addrspace_guard,
                PageSpan::new(first_page, mapped_pages),
                false,
            ))
        } else {
            None
        };
        drop(addrspace_guard);

        if let Some(cleanup) = cleanup {
            let notify_files = cleanup?;
            handle_notify_files(notify_files, token);
        }

        if frame_allocator.failed {
            let free_after = crate::memory::free_frames();
            let used_after = crate::memory::used_frames();
            println!(
                "ARMV7: EXEC STACK FRAME ALLOCATION FAILPOINT CLEAN free_before={} free_after={} used_before={} used_after={} mapped_pages={}",
                free_before, free_after, used_before, used_after, mapped_pages
            );
        }
        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
        {
            PAUSE_EXEC_BEFORE_PUBLISH.store(false, AtomicOrdering::Release);
            EXEC_PUBLISH_ABORTED.store(true, AtomicOrdering::Release);
        }
        return Err(error);
    }

    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
    let origin_first_frame = addrspace_guard
        .table
        .utable
        .translate(VirtualAddress::new(stack_base))
        .map_or(usize::MAX, |(physical, _)| physical.data() as usize);

    drop(addrspace_guard);
    Ok(MappedExecStack {
        sp,
        base: stack_base,
        page_count: header.stack_size / PAGE_SIZE,
        owner,
        free_frames_before: free_before,
        used_frames_before: used_before,
        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
        origin_first_frame,
    })
}

enum OpenTy {
    Ctxt(Arc<ContextLock>),
    Auth,
}

impl ProcScheme {
    fn openat_context(
        &self,
        path: &str,
        context: &Arc<ContextLock>,
        token: &mut CleanLockToken,
    ) -> Result<Option<(ContextHandle, bool)>> {
        Ok(Some(match path {
            "addrspace" => (
                ContextHandle::AddrSpace {
                    addrspace: Arc::clone(
                        context
                            .read(token.token())
                            .addr_space()
                            .map_err(|_| Error::new(ENOENT))?,
                    ),
                },
                true,
            ),
            "filetable" => (
                ContextHandle::Filetable {
                    filetable: Arc::downgrade(&context.read(token.token()).files),
                    binary_format: false,
                    data: Box::new([]),
                },
                true,
            ),
            "filetable-binary" => (
                ContextHandle::Filetable {
                    filetable: Arc::downgrade(&context.read(token.token()).files),
                    binary_format: true,
                    data: Box::new([]),
                },
                true,
            ),
            "current-addrspace" => (ContextHandle::CurrentAddrSpace, false),
            "current-addrspace-exec" => (ContextHandle::CurrentAddrSpaceExec, false),
            // A kernel Context currently represents one userspace thread. Expose
            // that context as redox-rt's managed initial thread capability.
            // This must remain OpenViaDup: exec validates AT_REDOX_THR_FD against
            // the exact Context selected by current-addrspace-exec.
            "thread-0" => (ContextHandle::OpenViaDup, false),
            "current-filetable" => (ContextHandle::CurrentFiletable, false),
            "regs/float" => (ContextHandle::Regs(RegsKind::Float), false),
            "regs/int" => (ContextHandle::Regs(RegsKind::Int), false),
            "regs/env" => (ContextHandle::Regs(RegsKind::Env), false),
            "sighandler" => (ContextHandle::Sighandler, false),
            "start" => (ContextHandle::Start, false),
            "open_via_dup" => (ContextHandle::OpenViaDup, false),
            "mmap-min-addr" => (
                ContextHandle::MmapMinAddr(Arc::clone(
                    context
                        .read(token.token())
                        .addr_space()
                        .map_err(|_| Error::new(ENOENT))?,
                )),
                false,
            ),
            "sched-affinity" => (ContextHandle::SchedAffinity, true),
            "status" => (ContextHandle::Status { privileged: false }, false),
            _ if path.starts_with("auth-") => {
                let nonprefix = &path["auth-".len()..];
                let next_dash = nonprefix.find('-').ok_or(Error::new(ENOENT))?;
                let auth_fd = nonprefix[..next_dash]
                    .parse::<usize>()
                    .map_err(|_| Error::new(ENOENT))?;
                let actual_name = &nonprefix[next_dash + 1..];

                let handle = match actual_name {
                    "attrs" => ContextHandle::Attr,
                    "status" => ContextHandle::Status { privileged: true },
                    _ => return Err(Error::new(ENOENT)),
                };

                let (hopefully_this_scheme, number) = extract_scheme_number(auth_fd, token)?;
                verify_scheme(hopefully_this_scheme)?;
                if !matches!(
                    HANDLES
                        .read(token.token())
                        .get(&number)
                        .ok_or(Error::new(ENOENT))?
                        .kind,
                    ContextHandle::Authority
                ) {
                    return Err(Error::new(ENOENT));
                }

                (handle, false)
            }
            _ => return Ok(None),
        }))
    }
    fn open_inner(
        &self,
        ty: OpenTy,
        operation_str: Option<&str>,
        _flags: usize,
        token: &mut CleanLockToken,
    ) -> Result<(usize, InternalFlags)> {
        let operation_name = operation_str.ok_or(Error::new(EINVAL))?;
        let (mut handle, positioned) = match ty {
            OpenTy::Ctxt(context) => match self.openat_context(operation_name, &context, token)? {
                Some((kind, positioned)) => (Handle { context, kind }, positioned),
                _ => {
                    return Err(Error::new(EINVAL));
                }
            },
            OpenTy::Auth => {
                extern "C" fn ret() {}
                let mut special_kind = None;
                let context = match operation_str.ok_or(Error::new(ENOENT))? {
                    "new-context" => {
                        let id = NonZeroUsize::new(NEXT_ID.fetch_add(1, Ordering::Relaxed))
                            .ok_or(Error::new(EMFILE))?;
                        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                        let handles_before = HANDLES.read(token.token()).len();
                        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                        let contexts_before = context::contexts(token.downgrade()).len();

                        let context = match context::spawn(true, Some(id), ret, token) {
                            Ok(context) => context,
                            Err(error) => {
                                #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                                {
                                    let stage = context::take_spawn_failpoint_hit();
                                    if stage != 0 {
                                        let handles_after = HANDLES.read(token.token()).len();
                                        let contexts_after =
                                            context::contexts(token.downgrade()).len();
                                        println!(
                                            "ARMV7: PROC CREATE FAILPOINT HANDLE TABLE CLEAN stage={} handles_before={} handles_after={} contexts_before={} contexts_after={}",
                                            stage, handles_before, handles_after, contexts_before, contexts_after
                                        );
                                    }
                                }
                                return Err(error);
                            }
                        };

                        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                        if FAIL_NEXT_CONTEXT_PUBLISH.swap(false, AtomicOrdering::AcqRel) {
                            let debug_id = context.read(token.token()).debug_id;
                            let free_before = crate::memory::free_frames();
                            let used_before = crate::memory::used_frames();
                            let removed = context::remove_unstarted_context(&context, token);
                            drop(context);
                            let free_after = crate::memory::free_frames();
                            let used_after = crate::memory::used_frames();
                            let contexts_after = context::contexts(token.downgrade()).len();
                            let handles_after = HANDLES.read(token.token()).len();
                            println!(
                                "ARMV7: PROC CONTEXT HANDLE PUBLISH FAILPOINT CLEAN id={} registry_removed={} handles_before={} handles_after={} contexts_before={} contexts_after={} free_before={} free_after={} used_before={} used_after={}",
                                debug_id, removed, handles_before, handles_after, contexts_before, contexts_after,
                                free_before, free_after, used_before, used_after
                            );
                            return Err(Error::new(ENOMEM));
                        }

                        let mut handles = HANDLES.write(token.token());
                        if handles.try_reserve(1).is_err() {
                            drop(handles);
                            let _ = context::remove_unstarted_context(&context, token);
                            drop(context);
                            return Err(Error::new(ENOMEM));
                        }
                        handles.insert(
                            id.get(),
                            Handle {
                                context,
                                kind: ContextHandle::OpenViaDup,
                            },
                        );
                        return Ok((id.get(), InternalFlags::empty()));
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-fail-context-after-init" => {
                        context::arm_spawn_failpoint(1);
                        Arc::clone(&*context::current())
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-fail-context-after-address-space" => {
                        context::arm_spawn_failpoint(2);
                        Arc::clone(&*context::current())
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-fail-context-after-registry" => {
                        context::arm_spawn_failpoint(3);
                        Arc::clone(&*context::current())
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-fail-context-handle-publish" => {
                        FAIL_NEXT_CONTEXT_PUBLISH.store(true, AtomicOrdering::Release);
                        Arc::clone(&*context::current())
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-fail-address-space-config" => {
                        FAIL_NEXT_ADDRSPACE_CONFIG.store(true, AtomicOrdering::Release);
                        Arc::clone(&*context::current())
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-fail-exec-publish" => {
                        FAIL_NEXT_EXEC_PUBLISH.store(true, AtomicOrdering::Release);
                        Arc::clone(&*context::current())
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-fail-exec-stack-frame-after-one" => {
                        FAIL_NEXT_EXEC_STACK_FRAME_AFTER.store(1, AtomicOrdering::Release);
                        Arc::clone(&*context::current())
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-mark-exec-handle-in-progress" => {
                        let context = Arc::clone(&*context::current());
                        let mut handles = HANDLES.write(token.token());
                        let selection = handles
                            .values_mut()
                            .find(|selection| {
                                Arc::ptr_eq(&selection.context, &context)
                                    && matches!(
                                        &selection.kind,
                                        ContextHandle::CurrentAddrSpaceExec
                                    )
                            })
                            .ok_or(Error::new(ENOENT))?;
                        selection.kind = ContextHandle::CurrentAddrSpaceExecInProgress;
                        context
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-release-exec-handle-in-progress" => {
                        let context = Arc::clone(&*context::current());
                        let mut handles = HANDLES.write(token.token());
                        let selection = handles
                            .values_mut()
                            .find(|selection| {
                                Arc::ptr_eq(&selection.context, &context)
                                    && matches!(
                                        &selection.kind,
                                        ContextHandle::CurrentAddrSpaceExecInProgress
                                    )
                            })
                            .ok_or(Error::new(ENOENT))?;
                        selection.kind = ContextHandle::CurrentAddrSpaceExec;
                        context
                    }
                    // Arm a one-shot rendezvous at the successful-map / publication boundary.
                    // The exec worker yields through the scheduler until a second worker releases it.
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-arm-exec-publish-pause" => {
                        EXEC_PUBLISH_PAUSED.store(false, AtomicOrdering::Release);
                        RELEASE_EXEC_PUBLISH.store(false, AtomicOrdering::Release);
                        EXEC_PUBLISH_ABORTED.store(false, AtomicOrdering::Release);
                        PAUSE_EXEC_BEFORE_PUBLISH.store(true, AtomicOrdering::Release);
                        Arc::clone(&*context::current())
                    }
                    // Wait until the exec worker has mapped its stack and reached the rendezvous.
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-wait-exec-publish-pause" => {
                        let context = Arc::clone(&*context::current());
                        // A failed exec must not strand the sibling forever if it
                        // never reaches the successful-map rendezvous.
                        let mut yields = 0usize;
                        while !EXEC_PUBLISH_PAUSED.load(AtomicOrdering::Acquire)
                            && !EXEC_PUBLISH_ABORTED.load(AtomicOrdering::Acquire)
                            && yields < 10_000
                        {
                            context::switch(token);
                            yields += 1;
                        }
                        if EXEC_PUBLISH_ABORTED.load(AtomicOrdering::Acquire)
                            || !EXEC_PUBLISH_PAUSED.load(AtomicOrdering::Acquire)
                        {
                            return Err(Error::new(ETIMEDOUT));
                        }
                        context
                    }
                    // Release the paused exec worker after the competing worker has completed.
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-release-exec-publish-pause" => {
                        RELEASE_EXEC_PUBLISH.store(true, AtomicOrdering::Release);
                        Arc::clone(&*context::current())
                    }
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    "test-read-exec-rollback-stats" => {
                        if !EXEC_ROLLBACK_STATS_READY.load(AtomicOrdering::Acquire) {
                            return Err(Error::new(EAGAIN));
                        }
                        let mut bytes =
                            Vec::with_capacity(EXEC_ROLLBACK_STATS.len() * size_of::<usize>());
                        for value in &EXEC_ROLLBACK_STATS {
                            bytes.extend_from_slice(
                                &value.load(AtomicOrdering::Acquire).to_ne_bytes(),
                            );
                        }
                        special_kind = Some(ContextHandle::ExecRollbackStats {
                            data: bytes.into_boxed_slice(),
                        });
                        Arc::clone(&*context::current())
                    }
                    "cur-context" => Arc::clone(&*context::current()),
                    _ => return Err(Error::new(ENOENT)),
                };

                (
                    Handle {
                        context,
                        kind: special_kind.unwrap_or(ContextHandle::OpenViaDup),
                    },
                    false,
                )
            }
        };

        {
            let filetable_opt = match handle {
                Handle {
                    kind:
                        ContextHandle::Filetable {
                            ref filetable,
                            binary_format,
                            ref mut data,
                        },
                    ..
                } => Some((
                    filetable.upgrade().ok_or(Error::new(EOWNERDEAD))?,
                    binary_format,
                    data,
                )),
                Handle {
                    kind:
                        ContextHandle::NewFiletable {
                            ref filetable,
                            binary_format,
                            ref mut data,
                        },
                    ..
                } => Some((Arc::clone(filetable), binary_format, data)),
                _ => None,
            };
            if let Some((filetable, binary_format, data)) = filetable_opt {
                *data = if binary_format {
                    let mut data = Vec::new();
                    for index in filetable
                        .read(token.token())
                        .enumerate_fds()
                        .map(|(i, _)| i)
                    {
                        data.extend((index as u64).to_le_bytes());
                    }
                    data.into_boxed_slice()
                } else {
                    use core::fmt::Write;

                    let mut data = String::new();
                    for index in filetable
                        .read(token.token())
                        .enumerate_fds()
                        .map(|(i, _)| i)
                    {
                        writeln!(data, "{}", index).unwrap();
                    }
                    data.into_bytes().into_boxed_slice()
                };
            }
        };

        let (id, int_fl) = new_handle(
            (
                handle.clone(),
                if positioned {
                    InternalFlags::POSITIONED
                } else {
                    InternalFlags::empty()
                },
            ),
            token,
        )?;

        Ok((id, int_fl))
    }
}

impl KernelScheme for ProcScheme {
    fn scheme_root(&self, token: &mut CleanLockToken) -> Result<usize> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        HANDLES.write(token.token()).insert(
            id,
            Handle {
                // TODO: placeholder
                context: Arc::clone(&*context::current()),
                kind: ContextHandle::Authority,
            },
        );
        Ok(id)
    }

    fn kopenat(
        &self,
        old_id: usize,
        path: StrOrBytes,
        flags: usize,
        _fcntl_flags: u32,
        _ctx: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<OpenResult> {
        // Proc paths are opened relative to an Authority capability or to an
        // existing OpenViaDup context handle. Keep the lookup guard out of
        // open_inner because creating a context can re-enter HANDLES.
        let info = {
            let handles = HANDLES.read(token.token());
            handles.get(&old_id).cloned().ok_or(Error::new(EBADF))?
        };
        let path = path.as_str().map_err(|_| Error::new(EINVAL))?;
        let ty = match info.kind {
            ContextHandle::Authority => OpenTy::Auth,
            ContextHandle::OpenViaDup => OpenTy::Ctxt(info.context),
            _ => return Err(Error::new(EBADF)),
        };

        self.open_inner(ty, Some(path), flags, token)
            .map(|(number, internal_flags)| OpenResult::SchemeLocal(number, internal_flags))
    }

    fn fevent(
        &self,
        id: usize,
        _flags: EventFlags,
        token: &mut CleanLockToken,
    ) -> Result<EventFlags> {
        let handles = HANDLES.read(token.token());
        let _handle = handles.get(&id).ok_or(Error::new(EBADF))?;

        Ok(EventFlags::empty())
    }

    fn close(&self, id: usize, token: &mut CleanLockToken) -> Result<()> {
        let mut handles = HANDLES.write(token.token());
        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
        let handles_before = handles.len();
        let handle = handles.remove(&id).ok_or(Error::new(EBADF))?;
        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
        let handles_after = handles.len();
        drop(handles);

        match handle {
            Handle {
                context,
                kind:
                    ContextHandle::AwaitingAddrSpaceChange {
                        new,
                        new_sp,
                        new_ip,
                        arg1,
                    },
            } => {
                let old_ctx = try_stop_context(context, token, |context, token| {
                    let regs = context.regs_mut().ok_or(Error::new(EBADFD))?;
                    regs.set_instr_pointer(new_ip);
                    regs.set_stack_pointer(new_sp);
                    #[cfg(any(
                        target_arch = "x86_64",
                        target_arch = "aarch64",
                        target_arch = "riscv64"
                    ))]
                    regs.set_arg1(arg1);
                    #[cfg(target_arch = "arm")]
                    let _ = arg1;

                    Ok(context.set_addr_space(Some(new), token))
                })?;
                if let Some(old_ctx) = old_ctx
                    && let Some(addrspace) = Arc::into_inner(old_ctx)
                {
                    addrspace.into_drop(token);
                }
                let _ = ptrace::send_event(
                    crate::syscall::ptrace_event!(PTRACE_EVENT_ADDRSPACE_SWITCH, 0),
                    token,
                );
            }
            Handle {
                kind: ContextHandle::AddrSpace { addrspace } | ContextHandle::MmapMinAddr(addrspace),
                ..
            } => {
                if let Some(addrspace) = Arc::into_inner(addrspace) {
                    addrspace.into_drop(token);
                }
            }

            Handle {
                kind: ContextHandle::AwaitingFiletableChange { new_ft },
                context,
            } => {
                context.write(token.token()).files = new_ft;
            }
            Handle {
                context,
                kind: ContextHandle::OpenViaDup,
            } => {
                let has_other_handles = HANDLES
                    .read(token.token())
                    .values()
                    .any(|other| Arc::ptr_eq(&other.context, &context));

                if !has_other_handles {
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    let debug_id = context.read(token.token()).debug_id;
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    let contexts_before = context::contexts(token.downgrade()).len();
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    let free_before = crate::memory::free_frames();
                    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                    let used_before = crate::memory::used_frames();

                    if context::remove_unstarted_context(&context, token) {
                        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                        let contexts_after = context::contexts(token.downgrade()).len();
                        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                        {
                            println!(
                                "ARMV7: UNSCHEDULED CONTEXT REMOVED id={} contexts_before={} contexts_after={} handles_before={} handles_after={}",
                                debug_id, contexts_before, contexts_after, handles_before, handles_after
                            );
                        }
                        drop(context);
                        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                        {
                            let free_after = crate::memory::free_frames();
                            let used_after = crate::memory::used_frames();
                            println!(
                                "ARMV7: UNSCHEDULED CONTEXT RECLAIMED id={} free_before={} free_after={} used_before={} used_after={}",
                                debug_id, free_before, free_after, used_before, used_after
                            );
                            println!("ARMV7: UNSCHEDULED CONTEXT HANDLE RELEASED");
                        }
                    }
                }
            }
            _ => (),
        }
        Ok(())
    }
    fn kfmap(
        &self,
        id: usize,
        dst_addr_space: &Arc<AddrSpaceWrapper>,
        map: &crate::syscall::data::Map,
        consume: bool,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let handle = HANDLES
            .read(token.token())
            .get(&id)
            .ok_or(Error::new(EBADF))?
            .clone();
        let Handle { kind, ref context } = handle;

        match kind {
            ContextHandle::AddrSpace { ref addrspace } => {
                if Arc::ptr_eq(addrspace, dst_addr_space) {
                    return Err(Error::new(EBUSY));
                }

                let PageSpan {
                    base: requested_dst_page,
                    ..
                } = crate::syscall::validate_region(map.address, map.size)?;
                let src_span =
                    PageSpan::validate_nonempty(VirtualAddress::new(map.offset), map.size)
                        .ok_or(Error::new(EINVAL))?;

                let fixed = map.flags.contains(MapFlags::MAP_FIXED)
                    || map.flags.contains(MapFlags::MAP_FIXED_NOREPLACE);
                let requested_dst_base = (map.address != 0 || fixed).then_some(requested_dst_page);

                let src_page_count = NonZeroUsize::new(src_span.count).ok_or(Error::new(EINVAL))?;

                let (mut src_addr_space_guard, mut dst_addrsp_guard) =
                    addrspace.acquire_two_write(dst_addr_space, token.downgrade());

                let mut notify_files = UnmapVec::new();

                // TODO: Validate flags
                let result_base = if consume {
                    dst_addrsp_guard.r#move(
                        dst_addr_space,
                        Some((addrspace, &mut *src_addr_space_guard)),
                        src_span,
                        requested_dst_base,
                        src_page_count.get(),
                        map.flags,
                        Some(&mut notify_files),
                    )?
                } else {
                    dst_addrsp_guard.mmap(
                        dst_addr_space,
                        requested_dst_base,
                        src_page_count,
                        map.flags,
                        Some(&mut notify_files),
                        |dst_page, _, dst_mapper, flusher| {
                            Grant::borrow(
                                Arc::clone(addrspace),
                                src_addr_space_guard.deref_mut(),
                                src_span.base,
                                dst_page,
                                src_span.count,
                                map.flags,
                                dst_mapper,
                                flusher,
                                true,
                                true,
                                false,
                            )
                        },
                    )?
                };

                drop(dst_addrsp_guard);
                drop(src_addr_space_guard);
                handle_notify_files(notify_files, token);

                Ok(result_base.start_address().data())
            }
            ContextHandle::Sighandler => {
                let context = context.read(token.token());
                // let (context, token) = context.token_split();
                let sig = context.sig.as_ref().ok_or(Error::new(EBADF))?;
                let frame = match map.offset {
                    // tctl
                    0 => &sig.thread_control,
                    // pctl
                    PAGE_SIZE => &sig.proc_control,
                    _ => return Err(Error::new(EINVAL)),
                };
                // TODO: Allocated or AllocatedShared?
                let addrsp = AddrSpace::current()?;
                // TODO: Lock ordering violation
                let mut token = unsafe { CleanLockToken::new() };
                let page = addrsp.acquire_write(token.downgrade()).mmap_anywhere(
                    &addrsp,
                    NonZeroUsize::new(1).unwrap(),
                    MapFlags::PROT_READ | MapFlags::PROT_WRITE,
                    |page, flags, mapper, flusher| {
                        Grant::allocated_shared_one_page(
                            frame.get(),
                            page,
                            flags,
                            mapper,
                            flusher,
                            false,
                        )
                    },
                )?;
                Ok(page.start_address().data())
            }
            _ => Err(Error::new(EBADF)),
        }
    }
    fn kreadoff(
        &self,
        id: usize,
        buf: UserSliceWo,
        offset: u64,
        _read_flags: u32,
        _stored_flags: u32,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        // Don't hold a global lock during the context switch later on
        let handle = {
            let handles = HANDLES.read(token.token());
            handles.get(&id).ok_or(Error::new(EBADF))?.clone()
        };

        let Handle { context, kind } = handle;
        kind.kreadoff(id, context, buf, offset, token)
    }
    fn kcall(
        &self,
        fds: &[usize],
        payload: UserSliceRw,
        flags: CallFlags,
        metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        if fds.len() != 1 {
            return Err(Error::new(EINVAL));
        }
        let id = fds[0];
        // TODO: simplify
        let handle = {
            let handles = HANDLES.read(token.token());
            let handle = handles.get(&id).ok_or(Error::new(EBADF))?;
            handle.clone()
        };

        handle
            .kind
            .kcall(fds, payload, flags, metadata, &handle.context, token)
    }
    fn kwriteoff(
        &self,
        id: usize,
        buf: UserSliceRo,
        _offset: u64,
        _fcntl_flags: u32,
        _stored_flags: u32,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        // TODO: offset

        // Don't hold a global lock during the context switch later on
        let handle = {
            let handles = HANDLES.read(token.token());
            let handle = handles.get(&id).ok_or(Error::new(EBADF))?;
            handle.clone()
        };

        let Handle { context, kind } = handle;
        kind.kwriteoff(id, context, buf, token)
    }

    fn kfpath(&self, _id: usize, buf: UserSliceWo, _token: &mut CleanLockToken) -> Result<usize> {
        //TODO: construct useful path?
        buf.copy_common_bytes_from_slice("/scheme/kernel.proc/".as_bytes())
    }

    fn kfstat(&self, id: usize, buffer: UserSliceWo, token: &mut CleanLockToken) -> Result<()> {
        let stat = {
            let handles = HANDLES.read(token.token());
            let handle = handles.get(&id).ok_or(Error::new(EBADF))?;

            Stat {
                st_mode: MODE_FILE | 0o666,
                st_size: handle.fsize()?,

                ..Stat::default()
            }
        };

        buffer.copy_exactly(&stat)?;

        Ok(())
    }

    fn fsize(&self, id: usize, token: &mut CleanLockToken) -> Result<u64> {
        let handles = HANDLES.read(token.token());
        let handle = handles.get(&id).ok_or(Error::new(EBADF))?;

        handle.fsize()
    }

    /// Dup is currently used to implement clone() and execve().
    fn kdup(
        &self,
        old_id: usize,
        raw_buf: UserSliceRo,
        _: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<OpenResult> {
        let info = {
            let handles = HANDLES.read(token.token());
            let handle = handles.get(&old_id).ok_or(Error::new(EBADF))?;

            handle.clone()
        };

        let handle = |h, positioned| {
            (
                h,
                if positioned {
                    InternalFlags::POSITIONED
                } else {
                    InternalFlags::empty()
                },
            )
        };
        let mut array = [0_u8; 64];
        if raw_buf.len() > array.len() {
            return Err(Error::new(EINVAL));
        }
        raw_buf.copy_to_slice(&mut array[..raw_buf.len()])?;
        let buf = &array[..raw_buf.len()];

        new_handle(
            match info {
                Handle {
                    kind: ContextHandle::Authority,
                    ..
                } => {
                    return self
                        .open_inner(
                            OpenTy::Auth,
                            Some(core::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?)
                                .filter(|s| !s.is_empty()),
                            O_RDWR,
                            token,
                        )
                        .map(|(r, fl)| OpenResult::SchemeLocal(r, fl))
                }
                Handle {
                    kind: ContextHandle::OpenViaDup,
                    context,
                } => {
                    return self
                        .open_inner(
                            OpenTy::Ctxt(context),
                            Some(core::str::from_utf8(buf).map_err(|_| Error::new(EINVAL))?)
                                .filter(|s| !s.is_empty()),
                            O_RDWR,
                            token,
                        )
                        .map(|(r, fl)| OpenResult::SchemeLocal(r, fl));
                }

                Handle {
                    kind:
                        ContextHandle::Filetable {
                            ref filetable,
                            binary_format,
                            ref data,
                        },
                    context,
                } => {
                    // TODO: Maybe allow userspace to either copy or transfer recently dupped file
                    // descriptors between file tables.
                    let new_handle = match buf {
                        b"copy" => {
                            let filetable = filetable.upgrade().ok_or(Error::new(EOWNERDEAD))?;

                            let new_filetable =
                                Arc::new(RwLock::new(filetable.read(token.token()).try_clone()?));

                            Handle {
                                kind: ContextHandle::NewFiletable {
                                    filetable: new_filetable,
                                    binary_format,
                                    data: data.clone(),
                                },
                                context,
                            }
                        }
                        b"refresh" => {
                            let filetable = filetable.upgrade().ok_or(Error::new(EOWNERDEAD))?;

                            let new_data = if binary_format {
                                let mut data = Vec::new();
                                for index in filetable
                                    .read(token.token())
                                    .enumerate_fds()
                                    .map(|(i, _)| i)
                                {
                                    data.extend((index as u64).to_le_bytes());
                                }
                                data.into_boxed_slice()
                            } else {
                                use core::fmt::Write;
                                let mut data = String::new();
                                for index in filetable
                                    .read(token.token())
                                    .enumerate_fds()
                                    .map(|(i, _)| i)
                                {
                                    writeln!(data, "{}", index).unwrap();
                                }
                                data.into_bytes().into_boxed_slice()
                            };
                            Handle {
                                kind: ContextHandle::Filetable {
                                    filetable: Arc::downgrade(&filetable),
                                    binary_format,
                                    data: new_data,
                                },
                                context,
                            }
                        }
                        _ => return Err(Error::new(EINVAL)),
                    };
                    handle(new_handle, true)
                }
                Handle {
                    kind: ContextHandle::AddrSpace { ref addrspace },
                    context,
                } => {
                    const GRANT_FD_PREFIX: &[u8] = b"grant-fd-";

                    let kind = match buf {
                        // Test-only capability clone: retain the exact same address-space Arc
                        // while a concurrent exec worker is paused between mapping and publish.
                        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                        b"test-retain" => ContextHandle::AddrSpace {
                            addrspace: Arc::clone(addrspace),
                        },
                        // TODO: Better way to obtain new empty address spaces, perhaps using SYS_OPEN. But
                        // in that case, what scheme?
                        b"empty" => ContextHandle::AddrSpace {
                            addrspace: AddrSpaceWrapper::new()?,
                        },
                        b"exclusive" => ContextHandle::AddrSpace {
                            addrspace: addrspace.try_clone(token)?,
                        },
                        b"mmap-min-addr" => ContextHandle::MmapMinAddr(Arc::clone(addrspace)),

                        _ if buf.starts_with(GRANT_FD_PREFIX) => {
                            let string = core::str::from_utf8(&buf[GRANT_FD_PREFIX.len()..])
                                .map_err(|_| Error::new(EINVAL))?;
                            let page_addr = usize::from_str_radix(string, 16)
                                .map_err(|_| Error::new(EINVAL))?;

                            if page_addr % PAGE_SIZE != 0 {
                                return Err(Error::new(EINVAL));
                            }

                            let page = Page::containing_address(VirtualAddress::new(page_addr));

                            let mut token = token.token();
                            let read_lock = addrspace.acquire_read(token.downgrade());
                            let (_, info) =
                                read_lock.grants.contains(page).ok_or(Error::new(EINVAL))?;
                            return Ok(OpenResult::External(
                                info.file_ref()
                                    .map(|r| Arc::clone(&r.description))
                                    .ok_or(Error::new(EBADF))?,
                            ));
                        }

                        _ => return Err(Error::new(EINVAL)),
                    };

                    handle(Handle { context, kind }, true)
                }
                _ => return Err(Error::new(EINVAL)),
            },
            token,
        )
        .map(|(r, fl)| OpenResult::SchemeLocal(r, fl))
    }
    fn kfdwrite(
        &self,
        id: usize,
        descs: Vec<Arc<context::file::LockedFileDescription>>,
        _flags: CallFlags,
        metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        // Resolve the handle while holding HANDLES, but close rejected descriptors
        // only after the read guard is gone: close() may re-enter ProcScheme.
        let context = {
            let mut handles = HANDLES.read(token.token());
            let (handles, _token) = handles.token_split();

            handles.get(&id).and_then(|handle| {
                let Handle { context, kind } = handle;
                if matches!(
                    kind,
                    ContextHandle::Filetable { .. } | ContextHandle::NewFiletable { .. }
                ) {
                    Some(context.clone())
                } else {
                    None
                }
            })
        };
        let Some(context) = context else {
            context::context::close_descriptions(descs, token);
            return Err(Error::new(EBADF));
        };

        let target_fd = match metadata.first() {
            Some(target_fd) => match usize::try_from(*target_fd) {
                Ok(target_fd) => target_fd,
                Err(_) => {
                    for description in descs {
                        let _ = (context::file::FileDescriptor { description }).close(token);
                    }
                    return Err(Error::new(EBADFD));
                }
            },
            None => {
                for description in descs {
                    let _ = (context::file::FileDescriptor { description }).close(token);
                }
                return Err(Error::new(EINVAL));
            }
        };

        let mut descriptions = descs.into_iter();
        let Some(description) = descriptions.next() else {
            return Err(Error::new(EINVAL));
        };
        let file = context::file::FileDescriptor { description };
        // This operation consumes one descriptor. Close any unexpected extras
        // instead of silently dropping their scheme-local handles.
        for description in descriptions {
            let _ = (context::file::FileDescriptor { description }).close(token);
        }

        if let Some(old_file) = {
            let mut context_guard = context.read(token.token());
            let (context, mut lock_token) = context_guard.token_split();
            context.remove_file(FileHandle(target_fd), &mut lock_token.token())
        } {
            if let Err(error) = old_file.close(token) {
                let _ = file.close(token);
                return Err(error);
            }
        }

        let insertion = {
            let mut context_guard = context.write(token.token());
            let (context, mut lock_token) = context_guard.token_split();
            context.insert_file_checked(FileHandle(target_fd), file, &mut lock_token)
        };

        match insertion {
            Ok((_, old_file)) => {
                if let Some(old_file) = old_file {
                    let _ = old_file.close(token);
                }
                Ok(0)
            }
            Err(file) => {
                let _ = file.close(token);
                Err(Error::new(EMFILE))
            }
        }
    }
}
fn extract_scheme_number(fd: usize, token: &mut CleanLockToken) -> Result<(KernelSchemes, usize)> {
    let current_lock = context::current();
    let mut current = current_lock.read(token.token());
    let (context, mut token) = current.token_split();
    let file_descriptor = context
        .get_file(FileHandle::from(fd), &mut token)
        .ok_or(Error::new(EBADF))?;

    let desc = file_descriptor.description.read(token.token());
    Ok((desc.scheme_ref.upgrade()?, desc.number))
}
fn verify_scheme(scheme: KernelSchemes) -> Result<()> {
    if !matches!(scheme, KernelSchemes::Global(GlobalSchemes::Proc)) {
        return Err(Error::new(EBADF));
    }
    Ok(())
}

/// Return an auxv value only after the wire-format parser has bounded the table.
fn exec_auxv_value(auxv: &[ExecStackAuxv], key: usize) -> Result<usize> {
    auxv.iter()
        .find(|entry| entry.key == key)
        .map(|entry| entry.value)
        .ok_or(Error::new(EINVAL))
}

/// Check that an inherited descriptor is still present in the calling file table
/// and that its backing scheme reference can still be upgraded.
fn validate_exec_open_fd(fd: usize, token: &mut CleanLockToken) -> Result<()> {
    if fd == usize::MAX {
        return Err(Error::new(EBADF));
    }

    extract_scheme_number(fd, token).map(|_| ())
}

/// The thread capability must be a live kernel ProcScheme OpenViaDup handle
/// for exactly the context selected by current-addrspace-exec.
fn validate_exec_thread_fd(
    fd: usize,
    context: &Arc<ContextLock>,
    token: &mut CleanLockToken,
) -> Result<()> {
    let (scheme, number) = extract_scheme_number(fd, token)?;
    verify_scheme(scheme)?;

    let handles = HANDLES.read(token.token());
    match handles.get(&number) {
        Some(Handle {
            context: owner,
            kind: ContextHandle::OpenViaDup,
        }) if Arc::ptr_eq(owner, context) => Ok(()),
        _ => Err(Error::new(EBADF)),
    }
}

/// The inherited filetable capability must refer to the selected context's
/// current table, not a stale or staged table from a different exec/fork path.
fn validate_exec_filetable_fd(
    fd: usize,
    context: &Arc<ContextLock>,
    token: &mut CleanLockToken,
) -> Result<()> {
    let (scheme, number) = extract_scheme_number(fd, token)?;
    verify_scheme(scheme)?;

    let expected_filetable = Arc::clone(&context.read(token.token()).files);
    let handles = HANDLES.read(token.token());
    match handles.get(&number) {
        Some(Handle {
            context: owner,
            kind:
                ContextHandle::Filetable {
                    filetable,
                    binary_format: true,
                    ..
                },
        }) if Arc::ptr_eq(owner, context)
            && filetable
                .upgrade()
                .is_some_and(|actual| Arc::ptr_eq(&actual, &expected_filetable)) =>
        {
            Ok(())
        }
        _ => Err(Error::new(EBADF)),
    }
}

/// The process capability must be a live ProcScheme authority or context
/// handle owned by the process being replaced, not merely an unrelated open FD.
fn validate_exec_proc_fd(
    fd: usize,
    context: &Arc<ContextLock>,
    token: &mut CleanLockToken,
) -> Result<()> {
    let (scheme, number) = extract_scheme_number(fd, token)?;
    verify_scheme(scheme)?;

    let handles = HANDLES.read(token.token());
    match handles.get(&number) {
        Some(Handle {
            context: owner,
            kind: ContextHandle::Authority | ContextHandle::OpenViaDup,
        }) if Arc::ptr_eq(owner, context) => Ok(()),
        _ => Err(Error::new(EBADF)),
    }
}

/// Validate inherited capabilities against the live caller FdTbl and, for
/// kernel-owned ProcScheme handles, against the exact object in HANDLES.
fn validate_exec_capability_fds(
    payload: &[u8],
    header: &ExecStackHeader,
    context: &Arc<ContextLock>,
    token: &mut CleanLockToken,
) -> Result<()> {
    let (_, _, _, auxv) = exec_stack_payload_slices(payload, header)?;

    let proc_fd = exec_auxv_value(&auxv, EXEC_AT_REDOX_PROC_FD)?;
    let thread_fd = exec_auxv_value(&auxv, EXEC_AT_REDOX_THR_FD)?;
    let namespace_fd = exec_auxv_value(&auxv, EXEC_AT_REDOX_NS_FD)?;
    let cwd_fd = exec_auxv_value(&auxv, EXEC_AT_REDOX_CWD_FD)?;
    let filetable_fd = exec_auxv_value(&auxv, EXEC_AT_REDOX_FILETABLE_FD)?;

    // Process, namespace and cwd capabilities may be backed by different schemes.
    // Their live FileDescription must exist, and its scheme reference must upgrade.
    validate_exec_proc_fd(proc_fd, context, token)?;
    if namespace_fd != usize::MAX {
        validate_exec_open_fd(namespace_fd, token)?;
    }
    if cwd_fd != usize::MAX {
        validate_exec_open_fd(cwd_fd, token)?;
    }

    validate_exec_thread_fd(thread_fd, context, token)?;
    validate_exec_filetable_fd(filetable_fd, context, token)
}
impl Handle {
    fn fsize(&self) -> Result<u64> {
        match self.kind {
            ContextHandle::Filetable { ref data, .. }
            | ContextHandle::NewFiletable { ref data, .. }
            | ContextHandle::ExecRollbackStats { ref data } => Ok(data.len() as u64),
            _ => Ok(0),
        }
    }
}
impl ContextHandle {
    fn kwriteoff(
        self,
        id: usize,
        context: Arc<ContextLock>,
        buf: UserSliceRo,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        match self {
            Self::AddrSpace { addrspace } => {
                let mut chunks = buf.usizes();
                let mut words_read = 0;
                let mut next = || {
                    words_read += 1;
                    chunks.next().ok_or(Error::new(EINVAL))
                };

                match next()?? {
                    op @ ADDRSPACE_OP_MMAP | op @ ADDRSPACE_OP_TRANSFER => {
                        let fd = next()??;
                        let offset = next()??;
                        let page_span = crate::syscall::validate_region(next()??, next()??)?;
                        let flags = MapFlags::from_bits(next()??).ok_or(Error::new(EINVAL))?;

                        if fd == !0 {
                            if op == ADDRSPACE_OP_TRANSFER {
                                return Err(Error::new(EOPNOTSUPP));
                            }

                            return MemoryScheme::fmap_anonymous(
                                &addrspace,
                                &Map {
                                    offset,
                                    size: page_span.count * PAGE_SIZE,
                                    address: page_span.base.start_address().data(),
                                    flags,
                                },
                                false,
                                MemoryType::Writeback,
                                token,
                            );
                        } else {
                            let (scheme, number) = extract_scheme_number(fd, token)?;

                            // ADDRSPACE_OP_MMAP and ADDRSPACE_OP_TRANSFER return the target address
                            // rather than the amount of written bytes.
                            // FIXME maybe make all these operations calls rather than writes?
                            return scheme.kfmap(
                                number,
                                &addrspace,
                                &Map {
                                    offset,
                                    size: page_span.count * PAGE_SIZE,
                                    address: page_span.base.start_address().data(),
                                    flags,
                                },
                                op == ADDRSPACE_OP_TRANSFER,
                                token,
                            );
                        }
                    }
                    ADDRSPACE_OP_MUNMAP => {
                        let page_span = crate::syscall::validate_region(next()??, next()??)?;

                        let unpin = false;
                        let res = addrspace.munmap(page_span, unpin, token)?;
                        handle_notify_files(res, token);
                    }
                    ADDRSPACE_OP_MPROTECT => {
                        let page_span = crate::syscall::validate_region(next()??, next()??)?;
                        let flags = MapFlags::from_bits(next()??).ok_or(Error::new(EINVAL))?;

                        addrspace.mprotect(page_span, flags, token)?;
                    }
                    _ => return Err(Error::new(EINVAL)),
                }
                Ok(words_read * size_of::<usize>())
            }
            ContextHandle::Regs(kind) => match kind {
                RegsKind::Float => {
                    let regs = unsafe { buf.read_exact::<FloatRegisters>()? };

                    try_stop_context(context, token, |context, _| {
                        // NOTE: The kernel will never touch floats

                        // Ignore the rare case of floating point
                        // registers being uninitiated
                        context.set_fx_regs(regs);

                        Ok(size_of::<FloatRegisters>())
                    })
                }
                RegsKind::Int => {
                    let regs = unsafe { buf.read_exact::<IntRegisters>()? };

                    try_stop_context(context, token, |context, _| match context.regs_mut() {
                        None => {
                            println!(
                                "{}:{}: Couldn't read registers from stopped process",
                                file!(),
                                line!()
                            );
                            Err(Error::new(ENOTRECOVERABLE))
                        }
                        Some(stack) => {
                            stack.load(&regs);

                            Ok(size_of::<IntRegisters>())
                        }
                    })
                }
                RegsKind::Env => {
                    let regs = unsafe { buf.read_exact::<EnvRegisters>()? };
                    write_env_regs(context, regs, token)?;
                    Ok(size_of::<EnvRegisters>())
                }
            },
            ContextHandle::Sighandler => {
                let data = unsafe { buf.read_exact::<SetSighandlerData>()? };

                if data.user_handler >= crate::USER_END_OFFSET
                    || data.excp_handler >= crate::USER_END_OFFSET
                {
                    return Err(Error::new(EPERM));
                }
                if data.thread_control_addr >= crate::USER_END_OFFSET
                    || data.proc_control_addr >= crate::USER_END_OFFSET
                {
                    return Err(Error::new(EFAULT));
                }

                let state = if data.thread_control_addr != 0 && data.proc_control_addr != 0 {
                    let validate_off = |addr, sz| {
                        let off: usize = addr % PAGE_SIZE;
                        if off.is_multiple_of(align_of::<usize>()) && off + sz <= PAGE_SIZE {
                            Ok(off as u16)
                        } else {
                            Err(Error::new(EINVAL))
                        }
                    };

                    let addrsp = Arc::clone(context.read(token.token()).addr_space()?);

                    Some(SignalState {
                        threadctl_off: validate_off(
                            data.thread_control_addr,
                            size_of::<Sigcontrol>(),
                        )?,
                        procctl_off: validate_off(
                            data.proc_control_addr,
                            size_of::<SigProcControl>(),
                        )?,
                        user_handler: NonZeroUsize::new(data.user_handler)
                            .ok_or(Error::new(EINVAL))?,
                        excp_handler: NonZeroUsize::new(data.excp_handler),
                        thread_control: addrsp.borrow_frame_enforce_rw_allocated(
                            Page::containing_address(VirtualAddress::new(data.thread_control_addr)),
                            token,
                        )?,
                        proc_control: addrsp.borrow_frame_enforce_rw_allocated(
                            Page::containing_address(VirtualAddress::new(data.proc_control_addr)),
                            token,
                        )?,
                    })
                } else {
                    None
                };

                context.write(token.token()).sig = state;

                Ok(size_of::<SetSighandlerData>())
            }
            ContextHandle::Start => {
                let cpu_id = {
                    let mut guard = context.write(token.token());
                    match guard.status {
                        ref mut status @ Status::HardBlocked {
                            reason: HardBlockedReason::NotYetStarted,
                        } => {
                            *status = Status::Runnable;
                            guard.cpu_id
                        }
                        _ => return Err(Error::new(EINVAL)),
                    }
                };

                wakeup_context(&context, cpu_id, &mut token.downgrade());
                Ok(buf.len())
            }
            ContextHandle::Filetable { .. } | ContextHandle::NewFiletable { .. } => {
                Err(Error::new(EBADF))
            }

            ContextHandle::CurrentFiletable => {
                let filetable_fd = buf.read_usize()?;
                let (hopefully_this_scheme, number) = extract_scheme_number(filetable_fd, token)?;
                verify_scheme(hopefully_this_scheme)?;

                let mut handles = HANDLES.write(token.token());
                let Entry::Occupied(mut entry) = handles.entry(number) else {
                    return Err(Error::new(EBADF));
                };
                let filetable = match *entry.get_mut() {
                    Handle {
                        kind: ContextHandle::Filetable { ref filetable, .. },
                        ..
                    } => filetable.upgrade().ok_or(Error::new(EOWNERDEAD))?,
                    Handle {
                        kind:
                            ContextHandle::NewFiletable {
                                ref filetable,
                                binary_format,
                                ref data,
                            },
                        ..
                    } => {
                        let ft = Arc::clone(filetable);
                        *entry.get_mut() = Handle {
                            kind: ContextHandle::Filetable {
                                filetable: Arc::downgrade(filetable),
                                binary_format,
                                data: data.clone(),
                            },
                            context: Arc::clone(&context),
                        };
                        ft
                    }

                    _ => return Err(Error::new(EBADF)),
                };

                *handles.get_mut(&id).ok_or(Error::new(EBADF))? = Handle {
                    kind: ContextHandle::AwaitingFiletableChange { new_ft: filetable },
                    context,
                };

                Ok(size_of::<usize>())
            }
            ContextHandle::CurrentAddrSpaceExecInProgress => Err(Error::new(EBUSY)),
            ContextHandle::CurrentAddrSpaceExec => {
                let written = buf.len();
                let payload = read_exec_stack_payload(buf)?;
                let header = parse_exec_stack_header(&payload)?;

                validate_exec_capability_fds(&payload, &header, &context, token)?;

                let (hopefully_this_scheme, number) =
                    extract_scheme_number(header.addrspace_fd, token)?;
                verify_scheme(hopefully_this_scheme)?;

                let new_addrspace = {
                    let handles = HANDLES.read(token.token());
                    match handles.get(&number) {
                        Some(Handle {
                            kind: ContextHandle::AddrSpace { addrspace },
                            context: owner,
                        }) if Arc::ptr_eq(owner, &context) => Arc::clone(addrspace),
                        _ => return Err(Error::new(EBADF)),
                    }
                };

                // Reserve this handle before doing any address-space work. A
                // concurrent writer must not build a second stack, and close()
                // may remove the reservation while mapping is in progress.
                {
                    let mut handles = HANDLES.write(token.token());
                    let selection = handles.get_mut(&id).ok_or(Error::new(EBADF))?;
                    if !Arc::ptr_eq(&selection.context, &context) {
                        return Err(Error::new(EBADF));
                    }
                    if matches!(&selection.kind, ContextHandle::CurrentAddrSpaceExec) {
                        selection.kind = ContextHandle::CurrentAddrSpaceExecInProgress;
                    } else if matches!(
                        &selection.kind,
                        ContextHandle::CurrentAddrSpaceExecInProgress
                    ) {
                        return Err(Error::new(EBUSY));
                    } else {
                        return Err(Error::new(EBADF));
                    }
                }

                let mapping = match map_exec_stack(&new_addrspace, &payload, &header, token) {
                    Ok(mapping) => mapping,
                    Err(error) => {
                        restore_exec_handle_reservation(id, &context, token);
                        return Err(error);
                    }
                };

                // The snapshot records live ownership references at the same boundary
                // exercised by the sibling pthread harness.
                #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                println!(
                    "ARMV7: EXEC STACK READY handle_id={} base={:#x} pages={} context_refs={} addrspace_refs={} free_before={} used_before={}",
                    id,
                    mapping.base,
                    mapping.page_count,
                    Arc::strong_count(&context),
                    Arc::strong_count(&new_addrspace),
                    mapping.free_frames_before,
                    mapping.used_frames_before,
                );

                // This test-only rendezvous is deliberately after the address-space
                // write guard has been released and before HANDLES publication. A second
                // scheduled worker can now close the exec/destination handle or exercise
                // the address-space API, making the interleaving deterministic without
                // sleeps or a busy loop that would starve a single-core scheduler.
                #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                if PAUSE_EXEC_BEFORE_PUBLISH.swap(false, AtomicOrdering::AcqRel) {
                    EXEC_PUBLISH_PAUSED.store(true, AtomicOrdering::Release);
                    while !RELEASE_EXEC_PUBLISH.load(AtomicOrdering::Acquire) {
                        context::switch(token);
                    }
                    EXEC_PUBLISH_PAUSED.store(false, AtomicOrdering::Release);
                    RELEASE_EXEC_PUBLISH.store(false, AtomicOrdering::Release);
                }

                #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                let fail_publish = FAIL_NEXT_EXEC_PUBLISH.swap(false, AtomicOrdering::AcqRel);
                #[cfg(not(all(target_arch = "arm", feature = "armv7-forcekill-probe")))]
                let fail_publish = false;
                let mut published = false;
                let mut publish_error = Error::new(EBADF);
                {
                    let mut handles = HANDLES.write(token.token());

                    let target_is_live = matches!(
                        handles.get(&number),
                        Some(Handle {
                            kind: ContextHandle::AddrSpace { addrspace },
                            context: owner,
                        }) if Arc::ptr_eq(owner, &context)
                            && Arc::ptr_eq(addrspace, &new_addrspace)
                    );

                    let exec_is_reserved = matches!(
                        handles.get(&id),
                        Some(Handle {
                            context: owner,
                            kind: ContextHandle::CurrentAddrSpaceExecInProgress,
                        }) if Arc::ptr_eq(owner, &context)
                    );

                    if exec_is_reserved && target_is_live && !fail_publish {
                        let selection = handles
                            .get_mut(&id)
                            .expect("reserved exec handle disappeared");
                        *selection = Handle {
                            context: Arc::clone(&context),
                            kind: ContextHandle::AwaitingAddrSpaceChange {
                                new: Arc::clone(&new_addrspace),
                                new_sp: mapping.sp,
                                new_ip: header.entry,
                                arg1: None,
                            },
                        };
                        published = true;
                    } else {
                        if exec_is_reserved {
                            let selection = handles
                                .get_mut(&id)
                                .expect("reserved exec handle disappeared");
                            selection.kind = ContextHandle::CurrentAddrSpaceExec;
                        }
                        if fail_publish {
                            publish_error = Error::new(ENOMEM);
                        }
                    }
                }

                if !published {
                    unmap_exec_stack(&new_addrspace, &mapping, token)?;
                    let free_after = crate::memory::free_frames();
                    let used_after = crate::memory::used_frames();

                    if fail_publish {
                        println!(
                            "ARMV7: EXEC STACK PUBLISH FAILPOINT CLEAN free_before={} free_after={} used_before={} used_after={} handle_restored=true context_refs={} addrspace_refs={}",
                            mapping.free_frames_before,
                            free_after,
                            mapping.used_frames_before,
                            used_after,
                            Arc::strong_count(&context),
                            Arc::strong_count(&new_addrspace),
                        );
                    }
                    return Err(publish_error);
                }

                Ok(written)
            }
            ContextHandle::CurrentAddrSpace => {
                let mut iter = buf.usizes();
                let addrspace_fd = iter.next().ok_or(Error::new(EINVAL))??;
                let sp = iter.next().ok_or(Error::new(EINVAL))??;
                let ip = iter.next().ok_or(Error::new(EINVAL))??;
                let arg1 = iter.next().transpose()?;

                let (hopefully_this_scheme, number) = extract_scheme_number(addrspace_fd, token)?;
                verify_scheme(hopefully_this_scheme)?;

                let debug_id = context.read(token.token()).debug_id;
                // Snapshot the source AddrSpace without holding HANDLES across
                // its read lock. The probe below needs a second lock token.
                let (new_addrspace, _source_refs_before) = {
                    let handles = HANDLES.read(token.token());
                    match handles.get(&number) {
                        Some(Handle {
                            kind: ContextHandle::AddrSpace { addrspace },
                            ..
                        }) => {
                            let refs_before = Arc::strong_count(addrspace);
                            (Arc::clone(addrspace), refs_before)
                        }
                        _ => {
                            #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                            println!(
                                "ARMV7: PROC ADDRSPACE CONFIG INVALID SOURCE REJECTED id={} unchanged=true",
                                debug_id
                            );
                            return Err(Error::new(EBADF));
                        }
                    }
                };

                #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                {
                    let page = Page::containing_address(VirtualAddress::new(sp));
                    let (has_grant, has_pte) = {
                        let mut lock_token = token.token();
                        let addrspace = new_addrspace.acquire_read(lock_token.downgrade());
                        (
                            addrspace.grants.contains(page).is_some(),
                            addrspace
                                .table
                                .utable
                                .translate(VirtualAddress::new(sp))
                                .is_some(),
                        )
                    };
                    let current_matches = AddrSpace::current()
                        .is_ok_and(|current| Arc::ptr_eq(&current, &new_addrspace));
                    println!(
                        "ARMV7: PROC ADDRSPACE SOURCE id={} ptr={:p} current_matches={} sp={:#x} ip={:#x} stack_grant={} stack_pte={}",
                        debug_id,
                        Arc::as_ptr(&new_addrspace),
                        current_matches,
                        sp,
                        ip,
                        has_grant,
                        has_pte
                    );
                }

                // Reacquire the handle table after releasing the AddrSpace read
                // lock, then revalidate both the target and the source capability.
                let mut handles = HANDLES.write(token.token());
                if !matches!(
                    handles.get(&id).map(|handle| &handle.kind),
                    Some(ContextHandle::CurrentAddrSpace)
                ) {
                    return Err(Error::new(EBADF));
                }
                if !matches!(
                    handles.get(&number).map(|handle| &handle.kind),
                    Some(ContextHandle::AddrSpace { addrspace })
                        if Arc::ptr_eq(addrspace, &new_addrspace)
                ) {
                    return Err(Error::new(EBADF));
                }

                #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
                if FAIL_NEXT_ADDRSPACE_CONFIG.swap(false, AtomicOrdering::AcqRel) {
                    drop(new_addrspace);
                    let source_refs_after = match handles.get(&number) {
                        Some(Handle {
                            kind: ContextHandle::AddrSpace { addrspace },
                            ..
                        }) => Arc::strong_count(addrspace),
                        _ => 0,
                    };
                    println!(
                        "ARMV7: PROC ADDRSPACE CONFIG FAILPOINT CLEAN id={} source_refs_before={} source_refs_after={} handle_unchanged=true",
                        debug_id, _source_refs_before, source_refs_after
                    );
                    return Err(Error::new(ENOMEM));
                }

                *handles.get_mut(&id).ok_or(Error::new(EBADF))? = Handle {
                    context,
                    kind: Self::AwaitingAddrSpaceChange {
                        new: new_addrspace,
                        new_sp: sp,
                        new_ip: ip,
                        arg1,
                    },
                };

                let written = if arg1.is_some() {
                    4 * size_of::<usize>()
                } else {
                    3 * size_of::<usize>()
                };

                Ok(written)
            }
            Self::MmapMinAddr(ref addrspace) => {
                let val = buf.read_usize()?;
                if val % PAGE_SIZE != 0 || val > crate::USER_END_OFFSET {
                    return Err(Error::new(EINVAL));
                }
                let mut lock_token = token.token();
                addrspace.acquire_write(lock_token.downgrade()).mmap_min = val;
                Ok(size_of::<usize>())
            }
            Self::SchedAffinity => {
                let cpuset = unsafe { buf.read_exact::<CpuSet>()? };

                unsafe {
                    context
                        .write(token.token())
                        .sched_affinity
                        .as_mut_ptr()
                        .as_mut()
                        .unwrap()
                        .override_from(cpuset.raw())
                };

                Ok(size_of_val(&cpuset))
            }
            ContextHandle::Status { privileged } => {
                let mut args = buf.usizes();

                let user_data = args.next().ok_or(Error::new(EINVAL))??;

                let context_verb =
                    ContextVerb::try_from_raw(user_data).ok_or(Error::new(EINVAL))?;

                match context_verb {
                    // TODO: lwp_park/lwp_unpark for bypassing procmgr?
                    ContextVerb::Unstop | ContextVerb::Stop if !privileged => {
                        Err(Error::new(EPERM))
                    }
                    ContextVerb::Stop => {
                        let mut guard = context.write(token.token());

                        match guard.status {
                            Status::Dead { .. } => return Err(Error::new(EOWNERDEAD)),
                            Status::HardBlocked {
                                reason: HardBlockedReason::AwaitingMmap { .. },
                            } => todo!(),
                            _ => (),
                        }
                        guard.status = Status::HardBlocked {
                            reason: HardBlockedReason::Stopped,
                        };
                        // TODO: wait for context to be switched away from, and/or IPI?
                        Ok(size_of::<usize>())
                    }
                    ContextVerb::Unstop => {
                        let mut guard = context.write(token.token());

                        if let Status::HardBlocked {
                            reason: HardBlockedReason::Stopped,
                        } = guard.status
                        {
                            guard.status = Status::Runnable;
                            let cpu_id = guard.cpu_id;
                            drop(guard);
                            wakeup_context(&context, cpu_id, &mut token.downgrade());
                        }
                        Ok(size_of::<usize>())
                    }
                    ContextVerb::Interrupt => {
                        unblock_context(&context, &mut token.token().downgrade());
                        Ok(size_of::<usize>())
                    }
                    ContextVerb::ForceKill => {
                        if context::is_current(&context) {
                            //trace!("FORCEKILL SELF {} {}", context.read().debug_id, context.read().pid);
                            // The following functionality simplifies the cleanup step when detached threads
                            // terminate.
                            if let Some(post_unmap) = args.next() {
                                let base = post_unmap?;
                                let size = args.next().ok_or(Error::new(EINVAL))??;

                                if size > 0 {
                                    let addrsp = AddrSpace::current()?;
                                    let res = addrsp.munmap(
                                        PageSpan::validate_nonempty(
                                            VirtualAddress::new(base),
                                            size,
                                        )
                                        .ok_or(Error::new(EINVAL))?,
                                        false,
                                        token,
                                    )?;
                                    handle_notify_files(res, token);
                                }
                            }
                            drop(context);
                            crate::syscall::exit_this_context(None, token);
                        } else {
                            let cpu_id = {
                                let mut ctxt = context.write(token.token());
                                //trace!("FORCEKILL NONSELF={} {}, SELF={}", ctxt.debug_id, ctxt.pid, context::current().read().debug_id);
                                if ctxt.status.is_dead() {
                                    return Ok(size_of::<usize>());
                                }
                                ctxt.status = context::Status::Runnable;
                                ctxt.being_sigkilled = true;
                                ctxt.cpu_id
                            };
                            wakeup_context(&context, cpu_id, &mut token.downgrade());
                            Ok(size_of::<usize>())
                        }
                    }
                }
            }
            ContextHandle::Attr => {
                let info = unsafe { buf.read_exact::<ProcSchemeAttrs>()? };

                let len = info
                    .debug_name
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(info.debug_name.len())
                    .min(crate::context::context::CONTEXT_NAME_CAPAC);

                let mut guard = context.write(token.token());
                let debug_name = core::str::from_utf8(&info.debug_name[..len])
                    .map_err(|_| Error::new(EINVAL))?;
                guard.name.clear();
                guard.name.push_str(debug_name);

                guard.pid = info.pid as usize;
                guard.euid = info.euid;
                guard.egid = info.egid;
                guard.prio = (info.prio as usize).min(39);

                #[cfg(feature = "profiling")]
                {
                    let debug_id = guard.debug_id;
                    let debug_name = guard.name;
                    drop(guard);
                    crate::profiling::DBG_ID_MAP
                        .write(token.token())
                        .insert(debug_id, debug_name);
                }
                Ok(size_of::<ProcSchemeAttrs>())
            }
            ContextHandle::OpenViaDup => {
                let mut args = buf.usizes();

                let user_data = args.next().ok_or(Error::new(EINVAL))??;

                let context_verb =
                    ContextVerb::try_from_raw(user_data).ok_or(Error::new(EINVAL))?;

                match context_verb {
                    ContextVerb::ForceKill => {
                        if context::is_current(&context) {
                            //trace!("FORCEKILL SELF {} {}", context.read().debug_id, context.read().pid);
                            // The following functionality simplifies the cleanup step when detached threads
                            // terminate.
                            if let Some(post_unmap) = args.next() {
                                let base = post_unmap?;
                                let size = args.next().ok_or(Error::new(EINVAL))??;

                                if size > 0 {
                                    let addrsp = AddrSpace::current()?;
                                    let res = addrsp.munmap(
                                        PageSpan::validate_nonempty(
                                            VirtualAddress::new(base),
                                            size,
                                        )
                                        .ok_or(Error::new(EINVAL))?,
                                        false,
                                        token,
                                    )?;
                                    handle_notify_files(res, token);
                                }
                            }
                            drop(context);
                            crate::syscall::exit_this_context(None, token);
                        } else {
                            Err(Error::new(EPERM))
                        }
                    }
                    _ => Err(Error::new(EINVAL)),
                }
            }
            _ => Err(Error::new(EBADF)),
        }
    }
    fn kreadoff(
        &self,
        _id: usize,
        context: Arc<ContextLock>,
        buf: UserSliceWo,
        offset: u64,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        match self {
            ContextHandle::Regs(kind) => {
                union Output {
                    float: FloatRegisters,
                    int: IntRegisters,
                    env: EnvRegisters,
                }

                let (output, size) = match kind {
                    RegsKind::Float => {
                        let context = context.read(token.token());
                        // NOTE: The kernel will never touch floats

                        (
                            Output {
                                float: context.get_fx_regs(),
                            },
                            size_of::<FloatRegisters>(),
                        )
                    }
                    RegsKind::Int => {
                        try_stop_context(context, token, |context, _| match context.regs() {
                            None => {
                                assert!(!context.running, "try_stop_context is broken, clearly");
                                println!(
                                    "{}:{}: Couldn't read registers from stopped process",
                                    file!(),
                                    line!()
                                );
                                Err(Error::new(ENOTRECOVERABLE))
                            }
                            Some(stack) => {
                                let mut regs = IntRegisters::default();
                                stack.save(&mut regs);
                                Ok((Output { int: regs }, size_of::<IntRegisters>()))
                            }
                        })?
                    }
                    RegsKind::Env => (
                        Output {
                            env: read_env_regs(context, token)?,
                        },
                        size_of::<EnvRegisters>(),
                    ),
                };

                let src_buf =
                    unsafe { slice::from_raw_parts(&output as *const _ as *const u8, size) };

                buf.copy_common_bytes_from_slice(src_buf)
            }
            ContextHandle::AddrSpace { addrspace } => {
                let Ok(offset) = usize::try_from(offset) else {
                    return Ok(0);
                };
                let grants_to_skip = offset / size_of::<GrantDesc>();

                // Output a list of grant descriptors, sufficient to allow relibc's fork()
                // implementation to fmap MAP_SHARED grants.
                let mut grants_read = 0;

                let mut dst = [GrantDesc::default(); 16];

                let mut token = token.token();
                let addr_space = addrspace.acquire_read(token.downgrade());
                for (dst, (grant_base, grant_info)) in dst
                    .iter_mut()
                    .zip(addr_space.grants.iter().skip(grants_to_skip))
                {
                    *dst = GrantDesc {
                        base: grant_base.start_address().data(),
                        size: grant_info.page_count() * PAGE_SIZE,
                        flags: grant_info.grant_flags(),
                        // The !0 is not a sentinel value; the availability of `offset` is
                        // indicated by the GRANT_SCHEME flag.
                        offset: grant_info.file_ref().map_or(!0, |f| f.base_offset as u64),
                    };
                    grants_read += 1;
                }
                drop(addr_space);
                for (src, chunk) in dst
                    .iter()
                    .take(grants_read)
                    .zip(buf.in_exact_chunks(size_of::<GrantDesc>()))
                {
                    chunk.copy_exactly(src)?;
                }

                Ok(grants_read * size_of::<GrantDesc>())
            }

            ContextHandle::Filetable { data, .. } => read_from(buf, data, offset),
            ContextHandle::ExecRollbackStats { data } => read_from(buf, data, offset),
            ContextHandle::MmapMinAddr(addrspace) => {
                let mmap_min = {
                    let mut token = token.token();
                    let addr = addrspace.acquire_read(token.downgrade());
                    addr.mmap_min
                };
                buf.write_usize(mmap_min)?;
                Ok(size_of::<usize>())
            }
            ContextHandle::SchedAffinity => {
                let mask = syscall::CpuSet::from_raw_mask(
                    context.read(token.token()).sched_affinity.to_raw(),
                );

                buf.copy_exactly(mask.as_bytes())?;
                Ok(size_of_val(&mask))
            } // TODO: Replace write() with SYS_SENDFD?
            ContextHandle::Status { .. } => {
                let status = {
                    let (status, being_sigkilled) = {
                        let context = context.read(token.token());
                        (context.status.clone(), context.being_sigkilled)
                    };
                    match status {
                        Status::Runnable | Status::Dead { excp: None } if being_sigkilled => {
                            ContextStatus::ForceKilled
                        }
                        Status::Dead { excp: None } => ContextStatus::Dead,
                        Status::Dead { excp: Some(excp) } => {
                            let (status, payload) =
                                buf.split_at(size_of::<usize>()).ok_or(Error::new(EINVAL))?;
                            status.copy_from_slice(
                                &(ContextStatus::UnhandledExcp as usize).to_ne_bytes(),
                            )?;
                            let len = payload.copy_common_bytes_from_slice(&excp)?;
                            return Ok(size_of::<usize>() + len);
                        }
                        Status::Runnable => ContextStatus::Runnable,
                        Status::Blocked => ContextStatus::Blocked,
                        Status::HardBlocked {
                            reason: HardBlockedReason::NotYetStarted,
                        } => ContextStatus::NotYetStarted,
                        Status::HardBlocked {
                            reason: HardBlockedReason::Stopped,
                        } => ContextStatus::Stopped,
                        _ => ContextStatus::Other,
                    }
                };
                buf.copy_common_bytes_from_slice(&(status as usize).to_ne_bytes())
            }
            ContextHandle::Attr => {
                let mut debug_name = [0; 32];
                let (euid, egid, pid, name, prio) = {
                    let c = context.read(token.token());
                    (c.euid, c.egid, c.pid as u32, c.name, c.prio as u32)
                };
                let min = name.len().min(debug_name.len());
                debug_name[..min].copy_from_slice(&name.as_bytes()[..min]);
                buf.copy_common_bytes_from_slice(&ProcSchemeAttrs {
                    pid,
                    euid,
                    egid,
                    prio,
                    debug_name,
                })
            }
            ContextHandle::Sighandler => {
                let data = match context.read(token.token()).sig {
                    Some(ref sig) => SetSighandlerData {
                        excp_handler: sig.excp_handler.map_or(0, NonZeroUsize::get),
                        user_handler: sig.user_handler.get(),
                        proc_control_addr: sig.procctl_off.into(),
                        thread_control_addr: sig.threadctl_off.into(),
                    },
                    None => SetSighandlerData::default(),
                };
                buf.copy_common_bytes_from_slice(&data)
            }

            // TODO: Find a better way to switch address spaces, since they also require switching
            // the instruction and stack pointer. Maybe remove `<pid>/regs` altogether and replace it
            // with `<pid>/ctx`
            _ => Err(Error::new(EBADF)),
        }
    }
    pub fn kcall(
        &self,
        fds: &[usize],
        payload: UserSliceRw,
        flags: CallFlags,
        metadata: &[u64],
        context: &Arc<ContextLock>,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        match self {
            ContextHandle::OpenViaDup => {
                let verb: u8 = (*metadata.first().ok_or(Error::new(EINVAL))?)
                    .try_into()
                    .map_err(|_| Error::new(EINVAL))?;
                let verb = ProcSchemeVerb::try_from_raw(verb).ok_or(Error::new(EINVAL))?;

                match verb {
                    ProcSchemeVerb::Iopl => context::current()
                        .write(token.token())
                        .set_userspace_io_allowed(true),
                    _ => return Err(Error::new(EINVAL)),
                }
                Ok(0)
            }
            ContextHandle::Filetable {
                filetable,
                binary_format,
                ..
            } => {
                let op = syscall::flag::FileTableVerb::try_from_raw(
                    u8::try_from(*metadata.first().ok_or(Error::new(EINVAL))?)
                        .map_err(|_| Error::new(EINVAL))?,
                )
                .ok_or(Error::new(EINVAL))?;

                match op {
                    FileTableVerb::Close => {
                        let files = filetable.upgrade().ok_or(Error::new(EOWNERDEAD))?;
                        let payload_chunks = payload.in_exact_chunks(size_of::<usize>());
                        let fds = payload_chunks
                            .map(|chunk| {
                                let fd = chunk.read_usize()?;
                                Ok(FileHandle::from(fd))
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let num_fds = fds.len();
                        let files_to_close = files.write(token.token()).bulk_remove_files(&fds)?;
                        files_to_close.into_iter().for_each(|file| {
                            let _ = file.close(token);
                        });
                        Ok(num_fds)
                    }
                    FileTableVerb::Dup2 | FileTableVerb::Move => {
                        let mut it = payload.usizes();
                        let old = FileHandle(it.next().ok_or(Error::new(EINVAL)).flatten()?);
                        let new = FileHandle(it.next().ok_or(Error::new(EINVAL)).flatten()?);
                        if it.next().is_some() {
                            return Err(Error::new(EINVAL));
                        }

                        if old == new {
                            return Ok(0);
                        }
                        let file = {
                            let mut context = context.read(token.token());
                            let (context, mut token) = context.token_split();
                            context.remove_file(new, &mut token)
                        };
                        if let Some(file) = file {
                            file.close(token)?;
                        }

                        let insertion = {
                            let mut context_guard = context.read(token.token());
                            let (context, mut lock_token) = context_guard.token_split();
                            let file = match op {
                                FileTableVerb::Move => context.remove_file(old, &mut lock_token),
                                _ => context.get_file(old, &mut lock_token),
                            }
                            .ok_or(Error::new(EBADF))?;
                            context.insert_file_checked(new, file, &mut lock_token)
                        };

                        match insertion {
                            Ok((_, old_file)) => {
                                if let Some(old_file) = old_file {
                                    let _ = old_file.close(token);
                                }
                                Ok(0)
                            }
                            Err(file) => {
                                let _ = file.close(token);
                                Err(Error::new(EMFILE))
                            }
                        }
                    }
                    FileTableVerb::Resize => {
                        let files = filetable.upgrade().ok_or(Error::new(EOWNERDEAD))?;
                        let Some(&[which, size]) = metadata.get(1..3) else {
                            return Err(Error::new(EINVAL));
                        };
                        files
                            .write(token.token())
                            .resize(which as usize, size as usize)?;
                        Ok(size as usize)
                    }
                    FileTableVerb::Refresh => {
                        let filetable = filetable.upgrade().ok_or(Error::new(EOWNERDEAD))?;

                        let new_data = if *binary_format {
                            let mut data = Vec::new();
                            for index in filetable
                                .read(token.token())
                                .enumerate_fds()
                                .map(|(i, _)| i)
                            {
                                data.extend((index as u64).to_le_bytes());
                            }
                            data.into_boxed_slice()
                        } else {
                            use core::fmt::Write;
                            let mut data = String::new();
                            for index in filetable
                                .read(token.token())
                                .enumerate_fds()
                                .map(|(i, _)| i)
                            {
                                writeln!(data, "{}", index).unwrap();
                            }
                            data.into_bytes().into_boxed_slice()
                        };

                        let mut handles = HANDLES.write(token.token());
                        let entry = handles.get_mut(&fds[0]).ok_or(Error::new(EBADF))?;
                        if let ContextHandle::Filetable { ref mut data, .. } = entry.kind {
                            *data = new_data;
                        }

                        Ok(0)
                    }
                    FileTableVerb::Swap => {
                        let mut it = payload.usizes();
                        let fd1 = FileHandle(it.next().ok_or(Error::new(EINVAL)).flatten()?);
                        let fd2 = FileHandle(it.next().ok_or(Error::new(EINVAL)).flatten()?);
                        if it.next().is_some() {
                            return Err(Error::new(EINVAL));
                        }

                        if fd1 == fd2 {
                            return Ok(0);
                        }
                        let (leftover, old1, old2) = {
                            let mut context_guard = context.read(token.token());
                            let (context, mut lock_token) = context_guard.token_split();
                            let file1_opt = context.remove_file(fd1, &mut lock_token);
                            let file2_opt = context.remove_file(fd2, &mut lock_token);
                            match (file1_opt, file2_opt) {
                                (Some(file1), Some(file2)) => {
                                    let (_, old1) = context
                                        .insert_file_checked(fd1, file2, &mut lock_token)
                                        .expect("removed fd slot must remain allocated");
                                    let (_, old2) = context
                                        .insert_file_checked(fd2, file1, &mut lock_token)
                                        .expect("removed fd slot must remain allocated");
                                    (None, old1, old2)
                                }
                                (Some(file), None) | (None, Some(file)) => (Some(file), None, None),
                                (None, None) => return Err(Error::new(EBADF)),
                            }
                        };
                        if let Some(file) = leftover {
                            let _ = file.close(token);
                            return Err(Error::new(EBADF));
                        }
                        for file in [old1, old2].into_iter().flatten() {
                            let _ = file.close(token);
                        }
                        Ok(0)
                    }

                    _ => Err(Error::new(EOPNOTSUPP)),
                }
            }
            ContextHandle::AddrSpace { addrspace } => {
                let op = syscall::flag::NumaVerb::try_from_raw(
                    *metadata.first().ok_or(Error::new(EINVAL))?,
                )
                .ok_or(Error::new(EINVAL))?;

                let NumaVerb::MemPolicy = op;

                if !numa::is_supported() {
                    return Err(Error::new(EOPNOTSUPP));
                }

                if flags.contains(CallFlags::WRITE) {
                    let mem_policy =
                        NumaMemoryPolicy::try_from(unsafe { payload.read_exact::<u64>()? })?;
                    let mut addrspace = addrspace.acquire_write(token.downgrade());
                    addrspace.table.utable.allocator_mut().0 = mem_policy;
                }
                if flags.contains(CallFlags::READ) {
                    let addrspace = addrspace.acquire_read(token.downgrade());
                    let mem_policy = (addrspace.table.utable.allocator().0 as u32).to_ne_bytes();
                    drop(addrspace);
                    payload.copy_from_slice(&mem_policy)?;
                }
                Ok(0)
            }
            _ => Err(Error::new(EBADF)),
        }
    }
}

fn write_env_regs(
    context: Arc<ContextLock>,
    regs: EnvRegisters,
    token: &mut CleanLockToken,
) -> Result<()> {
    #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
    let requested_tp = regs.tp;
    if context::is_current(&context) {
        let current_context = context::current();
        let mut current = current_context.write(token.token());
        current.write_current_env_regs(regs)?;
        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
        {
            let observed = current
                .read_current_env_regs()
                .map_or(usize::MAX, |env| env.tp);
            let saved = current.read_env_regs().map_or(usize::MAX, |env| env.tp);
            println!(
                "ARMV7: PROC ENV TP id={} requested={:#x} observed={:#x} saved={:#x}",
                current.debug_id, requested_tp, observed, saved
            );
        }
        Ok(())
    } else {
        #[cfg(all(target_arch = "arm", feature = "armv7-forcekill-probe"))]
        {
            let debug_id = context.read(token.token()).debug_id;
            println!(
                "ARMV7: PROC ENV TP NOT CURRENT id={} requested={:#x}",
                debug_id, requested_tp
            );
        }
        try_stop_context(context, token, |context, _| context.write_env_regs(regs))
    }
}

fn read_env_regs(context: Arc<ContextLock>, token: &mut CleanLockToken) -> Result<EnvRegisters> {
    if context::is_current(&context) {
        context::current()
            .read(token.token())
            .read_current_env_regs()
    } else {
        try_stop_context(context, token, |context, _| context.read_env_regs())
    }
}
