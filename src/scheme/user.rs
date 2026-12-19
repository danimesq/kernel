use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};
use core::{
    mem::{self, size_of, ManuallyDrop},
    num::NonZeroUsize,
    ops::DerefMut,
};
use slab::Slab;
use syscall::{
    schemev2::{Cqe, CqeOpcode, Opcode, Sqe, SqeFlags},
    CallFlags, FmoveFdFlags, FobtainFdFlags, MunmapFlags, RecvFdFlags, SchemeSocketCall,
    SendFdFlags, StdFsCallKind, EVENT_HUP, MAP_FIXED_NOREPLACE,
};

use crate::{
    context::{
        self,
        context::{
            accept_exclusive_fd_batch, bulk_insert_fds, close_descriptions, HardBlockedReason,
        },
        file::{FileDescriptor, InternalFlags, LockedFileDescription},
        memory::{
            handle_notify_files, AddrSpace, AddrSpaceWrapper, BorrowedFmapSource, Grant,
            GrantFileRef, MmapMode, PageSpan, UnmapVec, DANGLING,
        },
        unblock_context, wakeup_context, BorrowedHtBuf, ContextLock, PreemptGuardL1, Status,
    },
    event,
    memory::{Frame, Page, VirtualAddress, PAGE_SIZE},
    scheme::SchemeId,
    sync::{CleanLockToken, LockToken, Mutex, WaitQueue, L1},
    syscall::{
        data::{Map, StdFsCallMeta},
        error::*,
        flag::{EventFlags, MapFlags, EVENT_READ, O_NONBLOCK, PROT_READ},
        usercopy::{UserSlice, UserSliceRo, UserSliceRw, UserSliceWo},
    },
};

use super::{CallerCtx, FileHandle, KernelScheme, OpenResult};

pub struct UserInner {
    root_id: SchemeId,
    pub scheme_id: SchemeId,
    context: Weak<ContextLock>,
    todo: ManuallyDrop<WaitQueue<Sqe>>,

    // TODO: custom packed radix tree data structure
    states: Mutex<L1, Slab<State>>,
    // Scheme removal may race with an in-flight Arc<UserInner>. The final Arc
    // drop must still run explicit descriptor and grant cleanup.
    cleanup_done: bool,
}

enum State {
    Waiting {
        context: Weak<ContextLock>,
        fds: Vec<Arc<LockedFileDescription>>,
        callee_responsible: PageSpan,
        canceling: bool,
    },
    // A response has claimed this request and is releasing the handler-owned
    // mappings. The caller must remain blocked until that operation commits.
    Responding {
        context: Weak<ContextLock>,
        fds: Vec<Arc<LockedFileDescription>>,
        callee_responsible: PageSpan,
        canceling: bool,
    },
    Responded(Response),
    Fmap(Weak<ContextLock>),
    Placeholder,
}

#[derive(Debug)]
enum Response {
    Regular(Result<usize>, u8, bool),
    Fd(Arc<LockedFileDescription>),
    MultipleFds(Option<Vec<Arc<LockedFileDescription>>>),
}

fn metadata_to_usize(value: u64, max_value: u64) -> Result<usize> {
    if value > max_value {
        return Err(Error::new(EINVAL));
    }
    usize::try_from(value).map_err(|_| Error::new(EINVAL))
}

fn parse_scheme_socket_call(raw: u64, max_value: u64) -> Result<SchemeSocketCall> {
    SchemeSocketCall::try_from_raw(metadata_to_usize(raw, max_value)?).ok_or(Error::new(EINVAL))
}

impl Response {
    fn into_regular(self) -> Result<usize> {
        match self {
            Response::Regular(res, _, _) => res,
            Response::Fd(_) | Response::MultipleFds(_) => Err(Error::new(EIO)),
        }
    }

    fn close_owned_descriptors(self, token: &mut CleanLockToken) {
        match self {
            Response::Fd(description) => {
                let _ = (crate::context::file::FileDescriptor { description }).close(token);
            }
            Response::MultipleFds(Some(descriptions)) => close_descriptions(descriptions, token),
            Response::Regular(..) | Response::MultipleFds(None) => {}
        }
    }
}

const ONE: NonZeroUsize = match NonZeroUsize::new(1) {
    Some(one) => one,
    None => unreachable!(),
};

enum ParsedCqe {
    TriggerFevent {
        number: usize,
        flags: EventFlags,
    },
    RegularResponse {
        tag: u32,
        res: Result<usize>,
        extra0: u8,
    },
    ResponseWithFd {
        tag: u32,
        fd: usize,
    },
    ResponseWithMultipleFds {
        tag: u32,
        num_fds: usize,
    },
    ObtainFd {
        tag: u32,
        flags: FobtainFdFlags,
        dst_fd_or_ptr: usize,
    },
    ProvideMmap {
        tag: u32,
        offset: u64,
        base_addr: VirtualAddress,
        page_count: usize,
    },
    RespondAndNotifyOnDetach {
        tag: u32,
        res: Result<usize>,
        extra0: u8,
    },
}
impl ParsedCqe {
    fn parse_cqe(cqe: &Cqe) -> Result<Self> {
        Ok(
            match CqeOpcode::try_from_raw(cqe.flags & 0b111).ok_or(Error::new(EINVAL))? {
                CqeOpcode::RespondRegular => Self::RegularResponse {
                    tag: cqe.tag,
                    res: Error::demux(cqe.result as usize),
                    extra0: cqe.extra_raw[0],
                },
                CqeOpcode::RespondAndNotifyOnDetach => Self::RespondAndNotifyOnDetach {
                    tag: cqe.tag,
                    res: Error::demux(cqe.result as usize),
                    extra0: cqe.extra_raw[0],
                },
                CqeOpcode::RespondWithFd => Self::ResponseWithFd {
                    tag: cqe.tag,
                    fd: cqe.result as usize,
                },
                CqeOpcode::RespondWithMultipleFds => Self::ResponseWithMultipleFds {
                    tag: cqe.tag,
                    num_fds: cqe.result as usize,
                },
                CqeOpcode::SendFevent => Self::TriggerFevent {
                    number: cqe.result as usize,
                    flags: EventFlags::from_bits(cqe.tag as usize).ok_or(Error::new(EINVAL))?,
                },
                CqeOpcode::ObtainFd => Self::ObtainFd {
                    tag: cqe.tag,
                    flags: FobtainFdFlags::from_bits(cqe.extra() as usize)
                        .ok_or(Error::new(EINVAL))?,
                    dst_fd_or_ptr: cqe.result as usize,
                },
            },
        )
    }
}

// Controls whether `UserScheme` calls should by default direct-switch to the scheme's context.
// Userspace has been tested to work quite well with this, and it does improve performance in
// macro-benchmarks (often ~5%), likely related to the avoidance of BTreeMap in the scheduler and
// some locking.
//
// The drawback is that it may interfere with the scheduler heuristics, such as the SYS_YIELD
// penalty. For example, if context A only has 10% of its timeslice remaining, and direct-switches
// to context B that happens to already be ready and in another hardware thread's run_queue, then
// context A would be scheduled for a shorter timeslice than necessary (although it would quickly
// re-push itself to the run_queue afterwards and likely be prioritized by EEVDF). On the other
// hand, direct switching doesn't modify scheduler state, and can only interfere with it either by
// locking or "being first" as described above.
//
// TODO: measure 2nd-order impacts such as e.g. cache usage, with perf counters
// TODO: Add kernel statistics measuring the percentage of UserScheme calls where direct switching
// was possible. The same should also be done for direct-switch-back.
const DEF_ALLOW_DIRECT_SWITCH: bool = true;

impl UserInner {
    pub fn new(root_id: SchemeId, scheme_id: SchemeId, context: Weak<ContextLock>) -> UserInner {
        UserInner {
            root_id,
            scheme_id,
            context,
            todo: ManuallyDrop::new(WaitQueue::new()),
            states: Mutex::new(Slab::with_capacity(32)),
            cleanup_done: false,
        }
    }

    fn handler_addr_space(&self, token: &mut CleanLockToken) -> Option<Arc<AddrSpaceWrapper>> {
        self.context.upgrade().and_then(|context| {
            context
                .read(token.token())
                .addr_space()
                .ok()
                .map(Arc::clone)
        })
    }

    fn next_id(&self, token: &mut CleanLockToken) -> Result<u32> {
        let mut states = self.states.lock(token.token());
        let idx = states.insert(State::Placeholder);

        // Avoid leaving an unreachable Placeholder behind if the request ID
        // cannot be represented by the userspace ABI.
        u32::try_from(idx).map_err(|_| {
            let _ = states.remove(idx);
            Error::new(EAGAIN)
        })
    }

    fn call(
        &self,
        ctx: CallerCtx,
        fds: Vec<Arc<LockedFileDescription>>,
        opcode: Opcode,
        args: impl Args,
        caller_responsible: &mut PageSpan,
        token: &mut CleanLockToken,
        allow_direct_switch: bool,
    ) -> Result<Response> {
        let tag = match self.next_id(token) {
            Ok(tag) => tag,
            Err(error) => {
                close_descriptions(fds, token);
                return Err(error);
            }
        };

        self.call_inner(
            fds,
            Sqe {
                opcode: opcode as u8,
                sqe_flags: SqeFlags::empty(),
                tag,
                caller: ctx.pid as u64,
                args: {
                    let mut a = args.args();
                    a[5] = uid_gid_hack_merge([ctx.uid, ctx.gid]);
                    a
                },
                ..Default::default()
            },
            caller_responsible,
            token,
            allow_direct_switch,
        )
    }

    fn call_inner(
        &self,
        fds: Vec<Arc<LockedFileDescription>>,
        sqe: Sqe,
        caller_responsible: &mut PageSpan,
        token: &mut CleanLockToken,
        allow_direct_switch: bool,
    ) -> Result<Response> {
        {
            let current_context = context::current();
            current_context
                .write(token.token())
                .block("UserInner::call");
            {
                let mut states = self.states.lock(token.token());
                states[sqe.tag as usize] = State::Waiting {
                    context: Arc::downgrade(&current_context),
                    fds,
                    canceling: false,

                    // This is the part that the scheme handler will deallocate when responding. It
                    // starts as empty, so the caller can unmap it (optimal for TLB), but is populated
                    // the caller is interrupted by SIGKILL.
                    callee_responsible: PageSpan::empty(),
                };
            }
            self.todo.send(sqe, token);

            event::trigger(self.root_id, self.scheme_id.get(), EVENT_READ, token);
        }

        loop {
            if allow_direct_switch && let Some(handler_context) = self.context.upgrade() {
                // Direct switching can fail if e.g. the target context is blocked or currently
                // scheduled.
                context::switch::direct_switch_to(handler_context, token);
            } else {
                context::switch(token);
            }

            {
                let mut eintr_if_sigkill =
                    |callee_responsible: &mut PageSpan, token: &mut LockToken<L1>| {
                        // If SIGKILL was found without waiting for scheme, EINTR directly. In that
                        // case, data loss doesn't matter.
                        if context::current().read(token.token()).being_sigkilled {
                            // Callee must deallocate memory, rather than the caller. This is less optimal
                            // for TLB, but we don't really have any other choice. The scheme must be able
                            // to access the borrowed memory until it has responded to the request.
                            *callee_responsible =
                                mem::replace(caller_responsible, PageSpan::empty());

                            Err(Error::new(EINTR))
                        } else {
                            Ok(())
                        }
                    };

                let states = self.states.lock(token.token());
                let (mut states, mut token) = states.into_split();
                match states.get_mut(sqe.tag as usize) {
                    // invalid state
                    None => return Err(Error::new(EBADFD)),
                    Some(o) => match mem::replace(o, State::Placeholder) {
                        // signal wakeup while awaiting cancelation
                        State::Waiting {
                            canceling: true,
                            mut callee_responsible,
                            context,
                            fds,
                        } => {
                            let maybe_eintr =
                                eintr_if_sigkill(&mut callee_responsible, &mut token.token());
                            *o = State::Waiting {
                                canceling: true,
                                callee_responsible,
                                context,
                                fds,
                            };

                            maybe_eintr?;

                            context::current()
                                .write(token.token())
                                .block("UserInner::call (woken up after cancelation request)");

                            // We do not want to drop the lock before blocking
                            // as if we get preempted in between we might miss a
                            // wakeup.
                            drop(states);
                        }
                        // spurious wakeup
                        State::Waiting {
                            canceling: false,
                            fds,
                            context,
                            mut callee_responsible,
                        } => {
                            let maybe_eintr = eintr_if_sigkill(&mut callee_responsible, &mut token);
                            let current_context = context::current();

                            *o = State::Waiting {
                                // Currently we treat all spurious wakeups to have the same behavior
                                // as signals (i.e., we send a cancellation request). It is not something
                                // that should happen, but it certainly can happen, for example if a context
                                // is awoken through its thread handle without setting any sig bits, or if the
                                // caller clears its own sig bits. If it actually is a signal, then it is the
                                // intended behavior.
                                canceling: true,
                                fds,
                                context,
                                callee_responsible,
                            };

                            maybe_eintr?;

                            // We do not want to preempt between sending the
                            // cancellation and blocking again where we might
                            // miss a wakeup.
                            let mut preempt = PreemptGuardL1::new(&current_context, &mut token);
                            let token = preempt.token();

                            self.todo.send_locked(
                                Sqe {
                                    opcode: Opcode::Cancel as u8,
                                    sqe_flags: SqeFlags::ONEWAY,
                                    tag: sqe.tag,
                                    ..Default::default()
                                },
                                token.token(),
                            );
                            event::trigger_locked(
                                self.root_id,
                                self.scheme_id.get(),
                                EVENT_READ,
                                token.token(),
                            );

                            // 1. If cancellation was requested and arrived
                            // before the scheme processed the request, an
                            // acknowledgement will be sent back after the
                            // cancellation is processed and we will be woken up
                            // again. State will be State::Responded then.
                            //
                            // 2. If cancellation was requested but the scheme
                            // already processed the request, we will receive
                            // the actual response next and woken up again.
                            // State will be State::Responded then.
                            context::current()
                                .write(token.token())
                                .block("UserInner::call (spurious wakeup)");
                            drop(states);
                        }

                        // The responder owns the unmap phase. A spurious
                        // wakeup must re-block without sending cancellation or
                        // transferring callee-owned memory back to the caller.
                        State::Responding {
                            context,
                            fds,
                            callee_responsible,
                            canceling,
                        } => {
                            *o = State::Responding {
                                context,
                                fds,
                                callee_responsible,
                                canceling,
                            };
                            context::current()
                                .write(token.token())
                                .block("UserInner::call (awaiting callee-side unmap)");
                            drop(states);
                        }

                        // invalid state
                        old_state @ (State::Placeholder | State::Fmap(_)) => {
                            *o = old_state;
                            return Err(Error::new(EBADFD));
                        }

                        State::Responded(response) => {
                            states.remove(sqe.tag as usize);
                            return Ok(response);
                        }
                    },
                }
            }
        }
    }

