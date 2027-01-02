//! A process-wide limit on how many sub-agents run at once.
//!
//! One [`AgentLimiter`] caps the agents of every kind — workflow, background,
//! foreground and the ones started from an `ExecuteCode` script — at
//! `agents.maxParallel` (default 6). An agent takes a [`Permit`] before it
//! runs and the permit is released when it is dropped, so a success, an error,
//! an abort or a panic all free the slot. Extra agents wait in order; nobody
//! fails for lack of a slot.
//!
//! The one deadlock to avoid is a parent that holds a permit while it blocks
//! waiting for its own child: at `maxParallel = 1` the child could never get a
//! slot. [`relax`] solves it — a thread that already holds a permit gives it
//! back for the duration of the blocking wait and takes one again afterwards,
//! so the child it is waiting on can run. The main conversation holds no
//! permit; only sub-agents do.

use std::cell::{Cell, RefCell};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

/// The default `agents.maxParallel`.
pub const DEFAULT_MAX_PARALLEL: usize = 6;
/// The range `agents.maxParallel` is clamped to.
pub const MIN_MAX_PARALLEL: usize = 1;
pub const MAX_MAX_PARALLEL: usize = 64;

thread_local! {
    /// Permits held by the current thread, so [`relax`] knows whether this
    /// thread is a permit holder that must step aside while it waits.
    static HELD: Cell<usize> = const { Cell::new(0) };
    /// A cancel check for whatever is driving this thread (e.g. a workflow's
    /// stop), so a queued agent here leaves the queue when its owner stops.
    static THREAD_CANCEL: RefCell<Option<Box<dyn Fn() -> bool>>> = const { RefCell::new(None) };
}

/// Sets a cancel check for the current thread until the returned guard drops.
/// A thread about to run agents (a workflow's) sets this so its queued agents
/// are dequeued when it is stopped.
#[must_use]
pub fn set_thread_cancel(check: Box<dyn Fn() -> bool>) -> CancelGuard {
    THREAD_CANCEL.with(|cell| *cell.borrow_mut() = Some(check));
    CancelGuard(())
}

/// Clears the current thread's cancel check on drop.
pub struct CancelGuard(());

impl Drop for CancelGuard {
    fn drop(&mut self) {
        THREAD_CANCEL.with(|cell| *cell.borrow_mut() = None);
    }
}

fn thread_cancelled() -> bool {
    THREAD_CANCEL.with(|cell| cell.borrow().as_ref().is_some_and(|check| check()))
}

#[derive(Debug)]
struct State {
    capacity: usize,
    in_use: usize,
    waiting: usize,
}

/// A counting limiter: at most `capacity` permits are out at once.
#[derive(Debug)]
pub struct AgentLimiter {
    state: Mutex<State>,
    freed: Condvar,
}

