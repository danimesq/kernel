//! Lock-free queue for destructors that need a caller-owned CleanLockToken.
//!
//! A Rust `Drop::drop` method cannot receive the token that owns the current
//! lock-ordering scope. Such destructors move their resources into this queue;
//! the next CleanLockToken drop drains it while that token is still valid.
//!
//! This queue is intentionally limited to cleanup work that is safe to execute
//! on any kernel CPU. Context-affine cleanup must not be submitted here.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::sync::CleanLockToken;

type Cleanup = Box<dyn FnOnce(&mut CleanLockToken) + Send + 'static>;

struct Node {
    next: *mut Node,
    cleanup: Option<Cleanup>,
}

// The raw pointer is only the intrusive link in the atomic MPSC stack. The
// payload is Send, and publication/removal is synchronized by HEAD.
unsafe impl Send for Node {}

static HEAD: AtomicPtr<Node> = AtomicPtr::new(core::ptr::null_mut());

/// Enqueue cleanup to run when a CleanLockToken next leaves scope.
pub fn defer(cleanup: impl FnOnce(&mut CleanLockToken) + Send + 'static) {
    let node = Box::into_raw(Box::new(Node {
        next: core::ptr::null_mut(),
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

/// Drain every task currently queued, including tasks enqueued by a task being
/// drained. Multiple CPUs may drain independent detached batches concurrently.
pub fn drain(token: &mut CleanLockToken) {
    loop {
        let mut node = HEAD.swap(core::ptr::null_mut(), Ordering::Acquire);
        if node.is_null() {
            return;
        }

        while !node.is_null() {
            // SAFETY: this node was detached from HEAD exactly once by swap.
            let mut owned = unsafe { Box::from_raw(node) };
            node = owned.next;

            if let Some(cleanup) = owned.cleanup.take() {
                cleanup(token);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{defer, drain};
    use crate::sync::CleanLockToken;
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

        // The root token's Drop is the normal production drain point.
        drop(unsafe { CleanLockToken::new() });
        assert_eq!(completed.load(Ordering::SeqCst), PRODUCERS);
    }
}