    /// Map a readable structure to the scheme's userspace and return the
    /// pointer
    #[must_use = "copying back to head/tail buffers can fail"]
    fn capture_user<const READ: bool, const WRITE: bool>(
        &self,
        buf: UserSlice<READ, WRITE>,
        token: &mut CleanLockToken,
    ) -> Result<CaptureGuard<READ, WRITE>> {
        UserInner::capture_inner(&self.context, buf, token)
    }
    fn copy_and_capture_tail(
        &self,
        buf: &[u8],
        token: &mut CleanLockToken,
    ) -> Result<CaptureGuard<false, false>> {
        let dst_addr_space = {
            Arc::clone(
                self.context
                    .upgrade()
                    .ok_or(Error::new(ENODEV))?
                    .read(token.token())
                    .addr_space()?,
            )
        };

        let mut tail = BorrowedHtBuf::tail_locked(token.downgrade())?;
        let tail_frame = tail.frame();
        if buf.len() > tail.buf().len() {
            return Err(Error::new(EINVAL));
        }
        tail.buf_mut()[..buf.len()].copy_from_slice(buf);

        let is_pinned = true;
        let dst_page = {
            let mut lock_token = token.token();

            dst_addr_space
                .acquire_write(lock_token.downgrade())
                .mmap_anywhere(
                    &dst_addr_space,
                    ONE,
                    PROT_READ,
                    |dst_page, flags, mapper, flusher| {
                        Grant::allocated_shared_one_page(
                            tail_frame, dst_page, flags, mapper, flusher, is_pinned,
                        )
                    },
                )?
        };

        let base = dst_page.start_address().data();
        let len = buf.len();

        Ok(CaptureGuard {
            base,
            len,
            destroyed: false,
            head: CopyInfo {
                src: Some(tail),
                dst: None,
            },
            tail: CopyInfo {
                src: None,
                dst: None,
            },
            span: {
                let (first_page, page_count, _offset) = page_range_containing(base, len);
                PageSpan::new(first_page, page_count)
            },
            addrsp: Some(dst_addr_space),
        })
    }

    // TODO: Use an address space Arc over a context Arc. While contexts which share address spaces
    // still can access borrowed scheme pages, it would both be cleaner and would handle the case
    // where the initial context is closed.
    /// Capture a buffer owned by userspace, mapping it contiguously onto scheme memory.
    // TODO: Hypothetical accept_head_leak, accept_tail_leak options might be useful for
    // libc-controlled buffer pools.
    fn capture_inner<const READ: bool, const WRITE: bool>(
        context_weak: &Weak<ContextLock>,
        user_buf: UserSlice<READ, WRITE>,
        token: &mut CleanLockToken,
    ) -> Result<CaptureGuard<READ, WRITE>> {
        let mut map_flags = MapFlags::empty();
        map_flags.set(MapFlags::PROT_READ, READ);
        map_flags.set(MapFlags::PROT_WRITE, WRITE);

        if user_buf.is_empty() {
            // NOTE: Rather than returning NULL, we return a dummy dangling address, which
            // happens to be non-canonical on x86. This relieves scheme handlers from having to
            // check the length before e.g. creating nonnull Rust references (when an empty length
            // still requires a nonnull but possibly dangling pointer, and this has in practice
            // made nulld erroneously confuse an empty Some("") with None (invalid UTF-8), due to
            // enum layout optimization, as the pointer was null and not dangling). A good choice
            // is thus to simply set the most-significant bit to be compatible with all alignments.
            return Ok(CaptureGuard {
                destroyed: false,
                base: DANGLING,
                len: 0,
                head: CopyInfo {
                    src: None,
                    dst: None,
                },
                tail: CopyInfo {
                    src: None,
                    dst: None,
                },
                span: PageSpan::empty(),
                addrsp: None,
            });
        }

        let cur_space_lock = AddrSpace::current()?;
        let dst_space_lock = {
            match context_weak.upgrade() {
                Some(ctx) => {
                    if context::is_current(&ctx) {
                        // Will bail below this code
                        Arc::clone(&cur_space_lock)
                    } else {
                        Arc::clone(ctx.read(token.token()).addr_space()?)
                    }
                }
                None => return Err(Error::new(ESRCH)),
            }
        };

        if Arc::ptr_eq(&dst_space_lock, &cur_space_lock) {
            // Same address space, no need to remap anything!
            return Ok(CaptureGuard {
                destroyed: false,
                base: user_buf.addr(),
                len: user_buf.len(),
                head: CopyInfo {
                    src: None,
                    dst: None,
                },
                tail: CopyInfo {
                    src: None,
                    dst: None,
                },
                span: PageSpan::empty(),
                addrsp: Some(dst_space_lock),
            });
        }

        let (src_page, page_count, offset) = page_range_containing(user_buf.addr(), user_buf.len());

        let align_offset = if offset == 0 { 0 } else { PAGE_SIZE - offset };
        let (head_part_of_buf, middle_tail_part_of_buf) = user_buf
            .split_at(core::cmp::min(align_offset, user_buf.len()))
            .expect("split must succeed");

        let middle_page_count = middle_tail_part_of_buf.len() / PAGE_SIZE;
        let tail_size = middle_tail_part_of_buf.len() % PAGE_SIZE;

        let (_middle_part_of_buf, tail_part_of_buf) = middle_tail_part_of_buf
            .split_at(middle_page_count * PAGE_SIZE)
            .expect("split must succeed");

        let head_len = core::cmp::min(PAGE_SIZE - offset, user_buf.len());

        let head_buf_opt = if !head_part_of_buf.is_empty() {
            // FIXME: Signal context can probably recursively use head/tail.
            let mut array = BorrowedHtBuf::head_locked(token.downgrade())?;
            if READ {
                array.buf_mut()[..offset].fill(0_u8);
                array.buf_mut()[offset + head_len..].fill(0_u8);
                let slice = &mut array.buf_mut()[offset..][..head_len];

                head_part_of_buf
                    .reinterpret_unchecked::<true, false>()
                    .copy_to_slice(slice)?;
            } else {
                array.buf_mut().fill(0_u8);
            }
            Some(array)
        } else {
            None
        };

        let tail_buf_opt = if !tail_part_of_buf.is_empty() {
            // FIXME: Signal context can probably recursively use head/tail.
            let mut array = BorrowedHtBuf::tail_locked(token.downgrade())?;

            if READ {
                let (to_copy, to_zero) = array.buf_mut().split_at_mut(tail_size);
                to_zero.fill(0_u8);

                // FIXME: remove reinterpret_unchecked
                tail_part_of_buf
                    .reinterpret_unchecked::<true, false>()
                    .copy_to_slice(to_copy)?;
            } else {
                array.buf_mut().fill(0_u8);
            }
            Some(array)
        } else {
            None
        };

        let (mut dst_space_guard, mut cur_space_guard_opt) = if middle_page_count > 0 {
            let (dst, cur) = dst_space_lock.acquire_two_write(&cur_space_lock, token.downgrade());
            (dst, Some(cur))
        } else {
            (dst_space_lock.acquire_write(token.downgrade()), None)
        };
        let dst_space = dst_space_guard.deref_mut();

        let free_span = dst_space
            .grants
            .find_free(dst_space.mmap_min, page_count)
            .ok_or(Error::new(ENOMEM))?;

        let head = if let Some(array) = head_buf_opt {
            let frame = array.frame();
            dst_space.mmap(
                &dst_space_lock,
                Some(free_span.base),
                ONE,
                map_flags | MAP_FIXED_NOREPLACE,
                None,
                move |dst_page, page_flags, mapper, flusher| {
                    let is_pinned = true;
                    Grant::allocated_shared_one_page(
                        frame, dst_page, page_flags, mapper, flusher, is_pinned,
                    )
                },
            )?;

            CopyInfo {
                src: Some(array),
                dst: WRITE.then_some(head_part_of_buf.reinterpret_unchecked()),
            }
        } else {
            CopyInfo {
                src: None,
                dst: None,
            }
        };
        let (first_middle_dst_page, first_middle_src_page) = if !head_part_of_buf.is_empty() {
            (free_span.base.next(), src_page.next())
        } else {
            (free_span.base, src_page)
        };

        if let Some(middle_page_count) = NonZeroUsize::new(middle_page_count) {
            dst_space.mmap(
                &dst_space_lock,
                Some(first_middle_dst_page),
                middle_page_count,
                map_flags | MAP_FIXED_NOREPLACE,
                None,
                |dst_page, _, mapper, flusher| {
                    let eager = true;

                    // It doesn't make sense to allow a context, that has borrowed non-RAM physical
                    // memory, to DIRECTLY do scheme calls onto that memory.
                    //
                    // (TODO: Maybe there are some niche use cases for that, possibly PCI transfer
                    // BARs, but it doesn't make sense yet.)
                    let allow_phys = false;

                    // Deny any attempts by the scheme, to unmap these temporary pages. The only way to
                    // unmap them is to respond to the scheme socket.
                    let is_pinned_userscheme_borrow = true;

                    Grant::borrow(
                        Arc::clone(&cur_space_lock),
                        cur_space_guard_opt.as_deref_mut().unwrap(),
                        first_middle_src_page,
                        dst_page,
                        middle_page_count.get(),
                        map_flags,
                        mapper,
                        flusher,
                        eager,
                        allow_phys,
                        is_pinned_userscheme_borrow,
                    )
                },
            )?;
        }

        let tail = if let Some(array) = tail_buf_opt {
            let tail_dst_page = first_middle_dst_page.next_by(middle_page_count);
            let frame = array.frame();

            dst_space.mmap(
                &dst_space_lock,
                Some(tail_dst_page),
                ONE,
                map_flags | MAP_FIXED_NOREPLACE,
                None,
                move |dst_page, page_flags, mapper, flusher| {
                    let is_pinned = true;
                    Grant::allocated_shared_one_page(
                        frame, dst_page, page_flags, mapper, flusher, is_pinned,
                    )
                },
            )?;

            CopyInfo {
                src: Some(array),
                dst: WRITE.then_some(tail_part_of_buf.reinterpret_unchecked()),
            }
        } else {
            CopyInfo {
                src: None,
                dst: None,
            }
        };

        drop(cur_space_guard_opt);
        drop(dst_space_guard);

        let base = free_span.base.start_address().data() + offset;
        Ok(CaptureGuard {
            destroyed: false,
            base,
            len: user_buf.len(),
            head,
            tail,
            span: {
                let (first_page, page_count, _offset) = page_range_containing(base, user_buf.len());
                PageSpan::new(first_page, page_count)
            },
            addrsp: Some(dst_space_lock),
        })
    }