/// Returned by [`AgentLimiter::acquire`] when the wait was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AgentLimiter {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(State {
                capacity: capacity.clamp(MIN_MAX_PARALLEL, MAX_MAX_PARALLEL),
                in_use: 0,
                waiting: 0,
            }),
            freed: Condvar::new(),
        }
    }

    /// Changes the limit. Raising it wakes waiters; lowering it lets the
    /// agents already running finish, then holds the new, lower number.
    pub fn set_capacity(&self, capacity: usize) {
        let mut state = lock(&self.state);
        state.capacity = capacity.clamp(MIN_MAX_PARALLEL, MAX_MAX_PARALLEL);
        drop(state);
        self.freed.notify_all();
    }

    /// Running agents and the number waiting for a slot, for the UI.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        let state = lock(&self.state);
        (state.in_use, state.waiting)
    }

    /// The current limit.
    #[must_use]
    pub fn capacity(&self) -> usize {
        lock(&self.state).capacity
    }

    /// Waits for a slot and takes it. `cancelled` is polled while waiting (for
    /// a queued agent that is stopped); when it returns `true` the wait ends
    /// with [`Cancelled`] and the queue entry is removed.
    pub fn acquire(
        &self,
        cancelled: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<Permit<'_>, Cancelled> {
        let mut state = lock(&self.state);
        state.waiting += 1;
        let result = loop {
            if cancelled.is_some_and(|check| check()) || thread_cancelled() {
                break Err(Cancelled);
            }
            if state.in_use < state.capacity {
                state.in_use += 1;
                break Ok(());
            }
            // A timeout so a cancel is noticed even without a notify.
            state = self
                .freed
                .wait_timeout(state, Duration::from_millis(100))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        state.waiting -= 1;
        drop(state);
        result.map(|()| {
            HELD.with(|held| held.set(held.get() + 1));
            Permit { limiter: self }
        })
    }

    fn release_one(&self) {
        let mut state = lock(&self.state);
        state.in_use = state.in_use.saturating_sub(1);
        drop(state);
        self.freed.notify_one();
    }

    fn reacquire_one(&self) {
        let mut state = lock(&self.state);
        while state.in_use >= state.capacity {
            state = self
                .freed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.in_use += 1;
    }

    /// Runs `body`, giving back this thread's permit for its duration if it
    /// holds one. Wrap a blocking wait on a child agent in this so the parent
    /// does not hold the slot the child needs (the no-deadlock rule).
    pub fn relax<R>(&self, body: impl FnOnce() -> R) -> R {
        if HELD.with(Cell::get) == 0 {
            return body();
        }
        self.release_one();
        HELD.with(|held| held.set(held.get() - 1));
        // Restore the permit even if `body` unwinds.
        let restore = RestoreOnDrop { limiter: self };
        let out = body();
        drop(restore);
        out
    }
}

/// Re-takes a permit for the thread when a [`AgentLimiter::relax`] body ends.
struct RestoreOnDrop<'a> {
    limiter: &'a AgentLimiter,
}

impl Drop for RestoreOnDrop<'_> {
    fn drop(&mut self) {
        self.limiter.reacquire_one();
        HELD.with(|held| held.set(held.get() + 1));
    }
}

/// A held slot. Dropping it frees the slot — on success, error, abort or
/// panic alike.
#[derive(Debug)]
pub struct Permit<'a> {
    limiter: &'a AgentLimiter,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.limiter.release_one();
        HELD.with(|held| held.set(held.get().saturating_sub(1)));
    }
}

/// The one limiter every sub-agent shares.
#[must_use]
pub fn global_agent_limiter() -> &'static AgentLimiter {
    static LIMITER: OnceLock<AgentLimiter> = OnceLock::new();
    LIMITER.get_or_init(|| AgentLimiter::new(DEFAULT_MAX_PARALLEL))
}

/// Sets the global limiter's capacity from settings (already validated to
/// 1..=64). Safe to call on every config load.
pub fn configure_global(max_parallel: usize) {
    lock(&LIMITS).0 = max_parallel;
    fit_global();
}

/// The configured number, and a lower one the execution mode asks for.
static LIMITS: Mutex<(usize, Option<usize>)> = Mutex::new((DEFAULT_MAX_PARALLEL, None));

/// Lets no more than `most` agents run at once, whatever the settings allow;
/// `None` goes back to those.
pub(crate) fn hold_to(most: Option<usize>) {
    lock(&LIMITS).1 = most;
    fit_global();
}

fn fit_global() {
    let (configured, most) = *lock(&LIMITS);
    let capacity = most.map_or(configured, |most| most.min(configured));
    if global_agent_limiter().capacity() != capacity {
        global_agent_limiter().set_capacity(capacity);
    }
}

