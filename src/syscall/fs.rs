//! Filesystem syscalls

use core::num::NonZeroUsize;

use alloc::{string::String, sync::Arc, vec::Vec};

use crate::{
    context::{
        self,
        file::{FileDescription, FileDescriptor, InternalFlags, LockedFileDescription},
        memory::{
            handle_notify_files, AddrSpace, GenericFlusher, Grant, PageSpan, TlbShootdownActions,
            UnmapVec,
        },
    },
    memory::{Page, VirtualAddress, PAGE_SIZE},
    scheme::{CallerCtx, FileHandle, KernelScheme, OpenResult, StrOrBytes},
    sync::{CleanLockToken, LockToken, RwLock, L4},
    syscall::{error::*, flag::*},
};

use super::usercopy::{UserSliceRo, UserSliceRw, UserSliceWo};

fn with_current_ctx<T>(
    token: &mut CleanLockToken,
    f: impl FnOnce(&crate::context::Context, &mut LockToken<L4>) -> Result<T>,
) -> Result<T> {
    let current_lock = context::current();
    let mut current = current_lock.read(token.token());
    let (context, mut split_token) = current.token_split();
    f(context, &mut split_token)
}

pub fn file_op_generic<T>(
    fd: FileHandle,
    token: &mut CleanLockToken,
    op: impl FnOnce(&dyn KernelScheme, usize, &mut CleanLockToken) -> Result<T>,
) -> Result<T> {
    file_op_generic_ext(
        fd,
        token,
        |_, desc| desc.number,
        |s, desc_number, token| op(s, desc_number, token),
    )
}
pub fn file_op_generic_ext<T, U>(
    fd: FileHandle,
    token: &mut CleanLockToken,
    op_pre: impl FnOnce(&Arc<LockedFileDescription>, &FileDescription) -> U,
    op: impl FnOnce(&dyn KernelScheme, U, &mut CleanLockToken) -> Result<T>,
) -> Result<T> {
    let (desc, scheme) = with_current_ctx(token, |context, token| {
        let file = context.get_file(fd, token).ok_or(Error::new(EBADF))?;
        let desc = file.description.read(token.token());
        let desc_pre = op_pre(&file.description, &desc);
        let scheme = desc.scheme_ref.upgrade()?;
        Ok((desc_pre, scheme))
    })?;

    op(&*scheme, desc, token)
}
pub fn copy_path_to_buf(raw_path: UserSliceRo, max_len: usize) -> Result<String> {
    let mut path_buf = vec![0_u8; max_len];
    if raw_path.len() > path_buf.len() {
        return Err(Error::new(ENAMETOOLONG));
    }
    let path_len = raw_path.copy_common_bytes_to_slice(&mut path_buf)?;
    path_buf.truncate(path_len);
    String::from_utf8(path_buf).map_err(|_| Error::new(EINVAL))
    //core::str::from_utf8(&path_buf[..path_len]).map_err(|_| Error::new(EINVAL))
}
// TODO: Define elsewhere
const PATH_MAX: usize = PAGE_SIZE;

/// Open file descriptor to specified index
pub fn openat_into(
    fh: FileHandle,
    raw_path: UserSliceRo,
    flags: usize,
    fcntl_flags: u32,
    new_fd: FileHandle,
    token: &mut CleanLockToken,
) -> Result<FileHandle> {
    let path_buf = copy_path_to_buf(raw_path, PATH_MAX)?;

    let (caller_ctx, scheme, number) = with_current_ctx(token, |context, token| {
        let caller_ctx = context.caller_ctx();
        let pipe = context.get_file(fh, token).ok_or(Error::new(EBADF))?;
        let desc = pipe.description.read(token.token());
        Ok((caller_ctx, desc.scheme_ref.upgrade()?, desc.number))
    })?;

    let new_description = {
        let res = scheme.kopenat(
            number,
            StrOrBytes::from_str(&path_buf),
            flags,
            fcntl_flags,
            caller_ctx,
            token,
        );

        match res? {
            OpenResult::SchemeLocal(number, internal_flags) => {
                Arc::new(RwLock::new(FileDescription {
                    offset: 0,
                    internal_flags,
                    scheme_ref: scheme.downgrade(),
                    number,
                    flags: flags as u32,
                }))
            }
            OpenResult::External(desc) => desc,
        }
    };

    let inserted = with_current_ctx(token, |context, token| {
        Ok(context.insert_file_checked(
            new_fd,
            FileDescriptor {
                description: new_description,
            },
            token,
        ))
    })?;

    match inserted {
        Ok((fd, old_file)) => {
            if let Some(old_file) = old_file {
                let _ = old_file.close(token);
            }
            Ok(fd)
        }
        Err(file) => {
            let _ = file.close(token);
            Err(Error::new(EEXIST))
        }
    }
}