    pub fn read(&self, buf: UserSliceWo, flags: u32, token: &mut CleanLockToken) -> Result<usize> {
        // If O_NONBLOCK is used, do not block
        let nonblock = flags & O_NONBLOCK as u32 != 0;

        match self
            .todo
            .receive_into_user(buf, !nonblock, "UserInner::read (v2)", token)
        {
            // If we received requests, return them to the scheme handler
            Ok(byte_count) => Ok(byte_count),
            // If there were no requests and O_NONBLOCK was used (EAGAIN), or some other error
            // occurred, return that.
            Err(error) => Err(error),
        }
    }

    pub fn write(&self, buf: UserSliceRo, token: &mut CleanLockToken) -> Result<usize> {
        let mut bytes_read = 0;
        for chunk in buf.in_exact_chunks(size_of::<Cqe>()) {
            match ParsedCqe::parse_cqe(&unsafe { chunk.read_exact::<Cqe>()? })
                .and_then(|p| self.handle_parsed(&p, token))
            {
                Ok(()) => bytes_read += size_of::<Cqe>(),
                Err(_) if bytes_read > 0 => break,
                Err(error) => return Err(error),
            }
        }
        Ok(bytes_read)
    }
    pub fn request_fmap(
        &self,
        id: usize,
        _offset: u64,
        required_page_count: usize,
        flags: MapFlags,
        token: &mut CleanLockToken,
    ) -> Result<()> {
        info!("REQUEST FMAP");

        let tag = self.next_id(token)?;
        {
            let mut states = self.states.lock(token.token());
            states[tag as usize] = State::Fmap(Arc::downgrade(&context::current()));
        }

        self.todo.send(
            Sqe {
                opcode: Opcode::RequestMmap as u8,
                sqe_flags: SqeFlags::empty(),
                tag,
                args: {
                    let mut args =
                        [id as u64, flags.bits() as u64, required_page_count as u64].args();
                    args[5] = uid_gid_hack_merge(current_uid_gid(token));
                    args
                },
                caller: { context::current().read(token.token()).pid as u64 },
                ..Default::default()
            },
            token,
        );
        event::trigger(self.root_id, self.scheme_id.get(), EVENT_READ, token);

        Ok(())
    }
    fn handle_parsed(&self, cqe: &ParsedCqe, token: &mut CleanLockToken) -> Result<()> {
        match *cqe {
            ParsedCqe::RegularResponse { tag, res, extra0 } => {
                self.respond(tag, Response::Regular(res, extra0, false), token)?
            }
            ParsedCqe::RespondAndNotifyOnDetach { tag, res, extra0 } => {
                self.respond(tag, Response::Regular(res, extra0, true), token)?
            }
            ParsedCqe::ResponseWithFd { tag, fd } => self.respond(
                tag,
                Response::Fd({
                    {
                        let current_lock = context::current();
                        let mut current = current_lock.read(token.token());
                        let (context, mut token) = current.token_split();
                        context.remove_file(FileHandle::from(fd), &mut token)
                    }
                    .ok_or(Error::new(EINVAL))?
                    .description
                }),
                token,
            )?,
            ParsedCqe::ResponseWithMultipleFds { tag, num_fds: _ } => {
                self.respond(tag, Response::MultipleFds(None), token)?;
            }
            ParsedCqe::ObtainFd {
                tag,
                flags: _,
                dst_fd_or_ptr,
            } => {
                let description = {
                    match self
                        .states
                        .lock(token.token())
                        .get_mut(tag as usize)
                        .ok_or(Error::new(EINVAL))?
                    {
                        &mut State::Waiting { ref mut fds, .. } => {
                            if fds.is_empty() {
                                return Err(Error::new(ENOENT));
                            }
                            fds.remove(0)
                        }
                        _ => return Err(Error::new(ENOENT)),
                    }
                };

                let insertion = {
                    let current_lock = context::current();
                    let mut current = current_lock.read(token.token());
                    let (context, mut lock_token) = current.token_split();
                    context.insert_file_checked(
                        FileHandle::from(dst_fd_or_ptr),
                        FileDescriptor { description },
                        &mut lock_token,
                    )
                };
                match insertion {
                    Ok((_, old_file)) => {
                        if let Some(old_file) = old_file {
                            let _ = old_file.close(token);
                        }
                    }
                    Err(file) => {
                        let _ = file.close(token);
                        return Err(Error::new(EMFILE));
                    }
                }
            }
            ParsedCqe::ProvideMmap {
                tag,
                offset,
                base_addr,
                page_count,
            } => {
                info!(
                    "PROVIDE_MAP {:x} {:x} {:?} {:x}",
                    tag, offset, base_addr, page_count
                );

                if offset % PAGE_SIZE as u64 != 0 {
                    return Err(Error::new(EINVAL));
                }

                if base_addr.data() % PAGE_SIZE != 0 {
                    return Err(Error::new(EINVAL));
                }

                if page_count != 1 {
                    return Err(Error::new(EINVAL));
                }

                let context = {
                    let mut states = self.states.lock(token.token());
                    match states.get_mut(tag as usize) {
                        Some(o) => match mem::replace(o, State::Placeholder) {
                            // invalid state
                            State::Placeholder => {
                                return Err(Error::new(EBADFD));
                            }
                            // invalid kernel to scheme call
                            old_state @ (State::Waiting { .. }
                            | State::Responding { .. }
                            | State::Responded(_)) => {
                                *o = old_state;
                                return Err(Error::new(EINVAL));
                            }
                            State::Fmap(context) => {
                                states.remove(tag as usize);
                                context
                            }
                        },
                        None => return Err(Error::new(EINVAL)),
                    }
                };

                let context_lock = context.upgrade().ok_or(Error::new(ESRCH))?;

                let mut lock_token = token.token();
                let mut wake = (false, None);
                let (frame, _) = AddrSpace::current()?
                    .acquire_read(lock_token.downgrade())
                    .table
                    .utable
                    .translate(base_addr)
                    .ok_or(Error::new(EFAULT))?;

                {
                    let mut context = context_lock.write(token.token());
                    if let Status::HardBlocked {
                        reason: HardBlockedReason::AwaitingMmap { .. },
                    } = context.status
                    {
                        context.status = Status::Runnable;
                        wake = (true, context.cpu_id);
                    }
                    context.fmap_ret = Some(Frame::containing(frame));
                }
                if wake.0 {
                    wakeup_context(&context_lock, wake.1, &mut token.downgrade());
                }
            }
            ParsedCqe::TriggerFevent { number, flags } => {
                event::trigger(self.scheme_id, number, flags, token)
            }
        }
        Ok(())
    }
    fn respond(&self, tag: u32, response: Response, token: &mut CleanLockToken) -> Result<()> {
        self.respond_with_unmap(tag, response, token, |span, token| {
            match self.handler_addr_space(token) {
                Some(addr_space) => addr_space.munmap(span, true, token),
                None => Err(Error::new(ESRCH)),
            }
        })
    }

    /// Runs a UserScheme response with an injectable callee-unmap operation.
    ///
    /// Production callers use `respond`, which supplies the real address-space
    /// unmap. Keeping the operation injectable lets host tests control the
    /// commit window and deterministically exercise failure/retry behavior.
    fn respond_with_unmap(
        &self,
        tag: u32,
        mut response: Response,
        token: &mut CleanLockToken,
        unmap: impl FnOnce(PageSpan, &mut CleanLockToken) -> Result<UnmapVec>,
    ) -> Result<()> {
        // Upgrade before beginning the unmap phase, matching the previous
        // liveness contract: a live caller remains strongly owned until the
        // response is either published or rejected.
        let (callee_responsible, waiting_context) = {
            let mut states_lock = self.states.lock(token.token());
            match states_lock.get_mut(tag as usize) {
                Some(o) => match mem::replace(o, State::Placeholder) {
                    State::Placeholder => {
                        drop(states_lock);
                        response.close_owned_descriptors(token);
                        return Err(Error::new(EBADFD));
                    }
                    old_state @ (State::Responded(_)
                    | State::Responding { .. }
                    | State::Fmap(_)) => {
                        *o = old_state;
                        drop(states_lock);
                        response.close_owned_descriptors(token);
                        return Err(Error::new(EINVAL));
                    }
                    State::Waiting {
                        context,
                        fds,
                        canceling,
                        callee_responsible,
                    } => {
                        // Convert ECANCELED to EINTR if a request was being canceled (currently always
                        // due to signals).
                        if let Response::Regular(ref mut res, _, _) = response
                            && canceling
                            && *res == Err(Error::new(ECANCELED))
                        {
                            *res = Err(Error::new(EINTR));
                        }

                        // EINTR is only valid after cancellation has been requested.
                        if let Response::Regular(ref mut res, _, _) = response
                            && !canceling
                            && *res == Err(Error::new(EINTR))
                        {
                            *res = Err(Error::new(EIO));
                        }

                        let unmap_span = callee_responsible;
                        let waiting_context = context.upgrade();
                        *o = State::Responding {
                            context,
                            fds,
                            callee_responsible,
                            canceling,
                        };
                        (unmap_span, waiting_context)
                    }
                },
                None => {
                    drop(states_lock);
                    response.close_owned_descriptors(token);
                    return Err(Error::new(EBADFD));
                }
            }
        };

        // Do not publish Responded or wake the caller until the handler-owned
        // mappings have been successfully removed. The Responding state keeps
        // the request claimed while the state-table lock is released.
        if !callee_responsible.is_empty() {
            let unmap_result = unmap(callee_responsible, token);

            match unmap_result {
                Ok(unmapped) => handle_notify_files(unmapped, token),
                Err(error) => {
                    // A failed transactional munmap must leave the request
                    // retryable. Its original descriptors and PageSpan remain
                    // owned by Waiting; descriptors from the rejected response
                    // are closed below.
                    let restored = {
                        let mut states = self.states.lock(token.token());
                        match states.get_mut(tag as usize) {
                            Some(o) => match mem::replace(o, State::Placeholder) {
                                State::Responding {
                                    context,
                                    fds,
                                    callee_responsible,
                                    canceling,
                                } => {
                                    *o = State::Waiting {
                                        context,
                                        fds,
                                        callee_responsible,
                                        canceling,
                                    };
                                    true
                                }
                                old_state => {
                                    *o = old_state;
                                    false
                                }
                            },
                            None => false,
                        }
                    };

                    if !restored {
                        debug!(
                            "UserScheme response lost its Responding state after munmap failure"
                        );
                    }
                    response.close_owned_descriptors(token);
                    return Err(error);
                }
            }
        }

        let mut to_close = Vec::new();
        let mut orphaned_response = None;
        {
            let mut states_lock = self.states.lock(token.token());
            let (states, mut lock_token) = states_lock.token_split();

            match states.get_mut(tag as usize) {
                Some(o) => match mem::replace(o, State::Placeholder) {
                    State::Responding { fds, .. } => match waiting_context {
                        Some(context) => {
                            if let Response::MultipleFds(ref mut response_fds) = response {
                                *response_fds = Some(fds);
                            } else {
                                to_close = fds;
                            }

                            *o = State::Responded(response);
                            // Publication and wakeup are serialized by the
                            // state lock, after successful unmap completion.
                            unblock_context(&context, &mut lock_token.token().downgrade());
                        }
                        None => {
                            states.remove(tag as usize);
                            to_close = fds;
                            orphaned_response = Some(response);
                        }
                    },
                    old_state => {
                        *o = old_state;
                        drop(states_lock);
                        response.close_owned_descriptors(token);
                        return Err(Error::new(EIO));
                    }
                },
                None => {
                    drop(states_lock);
                    response.close_owned_descriptors(token);
                    return Err(Error::new(EBADFD));
                }
            }
        }

        if let Some(response) = orphaned_response {
            response.close_owned_descriptors(token);
        }
        close_descriptions(to_close, token);
        Ok(())
    }

    pub fn fevent(&self, flags: EventFlags, token: &mut CleanLockToken) -> Result<EventFlags> {
        // TODO: Should the root scheme also suppress events if `flags` does not contain
        // `EVENT_READ`?
        Ok(if self.todo.is_currently_empty(token) {
            EventFlags::empty()
        } else {
            EventFlags::EVENT_READ.intersection(flags)
        })
    }

