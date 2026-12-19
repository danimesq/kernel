use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use core::{
    mem,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use syscall::{data::GlobalSchemes, CallFlags};

use hashbrown::{hash_map::DefaultHashBuilder, HashMap};

use crate::{
    context::{
        context::{accept_exclusive_fd_batch, bulk_insert_fds, close_descriptions},
        file::{InternalFlags, LockedFileDescription},
    },
    event,
    sync::{CleanLockToken, Mutex, RwLock, WaitCondition, L1},
    syscall::{
        data::Stat,
        error::{Error, Result, EAGAIN, EBADF, EINTR, EINVAL, EMFILE, ENOENT, EPIPE},
        flag::{EventFlags, EVENT_ERR, EVENT_HUP, EVENT_READ, EVENT_WRITE, MODE_FIFO, O_NONBLOCK},
        usercopy::{UserSliceRo, UserSliceRw, UserSliceWo},
    },
};

use super::{CallerCtx, KernelScheme, OpenResult, SchemeExt, StrOrBytes};

// TODO: Preallocate a number of scheme IDs, since there can only be *one* root namespace, and
// therefore only *one* pipe scheme.
static PIPE_NEXT_ID: AtomicUsize = AtomicUsize::new(0);

enum Handle {
    Pipe(Arc<Pipe>),
    SchemeRoot,
}

// TODO: SLOB?
static PIPES: RwLock<L1, HashMap<usize, Handle>> =
    RwLock::new(HashMap::with_hasher(DefaultHashBuilder::new()));

const MAX_QUEUE_SIZE: usize = 65536;

// In almost all places where Rust (and LLVM) uses pointers, they are limited to nonnegative isize,
// so this is fine.
const WRITE_NOT_READ_BIT: usize = 1;

// Pipe FD writes are all-or-nothing: SYS_FDWRITE reports the full submitted
// count on success, so accepting only a prefix would silently lose the tail.
fn fd_batch_fits(queue_len: usize, batch_len: usize) -> bool {
    queue_len
        .checked_add(batch_len)
        .is_some_and(|new_len| new_len <= crate::context::CONTEXT_MAX_FILES)
}

fn close_interrupted_fdwrite_batch(
    descriptions: Vec<Arc<LockedFileDescription>>,
    token: &mut CleanLockToken,
) -> Result<usize> {
    close_descriptions(descriptions, token);
    Err(Error::new(EINTR))
}

fn from_raw_id(id: usize) -> (bool, usize) {
    (id & WRITE_NOT_READ_BIT != 0, id & !WRITE_NOT_READ_BIT)
}

pub fn pipe(token: &mut CleanLockToken) -> Result<(usize, usize)> {
    // Bit 0 is used for WRITE_NOT_READ_BIT
    let id = PIPE_NEXT_ID.fetch_add(2, Ordering::Relaxed);

    PIPES.write(token.token()).insert(
        id,
        Handle::Pipe(Arc::new(Pipe {
            queue: Mutex::new(VecDeque::new()),
            read_condition: WaitCondition::new(),
            write_condition: WaitCondition::new(),
            writer_is_alive: AtomicBool::new(true),
            reader_is_alive: AtomicBool::new(true),
            has_run_dup: AtomicBool::new(false),
            fd_queue: Mutex::new(VecDeque::new()),
        })),
    );

    Ok((id, id | WRITE_NOT_READ_BIT))
}

pub fn get_pipe_stat(token: &mut CleanLockToken) -> usize {
    PIPES.read(token.token()).len()
}

pub struct PipeScheme;

impl PipeScheme {
    fn get_pipe(key: usize, token: &mut CleanLockToken) -> Result<Arc<Pipe>> {
        PIPES
            .read(token.token())
            .get(&key)
            .and_then(|handle| match handle {
                Handle::Pipe(pipe) => Some(Arc::clone(pipe)),
                _ => None,
            })
            .ok_or(Error::new(EBADF))
    }
}

impl KernelScheme for PipeScheme {
    fn scheme_root(&self, token: &mut CleanLockToken) -> Result<usize> {
        let id = PIPE_NEXT_ID.fetch_add(2, Ordering::Relaxed);
        PIPES.write(token.token()).insert(id, Handle::SchemeRoot);
        Ok(id)
    }
    fn fevent(
        &self,
        id: usize,
        flags: EventFlags,
        token: &mut CleanLockToken,
    ) -> Result<EventFlags> {
        let (is_writer_not_reader, key) = from_raw_id(id);
        let pipe = Self::get_pipe(key, token)?;

        let mut ready = EventFlags::empty();

        if is_writer_not_reader {
            let reader_alive = pipe.reader_is_alive.load(Ordering::Acquire);
            if flags.contains(EVENT_WRITE)
                && (pipe.queue.lock(token.token()).len() < MAX_QUEUE_SIZE || !reader_alive)
            {
                ready |= EVENT_WRITE;
            }
            if !reader_alive {
                ready |= EVENT_ERR;
            }
        } else {
            let writer_alive = pipe.writer_is_alive.load(Ordering::Acquire);
            if flags.contains(EVENT_READ)
                && (!pipe.queue.lock(token.token()).is_empty() || !writer_alive)
            {
                ready |= EVENT_READ;
            }
            if !writer_alive {
                ready |= EVENT_HUP;
            }
        }

        Ok(ready)
    }

    fn close(&self, id: usize, token: &mut CleanLockToken) -> Result<()> {
        let (is_write_not_read, key) = from_raw_id(id);

        let pipe = Self::get_pipe(key, token)?;
        let scheme_id = GlobalSchemes::Pipe.scheme_id();

        let can_remove = if is_write_not_read {
            pipe.writer_is_alive.store(false, Ordering::SeqCst);
            event::trigger(scheme_id, key, EVENT_READ | EVENT_HUP, token);
            pipe.read_condition.notify(token);

            !pipe.reader_is_alive.load(Ordering::SeqCst)
        } else {
            pipe.reader_is_alive.store(false, Ordering::SeqCst);
            event::trigger(
                scheme_id,
                key | WRITE_NOT_READ_BIT,
                EVENT_WRITE | EVENT_ERR,
                token,
            );
            pipe.write_condition.notify(token);

            !pipe.writer_is_alive.load(Ordering::SeqCst)
        };

        if can_remove {
            drop(PIPES.write(token.token()).remove(&key));

            // Once both endpoints are closed, no new FDWRITE may enqueue
            // descriptors: writers observe reader_is_alive=false under the
            // same queue lock. Drain now, even if an in-flight operation still
            // holds an Arc<Pipe>; waiting for Arc::into_inner would leak the
            // queued descriptors when that last external Arc disappears.
            let queued_descriptors = {
                let mut queue = pipe.fd_queue.lock(token.token());
                mem::take(&mut *queue)
            };
            close_descriptions(queued_descriptors.into(), token);
        }

        if let Some(pipe) = Arc::into_inner(pipe) {
            {
                pipe.read_condition.into_drop(token);
            }
            {
                pipe.write_condition.into_drop(token);
            }
        }

        Ok(())
    }

    fn kdup(
        &self,
        old_id: usize,
        user_buf: UserSliceRo,
        _ctx: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<OpenResult> {
        let (is_writer_not_reader, key) = from_raw_id(old_id);

        if is_writer_not_reader {
            return Err(Error::new(EBADF));
        }

        let mut buf = [0_u8; 5];

        if user_buf.copy_common_bytes_to_slice(&mut buf)? < 5 || buf != *b"write" {
            return Err(Error::new(EINVAL));
        }

        let pipe = Self::get_pipe(key, token)?;

        if pipe.has_run_dup.swap(true, Ordering::SeqCst) {
            return Err(Error::new(EBADF));
        }

        Ok(OpenResult::SchemeLocal(
            key | WRITE_NOT_READ_BIT,
            InternalFlags::empty(),
        ))
    }
    fn kopenat(
        &self,
        id: usize,
        user_buf: StrOrBytes,
        _flags: usize,
        _fcntl_flags: u32,
        _ctx: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<OpenResult> {
        let (_, key) = from_raw_id(id);

        {
            let guard = PIPES.read(token.token());
            if let Some(Handle::SchemeRoot) = guard.get(&key) {
            } else if let Some(Handle::Pipe(pipe_arc)) = guard.get(&key) {
                let pipe = Arc::clone(pipe_arc);
                drop(guard);

                if user_buf.as_bytes() != b"write" {
                    return Err(Error::new(EINVAL));
                }

                if pipe.has_run_dup.swap(true, Ordering::SeqCst) {
                    return Err(Error::new(EBADF));
                }

                return Ok(OpenResult::SchemeLocal(
                    key | WRITE_NOT_READ_BIT,
                    InternalFlags::empty(),
                ));
            } else {
                return Err(Error::new(EBADF));
            }
        }

        let path = user_buf.as_str().or(Err(Error::new(EINVAL)))?;
        match path.trim_start_matches('/') {
            "" => (),
            "scheme-root" => {
                let id = PIPE_NEXT_ID.fetch_add(2, Ordering::Relaxed);
                PIPES.write(token.token()).insert(id, Handle::SchemeRoot);
                return Ok(OpenResult::SchemeLocal(id, InternalFlags::empty()));
            }
            _ => return Err(Error::new(ENOENT)),
        };

        let (read_id, _) = pipe(token)?;

        Ok(OpenResult::SchemeLocal(read_id, InternalFlags::empty()))
    }

    fn kread(
        &self,
        id: usize,
        user_buf: UserSliceWo,
        fcntl_flags: u32,
        _stored_flags: u32,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let (is_write_not_read, key) = from_raw_id(id);

        if is_write_not_read {
            return Err(Error::new(EBADF));
        }
        let pipe = Self::get_pipe(key, token)?;

        loop {
            let vec = pipe.queue.lock(token.token());
            let (mut vec, mut token) = vec.into_split();

            let (s1, s2) = vec.as_slices();
            let s1_count = core::cmp::min(user_buf.len(), s1.len());

            let (s1_dst, s2_buf) = user_buf
                .split_at(s1_count)
                .expect("s1_count <= user_buf.len()");
            s1_dst.copy_from_slice(&s1[..s1_count])?;

            let s2_count = core::cmp::min(s2_buf.len(), s2.len());
            s2_buf
                .limit(s2_count)
                .expect("s2_count <= s2_buf.len()")
                .copy_from_slice(&s2[..s2_count])?;

            let bytes_read = s1_count + s2_count;
            let _ = vec.drain(..bytes_read);

            if bytes_read > 0 {
                event::trigger_locked(
                    GlobalSchemes::Pipe.scheme_id(),
                    key | WRITE_NOT_READ_BIT,
                    EVENT_WRITE,
                    token.token(),
                );
                pipe.write_condition.notify_locked(token.token());

                return Ok(bytes_read);
            } else if user_buf.is_empty() {
                return Ok(0);
            }

            if !pipe.writer_is_alive.load(Ordering::SeqCst) {
                return Ok(0);
            } else if fcntl_flags & O_NONBLOCK as u32 != 0 {
                return Err(Error::new(EAGAIN));
            } else if !pipe.read_condition.wait(vec, "PipeRead::read", &mut token) {
                return Err(Error::new(EINTR));
            }
        }
    }
    fn kwrite(
        &self,
        id: usize,
        user_buf: UserSliceRo,
        fcntl_flags: u32,
        _stored_flags: u32,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let (is_write_not_read, key) = from_raw_id(id);

        if !is_write_not_read {
            return Err(Error::new(EBADF));
        }
        let pipe = Self::get_pipe(key, token)?;

        loop {
            let vec = pipe.queue.lock(token.token());
            let (mut vec, mut token) = vec.into_split();

            if !pipe.reader_is_alive.load(Ordering::Relaxed) {
                return Err(Error::new(EPIPE));
            }

            let bytes_left = MAX_QUEUE_SIZE.saturating_sub(vec.len());
            let bytes_to_write = core::cmp::min(bytes_left, user_buf.len());
            let src_buf = user_buf
                .limit(bytes_to_write)
                .expect("bytes_to_write <= user_buf.len()");

            const TMPBUF_SIZE: usize = 512;
            let mut tmp_buf = [0_u8; TMPBUF_SIZE];

            let mut bytes_written = 0;

            // TODO: Modify VecDeque so that the unwritten portions can be accessed directly?
            for (idx, chunk) in src_buf.in_variable_chunks(TMPBUF_SIZE).enumerate() {
                let chunk_byte_count = match chunk.copy_common_bytes_to_slice(&mut tmp_buf) {
                    Ok(c) => c,
                    Err(_) if idx > 0 => break,
                    Err(error) => return Err(error),
                };
                vec.extend(&tmp_buf[..chunk_byte_count]);
                bytes_written += chunk_byte_count;
            }

            if bytes_written > 0 {
                event::trigger_locked(
                    GlobalSchemes::Pipe.scheme_id(),
                    key,
                    EVENT_READ,
                    token.token(),
                );
                pipe.read_condition.notify_locked(token.token());

                return Ok(bytes_written);
            } else if user_buf.is_empty() {
                return Ok(0);
            }

            if fcntl_flags & O_NONBLOCK as u32 != 0 {
                return Err(Error::new(EAGAIN));
            } else if !pipe
                .write_condition
                .wait(vec, "PipeWrite::write", &mut token)
            {
                return Err(Error::new(EINTR));
            }
        }
    }
    fn kfpath(&self, _id: usize, buf: UserSliceWo, _token: &mut CleanLockToken) -> Result<usize> {
        //TODO: construct useful path?
        buf.copy_common_bytes_from_slice("/scheme/pipe/".as_bytes())
    }
    fn kfstat(&self, _id: usize, buf: UserSliceWo, _token: &mut CleanLockToken) -> Result<()> {
        buf.copy_exactly(&Stat {
            st_mode: MODE_FIFO | 0o666,
            ..Default::default()
        })?;

        Ok(())
    }
    fn kfdwrite(
        &self,
        id: usize,
        mut descs: Vec<Arc<LockedFileDescription>>,
        _flags: CallFlags,
        _metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let (is_write_not_read, key) = from_raw_id(id);

        if !is_write_not_read {
            close_descriptions(descs, token);
            return Err(Error::new(EBADF));
        }
        let pipe = match Self::get_pipe(key, token) {
            Ok(pipe) => pipe,
            Err(error) => {
                close_descriptions(descs, token);
                return Err(error);
            }
        };

        if descs.len() > crate::context::CONTEXT_MAX_FILES {
            close_descriptions(descs, token);
            return Err(Error::new(EMFILE));
        }

        loop {
            let queue = pipe.fd_queue.lock(token.token());
            let (mut queue, mut lock_token) = queue.into_split();

            if !pipe.reader_is_alive.load(Ordering::Relaxed) {
                drop(queue);
                drop(lock_token);
                close_descriptions(descs, token);
                return Err(Error::new(EPIPE));
            }
            if descs.is_empty() {
                return Ok(0);
            }

            if fd_batch_fits(queue.len(), descs.len()) {
                let fds_written = descs.len();
                queue.extend(descs.drain(..));

                event::trigger_locked(
                    GlobalSchemes::Pipe.scheme_id(),
                    key,
                    EVENT_READ,
                    lock_token.token(),
                );
                pipe.read_condition.notify_locked(lock_token.token());

                return Ok(fds_written);
            }

            let interrupted =
                !pipe
                    .write_condition
                    .wait(queue, "PipeWrite::write", &mut lock_token);
            if interrupted {
                drop(lock_token);
                return close_interrupted_fdwrite_batch(descs, token);
            }
        }
    }
    fn kfdread(
        &self,
        id: usize,
        payload: UserSliceRw,
        flags: CallFlags,
        _metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let (is_write_not_read, key) = from_raw_id(id);

        if is_write_not_read {
            return Err(Error::new(EBADF));
        }
        let pipe = match Self::get_pipe(key, token) {
            Ok(p) => p,
            Err(e) => {
                return Err(e);
            }
        };

        if payload.is_empty() {
            return Ok(0);
        }

        loop {
            let vec = pipe.fd_queue.lock(token.token());
            let (mut vec, mut lock_token) = vec.into_split();

            let fds_available = vec.len();
            let max_fds_read = payload.len() / size_of::<usize>();
            let fds_to_read = core::cmp::min(fds_available, max_fds_read);
            if fds_to_read > 0 {
                let fds_to_transfer: Vec<_> = vec.drain(..fds_to_read).collect();
                drop(vec);

                event::trigger_locked(
                    GlobalSchemes::Pipe.scheme_id(),
                    key | WRITE_NOT_READ_BIT,
                    EVENT_WRITE,
                    lock_token.token(),
                );
                pipe.write_condition.notify_locked(lock_token.token());
                drop(lock_token);

                if flags.contains(CallFlags::FD_UPPER) {
                    let fds_to_transfer = if flags.contains(CallFlags::FD_EXCLUSIVE) {
                        accept_exclusive_fd_batch(fds_to_transfer, token)?
                    } else {
                        fds_to_transfer
                    };
                    bulk_insert_fds(fds_to_transfer, payload, token)?;
                } else {
                    close_descriptions(fds_to_transfer, token);
                }

                return Ok(fds_to_read);
            }

            if !pipe.writer_is_alive.load(Ordering::SeqCst) {
                return Ok(0);
            } else if !pipe
                .read_condition
                .wait(vec, "PipeRead::read", &mut lock_token)
            {
                return Err(Error::new(EINTR));
            }
        }
    }
}

pub struct Pipe {
    read_condition: WaitCondition, // signals whether there are available bytes to read
    write_condition: WaitCondition, // signals whether there is room for additional bytes
    queue: Mutex<L1, VecDeque<u8>>,
    reader_is_alive: AtomicBool, // starts set, unset when reader closes
    writer_is_alive: AtomicBool, // starts set, unset when writer closes
    has_run_dup: AtomicBool,
    fd_queue: Mutex<L1, VecDeque<Arc<LockedFileDescription>>>,
}

#[cfg(test)]
mod tests {
    use super::{fd_batch_fits, pipe, PipeScheme};
    use crate::{
        context::file::{close_observer, FileDescription, InternalFlags, KernelSchemeRef},
        scheme::{KernelScheme, KernelSchemes},
        sync::{CleanLockToken, RwLock, L6},
    };
    use alloc::sync::Arc;
    use syscall::{data::GlobalSchemes, CallFlags};

    #[test]
    fn final_pipe_endpoint_closes_queued_descriptors() {
        close_observer::install_mock_percpu();
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let time = KernelSchemes::Global(GlobalSchemes::Time);
        let number = time.scheme_root(&mut token).expect("Time root");

        let description = Arc::new(RwLock::<L6, _>::new(FileDescription {
            offset: 0,
            scheme_ref: KernelSchemeRef::Global(GlobalSchemes::Time),
            number,
            flags: 0,
            internal_flags: InternalFlags::NOTIFY_ON_NEXT_DETACH,
        }));
        let _observer = close_observer::watch(&description);
        let queued_description = Arc::clone(&description);
        drop(description);

        let (reader, writer) = pipe(&mut token).expect("create pipe");
        // Keep an in-flight operation's Arc alive across final endpoint close.
        // The queued descriptors must be drained even when Arc::into_inner
        // cannot take ownership of the Pipe yet.
        let held_pipe = PipeScheme::get_pipe(reader, &mut token).expect("hold pipe Arc");
        PipeScheme
            .kfdwrite(
                writer,
                alloc::vec![queued_description],
                CallFlags::empty(),
                &[],
                &mut token,
            )
            .expect("queue descriptor");

        PipeScheme.close(reader, &mut token).expect("close reader");
        assert_eq!(close_observer::snapshot(), (0, 0, 0, 0, 0, 0));

        PipeScheme
            .close(writer, &mut token)
            .expect("close final writer");
        assert_eq!(close_observer::snapshot(), (1, 1, 1, 1, 1, 1));
        drop(held_pipe);
    }

    #[test]
    fn fdwrite_to_closed_reader_closes_rejected_descriptors() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let time = KernelSchemes::Global(GlobalSchemes::Time);
        let number = time.scheme_root(&mut token).expect("Time root");
        let description = Arc::new(RwLock::<L6, _>::new(FileDescription {
            offset: 0,
            scheme_ref: KernelSchemeRef::Global(GlobalSchemes::Time),
            number,
            flags: 0,
            internal_flags: InternalFlags::NOTIFY_ON_NEXT_DETACH,
        }));
        let _observer = close_observer::watch(&description);

        let (reader, writer) = pipe(&mut token).expect("create pipe");
        PipeScheme.close(reader, &mut token).expect("close reader");
        assert!(PipeScheme
            .kfdwrite(
                writer,
                alloc::vec![description],
                CallFlags::empty(),
                &[],
                &mut token,
            )
            .is_err());
        assert_eq!(close_observer::snapshot(), (1, 1, 1, 1, 1, 1));

        PipeScheme
            .close(writer, &mut token)
            .expect("close final writer");
    }

    #[test]
    fn oversized_fdwrite_batch_closes_every_submitted_descriptor() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let time = KernelSchemes::Global(GlobalSchemes::Time);
        let number = time.scheme_root(&mut token).expect("Time scheme root");
        let description = Arc::new(RwLock::<L6, _>::new(FileDescription {
            offset: 0,
            scheme_ref: KernelSchemeRef::Global(GlobalSchemes::Time),
            number,
            flags: 0,
            internal_flags: InternalFlags::NOTIFY_ON_NEXT_DETACH,
        }));
        let _observer = close_observer::watch(&description);
        let submitted =
            alloc::vec![Arc::clone(&description); crate::context::CONTEXT_MAX_FILES + 1];

        let (reader, writer) = pipe(&mut token).expect("create pipe");
        assert_eq!(
            PipeScheme
                .kfdwrite(writer, submitted, CallFlags::empty(), &[], &mut token)
                .unwrap_err()
                .errno,
            syscall::error::EMFILE
        );
        let count = crate::context::CONTEXT_MAX_FILES + 1;
        assert_eq!(close_observer::snapshot(), (count, count, count, 2, 0, 0));

        crate::context::file::FileDescriptor { description }
            .close(&mut token)
            .expect("close final descriptor owner");
        assert_eq!(
            close_observer::snapshot(),
            (count + 1, count + 1, count + 1, 1, 1, 1)
        );

        PipeScheme.close(reader, &mut token).expect("close reader");
        PipeScheme.close(writer, &mut token).expect("close writer");
    }

    #[test]
    fn interrupted_fdwrite_wait_closes_the_unqueued_batch() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let time = KernelSchemes::Global(GlobalSchemes::Time);
        let number = time.scheme_root(&mut token).expect("Time scheme root");
        let description = Arc::new(RwLock::<L6, _>::new(FileDescription {
            offset: 0,
            scheme_ref: KernelSchemeRef::Global(GlobalSchemes::Time),
            number,
            flags: 0,
            internal_flags: InternalFlags::NOTIFY_ON_NEXT_DETACH,
        }));
        let _observer = close_observer::watch(&description);

        let error = super::close_interrupted_fdwrite_batch(alloc::vec![description], &mut token)
            .unwrap_err();
        assert_eq!(error.errno, syscall::error::EINTR);
        assert_eq!(close_observer::snapshot(), (1, 1, 1, 1, 1, 1));
    }

    #[test]
    fn fd_batch_capacity_is_checked_for_the_entire_batch() {
        let max = crate::context::CONTEXT_MAX_FILES;

        assert!(fd_batch_fits(0, 0));
        assert!(fd_batch_fits(0, max));
        assert!(fd_batch_fits(max - 1, 1));
        assert!(fd_batch_fits(max - 2, 2));

        assert!(!fd_batch_fits(max - 1, 2));
        assert!(!fd_batch_fits(max, 1));
        assert!(!fd_batch_fits(usize::MAX, 1));
    }
}