/// Close syscall
pub fn close(fd: FileHandle, token: &mut CleanLockToken) -> Result<()> {
    let file = with_current_ctx(token, |context, token| {
        context.remove_file(fd, token).ok_or(Error::new(EBADF))
    })?;

    file.close(token)
}

fn duplicate_file(
    file: FileDescriptor,
    user_buf: UserSliceRo,
    caller_ctx: CallerCtx,
    token: &mut CleanLockToken,
) -> Result<FileDescriptor> {
    if user_buf.is_empty() {
        return Ok(FileDescriptor {
            description: Arc::clone(&file.description),
        });
    }

    let description = { file.description.read(token.token()) };
    let scheme = description.scheme_ref.upgrade()?;
    let (number, flags) = (description.number, description.flags);
    drop(description);

    let new_description = match scheme.kdup(number, user_buf, caller_ctx, token)? {
        OpenResult::SchemeLocal(number, internal_flags) => Arc::new(RwLock::new(FileDescription {
            offset: 0,
            internal_flags,
            scheme_ref: scheme.downgrade(),
            number,
            flags,
        })),
        OpenResult::External(desc) => desc,
    };

    Ok(FileDescriptor {
        description: new_description,
    })
}

/// Duplicate file descriptor to specified index
pub fn dup_into(
    fd: FileHandle,
    new_fd: FileHandle,
    buf: UserSliceRo,
    token: &mut CleanLockToken,
) -> Result<FileHandle> {
    let (caller_ctx, file) = with_current_ctx(token, |context, token| {
        let file = context.get_file(fd, token).ok_or(Error::new(EBADF))?;
        Ok((context.caller_ctx(), file))
    })?;
    let new_file = duplicate_file(file, buf, caller_ctx, token)?;
    let inserted = with_current_ctx(token, |context, token| {
        Ok(context.insert_file_checked(new_fd, new_file, token))
    })?;

    match inserted {
        Ok((fd, old_file)) => {
            // Preserve dup2 replacement semantics, but release the displaced
            // scheme-local handle after the file-table lock has been dropped.
            if let Some(old_file) = old_file {
                let _ = old_file.close(token);
            }
            Ok(fd)
        }
        Err(file) => {
            // kdup may have allocated a scheme-local handle. Close it before
            // returning EEXIST so the scheme's handle table cannot leak.
            let _ = file.close(token);
            Err(Error::new(EEXIST))
        }
    }
}

pub fn call(
    fds: &[usize],
    payload: UserSliceRw,
    flags: CallFlags,
    metadata: UserSliceRo,
    token: &mut CleanLockToken,
) -> Result<usize> {
    let mut meta = [0_u64; 3];

    // TODO: bytemuck/plain
    let copied = metadata.copy_common_bytes_to_slice(unsafe {
        core::slice::from_raw_parts_mut(meta.as_mut_ptr().cast(), meta.len() * 8)
    })?;

    match flags {
        f if f.contains(CallFlags::WRITE | CallFlags::FD) => {
            if fds.len() != 1 {
                return Err(Error::new(EINVAL));
            }
            call_fdwrite(
                FileHandle::from(fds[0]),
                payload,
                flags,
                &meta[..copied / 8],
                token,
            )
        }
        f if f.contains(CallFlags::READ | CallFlags::FD) => {
            if fds.len() != 1 {
                return Err(Error::new(EINVAL));
            }
            call_fdread(
                FileHandle::from(fds[0]),
                payload,
                flags,
                &meta[..copied / 8],
                token,
            )
        }
        _ => call_normal(fds, payload, flags, &meta[..copied / 8], token),
    }
}