    fn fmap_inner(
        &self,
        dst_addr_space: Arc<AddrSpaceWrapper>,
        file: usize,
        map: &Map,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let unaligned_size = map.size;

        if unaligned_size == 0 {
            return Err(Error::new(EINVAL));
        }

        let page_count = unaligned_size.div_ceil(PAGE_SIZE);

        if !map.address.is_multiple_of(PAGE_SIZE) {
            return Err(Error::new(EINVAL));
        };

        let fixed = map.flags.contains(MapFlags::MAP_FIXED)
            || map.flags.contains(MapFlags::MAP_FIXED_NOREPLACE);
        let dst_base = (map.address != 0 || fixed)
            .then_some(Page::containing_address(VirtualAddress::new(map.address)));

        if !map.offset.is_multiple_of(PAGE_SIZE) {
            return Err(Error::new(EINVAL));
        }

        let src_address_space = {
            Arc::clone(
                self.context
                    .upgrade()
                    .ok_or(Error::new(ENODEV))?
                    .read(token.token())
                    .addr_space()?,
            )
        };
        if Arc::ptr_eq(&src_address_space, &dst_addr_space) {
            return Err(Error::new(EBUSY));
        }

        let (ctx, desc) = {
            let current_lock = context::current();
            let mut current = current_lock.read(token.token());
            let (context, mut token) = current.token_split();
            let mut files = context.files.read(token.token());
            let (files, mut token) = files.token_split();
            let desc = files.find_by_scheme(self.scheme_id, file, &mut token)?;
            (context.caller_ctx(), desc.description)
        };

        let response = self.call(
            ctx,
            Vec::new(),
            Opcode::MmapPrep,
            [
                file as u64,
                unaligned_size as u64,
                map.flags.bits() as u64,
                map.offset as u64,
            ],
            &mut PageSpan::empty(),
            token,
            DEF_ALLOW_DIRECT_SWITCH,
        )?;

        // TODO: I've previously tested that this works, but because the scheme trait all of
        // Redox's schemes currently rely on doesn't allow one-way messages, there's no current
        // code using it.

        //let mapping_is_lazy = map.flags.contains(MapFlags::MAP_LAZY);
        let mapping_is_lazy = false;

        let base_page_opt = (!mapping_is_lazy).then_some(response.into_regular()?);

        let file_ref = GrantFileRef {
            description: desc,
            base_offset: map.offset,
        };

        let (mut dst_guard, src) = match base_page_opt {
            Some(base_addr) => {
                if base_addr % PAGE_SIZE != 0 {
                    return Err(Error::new(EINVAL));
                }
                let src_base = Page::containing_address(VirtualAddress::new(base_addr));

                src_address_space.prefault_read(PageSpan::new(src_base, page_count), token)?;

                let (dst_guard, src_guard) =
                    dst_addr_space.acquire_two_write(&src_address_space, token.downgrade());
                let src = BorrowedFmapSource {
                    src_base,
                    addr_space_lock: &src_address_space,
                    addr_space_guard: src_guard,
                    mode: if map.flags.contains(MapFlags::MAP_SHARED) {
                        MmapMode::Shared
                    } else {
                        MmapMode::Cow
                    },
                };
                (dst_guard, Some(src))
            }
            None => (dst_addr_space.acquire_write(token.downgrade()), None),
        };

        let page_count_nz = NonZeroUsize::new(page_count).expect("already validated map.size != 0");
        let mut notify_files = UnmapVec::new();
        let dst_base = dst_guard.mmap(
            &dst_addr_space,
            dst_base,
            page_count_nz,
            map.flags,
            Some(&mut notify_files),
            |dst_base, flags, mapper, flusher| {
                Grant::borrow_fmap(
                    PageSpan::new(dst_base, page_count),
                    flags,
                    file_ref,
                    src,
                    &dst_addr_space,
                    mapper,
                    flusher,
                )
            },
        )?;
        drop(dst_guard);

        handle_notify_files(notify_files, token);

        Ok(dst_base.start_address().data())
    }

    pub fn call_fdwrite(
        &self,
        descs: Vec<Arc<LockedFileDescription>>,
        flags: CallFlags,
        metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        if metadata.is_empty() {
            close_descriptions(descs, token);
            return Err(Error::new(EINVAL));
        }
        let verb = match parse_scheme_socket_call(metadata[0], usize::MAX as u64) {
            Ok(verb) => verb,
            Err(error) => {
                close_descriptions(descs, token);
                return Err(error);
            }
        };

        match verb {
            SchemeSocketCall::MoveFd => {
                if metadata.len() != 2 {
                    close_descriptions(descs, token);
                    return Err(Error::new(EINVAL));
                }
                let request_id = match metadata_to_usize(metadata[1], usize::MAX as u64) {
                    Ok(request_id) => request_id,
                    Err(error) => {
                        close_descriptions(descs, token);
                        return Err(error);
                    }
                };
                let mut movefd_flags = FmoveFdFlags::empty();
                if flags.contains(CallFlags::FD_EXCLUSIVE) {
                    movefd_flags |= FmoveFdFlags::EXCLUSIVE;
                }
                if flags.contains(CallFlags::FD_CLONE) {
                    movefd_flags |= FmoveFdFlags::CLONE;
                }
                self.handle_movefd(descs, request_id, movefd_flags, token)
            }
            _ => {
                close_descriptions(descs, token);
                Err(Error::new(EINVAL))
            }
        }
    }

    fn handle_movefd(
        &self,
        descs: Vec<Arc<LockedFileDescription>>,
        request_id: usize,
        _flags: FmoveFdFlags,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let num_fds = descs.len();
        let mut descs = descs;
        let result = {
            let mut states = self.states.lock(token.token());
            match states.get_mut(request_id) {
                Some(State::Waiting { fds, .. }) => {
                    // MoveFd replaces the pending request's descriptor set.
                    // Close the displaced set after releasing the state lock.
                    Ok(mem::replace(fds, mem::take(&mut descs)))
                }
                Some(_) => Err(Error::new(ENOENT)),
                None => Err(Error::new(EINVAL)),
            }
        };

        // On rejection descs still contains the incoming batch; on success it
        // is empty because ownership moved into State::Waiting.
        close_descriptions(descs, token);

        match result {
            Ok(replaced) => {
                close_descriptions(replaced, token);
                Ok(num_fds)
            }
            Err(error) => Err(error),
        }
    }

    pub fn call_fdread(
        &self,
        payload: UserSliceRw,
        flags: CallFlags,
        metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        if metadata.is_empty() {
            return Err(Error::new(EINVAL));
        }
        debug!(
            "call_fdread: payload: {} metadata: {}",
            payload.len(),
            metadata.len()
        );

        let verb = parse_scheme_socket_call(metadata[0], usize::MAX as u64)?;

        match verb {
            SchemeSocketCall::ObtainFd => {
                if metadata.len() != 2 {
                    return Err(Error::new(EINVAL));
                }
                let mut obtainfd_flags = FobtainFdFlags::empty();
                if flags.contains(CallFlags::FD_UPPER) {
                    obtainfd_flags |= FobtainFdFlags::UPPER_TBL;
                }
                if flags.contains(CallFlags::FD_EXCLUSIVE) {
                    obtainfd_flags |= FobtainFdFlags::EXCLUSIVE;
                }
                let request_id = metadata_to_usize(metadata[1], usize::MAX as u64)?;
                self.handle_obtainfd(payload, request_id, obtainfd_flags, token)
            }
            _ => Err(Error::new(EINVAL)),
        }
    }

    fn handle_obtainfd(
        &self,
        payload: UserSliceRw,
        request_id: usize,
        flags: FobtainFdFlags,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let descriptions = match self
            .states
            .lock(token.token())
            .get_mut(request_id)
            .ok_or(Error::new(EINVAL))?
        {
            &mut State::Waiting { ref mut fds, .. } => mem::take(fds),
            _ => return Err(Error::new(ENOENT)),
        };

        let descriptions = if flags.contains(FobtainFdFlags::EXCLUSIVE) {
            accept_exclusive_fd_batch(descriptions, token)?
        } else {
            descriptions
        };

        let num_fds = bulk_insert_fds(descriptions, payload, token)?;
        Ok(num_fds)
    }

    pub fn into_drop(mut self, token: &mut CleanLockToken) {
        self.inner_drop(token);
    }

    // Shared by explicit scheme teardown and the final Arc drop. This must be
    // idempotent because SchemeList can unwrap the Arc immediately, or an
    // in-flight caller can become the final owner after SchemeList::remove.
    fn inner_drop(&mut self, token: &mut CleanLockToken) {
        if self.cleanup_done {
            return;
        }
        self.cleanup_done = true;

        // The exclusive &mut self lets us take both resources without
        // acquiring another lock level.
        let todo = unsafe { ManuallyDrop::take(&mut self.todo) };
        let states = mem::replace(&mut self.states, Mutex::new(Slab::new())).into_inner();
        Self::cleanup_parts(self.context.clone(), todo, states, token);
    }

    fn cleanup_parts(
        context: Weak<ContextLock>,
        todo: WaitQueue<Sqe>,
        mut states: Slab<State>,
        token: &mut CleanLockToken,
    ) {
        // Keep the handler address space alive while releasing callee-owned
        // spans. Its grant registry remains the owner if munmap rejects one.
        let handler_addr_space = context.upgrade().and_then(|context| {
            context
                .read(token.token())
                .addr_space()
                .ok()
                .map(Arc::clone)
        });

        // WaitCondition must be explicitly consumed with this token instead
        // of running its fallback Drop implementation.
        todo.condition.into_drop(token);

        while let Some(index) = states.iter().next().map(|(index, _)| index) {
            match states.remove(index) {
                State::Waiting {
                    fds,
                    callee_responsible,
                    ..
                }
                | State::Responding {
                    fds,
                    callee_responsible,
                    ..
                } => {
                    close_descriptions(fds, token);

                    if !callee_responsible.is_empty() {
                        // PageSpan is only a Copy range descriptor; grants are
                        // owned by AddrSpaceWrapper. munmap_inner preflights
                        // the entire range before mutation, so an Err leaves
                        // the grants registered. The final address-space owner
                        // reclaims them.
                        match handler_addr_space.as_ref() {
                            Some(addr_space) => {
                                match addr_space.munmap(callee_responsible, true, token) {
                                    Ok(unmapped) => handle_notify_files(unmapped, token),
                                    Err(error) => debug!(
                                        "UserScheme teardown could not unmap callee-owned memory: {:?}",
                                        error
                                    ),
                                }
                            }
                            None => debug!(
                                "UserScheme teardown could not access the handler address space"
                            ),
                        }
                    }
                }
                State::Responded(response) => response.close_owned_descriptors(token),
                State::Fmap(_) | State::Placeholder => {}
            }
        }
    }
}
impl Drop for UserInner {
    fn drop(&mut self) {
        if self.cleanup_done {
            return;
        }

        // Drop has no way to receive the caller's CleanLockToken. Move the
        // owned resources into the lock-free deferred queue instead of
        // manufacturing a second root token while the caller's token exists.
        self.cleanup_done = true;
        let todo = unsafe { ManuallyDrop::take(&mut self.todo) };
        let states = mem::replace(&mut self.states, Mutex::new(Slab::new())).into_inner();
        let context = self.context.clone();

        crate::deferred::defer_current(move |token| {
            UserInner::cleanup_parts(context, todo, states, token);
        });
    }
}

pub struct CaptureGuard<const READ: bool, const WRITE: bool> {
    destroyed: bool,
    base: usize,
    len: usize,
    span: PageSpan,

    head: CopyInfo<READ, WRITE>,
    tail: CopyInfo<READ, WRITE>,
    addrsp: Option<Arc<AddrSpaceWrapper>>,
}
impl<const READ: bool, const WRITE: bool> CaptureGuard<READ, WRITE> {
    fn base(&self) -> usize {
        self.base
    }
    fn len(&self) -> usize {
        self.len
    }
    fn span(&mut self) -> &mut PageSpan {
        &mut self.span
    }
}
struct CopyInfo<const READ: bool, const WRITE: bool> {
    src: Option<BorrowedHtBuf>,

    // TODO
    dst: Option<UserSlice<true, true>>,
}
impl<const READ: bool, const WRITE: bool> CaptureGuard<READ, WRITE> {
    fn release_inner_drop(&mut self, token: &mut CleanLockToken) -> Result<()> {
        let mut res = Ok(());
        let unpin = true;
        if let Some(addrsp) = self.addrsp.take() {
            if !self.span.is_empty() {
                res = addrsp.munmap(self.span, unpin, token).map(|res| {
                    handle_notify_files(res, token);
                });
            }
            if let Some(addrsp) = Arc::into_inner(addrsp) {
                addrsp.into_drop(token);
            }
        }
        if let Some(src) = self.head.src.take() {
            src.into_drop(token);
        }
        if let Some(src) = self.tail.src.take() {
            src.into_drop(token);
        }
        res
    }
    fn release_inner(&mut self, token: &mut CleanLockToken) -> Result<()> {
        if self.destroyed {
            return self.release_inner_drop(token);
        }
        self.destroyed = true;

        if self.base == DANGLING {
            return self.release_inner_drop(token);
        }

        // TODO: Encode src and dst better using const generics.
        if let CopyInfo {
            src: Some(ref src),
            dst: Some(ref mut dst),
        } = self.head
        {
            dst.copy_from_slice(&src.buf()[self.base % PAGE_SIZE..][..dst.len()])?;
        }
        if let CopyInfo {
            src: Some(ref src),
            dst: Some(ref mut dst),
        } = self.tail
        {
            dst.copy_from_slice(&src.buf()[..dst.len()])?;
        }
        self.release_inner_drop(token)
    }
    pub fn release(mut self, token: &mut CleanLockToken) -> Result<()> {
        self.release_inner(token)?;

        // Safe to ignore as we're already dropped all that need drop
        let _ = ManuallyDrop::new(self);
        Ok(())
    }
}
impl<const READ: bool, const WRITE: bool> Drop for CaptureGuard<READ, WRITE> {
    fn drop(&mut self) {
        // The destructor cannot manufacture a second CleanLockToken. Move the
        // capture resources into an owner-context task so copy-back and unmap
        // happen with the original caller address space still current.
        let mut cleanup = ManuallyDrop::new(Self {
            destroyed: self.destroyed,
            base: self.base,
            len: self.len,
            span: self.span,
            head: CopyInfo {
                src: self.head.src.take(),
                dst: self.head.dst,
            },
            tail: CopyInfo {
                src: self.tail.src.take(),
                dst: self.tail.dst,
            },
            addrsp: self.addrsp.take(),
        });

        crate::deferred::defer_current(move |token| {
            // Preserve the normal output-copy path. If a usercopy fails, still
            // release mappings and return the syscall head/tail frames.
            if cleanup.release_inner(token).is_err() {
                let _ = cleanup.release_inner_drop(token);
            }
        });

        #[cfg(feature = "drop_panic")]
        {
            panic!("CaptureGuard dropped");
        }
    }
}
/// base..base+size => page..page+page_count*PAGE_SIZE, offset
fn page_range_containing(base: usize, size: usize) -> (Page, usize, usize) {
    let first_page = Page::containing_address(VirtualAddress::new(base));
    let offset = base - first_page.start_address().data();

    (first_page, (size + offset).div_ceil(PAGE_SIZE), offset)
}

