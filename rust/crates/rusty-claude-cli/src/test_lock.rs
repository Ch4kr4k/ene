//! One lock for tests that change process-wide state (environment
//! variables, the current directory). It is re-entrant: a test holding it
//! can call helpers that take it again. Separate locks for the environment
//! and the current directory let such tests interleave, so a parser test
//! could read another test's temporary project.

use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::ThreadId;

/// The owning thread and how many guards it holds.
static STATE: Mutex<(Option<ThreadId>, usize)> = Mutex::new((None, 0));
static FREED: Condvar = Condvar::new();

pub(crate) struct Guard(());

pub(crate) fn lock() -> Guard {
    let me = std::thread::current().id();
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    while state.0.is_some_and(|owner| owner != me) {
        state = FREED.wait(state).unwrap_or_else(PoisonError::into_inner);
    }
    state.0 = Some(me);
    state.1 += 1;
    Guard(())
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        state.1 -= 1;
        if state.1 == 0 {
            state.0 = None;
            FREED.notify_all();
        }
    }
}