fn close_consumed_call_descriptors(
    result: Result<usize>,
    target_file: Arc<LockedFileDescription>,
    consumed_files: Vec<FileDescriptor>,
    token: &mut CleanLockToken,
) -> Result<usize> {
    // Drop the temporary target reference before closing the consumed file
    // table entries, so the final descriptor owner reaches scheme.close.
    drop(target_file);
    for file in consumed_files {
        let _ = file.close(token);
    }
    result
}

fn accept_exclusive_fd_batch(
    descriptions: Vec<Arc<LockedFileDescription>>,
    token: &mut CleanLockToken,
) -> Result<Vec<Arc<LockedFileDescription>>> {
    context::context::accept_exclusive_fd_batch(descriptions, token)
}

fn call_normal(
    fds: &[usize],
    payload: UserSliceRw,
    flags: CallFlags,
    metadata: &[u64],
    token: &mut CleanLockToken,
) -> Result<usize> {
    if fds.len() > 2 || fds.is_empty() {
        return Err(Error::new(EINVAL));
    }

    let consume = flags.contains(CallFlags::CONSUME);
    let (scheme, nums, target_file, consumed_files) = with_current_ctx(token, |context, token| {
        let mut nums = arrayvec::ArrayVec::<_, 2>::new();
        let mut scheme = None;
        let mut target_file = None;
        let mut handles_to_remove = Vec::new();

        // Validate every descriptor and scheme association before changing
        // the file table. This prevents a bad later FD from consuming an
        // earlier one.
        for &raw_fd in fds {
            let fd = FileHandle::from(raw_fd);
            let file = context.get_file(fd, token).ok_or(Error::new(EBADF))?;
            let desc = file.description.read(token.token());
            let current_scheme = desc.scheme_ref.upgrade()?;

            if let Some(existing_scheme) = &scheme {
                if !desc.scheme_ref.same_ref_as(existing_scheme) {
                    return Err(Error::new(EXDEV));
                }
            } else {
                scheme = Some(current_scheme);
            }

            nums.push(desc.number);
            if target_file.is_none() {
                target_file = Some(Arc::clone(&file.description));
            }
            if consume {
                handles_to_remove.push(fd);
            }
        }

        let scheme = scheme.ok_or(Error::new(EBADF))?;
        let consumed_files = if consume {
            context.bulk_remove_files(&handles_to_remove, token)?
        } else {
            Vec::new()
        };
        let target_file = target_file.ok_or(Error::new(EBADF))?;

        Ok((scheme, nums, target_file, consumed_files))
    })?;

    let result = if flags.contains(CallFlags::STD_FS) {
        scheme.translate_std_fs_call(
            &nums,
            Arc::clone(&target_file),
            payload,
            flags,
            metadata,
            token,
        )
    } else {
        scheme.kcall(&nums, payload, flags, metadata, token)
    };

    // CONSUME transfers the caller's descriptors out of its table before
    // dispatch. Keep them alive for the duration of the call, then close them
    // explicitly, even when the scheme returns an error.
    close_consumed_call_descriptors(result, target_file, consumed_files, token)
}

fn call_fdwrite(
    fd: FileHandle,
    payload: UserSliceRw,
    flags: CallFlags,
    metadata: &[u64],
    token: &mut CleanLockToken,
) -> Result<usize> {
    let payload_chunks = payload.in_exact_chunks(size_of::<usize>());
    let fds = payload_chunks
        .map(|chunk| {
            let fd = chunk.read_usize()?;
            Ok(FileHandle::from(fd))
        })
        .collect::<Result<Vec<_>>>()?;

    let len = fds.len();

    // TODO: Ensure deadlocks can't happen
    let (scheme, number, descs_to_send) = {
        let (scheme, number) = with_current_ctx(token, |context, token| {
            let file_descriptor = context.get_file(fd, token).ok_or(Error::new(EBADF))?;
            let desc = file_descriptor.description.read(token.token());
            Ok((desc.scheme_ref.upgrade()?, desc.number))
        })?;

        with_current_ctx(token, |context, token| {
            Ok((
                scheme,
                number,
                if flags.contains(CallFlags::FD_CLONE) {
                    context.bulk_get_files(&fds, token)
                } else {
                    context.bulk_remove_files(&fds, token)
                }?
                .into_iter()
                .map(|f| f.description)
                .collect::<Vec<_>>(),
            ))
        })?
    };

    // Inform the scheme whether there are still references to the file
    // description to be sent. An exclusive rejection closes the whole batch.
    let (descs_to_send, flags_to_scheme) = if flags.contains(CallFlags::FD_EXCLUSIVE) {
        (
            accept_exclusive_fd_batch(descs_to_send, token)?,
            CallFlags::FD_EXCLUSIVE,
        )
    } else {
        (descs_to_send, CallFlags::empty())
    };

    scheme.kfdwrite(number, descs_to_send, flags_to_scheme, metadata, token)?;

    Ok(len)
}

