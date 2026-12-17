//! Deferred teardown queue for destructors that need a caller-owned CleanLockToken.
//!
//! A Rust `Drop::drop` method cannot receive the token that owns the current
//! lock-ordering scope. Such destructors move their resources into this queue.
//! Context-dependent work is bound to the ContextLock current at enqueue time;
//! context-independent work may be run by any current context.

use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::{context::ContextLock, sync::CleanLockToken};

type Cleanup = Box<dyn FnOnce(&mut CleanLockToken) + Send + 'static>;

struct Node {
    next: *mut Node,
    owner: Option<Arc<ContextLock>>,
    cleanup: Option<Cleanup>,
}

// The raw pointer is the intrusive link in the atomic MPSC stack. The payload
// is Send and publication/removal is synchronized by HEAD.
unsafe impl Send for Node {}

static HEAD: AtomicPtr<Node> = AtomicPtr::new(core::ptr::null_mut());

fn push(
    owner: Option<Arc<ContextLock>>,
    cleanup: impl FnOnce(&mut CleanLockToken) + Send + 'static,
) {
    let node = Box::into_raw(Box::new(Node {
        next: core::ptr::null_mut(),
        owner,
        cleanup: Some(Box::new(cleanup)),
    }));

    let mut head = HEAD.load(Ordering::Relaxed);
    loop {
        // SAFETY: node is exclusively owned until the successful CAS publishes it.
        unsafe {
            (*node).next = head;
        }

        match HEAD.compare_exchange_weak(head, node, Ordering::Release, Ordering::Relaxed) {
            Ok(_) => return,
            Err(actual) => head = actual,
        }
    }
}

/// Enqueue context-independent work that may be drained by any valid token.
///
/// Use this only when the cleanup does not depend on `context::current()`.
pub fn defer(cleanup: impl FnOnce(&mut CleanLockToken) + Send + 'static) {
    push(None, cleanup);
}

/// Enqueue cleanup to run with a valid token in the ContextLock current at
/// destruction time. The queue retains that context until the cleanup runs.
pub fn defer_current(cleanup: impl FnOnce(&mut CleanLockToken) + Send + 'static) {
    let owner = {
        let current = crate::context::try_current();
        current
            .as_ref()
            .map(Arc::clone)
            .expect("context-affine deferred cleanup requires a current context")
    };
    push(Some(owner), cleanup);
}

/// Enqueue cleanup for an explicit context. This is useful for tests and for
/// teardown paths that already retain the originating ContextLock.
pub fn defer_for(
    owner: Arc<ContextLock>,
    cleanup: impl FnOnce(&mut CleanLockToken) + Send + 'static,
) {
    push(Some(owner), cleanup);
}

/// Drain context-independent tasks and tasks owned by the current context.
///
/// Tasks belonging to another context are requeued. The loop also drains tasks
/// enqueued by callbacks in the same context. Multiple CPUs may detach and
/// drain independent batches concurrently.
pub fn drain(token: &mut CleanLockToken) {
    loop {
        let mut node = HEAD.swap(core::ptr::null_mut(), Ordering::Acquire);
        if node.is_null() {
            return;
        }

        let mut pending_head = core::ptr::null_mut();
        let mut pending_tail = core::ptr::null_mut();
        let mut did_work = false;
        let mut current_checked = false;
        let mut current_context: Option<Arc<ContextLock>> = None;

        while !node.is_null() {
            // SAFETY: this node was detached from HEAD exactly once by swap.
            let mut owned = unsafe { Box::from_raw(node) };
            node = owned.next;

            let may_run = match owned.owner.as_ref() {
                None => true,
                Some(owner) => {
                    if !current_checked {
                        let current = crate::context::try_current();
                        current_context = current.as_ref().map(Arc::clone);
                        current_checked = true;
                    }
                    current_context
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, owner))
                }
            };

            if may_run {
                if let Some(cleanup) = owned.cleanup.take() {
                    cleanup(token);
                }
                did_work = true;
            } else {
                // Keep ownership of the node and prepend it to a private list.
                // It will be republished atomically after the detached batch.
                owned.next = pending_head;
                let raw = Box::into_raw(owned);
                if pending_head.is_null() {
                    pending_tail = raw;
                }
                pending_head = raw;
            }
        }

        if !pending_head.is_null() {
            let mut head = HEAD.load(Ordering::Relaxed);
            loop {
                // SAFETY: pending_tail is the final node in our private chain.
                unsafe {
                    (*pending_tail).next = head;
                }
                match HEAD.compare_exchange_weak(
                    head,
                    pending_head,
                    Ordering::Release,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => head = actual,
                }
            }
        }

        // If only other contexts' tasks were present, stop rather than
        // repeatedly detaching and republishing the same nodes.
        if !did_work {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{defer, defer_for, drain};
    use crate::{
        context::{file::close_observer, Context, ContextLock},
        percpu::PercpuBlock,
        sync::CleanLockToken,
    };
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn drain_also_processes_tasks_enqueued_by_cleanup() {
        let completed = Arc::new(AtomicUsize::new(0));
        let mut token = unsafe { CleanLockToken::new() };

        let nested_completed = Arc::clone(&completed);
        defer(move |_| {
            nested_completed.fetch_add(1, Ordering::SeqCst);
            let final_completed = Arc::clone(&nested_completed);
            defer(move |_| {
                final_completed.fetch_add(1, Ordering::SeqCst);
            });
        });

        drain(&mut token);
        assert_eq!(completed.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn concurrent_producers_are_drained_exactly_once() {
        use std::sync::{Arc as StdArc, Barrier};

        const PRODUCERS: usize = 8;
        let completed = Arc::new(AtomicUsize::new(0));
        let start = StdArc::new(Barrier::new(PRODUCERS + 1));
        let mut workers = Vec::new();

        for _ in 0..PRODUCERS {
            let completed = Arc::clone(&completed);
            let start = StdArc::clone(&start);
            workers.push(std::thread::spawn(move || {
                start.wait();
                defer(move |_| {
                    completed.fetch_add(1, Ordering::SeqCst);
                });
            }));
        }

        start.wait();
        for worker in workers {
            worker.join().expect("deferred producer must finish");
        }

        // These tasks are explicitly context-independent.
        drop(unsafe { CleanLockToken::new() });
        assert_eq!(completed.load(Ordering::SeqCst), PRODUCERS);
    }

    #[test]
    fn context_owned_tasks_wait_for_their_originating_context() {
        close_observer::install_mock_percpu();
        let original_context = {
            let current = crate::context::try_current();
            Arc::clone(current.as_ref().expect("mock current context installed"))
        };
        let other_context = Arc::new(ContextLock::new(Context::new_test_context()));
        let completed = Arc::new(AtomicUsize::new(0));
        let task_completed = Arc::clone(&completed);

        defer_for(Arc::clone(&other_context), move |_| {
            task_completed.fetch_add(1, Ordering::SeqCst);
        });

        let mut token = unsafe { CleanLockToken::new() };
        drain(&mut token);
        assert_eq!(completed.load(Ordering::SeqCst), 0);

        unsafe {
            PercpuBlock::current()
                .switch_internals
                .set_current_context(Arc::clone(&other_context));
        }
        drain(&mut token);
        assert_eq!(completed.load(Ordering::SeqCst), 1);

        unsafe {
            PercpuBlock::current()
                .switch_internals
                .set_current_context(original_context);
        }
    }
}