/// `UserInner` has to be wrapped
#[derive(Clone)]
pub struct UserScheme {
    pub(crate) inner: Arc<UserInner>,
}

impl UserScheme {
    pub fn new(inner: Arc<UserInner>) -> UserScheme {
        UserScheme { inner }
    }

    fn call_generic<const READ: bool, const WRITE: bool>(
        &self,
        opcode: Opcode,
        fds: &[usize],
        slice: UserSlice<READ, WRITE>,
        metadata: &[u64],
        mut on_response: impl FnMut(bool, &mut CleanLockToken),
        allow_direct_switch: bool,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let inner = self.inner.clone();

        let mut address = inner.capture_user(slice, token)?;
        let ctx = { context::current().read(token.token()).caller_ctx() };

        let mut sqe_flags = SqeFlags::empty();
        let mut last_arg = 0;
        if fds.len() == 2 {
            sqe_flags |= SqeFlags::MULTIPLE_IDS;
            last_arg = fds[1] as u64;
        } else if fds.len() > 2 || fds.is_empty() {
            return Err(Error::new(EINVAL));
        }

        let mut sqe = Sqe {
            opcode: opcode as u8,
            sqe_flags,
            tag: inner.next_id(token)?,
            caller: ctx.pid as u64,
            args: {
                let mut args = [fds[0] as u64, address.base() as u64, address.len() as u64].args();
                args[5] = last_arg;
                args
            },
            ..Default::default()
        };

        if fds.len() == 2 {
            let dst = &mut sqe.args[3..5];
            let len = dst.len().min(metadata.len());
            dst[..len].copy_from_slice(&metadata[..len]);
        } else {
            let dst = &mut sqe.args[3..];
            let len = dst.len().min(metadata.len());
            dst[..len].copy_from_slice(&metadata[..len]);
        }

        match inner.call_inner(Vec::new(), sqe, address.span(), token, allow_direct_switch) {
            Ok(Response::Regular(res, _, notify_on_detach)) => {
                address.release(token)?;
                on_response(notify_on_detach, token);
                res
            }
            Ok(_) => {
                let _ = address.release(token);
                Err(Error::new(EIO))
            }
            Err(e) => {
                let _ = address.release(token);
                Err(e)
            }
        }
    }
}