fn call_fdread(
    fd: FileHandle,
    payload: UserSliceRw,
    flags: CallFlags,
    metadata: &[u64],
    token: &mut CleanLockToken,
) -> Result<usize> {
    let (scheme, number) = with_current_ctx(token, |context, token| {
        let file_descriptor = context.get_file(fd, token).ok_or(Error::new(EBADF))?;
        let desc = file_descriptor.description.read(token.token());
        Ok((desc.scheme_ref.upgrade()?, desc.number))
    })?;

    scheme.kfdread(number, payload, flags, metadata, token)
}

/// File descriptor controls
pub fn fcntl(fd: FileHandle, cmd: usize, arg: usize, token: &mut CleanLockToken) -> Result<usize> {
    let file = with_current_ctx(token, |context, token| {
        context.get_file(fd, token).ok_or(Error::new(EBADF))
    })?;

    let (scheme, number, flags) = {
        let desc = file.description.read(token.token());
        (desc.scheme_ref.upgrade()?, desc.number, desc.flags)
    };

    // Communicate fcntl with scheme
    if cmd != F_GET_SCHEMEID {
        scheme.fcntl(number, cmd, arg, token)?;
    }

    // Perform kernel operation if scheme agrees
    with_current_ctx(token, |context, token| {
        let mut files = context.files.write(token.token());
        let (files, mut token) = files.token_split();
        match files.get_file_mut(fd) {
            Some(ref mut file) => match cmd {
                F_GETFL => Ok(flags as usize),
                F_SETFL => {
                    let new_flags = (flags & O_ACCMODE as u32) | (arg as u32 & !O_ACCMODE as u32);
                    file.description.write(token.token()).flags = new_flags;
                    Ok(0)
                }
                F_GET_SCHEMEID => Ok(file
                    .description
                    .read(token.token())
                    .scheme_ref
                    .upgrade()?
                    .scheme_id()
                    .get()),
                _ => Err(Error::new(EINVAL)),
            },
            None => Err(Error::new(EBADF)),
        }
    })
}

pub fn funmap(virtual_address: usize, length: usize, token: &mut CleanLockToken) -> Result<usize> {
    // Partial lengths in funmap are allowed according to POSIX, but not particularly meaningful;
    // since the memory needs to SIGSEGV if later read, the entire page needs to disappear.
    //
    // Thus, while (temporarily) allowing unaligned lengths for compatibility, aligning the length
    // should be done by libc.

    let length_aligned = length.next_multiple_of(PAGE_SIZE);
    if length != length_aligned {
        warn!(
            "funmap passed length {:#x} instead of {:#x}",
            length, length_aligned
        );
    }

    let addr_space = AddrSpace::current()?;
    let span = PageSpan::validate_nonempty(VirtualAddress::new(virtual_address), length_aligned)
        .ok_or(Error::new(EINVAL))?;
    let unpin = false;
    let notify = addr_space.munmap(span, unpin, token)?;
    handle_notify_files(notify, token);

    Ok(0)
}

