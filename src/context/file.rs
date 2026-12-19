//! File structs

use crate::{
    event,
    scheme::{
        user::{UserInner, UserScheme},
        KernelSchemes,
    },
    sync::{CleanLockToken, RwLock, L6},
    syscall::error::Result,
};
use alloc::sync::{Arc, Weak};
use syscall::{schemev2::NewFdFlags, Error, GlobalSchemes, RwFlags, ENODEV, O_APPEND, O_NONBLOCK};

pub type LockedFileDescription = RwLock<L6, FileDescription>;

#[derive(Clone, Debug)]
pub enum KernelSchemeRef {
    SchemeMgr,
    Global(GlobalSchemes),
    User(Weak<UserInner>),
    #[cfg(test)]
    TestKfunmap(Arc<crate::scheme::TestKfunmapScheme>),
}
impl KernelSchemeRef {
    pub fn upgrade(&self) -> Result<KernelSchemes> {
        Ok(match self {
            Self::SchemeMgr => KernelSchemes::SchemeMgr,
            Self::Global(gl) => KernelSchemes::Global(*gl),
            Self::User(u) => {
                KernelSchemes::User(UserScheme::new(u.upgrade().ok_or(Error::new(ENODEV))?))
            }
            #[cfg(test)]
            Self::TestKfunmap(scheme) => KernelSchemes::TestKfunmap(Arc::clone(scheme)),
        })
    }
    #[inline]
    pub fn same_ref_as(&self, other: &KernelSchemes) -> bool {
        match (self, other) {
            (Self::SchemeMgr, KernelSchemes::SchemeMgr) => true,
            (Self::Global(gl1), KernelSchemes::Global(gl2)) => gl1 == gl2,
            (Self::User(weak), KernelSchemes::User(user)) => {
                Weak::as_ptr(weak) == Arc::as_ptr(&user.inner)
            }
            #[cfg(test)]
            (Self::TestKfunmap(scheme), KernelSchemes::TestKfunmap(other)) => {
                Arc::ptr_eq(scheme, other)
            }
            _ => false,
        }
    }
}

/// A file description, as defined in e.g. POSIX.
//
// TODO: Consider "rotating" the way these are stored so that there's one big file description
// array/radix tree per scheme. That would improve efficiency in part because `scheme_ref` would be
// implicit. The scheme can be pointed to either by aligning-down the pointers or in the
// `PageInfo`s. Another advantage is that `number` can be typed into e.g. `Arc<T>`, improving code
// clarity and likely performance as redundant slabs/hashmaps can be eliminated.
#[derive(Clone, Debug)]
pub struct FileDescription {
    /// The current file offset (seek)
    // XXX: This is stored in the kernel because of the nowadays rather stupid design decision of
    // POSIX to associate the file cursor with *file descriptions* rather than *file descriptors*.
    // This makes it much harder to move that state to userspace as POSIX applications can
    // technically expect this cursor to be updated across multiple fork children whose address
    // spaces can have diverged for long. It would be good to either work around that, or find
    // another use for this field for the other 99% of cases in practice.
    pub offset: u64,
    /// The scheme that this file refers to
    pub scheme_ref: KernelSchemeRef,
    /// An arbitrary identifier chosen by the scheme to distinguish between file descriptions it
    /// provides.
    pub number: usize,
    /// The flags passed to open or fcntl(SETFL)
    pub flags: u32,
    pub internal_flags: InternalFlags,
}
bitflags! {
    #[derive(Clone, Copy, Debug)]
    pub struct InternalFlags: u32 {
        const POSITIONED = 1 << 0;
        const NOTIFY_ON_NEXT_DETACH = 1 << 1;
    }
}
impl FileDescription {
    pub fn rw_flags(flags: u32, rw: RwFlags) -> u32 {
        let mut ret = flags & !(O_NONBLOCK | O_APPEND) as u32;
        if rw.contains(RwFlags::APPEND) {
            ret |= O_APPEND as u32;
        }
        if rw.contains(RwFlags::NONBLOCK) {
            ret |= O_NONBLOCK as u32;
        }
        ret
    }
}
impl InternalFlags {
    pub fn from_extra0(fl: u8) -> Option<Self> {
        Some(
            NewFdFlags::from_bits(fl)?
                .iter()
                .map(|fd| {
                    if fd == NewFdFlags::POSITIONED {
                        Self::POSITIONED
                    } else {
                        Self::empty()
                    }
                })
                .collect(),
        )
    }
}

/// A file descriptor
#[derive(Clone, Debug)]
#[must_use = "File descriptors must be closed"]
pub struct FileDescriptor {
    /// Corresponding file description
    pub description: Arc<LockedFileDescription>,
}