impl KernelScheme for UserScheme {
    fn kopenat(
        &self,
        file: usize,
        path: super::StrOrBytes,
        flags: usize,
        fcntl_flags: u32,
        ctx: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<OpenResult> {
        let mut address = self.inner.copy_and_capture_tail(path.as_bytes(), token)?;
        let result = self.inner.call(
            ctx,
            Vec::new(),
            Opcode::OpenAt,
            [file, address.base(), address.len(), flags, fcntl_flags as _],
            address.span(),
            token,
            DEF_ALLOW_DIRECT_SWITCH,
        );

        address.release(token)?;

        match result? {
            Response::Regular(res, fl, _) => Ok({
                let fd = res?;
                OpenResult::SchemeLocal(
                    fd,
                    InternalFlags::from_extra0(fl).ok_or(Error::new(EINVAL))?,
                )
            }),
            Response::Fd(desc) => Ok(OpenResult::External(desc)),
            Response::MultipleFds(_) => Err(Error::new(EIO)),
        }
    }

    fn fsize(&self, file: usize, token: &mut CleanLockToken) -> Result<u64> {
        let ctx = { context::current().read(token.token()).caller_ctx() };
        self.inner
            .call(
                ctx,
                Vec::new(),
                Opcode::Fsize,
                [file],
                &mut PageSpan::empty(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular()
            .map(|o| o as u64)
    }

    fn fchown(&self, file: usize, uid: u32, gid: u32, token: &mut CleanLockToken) -> Result<()> {
        {
            let ctx = context::current();
            let cx = &ctx.read(token.token());
            if cx.euid != 0 && (uid != cx.euid || gid != cx.egid) {
                return Err(Error::new(EPERM));
            }
        }

        let ctx = { context::current().read(token.token()).caller_ctx() };
        self.inner
            .call(
                ctx,
                Vec::new(),
                Opcode::Fchown,
                [file, uid as usize, gid as usize],
                &mut PageSpan::empty(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular()?;
        Ok(())
    }

    fn fcntl(
        &self,
        file: usize,
        cmd: usize,
        arg: usize,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let ctx = { context::current().read(token.token()).caller_ctx() };
        self.inner
            .call(
                ctx,
                Vec::new(),
                Opcode::Fcntl,
                [file, cmd, arg],
                &mut PageSpan::empty(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular()
    }

    fn fevent(
        &self,
        file: usize,
        flags: EventFlags,
        token: &mut CleanLockToken,
    ) -> Result<EventFlags> {
        let ctx = { context::current().read(token.token()).caller_ctx() };
        self.inner
            .call(
                ctx,
                Vec::new(),
                Opcode::Fevent,
                [file, flags.bits()],
                &mut PageSpan::empty(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular()
            .map(EventFlags::from_bits_truncate)
    }

    fn flink(
        &self,
        file: usize,
        path: &str,
        ctx: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<()> {
        let mut address = self.inner.copy_and_capture_tail(path.as_bytes(), token)?;
        match self.inner.call(
            ctx,
            Vec::new(),
            Opcode::Flink,
            [file, address.base(), address.len()],
            address.span(),
            token,
            DEF_ALLOW_DIRECT_SWITCH,
        ) {
            Ok(res) => {
                address.release(token)?;
                res.into_regular()
            }
            Err(err) => {
                let _ = address.release(token);
                Err(err)
            }
        }?;
        Ok(())
    }

    fn frename(
        &self,
        file: usize,
        path: &str,
        ctx: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<()> {
        let mut address = self.inner.copy_and_capture_tail(path.as_bytes(), token)?;
        match self.inner.call(
            ctx,
            Vec::new(),
            Opcode::Frename,
            [file, address.base(), address.len()],
            address.span(),
            token,
            DEF_ALLOW_DIRECT_SWITCH,
        ) {
            Ok(res) => {
                address.release(token)?;
                res.into_regular()
            }
            Err(err) => {
                let _ = address.release(token);
                Err(err)
            }
        }?;
        Ok(())
    }

    fn fsync(&self, file: usize, token: &mut CleanLockToken) -> Result<()> {
        let ctx = { context::current().read(token.token()).caller_ctx() };
        self.inner
            .call(
                ctx,
                Vec::new(),
                Opcode::Fsync,
                [file],
                &mut PageSpan::empty(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular()?;
        Ok(())
    }

    fn close(&self, id: usize, token: &mut CleanLockToken) -> Result<()> {
        self.inner.todo.send(
            Sqe {
                opcode: Opcode::CloseMsg as u8,
                sqe_flags: SqeFlags::empty(),
                args: [id as u64].args(),
                caller: 0, // TODO?
                ..Default::default()
            },
            token,
        );

        event::trigger(
            self.inner.root_id,
            self.inner.scheme_id.get(),
            EVENT_READ | EVENT_HUP,
            token,
        );

        Ok(())
    }

    fn detach(&self, id: usize, token: &mut CleanLockToken) -> Result<()> {
        let ctx = { context::current().read(token.token()).caller_ctx() };
        self.inner.todo.send(
            Sqe {
                opcode: Opcode::Detach as u8,
                sqe_flags: SqeFlags::empty(),
                args: [id as u64].args(),
                caller: ctx.pid as u64,
                ..Default::default()
            },
            token,
        );
        event::trigger(
            self.inner.root_id,
            self.inner.scheme_id.get(),
            EVENT_READ,
            token,
        );
        Ok(())
    }

    fn kdup(
        &self,
        file: usize,
        buf: UserSliceRo,
        ctx: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<OpenResult> {
        let inner = self.inner.clone();
        let mut address = inner.capture_user(buf, token)?;
        let result = inner.call(
            ctx,
            Vec::new(),
            Opcode::Dup,
            [file, address.base(), address.len()],
            address.span(),
            token,
            DEF_ALLOW_DIRECT_SWITCH,
        );

        address.release(token)?;

        match result? {
            Response::Regular(res, fl, _) => Ok({
                let fd = res?;
                OpenResult::SchemeLocal(
                    fd,
                    InternalFlags::from_extra0(fl).ok_or(Error::new(EINVAL))?,
                )
            }),
            Response::Fd(desc) => Ok(OpenResult::External(desc)),
            Response::MultipleFds(_) => Err(Error::new(EIO)),
        }
    }
    fn kfpath(&self, file: usize, buf: UserSliceWo, token: &mut CleanLockToken) -> Result<usize> {
        let ctx = { context::current().read(token.token()).caller_ctx() };
        let mut address = self.inner.capture_user(buf, token)?;
        let result = self
            .inner
            .call(
                ctx,
                Vec::new(),
                Opcode::Fpath,
                [file, address.base(), address.len()],
                address.span(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular();
        address.release(token)?;
        result
    }

    fn kreadoff(
        &self,
        file: usize,
        buf: UserSliceWo,
        offset: u64,
        call_flags: u32,
        _stored_flags: u32,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let ctx = { context::current().read(token.token()).caller_ctx() };

        let mut address = self.inner.capture_user(buf, token)?;
        let result = self
            .inner
            .call(
                ctx,
                Vec::new(),
                Opcode::Read,
                [
                    file as u64,
                    address.base() as u64,
                    address.len() as u64,
                    offset,
                    u64::from(call_flags),
                ],
                address.span(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular();
        address.release(token)?;

        result
    }

    fn kwriteoff(
        &self,
        file: usize,
        buf: UserSliceRo,
        offset: u64,
        call_flags: u32,
        _stored_flags: u32,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let ctx = { context::current().read(token.token()).caller_ctx() };

        let mut address = self.inner.capture_user(buf, token)?;
        let result = self
            .inner
            .call(
                ctx,
                Vec::new(),
                Opcode::Write,
                [
                    file as u64,
                    address.base() as u64,
                    address.len() as u64,
                    offset,
                    u64::from(call_flags),
                ],
                address.span(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular();
        address.release(token)?;

        result
    }
    fn getdents(
        &self,
        _file: usize,
        _buf: UserSliceWo,
        _header_size: u16,
        _opaque_id_start: u64,
        _token: &mut CleanLockToken,
    ) -> Result<usize> {
        // SYS_FSTATVFS has been removed, so this should be unreachable for UserScheme which
        // overrides translate_stdfscall
        error!("getdents should be unreachable for UserScheme");
        Err(Error::new(EBADFD))
    }
    fn kfstat(&self, file: usize, stat: UserSliceWo, token: &mut CleanLockToken) -> Result<()> {
        let ctx = { context::current().read(token.token()).caller_ctx() };
        let mut address = self.inner.capture_user(stat, token)?;
        let result = self
            .inner
            .call(
                ctx,
                Vec::new(),
                Opcode::Fstat,
                [file, address.base(), address.len()],
                address.span(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular();
        address.release(token)?;
        result.map(|_| ())
    }
    fn kfstatvfs(
        &self,
        _file: usize,
        _stat: UserSliceWo,
        _token: &mut CleanLockToken,
    ) -> Result<()> {
        // SYS_FSTATVFS has been removed, so this should be unreachable for UserScheme which
        // overrides translate_stdfscall
        error!("kfstatvfs should be unreachable for UserScheme");
        Err(Error::new(EBADFD))
    }
    fn kfmap(
        &self,
        file: usize,
        addr_space: &Arc<AddrSpaceWrapper>,
        map: &Map,
        _consume: bool,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        self.inner
            .fmap_inner(Arc::clone(addr_space), file, map, token)
    }
    fn kfunmap(
        &self,
        number: usize,
        offset: usize,
        size: usize,
        flags: MunmapFlags,
        token: &mut CleanLockToken,
    ) -> Result<()> {
        let inner = self.inner.clone();

        let ctx = { context::current().read(token.token()).caller_ctx() };
        let res = inner.call(
            ctx,
            Vec::new(),
            Opcode::Munmap,
            [number, size, flags.bits(), offset],
            &mut PageSpan::empty(),
            token,
            DEF_ALLOW_DIRECT_SWITCH,
        )?;

        res.into_regular()?;
        Ok(())
    }
    fn kcall(
        &self,
        fds: &[usize],
        payload: UserSliceRw,
        flags: CallFlags,
        metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let allow_direct_switch =
            flags.contains(CallFlags::ALLOW_DIRECT_SWITCH) || DEF_ALLOW_DIRECT_SWITCH;

        if flags.contains(CallFlags::READ) {
            self.call_generic(
                Opcode::Call,
                fds,
                payload,
                metadata,
                |_, _| {},
                allow_direct_switch,
                token,
            )
        } else {
            let ro_slice = payload.reinterpret_unchecked::<true, false>();
            self.call_generic(
                Opcode::Call,
                fds,
                ro_slice,
                metadata,
                |_, _| {},
                allow_direct_switch,
                token,
            )
        }
    }
    fn kstdfscall(
        &self,
        fds: &[usize],
        _kind: StdFsCallKind,
        desc: Arc<LockedFileDescription>,
        payload: UserSliceRw,
        flags: CallFlags,
        metadata: StdFsCallMeta,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let allow_direct_switch =
            flags.contains(CallFlags::ALLOW_DIRECT_SWITCH) || DEF_ALLOW_DIRECT_SWITCH;

        let on_response = |notify_on_detach: bool, token: &mut CleanLockToken| {
            desc.write(token.token())
                .internal_flags
                .set(InternalFlags::NOTIFY_ON_NEXT_DETACH, notify_on_detach);
        };

        if flags.contains(CallFlags::READ) {
            self.call_generic(
                Opcode::StdFsCall,
                fds,
                payload,
                &metadata,
                on_response,
                allow_direct_switch,
                token,
            )
        } else {
            let ro_slice = payload.reinterpret_unchecked::<true, false>();
            self.call_generic(
                Opcode::StdFsCall,
                fds,
                ro_slice,
                &metadata,
                on_response,
                allow_direct_switch,
                token,
            )
        }
    }
    fn kfdwrite(
        &self,
        number: usize,
        descs: Vec<Arc<LockedFileDescription>>,
        flags: CallFlags,
        metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let inner = self.inner.clone();

        let mut sendfd_flags = SendFdFlags::empty();
        if flags.contains(CallFlags::FD_EXCLUSIVE) {
            sendfd_flags |= SendFdFlags::EXCLUSIVE;
        }

        let ctx = { context::current().read(token.token()).caller_ctx() };
        let len = descs.len();
        let metadata_arg = match metadata.first().copied() {
            Some(value) => match metadata_to_usize(value, usize::MAX as u64) {
                Ok(value) => value,
                Err(error) => {
                    close_descriptions(descs, token);
                    return Err(error);
                }
            },
            None => 0,
        };
        inner
            .call(
                ctx,
                descs,
                Opcode::Sendfd,
                [number, sendfd_flags.bits(), metadata_arg, len],
                &mut PageSpan::empty(),
                token,
                DEF_ALLOW_DIRECT_SWITCH,
            )?
            .into_regular()
    }
    fn kfdread(
        &self,
        id: usize,
        payload: UserSliceRw,
        flags: CallFlags,
        metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let inner = self.inner.clone();
        if !payload.len().is_multiple_of(size_of::<usize>()) {
            return Err(Error::new(EINVAL));
        }

        let mut recvfd_flags = RecvFdFlags::empty();
        if flags.contains(CallFlags::FD_UPPER) {
            recvfd_flags |= RecvFdFlags::UPPER_TBL;
        }
        let ctx = { context::current().read(token.token()).caller_ctx() };
        let len = payload.len() / size_of::<usize>();
        let metadata_arg0 =
            metadata_to_usize(metadata.first().copied().unwrap_or(0), usize::MAX as u64)?;
        let metadata_arg1 =
            metadata_to_usize(metadata.get(1).copied().unwrap_or(0), usize::MAX as u64)?;
        let res = inner.call(
            ctx,
            Vec::new(),
            Opcode::Recvfd,
            [id, recvfd_flags.bits(), len, metadata_arg0, metadata_arg1],
            &mut PageSpan::empty(),
            token,
            DEF_ALLOW_DIRECT_SWITCH,
        )?;

        let descriptions_opt = match res {
            Response::Regular(res, _, _) => {
                return match res {
                    Ok(_) => Err(Error::new(EIO)),
                    Err(e) => Err(e),
                }
            }
            Response::Fd(_) => return Err(Error::new(EIO)),
            Response::MultipleFds(fds) => fds,
        };

        let num_fds = if let Some(descriptions) = descriptions_opt {
            let descriptions = if flags.contains(CallFlags::FD_EXCLUSIVE) {
                accept_exclusive_fd_batch(descriptions, token)?
            } else {
                descriptions
            };
            bulk_insert_fds(descriptions, payload, token)?
        } else {
            0
        };

        Ok(num_fds)
    }

    fn translate_std_fs_call(
        &self,
        fds: &[usize],
        desc: Arc<LockedFileDescription>,
        payload: UserSliceRw,
        flags: CallFlags,
        metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let &[kind, arg1, arg2, ..] = metadata else {
            return Err(Error::new(EINVAL));
        };
        let kind = u8::try_from(kind).map_err(|_| Error::new(EOPNOTSUPP))?;
        let Some(kind) = StdFsCallKind::try_from_raw(kind) else {
            return Err(Error::new(EOPNOTSUPP));
        };
        let metadata = StdFsCallMeta::new(kind, arg1, arg2);
        self.kstdfscall(fds, kind, desc, payload, flags, metadata, token)
    }
}

trait Args: Copy {
    fn args(self) -> [u64; 6];
}
impl<const N: usize> Args for [u64; N] {
    fn args(self) -> [u64; 6] {
        const { assert!(N <= 6) };
        core::array::from_fn(|i| self.get(i).copied().unwrap_or(0))
    }
}
impl<const N: usize> Args for [usize; N] {
    fn args(self) -> [u64; 6] {
        self.map(|s| s as u64).args()
    }
}

// TODO: Find a better way to do authentication. No scheme call currently uses arg 5 but this will
// likely change. Ideally this mechanism would also allow the scheme to query the supplementary
// group list.
fn uid_gid_hack_merge([uid, gid]: [u32; 2]) -> u64 {
    u64::from(uid) | (u64::from(gid) << 32)
}
fn current_uid_gid(token: &mut CleanLockToken) -> [u32; 2] {
    let ctx = context::current();
    let p = &ctx.read(token.token());
    [p.euid, p.egid]
}

/// Drive the production UserScheme response state machine against a real handler
/// address space, pausing after the real munmap commits but before response
/// publication. The scheduler integration test uses the pause to verify that
/// the caller is still blocked at this exact boundary.
#[cfg(test)]
pub(crate) fn respond_with_real_unmap_for_scheduler_test(
    handler: &Arc<ContextLock>,
    caller: &Arc<ContextLock>,
    span: PageSpan,
    token: &mut CleanLockToken,
    after_unmap_before_publish: impl FnOnce(),
) -> Arc<UserInner> {
    use crate::scheme::SchemeExt;
    use syscall::data::GlobalSchemes;

    let scheme_id = GlobalSchemes::Time.scheme_id();
    let inner = Arc::new(UserInner::new(
        scheme_id,
        scheme_id,
        Arc::downgrade(handler),
    ));
    let tag = {
        let mut states = inner.states.lock(token.token());
        let tag = states.insert(State::Waiting {
            context: Arc::downgrade(caller),
            fds: Vec::new(),
            callee_responsible: span,
            canceling: false,
        });
        u32::try_from(tag).expect("request tag fits the UserScheme ABI")
    };

    inner
        .respond_with_unmap(
            tag,
            Response::Regular(Ok(42), 0, false),
            token,
            |span, token| {
                let handler_addr_space = inner
                    .handler_addr_space(token)
                    .expect("the live handler must own an address space");
                let unmapped = handler_addr_space.munmap(span, true, token)?;

                // This is the important publication boundary: the actual
                // address-space munmap has committed, but respond_with_unmap
                // has not yet published Responded or called unblock_context.
                {
                    let states = inner.states.lock(token.token());
                    assert!(
                        matches!(
                            states.get(tag as usize),
                            Some(State::Responding { .. })
                        ),
                        "the request must remain Responding after munmap and before publication"
                    );
                }
                assert!(
                    matches!(
                        caller.read(token.token()).status,
                        Status::Blocked
                    ),
                    "the caller must remain blocked until the successful unmap is published"
                );

                after_unmap_before_publish();
                Ok(unmapped)
            },
        )
        .expect("the real handler munmap must publish the UserScheme response");

    {
        let states = inner.states.lock(token.token());
        assert!(
            matches!(
                states.get(tag as usize),
                Some(State::Responded(Response::Regular(Ok(42), 0, false)))
            ),
            "the response must be published after the real unmap completes"
        );
    }

    inner
}

#[cfg(test)]
mod fd_metadata_tests {
    use super::{
        metadata_to_usize, parse_scheme_socket_call, BorrowedHtBuf, Error, EventFlags, Response,
        SchemeSocketCall, State, UnmapVec, UserInner, DANGLING,
    };
    use crate::{
        context::{
            self,
            file::{
                close_observer, FileDescription, FileDescriptor, InternalFlags, KernelSchemeRef,
            },
            memory::PageSpan,
        },
        scheme::{KernelSchemes, SchemeExt},
        sync::{CleanLockToken, RwLock, L6},
    };
    use alloc::sync::Arc;
    use syscall::data::GlobalSchemes;

    fn time_description(
        token: &mut CleanLockToken,
    ) -> Arc<crate::context::file::LockedFileDescription> {
        let scheme = KernelSchemes::Global(GlobalSchemes::Time);
        let number = scheme.scheme_root(token).expect("Time scheme root");
        Arc::new(RwLock::<L6, _>::new(FileDescription {
            offset: 0,
            scheme_ref: KernelSchemeRef::Global(GlobalSchemes::Time),
            number,
            flags: 0,
            internal_flags: InternalFlags::NOTIFY_ON_NEXT_DETACH,
        }))
    }

    #[test]
    fn orphaned_single_fd_response_closes_its_owned_description() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);

        Response::Fd(description).close_owned_descriptors(&mut token);
        assert_eq!(close_observer::snapshot(), (1, 1, 1, 1, 1, 1));
    }

    #[test]
    fn orphaned_multiple_fd_response_closes_every_owned_description() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let first = time_description(&mut token);
        let _observer = close_observer::watch(&first);

        Response::MultipleFds(Some(alloc::vec![Arc::clone(&first), Arc::clone(&first),]))
            .close_owned_descriptors(&mut token);

        assert_eq!(close_observer::snapshot(), (2, 2, 2, 2, 0, 0));
        FileDescriptor { description: first }
            .close(&mut token)
            .expect("close final descriptor owner");
        assert_eq!(close_observer::snapshot(), (3, 3, 3, 1, 1, 1));
    }

    #[test]
    fn dead_handler_teardown_closes_waiting_and_responded_descriptors_without_handler_addrspace() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let scheme_id = syscall::data::GlobalSchemes::Time.scheme_id();
        let inner = UserInner::new(scheme_id, scheme_id, alloc::sync::Weak::new());

        {
            let mut states = inner.states.lock(token.token());
            states.insert(State::Waiting {
                context: alloc::sync::Weak::new(),
                fds: alloc::vec![Arc::clone(&description)],
                callee_responsible: PageSpan::new(
                    crate::memory::Page::containing_address(crate::memory::VirtualAddress::new(
                        crate::memory::PAGE_SIZE,
                    )),
                    1,
                ),
                canceling: false,
            });
            states.insert(State::Responded(Response::Fd(Arc::clone(&description))));
            states.insert(State::Responded(Response::MultipleFds(Some(alloc::vec![
                Arc::clone(&description),
                Arc::clone(&description),
            ]))));
        }

        // The handler context is already unavailable. PageSpan is only a
        // virtual range descriptor, not the owner of its grants; teardown must
        // still close transferred descriptors without inventing an unmap.
        inner.into_drop(&mut token);
        assert_eq!(close_observer::snapshot(), (4, 4, 4, 2, 0, 0));

        FileDescriptor { description }
            .close(&mut token)
            .expect("close final descriptor owner");
        assert_eq!(close_observer::snapshot(), (5, 5, 5, 1, 1, 1));
    }

    #[test]
    fn concurrent_duplicate_orphan_responses_close_every_descriptor_once() {
        use std::sync::{Arc as StdArc, Barrier};

        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let scheme_id = GlobalSchemes::Time.scheme_id();

        // Re-run the same claim race with fresh state tables. Each round has
        // two real host threads contending on UserInner's actual state lock.
        for _ in 0..16 {
            let inner = Arc::new(UserInner::new(
                scheme_id,
                scheme_id,
                alloc::sync::Weak::new(),
            ));
            let tag = {
                let mut states = inner.states.lock(token.token());
                let tag = states.insert(State::Waiting {
                    context: alloc::sync::Weak::new(),
                    fds: alloc::vec![Arc::clone(&description)],
                    callee_responsible: PageSpan::empty(),
                    canceling: false,
                });
                u32::try_from(tag).expect("request tag fits the UserScheme ABI")
            };

            let start = StdArc::new(Barrier::new(3));
            let first = {
                let inner = Arc::clone(&inner);
                let description = Arc::clone(&description);
                let start = StdArc::clone(&start);
                std::thread::spawn(move || {
                    close_observer::install_mock_percpu();
                    let mut token = unsafe { CleanLockToken::new() };
                    start.wait();
                    inner.respond(tag, Response::Fd(description), &mut token)
                })
            };
            let second = {
                let inner = Arc::clone(&inner);
                let description = Arc::clone(&description);
                let start = StdArc::clone(&start);
                std::thread::spawn(move || {
                    close_observer::install_mock_percpu();
                    let mut token = unsafe { CleanLockToken::new() };
                    start.wait();
                    inner.respond(tag, Response::Fd(description), &mut token)
                })
            };

            // Release both response workers together. Exactly one may claim
            // the Waiting state; the loser must close the FD it supplied.
            start.wait();
            let first_result = first.join().expect("first response worker must finish");
            let second_result = second.join().expect("second response worker must finish");
            let first_succeeded = first_result.is_ok();
            let second_succeeded = second_result.is_ok();
            assert_ne!(
                first_succeeded, second_succeeded,
                "exactly one response may claim a Waiting request"
            );
            // The loser may observe the entry while the winner is still
            // Responding (EINVAL), or after an orphaned winner removed it
            // (EBADFD). Both are valid rejection outcomes.
            if !first_succeeded {
                assert!(
                    first_result == Err(syscall::Error::new(syscall::EBADFD))
                        || first_result == Err(syscall::Error::new(syscall::EINVAL)),
                    "losing response must be rejected as in-progress or removed"
                );
            }
            if !second_succeeded {
                assert!(
                    second_result == Err(syscall::Error::new(syscall::EBADFD))
                        || second_result == Err(syscall::Error::new(syscall::EINVAL)),
                    "losing response must be rejected as in-progress or removed"
                );
            }

            assert!(
                inner.states.lock(token.token()).is_empty(),
                "the claimed request must not leave a stale slab entry"
            );
            assert_eq!(
                Arc::strong_count(&description),
                1,
                "the waiting FD and both response-owned FDs must all be closed"
            );

            match Arc::try_unwrap(inner) {
                Ok(inner) => inner.into_drop(&mut token),
                Err(_) => panic!("response workers must release every UserInner reference"),
            };
        }

        let (
            closes,
            detaches,
            detach_completions,
            observed_arc_count,
            final_close_attempts,
            scheme_closes,
        ) = close_observer::snapshot();
        assert_eq!(closes, 48);
        assert_eq!(detaches, 48);
        assert_eq!(detach_completions, 48);
        assert!(
            (2..=4).contains(&observed_arc_count),
            "concurrent close observation must see a live shared Arc"
        );
        assert_eq!(final_close_attempts, 0);
        assert_eq!(scheme_closes, 0);

        FileDescriptor { description }
            .close(&mut token)
            .expect("close the final descriptor owner");
        assert_eq!(close_observer::snapshot(), (49, 49, 49, 1, 1, 1));
    }

    #[test]
    fn caller_last_arc_drop_races_with_userscheme_response_upgrade() {
        use std::sync::{Arc as StdArc, Barrier};

        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let scheme_id = GlobalSchemes::Time.scheme_id();

        // Race the final strong ContextLock drop directly against the real
        // Weak::upgrade inside UserInner::respond. No scheduler thread is
        // involved: the synthetic caller is Dead, so a successful upgrade
        // exercises retention without queueing a fake context for scheduling.
        for _ in 0..8 {
            let test_context = crate::context::context::Context::new_test_context();
            let caller = Arc::new(crate::context::ContextLock::new(test_context));
            unsafe {
                caller.write_arc().status = crate::context::Status::Dead { excp: None };
            }

            let inner = Arc::new(UserInner::new(
                scheme_id,
                scheme_id,
                alloc::sync::Weak::new(),
            ));
            let tag = {
                let mut states = inner.states.lock(token.token());
                let tag = states.insert(State::Waiting {
                    context: Arc::downgrade(&caller),
                    fds: alloc::vec![Arc::clone(&description)],
                    callee_responsible: PageSpan::empty(),
                    canceling: false,
                });
                u32::try_from(tag).expect("request tag fits the UserScheme ABI")
            };

            let start = StdArc::new(Barrier::new(2));
            let response = {
                let inner = Arc::clone(&inner);
                let description = Arc::clone(&description);
                let start = StdArc::clone(&start);
                std::thread::spawn(move || {
                    close_observer::install_mock_percpu();
                    let mut token = unsafe { CleanLockToken::new() };
                    start.wait();
                    inner.respond(tag, Response::Fd(description), &mut token)
                })
            };

            // Both operations start together: either the response upgrades
            // the caller before this drop, or the Weak is already dead.
            start.wait();
            drop(caller);
            response
                .join()
                .expect("response worker must finish")
                .expect("one response must complete regardless of caller liveness");

            {
                let states = inner.states.lock(token.token());
                let response_was_stored = matches!(
                    states.iter().next().map(|(_, state)| state),
                    Some(State::Responded(_))
                );
                assert!(
                    states.is_empty() || response_was_stored,
                    "response must leave either no state or one completed response"
                );
            }

            match Arc::try_unwrap(inner) {
                Ok(inner) => inner.into_drop(&mut token),
                Err(_) => panic!("response worker must release its UserInner reference"),
            };
            assert_eq!(
                Arc::strong_count(&description),
                1,
                "stored and response-owned descriptors must be closed in either ordering"
            );
        }

        let (
            closes,
            detaches,
            detach_completions,
            observed_arc_count,
            final_close_attempts,
            scheme_closes,
        ) = close_observer::snapshot();
        assert_eq!(closes, 16);
        assert_eq!(detaches, 16);
        assert_eq!(detach_completions, 16);
        assert!(
            (2..=3).contains(&observed_arc_count),
            "the final caller-drop race must retain shared descriptor ownership"
        );
        assert_eq!(final_close_attempts, 0);
        assert_eq!(scheme_closes, 0);

        FileDescriptor { description }
            .close(&mut token)
            .expect("close the final descriptor owner");
        assert_eq!(close_observer::snapshot(), (17, 17, 17, 1, 1, 1));
    }

    #[test]
    fn failed_callee_unmap_does_not_publish_or_consume_the_response() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let caller = Arc::new(crate::context::ContextLock::new(
            crate::context::context::Context::new_test_context(),
        ));
        unsafe {
            caller.write_arc().status = crate::context::Status::Dead { excp: None };
        }

        let scheme_id = GlobalSchemes::Time.scheme_id();
        let inner = UserInner::new(scheme_id, scheme_id, alloc::sync::Weak::new());
        let tag = {
            let mut states = inner.states.lock(token.token());
            let tag = states.insert(State::Waiting {
                context: Arc::downgrade(&caller),
                fds: Vec::new(),
                callee_responsible: PageSpan::new(
                    crate::memory::Page::containing_address(crate::memory::VirtualAddress::new(
                        crate::memory::PAGE_SIZE,
                    )),
                    1,
                ),
                canceling: false,
            });
            u32::try_from(tag).expect("request tag fits the UserScheme ABI")
        };

        assert_eq!(
            inner.respond(tag, Response::Fd(Arc::clone(&description)), &mut token),
            Err(syscall::Error::new(syscall::ESRCH)),
            "the handler has no live address space, so callee-owned unmap must fail"
        );

        {
            let states = inner.states.lock(token.token());
            assert!(
                matches!(states.get(tag as usize), Some(State::Waiting { .. })),
                "failed unmap must restore Waiting rather than publishing Responded"
            );
        }
        assert!(
            matches!(
                caller.read(token.token()).status,
                crate::context::Status::Dead { .. }
            ),
            "a failed unmap must not make the caller runnable"
        );
        assert_eq!(close_observer::snapshot(), (1, 1, 1, 2, 0, 0));

        inner.into_drop(&mut token);
        drop(caller);
        FileDescriptor { description }
            .close(&mut token)
            .expect("close final descriptor owner");
        assert_eq!(close_observer::snapshot(), (2, 2, 2, 1, 1, 1));
    }

    #[test]
    fn caller_stays_blocked_until_callee_unmap_commits() {
        use std::sync::{Arc as StdArc, Barrier};

        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let caller = Arc::new(crate::context::ContextLock::new(
            crate::context::context::Context::new_test_context(),
        ));
        unsafe {
            caller.write_arc().status = crate::context::Status::Blocked;
        }

        let scheme_id = GlobalSchemes::Time.scheme_id();
        let inner = Arc::new(UserInner::new(
            scheme_id,
            scheme_id,
            alloc::sync::Weak::new(),
        ));
        let expected_span = PageSpan::new(
            crate::memory::Page::containing_address(crate::memory::VirtualAddress::new(
                crate::memory::PAGE_SIZE * 3,
            )),
            1,
        );
        let tag = {
            let mut states = inner.states.lock(token.token());
            let tag = states.insert(State::Waiting {
                context: Arc::downgrade(&caller),
                fds: Vec::new(),
                callee_responsible: expected_span,
                canceling: false,
            });
            u32::try_from(tag).expect("request tag fits the UserScheme ABI")
        };

        let unmap_entered = StdArc::new(Barrier::new(2));
        let allow_unmap_commit = StdArc::new(Barrier::new(2));
        let worker_inner = Arc::clone(&inner);
        let worker_entered = StdArc::clone(&unmap_entered);
        let worker_commit = StdArc::clone(&allow_unmap_commit);
        let worker = std::thread::spawn(move || {
            close_observer::install_mock_percpu();
            let mut worker_token = unsafe { CleanLockToken::new() };

            worker_inner.respond_with_unmap(
                tag,
                Response::Regular(Ok(42), 0, false),
                &mut worker_token,
                move |span, _token| {
                    assert_eq!(span.base, expected_span.base);
                    assert_eq!(span.count, expected_span.count);
                    worker_entered.wait();
                    worker_commit.wait();
                    Ok(UnmapVec::new())
                },
            )
        });

        // The responder has claimed the request and entered its unmap phase.
        // This barrier makes the otherwise narrow publication window stable.
        unmap_entered.wait();
        {
            let states = inner.states.lock(token.token());
            assert!(
                matches!(
                    states.get(tag as usize),
                    Some(State::Responding { callee_responsible, .. })
                        if callee_responsible.base == expected_span.base
                            && callee_responsible.count == expected_span.count
                ),
                "the request must remain Responding throughout callee unmap"
            );
        }
        assert!(
            matches!(
                caller.read(token.token()).status,
                crate::context::Status::Blocked
            ),
            "the caller must not be made runnable before unmap commits"
        );

        allow_unmap_commit.wait();
        worker
            .join()
            .expect("response worker must complete")
            .expect("successful unmap must publish the response");

        assert!(
            matches!(
                caller.read(token.token()).status,
                crate::context::Status::Runnable
            ),
            "the caller becomes runnable only after the response is published"
        );
        {
            let states = inner.states.lock(token.token());
            assert!(matches!(
                states.get(tag as usize),
                Some(State::Responded(Response::Regular(Ok(42), 0, false)))
            ));
        }

        match Arc::try_unwrap(inner) {
            Ok(inner) => inner.into_drop(&mut token),
            Err(_) => panic!("test must own the final UserInner reference"),
        }
        drop(caller);
    }

    #[test]
    fn failed_callee_unmap_preserves_request_for_retry() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let caller = Arc::new(crate::context::ContextLock::new(
            crate::context::context::Context::new_test_context(),
        ));
        unsafe {
            caller.write_arc().status = crate::context::Status::Blocked;
        }

        let scheme_id = GlobalSchemes::Time.scheme_id();
        let inner = UserInner::new(scheme_id, scheme_id, alloc::sync::Weak::new());
        let expected_span = PageSpan::new(
            crate::memory::Page::containing_address(crate::memory::VirtualAddress::new(
                crate::memory::PAGE_SIZE * 5,
            )),
            1,
        );
        let tag = {
            let mut states = inner.states.lock(token.token());
            let tag = states.insert(State::Waiting {
                context: Arc::downgrade(&caller),
                fds: alloc::vec![Arc::clone(&description)],
                callee_responsible: expected_span,
                canceling: false,
            });
            u32::try_from(tag).expect("request tag fits the UserScheme ABI")
        };

        let error = inner.respond_with_unmap(
            tag,
            Response::Regular(Err(Error::new(syscall::EBUSY)), 0, false),
            &mut token,
            |span, _token| {
                assert_eq!(span.base, expected_span.base);
                assert_eq!(span.count, expected_span.count);
                Err(Error::new(syscall::EBUSY))
            },
        );
        assert_eq!(error, Err(Error::new(syscall::EBUSY)));

        {
            let states = inner.states.lock(token.token());
            match states.get(tag as usize) {
                Some(State::Waiting {
                    fds,
                    callee_responsible,
                    canceling: false,
                    ..
                }) => {
                    assert_eq!(fds.len(), 1, "the original descriptors stay owned");
                    assert_eq!(Arc::as_ptr(&fds[0]), Arc::as_ptr(&description));
                    assert_eq!(callee_responsible.base, expected_span.base);
                    assert_eq!(callee_responsible.count, expected_span.count);
                }
                _ => panic!("failed unmap must restore the original Waiting state"),
            }
        }
        assert!(
            matches!(
                caller.read(token.token()).status,
                crate::context::Status::Blocked
            ),
            "failed unmap must not wake the caller"
        );
        assert_eq!(
            close_observer::snapshot(),
            (0, 0, 0, 0, 0, 0),
            "a regular rejected response must not consume the waiting descriptor"
        );

        // Once the backing grant becomes unpinned, the same request can retry.
        inner
            .respond_with_unmap(
                tag,
                Response::Regular(Ok(84), 0, false),
                &mut token,
                |span, _token| {
                    assert_eq!(span.base, expected_span.base);
                    assert_eq!(span.count, expected_span.count);
                    Ok(UnmapVec::new())
                },
            )
            .expect("retry after the grant becomes releasable");

        assert!(matches!(
            caller.read(token.token()).status,
            crate::context::Status::Runnable
        ));
        assert!(matches!(
            inner.states.lock(token.token()).get(tag as usize),
            Some(State::Responded(Response::Regular(Ok(84), 0, false)))
        ));
        assert_eq!(close_observer::snapshot(), (1, 1, 1, 2, 0, 0));

        inner.into_drop(&mut token);
        drop(caller);
        FileDescriptor { description }
            .close(&mut token)
            .expect("close the final descriptor owner");
        assert_eq!(close_observer::snapshot(), (2, 2, 2, 1, 1, 1));
    }

    #[test]
    fn scheme_list_remove_defers_cleanup_until_inflight_operation_releases_arc() {
        use std::sync::{Arc as StdArc, Barrier};

        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let scheme_list = super::super::SchemeList;
        let scheme_id = scheme_list
            .insert(alloc::sync::Weak::new(), &mut token)
            .expect("register a real UserScheme handle");

        {
            let inner = scheme_list
                .get_user_inner(scheme_id.get(), &mut token)
                .expect("registered handle must resolve");
            let mut states = inner.states.lock(token.token());
            states.insert(State::Waiting {
                context: alloc::sync::Weak::new(),
                fds: alloc::vec![Arc::clone(&description)],
                callee_responsible: PageSpan::empty(),
                canceling: false,
            });
        }

        let ready = StdArc::new(Barrier::new(2));
        let release = StdArc::new(Barrier::new(2));
        let ready_for_worker = StdArc::clone(&ready);
        let release_for_worker = StdArc::clone(&release);
        let worker = std::thread::spawn(move || {
            close_observer::install_mock_percpu();
            let mut worker_token = unsafe { CleanLockToken::new() };
            let worker_scheme_list = super::super::SchemeList;
            let inner = worker_scheme_list
                .get_user_inner(scheme_id.get(), &mut worker_token)
                .expect("worker must acquire the real registered UserInner");
            ready_for_worker.wait();
            release_for_worker.wait();

            // Exercise a real UserInner operation while SchemeList::remove runs.
            inner
                .fevent(EventFlags::EVENT_READ, &mut worker_token)
                .expect("in-flight fevent must complete");
            // Dropping this last Arc queues cleanup; dropping worker_token drains it.
        });

        ready.wait();
        scheme_list.remove(scheme_id.get(), &mut token);
        release.wait();
        worker
            .join()
            .expect("in-flight UserScheme operation must finish");

        assert_eq!(
            close_observer::snapshot(),
            (1, 1, 1, 2, 0, 0),
            "the final UserInner owner must close its waiting descriptor exactly once"
        );

        FileDescriptor { description }
            .close(&mut token)
            .expect("close the final descriptor owner");
        assert_eq!(close_observer::snapshot(), (2, 2, 2, 1, 1, 1));
    }

    #[test]
    fn dropping_last_userscheme_arc_closes_waiting_and_responded_descriptors() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let scheme_id = GlobalSchemes::Time.scheme_id();
        let inner = Arc::new(UserInner::new(
            scheme_id,
            scheme_id,
            alloc::sync::Weak::new(),
        ));

        {
            let mut states = inner.states.lock(token.token());
            states.insert(State::Waiting {
                context: alloc::sync::Weak::new(),
                fds: alloc::vec![Arc::clone(&description)],
                callee_responsible: PageSpan::empty(),
                canceling: false,
            });
            states.insert(State::Responded(Response::Fd(Arc::clone(&description))));
            states.insert(State::Responded(Response::MultipleFds(Some(alloc::vec![
                Arc::clone(&description),
                Arc::clone(&description),
            ]))));
        }

        // Model SchemeList::remove: dropping the scheme handle while an
        // in-flight operation owns another Arc makes into_inner return None.
        let in_flight = Arc::clone(&inner);
        assert!(Arc::into_inner(inner).is_none());
        drop(in_flight);
        crate::deferred::drain(&mut token);
        assert_eq!(close_observer::snapshot(), (4, 4, 4, 2, 0, 0));

        FileDescriptor { description }
            .close(&mut token)
            .expect("close final descriptor owner");
        assert_eq!(close_observer::snapshot(), (5, 5, 5, 1, 1, 1));
    }

    #[test]
    fn scheme_removal_during_inflight_response_cleans_on_final_arc_drop() {
        use std::sync::{Arc as StdArc, Barrier};

        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let scheme_id = GlobalSchemes::Time.scheme_id();
        let caller = Arc::new(crate::context::ContextLock::new(
            crate::context::context::Context::new_test_context(),
        ));
        unsafe {
            caller.write_arc().status = crate::context::Status::Dead { excp: None };
        }

        let inner = Arc::new(UserInner::new(
            scheme_id,
            scheme_id,
            alloc::sync::Weak::new(),
        ));
        let tag = {
            let mut states = inner.states.lock(token.token());
            let tag = states.insert(State::Waiting {
                context: Arc::downgrade(&caller),
                fds: alloc::vec![Arc::clone(&description)],
                callee_responsible: PageSpan::empty(),
                canceling: false,
            });
            u32::try_from(tag).expect("request tag fits the UserScheme ABI")
        };

        let ready = StdArc::new(Barrier::new(2));
        let release = StdArc::new(Barrier::new(2));
        let ready_for_worker = StdArc::clone(&ready);
        let release_for_worker = StdArc::clone(&release);
        let in_flight = Arc::clone(&inner);
        let response_description = Arc::clone(&description);
        let worker = std::thread::spawn(move || {
            close_observer::install_mock_percpu();
            let mut worker_token = unsafe { CleanLockToken::new() };
            ready_for_worker.wait();

            // SchemeList::remove drops its handle while this in-flight Arc
            // keeps UserInner alive. The response then stores a descriptor;
            // this worker owns the final Arc and must trigger cleanup on drop.
            release_for_worker.wait();
            in_flight
                .respond(tag, Response::Fd(response_description), &mut worker_token)
                .expect("in-flight response must complete after scheme removal");

            // Release the final Arc while its originating clean token is still
            // alive. The token's Drop must drain the queued teardown.
            drop(in_flight);
            drop(worker_token);
        });

        // Wait until the in-flight operation definitely owns its Arc.
        ready.wait();
        assert!(
            Arc::into_inner(inner).is_none(),
            "removing the scheme handle must defer teardown while a call is in flight"
        );
        release.wait();
        worker
            .join()
            .expect("in-flight response worker must finish");

        assert!(
            matches!(
                caller.read(token.token()).status,
                crate::context::Status::Dead { .. }
            ),
            "the synthetic caller remains dead while the response is retained"
        );
        assert_eq!(
            close_observer::snapshot(),
            (2, 2, 2, 2, 0, 0),
            "the final UserInner Arc drop must close waiting and stored response descriptors"
        );

        drop(caller);
        FileDescriptor { description }
            .close(&mut token)
            .expect("close the final descriptor owner");
        assert_eq!(close_observer::snapshot(), (3, 3, 3, 1, 1, 1));
    }

    #[test]
    fn capture_and_borrowed_buffer_drops_restore_syscall_frames_with_owner_token() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };

        let head_frame =
            crate::memory::RaiiFrame::allocate().expect("allocate the test syscall head frame");
        let head_phys = head_frame.get();
        let tail_frame =
            crate::memory::RaiiFrame::allocate().expect("allocate the test syscall tail frame");
        let tail_phys = tail_frame.get();

        {
            let current = context::current();
            let mut current = current.write(token.token());
            current.syscall_head = crate::context::context::SyscallFrame::Free(head_frame);
            current.syscall_tail = crate::context::context::SyscallFrame::Free(tail_frame);
        }

        // Use the production constructors so this test covers the real slot
        // transition from Free to Used before deferred Drop restoration.
        let borrowed_head = BorrowedHtBuf::head_locked(token.downgrade())
            .expect("borrow the current context syscall head");
        drop(borrowed_head);

        // CaptureGuard owns a second real borrowed buffer. Its Drop is deferred
        // too, and its release path must restore the tail frame exactly once.
        let borrowed_tail = BorrowedHtBuf::tail_locked(token.downgrade())
            .expect("borrow the current context syscall tail");
        let capture = super::CaptureGuard::<false, false> {
            destroyed: false,
            base: DANGLING,
            len: 0,
            span: PageSpan::empty(),
            head: super::CopyInfo::<false, false> {
                src: None,
                dst: None,
            },
            tail: super::CopyInfo::<false, false> {
                src: Some(borrowed_tail),
                dst: None,
            },
            addrsp: None,
        };
        drop(capture);

        {
            let current = context::current();
            let current = current.read(token.token());
            assert!(
                matches!(
                    current.syscall_head,
                    crate::context::context::SyscallFrame::Used { .. }
                ),
                "BorrowedHtBuf Drop must defer slot restoration"
            );
            assert!(
                matches!(
                    current.syscall_tail,
                    crate::context::context::SyscallFrame::Used { .. }
                ),
                "CaptureGuard Drop must defer slot restoration"
            );
        }

        // The root token drains only after all guards above have been dropped.
        drop(token);

        let mut token = unsafe { CleanLockToken::new() };
        {
            let current = context::current();
            let mut current = current.write(token.token());
            match &current.syscall_head {
                crate::context::context::SyscallFrame::Free(frame) => {
                    assert_eq!(frame.get(), head_phys);
                }
                _ => panic!("deferred BorrowedHtBuf cleanup did not restore syscall_head"),
            }
            match &current.syscall_tail {
                crate::context::context::SyscallFrame::Free(frame) => {
                    assert_eq!(frame.get(), tail_phys);
                }
                _ => panic!("deferred CaptureGuard cleanup did not restore syscall_tail"),
            }

            // Restore the mock Context fixture for later host tests.
            current.syscall_head = crate::context::context::SyscallFrame::Dummy;
            current.syscall_tail = crate::context::context::SyscallFrame::Dummy;
        }
    }

    #[test]
    fn armv7_metadata_values_do_not_truncate_into_valid_fd_verbs() {
        let armv7_max = u64::from(u32::MAX);
        let valid_move_fd = SchemeSocketCall::MoveFd as u64;
        let truncated_alias = (1_u64 << 32) | valid_move_fd;

        assert!(parse_scheme_socket_call(valid_move_fd, armv7_max).is_ok());
        assert!(parse_scheme_socket_call(truncated_alias, armv7_max).is_err());
    }

    #[test]
    fn armv7_metadata_request_ids_are_range_checked() {
        let armv7_max = u64::from(u32::MAX);
        assert_eq!(
            metadata_to_usize(u64::from(u32::MAX), armv7_max).unwrap(),
            u32::MAX as usize
        );
        assert!(metadata_to_usize((1_u64 << 32) | 7, armv7_max).is_err());
    }

    #[test]
    fn native_metadata_conversion_accepts_the_native_word_maximum() {
        let native_max = usize::MAX as u64;
        assert_eq!(
            metadata_to_usize(native_max, native_max).unwrap(),
            usize::MAX
        );
    }
}