pub fn mremap(
    old_address: usize,
    old_size: usize,
    new_address: usize,
    new_size: usize,
    flags: usize,
    token: &mut CleanLockToken,
) -> Result<usize> {
    if !old_address.is_multiple_of(PAGE_SIZE)
        || !old_size.is_multiple_of(PAGE_SIZE)
        || !new_address.is_multiple_of(PAGE_SIZE)
        || !new_size.is_multiple_of(PAGE_SIZE)
    {
        return Err(Error::new(EINVAL));
    }
    if old_size == 0 || new_size == 0 {
        return Err(Error::new(EINVAL));
    }

    let old_base = Page::containing_address(VirtualAddress::new(old_address));
    let new_base = Page::containing_address(VirtualAddress::new(new_address));

    let mremap_flags = MremapFlags::from_bits_truncate(flags);
    let prot_flags = MapFlags::from_bits_truncate(flags)
        & (MapFlags::PROT_READ | MapFlags::PROT_WRITE | MapFlags::PROT_EXEC);

    let map_flags = if mremap_flags.contains(MremapFlags::FIXED_REPLACE) {
        MapFlags::MAP_FIXED
    } else if mremap_flags.contains(MremapFlags::FIXED) {
        MapFlags::MAP_FIXED_NOREPLACE
    } else {
        MapFlags::empty()
    } | prot_flags;

    let addr_space = AddrSpace::current()?;
    let src_span = PageSpan::new(old_base, old_size.div_ceil(PAGE_SIZE));
    let new_page_count = new_size.div_ceil(PAGE_SIZE);
    let fixed = map_flags.contains(MapFlags::MAP_FIXED)
        || map_flags.contains(MapFlags::MAP_FIXED_NOREPLACE);
    let requested_dst_base = (new_address != 0 || fixed).then_some(new_base);

    if mremap_flags.contains(MremapFlags::KEEP_OLD) {
        // TODO: This is a hack! Find a better interface for replacing this, perhaps a capability
        // for non-CoW-borrowed i.e. owned frames, that can be inserted into address spaces.
        if new_page_count != 1 {
            return Err(Error::new(EOPNOTSUPP));
        }

        let raii_frame = addr_space.borrow_frame_enforce_rw_allocated(src_span.base, token)?;

        let mut token = token.token();
        let base = addr_space.acquire_write(token.downgrade()).mmap(
            &addr_space,
            requested_dst_base,
            NonZeroUsize::new(1).expect("value specified is not zero"),
            map_flags,
            None,
            |page, page_flags, mapper, flusher| {
                let frame = raii_frame.take();
                // XXX: add_ref(RefKind::Shared) is internally done by borrow_frame_enforce_rw_allocated(src_span.base).
                // The page does not get unref-ed as we call take() on the `raii_frame`.
                unsafe {
                    mapper
                        .map_phys(page.start_address(), frame.base(), page_flags, 0)
                        .ok_or(Error::new(ENOMEM))?
                        .ignore();

                    flusher.queue(frame, None, TlbShootdownActions::NEW_MAPPING);
                }

                Ok(Grant::allocated_one_page_nomap(page, page_flags))
            },
        )?;

        Ok(base.start_address().data())
    } else {
        let mut notify_files = UnmapVec::new();
        let base = addr_space.acquire_write(token.downgrade()).r#move(
            &addr_space,
            None,
            src_span,
            requested_dst_base,
            new_page_count,
            map_flags,
            Some(&mut notify_files),
        )?;
        handle_notify_files(notify_files, token);

        Ok(base.start_address().data())
    }
}

