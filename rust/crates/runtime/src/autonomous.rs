//! An autonomous run (`--autonomous`, `/autonomous`): nothing stops to ask
//! the user, destructive commands included. Off by default, and only for
//! this process: no settings file can turn it on. What is forbidden (`deny`
//! rules, `autoMode.hard_deny`, denied tools, hooks) stays forbidden.

use std::sync::atomic::{AtomicBool, Ordering};

static AUTONOMOUS: AtomicBool = AtomicBool::new(false);

/// Whether questions are answered with yes instead of being asked. For tool
/// calls that holds in every mode but read-only: see `approvals::is_approved`.
#[must_use]
pub fn is_autonomous() -> bool {
    AUTONOMOUS.load(Ordering::Relaxed)
}

pub fn set_autonomous(on: bool) {
    AUTONOMOUS.store(on, Ordering::Relaxed);
}

/// What the model is told when it asks the user something.
pub const NOBODY_ANSWERS: &str = "This is an autonomous run: the user is not answering questions. Decide yourself, taking the safest option that still does what the user asked for, go on, and say in your final answer what you decided.";