impl FileDescription {
    /// Try closing a file, although at this point the description will be destroyed anyway, if
    /// doing so fails.
    pub fn try_close(
        self,
        token: &mut CleanLockToken,
        #[cfg(test)] description_ptr: usize,
    ) -> Result<()> {
        let scheme = self.scheme_ref.upgrade()?;
        event::unregister_file(scheme.scheme_id(), self.number, token);

        let result = scheme.close(self.number, token);
        #[cfg(test)]
        if result.is_ok() {
            close_observer::record_scheme_close_completed(description_ptr);
        }
        result
    }
}

impl FileDescriptor {
    pub fn close(self, token: &mut CleanLockToken) -> Result<()> {
        #[cfg(test)]
        let description_ptr = Arc::as_ptr(&self.description) as usize;
        #[cfg(test)]
        close_observer::record_descriptor_close(
            description_ptr,
            Arc::strong_count(&self.description),
        );

        {
            let (scheme, number, internal_flags) = {
                let desc = self.description.read(token.token());
                (desc.scheme_ref.upgrade()?, desc.number, desc.internal_flags)
            };
            if internal_flags.contains(InternalFlags::NOTIFY_ON_NEXT_DETACH) {
                #[cfg(test)]
                close_observer::record_detach_attempt(description_ptr);
                scheme.detach(number, token)?;
                #[cfg(test)]
                close_observer::record_detach_completed(description_ptr);
            }
        }

        if let Ok(file) = Arc::try_unwrap(self.description).map(RwLock::into_inner) {
            #[cfg(test)]
            close_observer::record_final_close_attempt(description_ptr);
            file.try_close(
                token,
                #[cfg(test)]
                description_ptr,
            )?;
        }

        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod close_observer {
    use super::LockedFileDescription;
    use alloc::{boxed::Box, sync::Arc};
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use crate::{cpu_set::LogicalCpuId, percpu::PercpuBlock};

    std::thread_local! {
        // CleanLockToken may consult PercpuBlock while it is dropped, after
        // the observer guard itself. Keep the mock CPU alive for the whole
        // test thread rather than tying its lifetime to the observer guard.
        static MOCK_PERCPU_OWNER: std::cell::RefCell<Option<Box<PercpuBlock>>> =
            const { std::cell::RefCell::new(None) };
    }

    // Test-only, pointer-scoped counters. Unrelated kernel tests and descriptor
    // closes cannot affect the observations for the descriptor under test.
    static OBSERVER_LOCKED: AtomicBool = AtomicBool::new(false);
    static OBSERVED_DESCRIPTION: AtomicUsize = AtomicUsize::new(0);
    static DESCRIPTOR_CLOSES: AtomicUsize = AtomicUsize::new(0);
    static DETACHES: AtomicUsize = AtomicUsize::new(0);
    static FINAL_CLOSE_ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
    static DETACH_COMPLETIONS: AtomicUsize = AtomicUsize::new(0);
    static SCHEME_CLOSE_COMPLETIONS: AtomicUsize = AtomicUsize::new(0);
    static FUNMAP_DISPATCHES: AtomicUsize = AtomicUsize::new(0);
    static EXTERNAL_UNPIN_DISPATCHES: AtomicUsize = AtomicUsize::new(0);
    static LAST_ARC_STRONG_COUNT: AtomicUsize = AtomicUsize::new(0);

    pub(crate) struct ObserverGuard;

    pub(crate) fn install_mock_percpu() {
        MOCK_PERCPU_OWNER.with(|owner| {
            let mut owner = owner.borrow_mut();
            if owner.is_none() {
                *owner = Some(Box::new(PercpuBlock::init(LogicalCpuId::new(0))));
            }
            let ptr = owner.as_ref().expect("mock percpu installed").as_ref() as *const PercpuBlock;
            PercpuBlock::set_mock_current(ptr);

            // Context-affine deferred cleanup tests require a real current
            // ContextLock on the mocked CPU.
            let percpu = unsafe { &*ptr };
            let current_missing = { percpu.switch_internals.current_context_raw().is_none() };
            if current_missing {
                let context = Arc::new(crate::context::ContextLock::new(
                    crate::context::context::Context::new_test_context(),
                ));
                unsafe {
                    percpu.switch_internals.set_current_context(context);
                }
            }
        });
    }

    pub(crate) fn watch(description: &Arc<LockedFileDescription>) -> ObserverGuard {
        install_mock_percpu();
        while OBSERVER_LOCKED
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }

        DESCRIPTOR_CLOSES.store(0, Ordering::Relaxed);
        DETACHES.store(0, Ordering::Relaxed);
        FINAL_CLOSE_ATTEMPTS.store(0, Ordering::Relaxed);
        DETACH_COMPLETIONS.store(0, Ordering::Relaxed);
        SCHEME_CLOSE_COMPLETIONS.store(0, Ordering::Relaxed);
        FUNMAP_DISPATCHES.store(0, Ordering::Relaxed);
        EXTERNAL_UNPIN_DISPATCHES.store(0, Ordering::Relaxed);
        LAST_ARC_STRONG_COUNT.store(0, Ordering::Relaxed);
        OBSERVED_DESCRIPTION.store(Arc::as_ptr(description) as usize, Ordering::Release);

        ObserverGuard
    }

    fn is_observed(description_ptr: usize) -> bool {
        OBSERVED_DESCRIPTION.load(Ordering::Acquire) == description_ptr
    }

    pub(super) fn record_descriptor_close(description_ptr: usize, strong_count: usize) {
        if is_observed(description_ptr) {
            DESCRIPTOR_CLOSES.fetch_add(1, Ordering::Relaxed);
            LAST_ARC_STRONG_COUNT.store(strong_count, Ordering::Relaxed);
        }
    }

    pub(super) fn record_detach_attempt(description_ptr: usize) {
        if is_observed(description_ptr) {
            DETACHES.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn record_detach_completed(description_ptr: usize) {
        if is_observed(description_ptr) {
            DETACH_COMPLETIONS.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn record_final_close_attempt(description_ptr: usize) {
        if is_observed(description_ptr) {
            FINAL_CLOSE_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn record_scheme_close_completed(description_ptr: usize) {
        if is_observed(description_ptr) {
            SCHEME_CLOSE_COMPLETIONS.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn record_funmap_dispatch(description_ptr: usize) {
        if is_observed(description_ptr) {
            FUNMAP_DISPATCHES.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn record_external_unpin_dispatch() {
        if OBSERVER_LOCKED.load(Ordering::Acquire)
            && OBSERVED_DESCRIPTION.load(Ordering::Acquire) != 0
        {
            EXTERNAL_UNPIN_DISPATCHES.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn funmap_dispatches() -> usize {
        FUNMAP_DISPATCHES.load(Ordering::Relaxed)
    }

    pub(crate) fn external_unpin_dispatches() -> usize {
        EXTERNAL_UNPIN_DISPATCHES.load(Ordering::Relaxed)
    }

    pub(crate) fn snapshot() -> (usize, usize, usize, usize, usize, usize) {
        (
            DESCRIPTOR_CLOSES.load(Ordering::Relaxed),
            DETACHES.load(Ordering::Relaxed),
            DETACH_COMPLETIONS.load(Ordering::Relaxed),
            LAST_ARC_STRONG_COUNT.load(Ordering::Relaxed),
            FINAL_CLOSE_ATTEMPTS.load(Ordering::Relaxed),
            SCHEME_CLOSE_COMPLETIONS.load(Ordering::Relaxed),
        )
    }

    impl Drop for ObserverGuard {
        fn drop(&mut self) {
            OBSERVED_DESCRIPTION.store(0, Ordering::Release);
            OBSERVER_LOCKED.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{close_observer, FileDescription, FileDescriptor, InternalFlags, KernelSchemeRef};
    use crate::{
        scheme::KernelSchemes,
        sync::{CleanLockToken, RwLock, L6},
    };
    use alloc::sync::Arc;
    use syscall::GlobalSchemes;

    #[test]
    fn shared_descriptor_close_detaches_without_closing_until_last_arc() {
        close_observer::install_mock_percpu();
        let mut token = unsafe { CleanLockToken::new() };
        let scheme = KernelSchemes::Global(GlobalSchemes::Time);
        let number = scheme
            .scheme_root(&mut token)
            .expect("Time scheme root should be created");

        let description = Arc::new(RwLock::<L6, _>::new(FileDescription {
            offset: 0,
            scheme_ref: KernelSchemeRef::Global(GlobalSchemes::Time),
            number,
            flags: 0,
            internal_flags: InternalFlags::NOTIFY_ON_NEXT_DETACH,
        }));
        let _observer = close_observer::watch(&description);

        FileDescriptor {
            description: Arc::clone(&description),
        }
        .close(&mut token)
        .expect("closing a shared descriptor reference should succeed");

        assert_eq!(Arc::strong_count(&description), 1);
        assert_eq!(close_observer::snapshot(), (1, 1, 1, 2, 0, 0));

        FileDescriptor { description }
            .close(&mut token)
            .expect("closing the final descriptor reference should succeed");

        assert_eq!(close_observer::snapshot(), (2, 2, 2, 1, 1, 1));
    }
}