/// [`AgentLimiter::relax`] on the global limiter.
pub fn relax<R>(body: impl FnOnce() -> R) -> R {
    global_agent_limiter().relax(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn a_permit_is_freed_on_drop_and_the_count_falls() {
        let limiter = AgentLimiter::new(2);
        {
            let _a = limiter.acquire(None).expect("a");
            let _b = limiter.acquire(None).expect("b");
            assert_eq!(limiter.counts().0, 2);
        }
        assert_eq!(limiter.counts(), (0, 0));
    }

    #[test]
    fn a_slot_is_freed_even_when_the_agent_panics() {
        let limiter = Arc::new(AgentLimiter::new(1));
        let clone = Arc::clone(&limiter);
        let joined = thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _permit = clone.acquire(None).expect("permit");
                panic!("boom");
            }));
            assert!(result.is_err());
        });
        joined.join().expect("thread");
        assert_eq!(limiter.counts().0, 0, "the panicked agent freed its slot");
    }

    #[test]
    fn the_limit_holds_and_an_extra_agent_waits_then_proceeds() {
        let limiter = Arc::new(AgentLimiter::new(1));
        let held = limiter.acquire(None).expect("held");
        let clone = Arc::clone(&limiter);
        let got = Arc::new(AtomicBool::new(false));
        let got_clone = Arc::clone(&got);
        let waiter = thread::spawn(move || {
            let _permit = clone.acquire(None).expect("permit");
            got_clone.store(true, Ordering::SeqCst);
        });
        // Give the waiter time to queue.
        thread::sleep(Duration::from_millis(150));
        assert!(!got.load(Ordering::SeqCst), "the second agent must wait");
        assert_eq!(limiter.counts().1, 1, "one waiting");
        drop(held);
        waiter.join().expect("waiter");
        assert!(got.load(Ordering::SeqCst), "it proceeds once a slot frees");
    }

    #[test]
    fn a_queued_agent_can_be_cancelled_out_of_the_queue() {
        let limiter = AgentLimiter::new(1);
        let _held = limiter.acquire(None).expect("held");
        let cancel = AtomicBool::new(true);
        let check = || cancel.load(Ordering::SeqCst);
        let result = limiter.acquire(Some(&check));
        assert_eq!(result.err(), Some(Cancelled));
        assert_eq!(
            limiter.counts(),
            (1, 0),
            "the cancelled waiter left the queue"
        );
    }

    #[test]
    fn a_parent_waiting_on_its_child_does_not_deadlock_at_one() {
        // maxParallel = 1: the parent holds the only slot, then relaxes to run
        // a child that needs that slot. Without relax this would hang forever.
        let limiter = Arc::new(AgentLimiter::new(1));
        let clone = Arc::clone(&limiter);
        let done = Arc::new(AtomicBool::new(false));
        let done_clone = Arc::clone(&done);
        let worker = thread::spawn(move || {
            let _parent = clone.acquire(None).expect("parent");
            clone.relax(|| {
                let _child = clone.acquire(None).expect("child");
            });
            done_clone.store(true, Ordering::SeqCst);
        });
        // It must finish quickly, not hang.
        thread::sleep(Duration::from_millis(500));
        assert!(
            done.load(Ordering::SeqCst),
            "nested agent completed, no deadlock"
        );
        worker.join().expect("worker");
        assert_eq!(limiter.counts(), (0, 0));
    }

    #[test]
    fn a_thread_cancel_dequeues_a_waiter() {
        let limiter = AgentLimiter::new(1);
        let _held = limiter.acquire(None).expect("held");
        let guard = set_thread_cancel(Box::new(|| true));
        let result = limiter.acquire(None);
        drop(guard);
        assert_eq!(
            result.err(),
            Some(Cancelled),
            "the thread cancel dequeued it"
        );
        assert_eq!(limiter.counts(), (1, 0));
    }

    #[test]
    fn relax_restores_the_parent_permit_afterwards() {
        let limiter = AgentLimiter::new(2);
        let _parent = limiter.acquire(None).expect("parent");
        limiter.relax(|| {});
        assert_eq!(limiter.counts().0, 1, "the parent holds its slot again");
    }
}