pub fn lseek(fd: FileHandle, pos: i64, whence: usize, token: &mut CleanLockToken) -> Result<usize> {
    let (fsize, desc) = file_op_generic_ext(
        fd,
        token,
        |desc_arc, desc| (desc_arc.clone(), desc.number),
        |scheme, (desc_arc, desc_num), token| {
            Ok(if whence == SEEK_END {
                (Some(scheme.fsize(desc_num, token)?), desc_arc)
            } else {
                (None, desc_arc)
            })
        },
    )?;

    let mut guard = desc.write(token.token());

    let new_pos = match whence {
        SEEK_SET => pos,
        SEEK_CUR => pos
            .checked_add_unsigned(guard.offset)
            .ok_or(Error::new(EOVERFLOW))?,
        SEEK_END => pos
            .checked_add_unsigned(fsize.expect("fsize not None as whence is SEEK_END"))
            .ok_or(Error::new(EOVERFLOW))?,
        _ => return Err(Error::new(EINVAL)),
    };
    guard.offset = new_pos.try_into().map_err(|_| Error::new(EINVAL))?;

    Ok(guard.offset as usize)
}
pub fn sys_read(fd: FileHandle, buf: UserSliceWo, token: &mut CleanLockToken) -> Result<usize> {
    let (bytes_read, desc_arc) = file_op_generic_ext(
        fd,
        token,
        |desc_arc, desc| {
            let positioned = desc.internal_flags.contains(InternalFlags::POSITIONED);
            (
                positioned.then(|| desc_arc.clone()),
                desc.number,
                desc.offset as u64,
                desc.flags,
                positioned,
            )
        },
        |scheme, (desc_arc, desc_number, desc_offset, desc_flags, positioned), token| {
            let offset = if positioned { desc_offset } else { u64::MAX };
            Ok((
                scheme.kreadoff(desc_number, buf, offset, desc_flags, desc_flags, token)?,
                desc_arc,
            ))
        },
    )?;
    if let Some(desc_arc) = desc_arc {
        let offset = &mut desc_arc.write(token.token()).offset;
        *offset = offset.saturating_add(bytes_read as u64)
    }
    Ok(bytes_read)
}
pub fn sys_write(fd: FileHandle, buf: UserSliceRo, token: &mut CleanLockToken) -> Result<usize> {
    let (bytes_written, desc_arc) = file_op_generic_ext(
        fd,
        token,
        |desc_arc, desc| {
            let positioned = desc.internal_flags.contains(InternalFlags::POSITIONED);
            (
                positioned.then(|| desc_arc.clone()),
                desc.number,
                desc.offset as u64,
                desc.flags,
                positioned,
            )
        },
        |scheme, (desc_arc, desc_number, desc_offset, desc_flags, positioned), token| {
            let offset = if positioned { desc_offset } else { u64::MAX };
            Ok((
                scheme.kwriteoff(desc_number, buf, offset, desc_flags, desc_flags, token)?,
                desc_arc,
            ))
        },
    )?;
    if let Some(desc_arc) = desc_arc {
        let offset = &mut desc_arc.write(token.token()).offset;
        *offset = offset.saturating_add(bytes_written as u64)
    }
    Ok(bytes_written)
}

#[cfg(test)]
mod fd_ownership_tests {
    use super::{accept_exclusive_fd_batch, close_consumed_call_descriptors};
    use crate::{
        context::file::{
            close_observer, FileDescription, FileDescriptor, InternalFlags, KernelSchemeRef,
            LockedFileDescription,
        },
        scheme::KernelSchemes,
        sync::{CleanLockToken, RwLock, L6},
    };
    use alloc::sync::Arc;
    use syscall::{data::GlobalSchemes, error::EIO};

    fn time_description(token: &mut CleanLockToken) -> Arc<LockedFileDescription> {
        close_observer::install_mock_percpu();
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
    fn fd_exclusive_rejection_closes_the_submitted_batch() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let submitted = alloc::vec![Arc::clone(&description), Arc::clone(&description)];

        let error = accept_exclusive_fd_batch(submitted, &mut token)
            .expect_err("shared descriptor batch must fail FD_EXCLUSIVE");
        assert_eq!(error.errno, syscall::error::EBUSY);
        assert_eq!(close_observer::snapshot(), (2, 2, 2, 2, 0, 0));

        FileDescriptor { description }
            .close(&mut token)
            .expect("close final descriptor owner");
        assert_eq!(close_observer::snapshot(), (3, 3, 3, 1, 1, 1));
    }

    #[test]
    fn fd_exclusive_accepts_a_uniquely_owned_descriptor() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);

        let accepted = accept_exclusive_fd_batch(alloc::vec![description], &mut token)
            .expect("uniquely-owned descriptor batch must satisfy FD_EXCLUSIVE");
        assert_eq!(accepted.len(), 1);

        FileDescriptor {
            description: accepted.into_iter().next().unwrap(),
        }
        .close(&mut token)
        .expect("close accepted descriptor");
    }

    #[test]
    fn consume_closes_descriptors_even_when_scheme_call_fails() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let description = time_description(&mut token);
        let _observer = close_observer::watch(&description);
        let target_file = Arc::clone(&description);
        let consumed = alloc::vec![
            FileDescriptor {
                description: Arc::clone(&description),
            },
            FileDescriptor { description },
        ];

        let result = close_consumed_call_descriptors(
            Err(syscall::error::Error::new(EIO)),
            target_file,
            consumed,
            &mut token,
        );

        assert_eq!(result.unwrap_err().errno, EIO);
        assert_eq!(close_observer::snapshot(), (2, 2, 2, 1, 1, 1));
    }
}
