//! The session's own hooks (`SessionStart`, `SessionEnd`, `Stop`,
//! `PreCompact`; see [`runtime::HookRunner`]) and the saved memories that
//! go with a prompt. `SubagentStop` runs where sub-agents do, in the tools
//! crate.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[allow(clippy::wildcard_imports)]
use crate::*;
pub(crate) use ene_session::session_hooks::*;

/// Messages from other sessions the user has not been shown yet.
static ARRIVED: Mutex<Vec<runtime::live_sessions::Received>> = Mutex::new(Vec::new());

/// Keeps `message` for [`show_messages`].
pub(crate) fn keep_message(message: runtime::live_sessions::Received) {
    ARRIVED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(message);
}

/// Shows the messages that arrived from other sessions; false when there
/// are none.
pub(crate) fn show_messages() -> bool {
    let arrived = std::mem::take(
        &mut *ARRIVED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    for message in &arrived {
        let mut lines = message_lines(message).into_iter();
        let head = lines.next().unwrap_or_default();
        println!("  {TOOL_DIM_STYLE}⎿{STYLE_RESET} {head}");
        for line in lines {
            println!("    {TOOL_DIM_STYLE}{line}{STYLE_RESET}");
        }
    }
    !arrived.is_empty()
}

/// How long ene waits at the prompt after a turn before it says so.
const IDLE_AFTER: Duration = Duration::from_secs(60);
/// A turn ended since the last look.
static TURN_ENDED: AtomicBool = AtomicBool::new(false);
/// The hooks to run when the user does not come back.
static WAITING: Mutex<Option<runtime::HookRunner>> = Mutex::new(None);

fn waiting() -> std::sync::MutexGuard<'static, Option<runtime::HookRunner>> {
    WAITING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn turn_ended() {
    TURN_ENDED.store(true, Ordering::Relaxed);
}

/// A key was pressed at the prompt.
pub(crate) fn user_is_back() {
    waiting().take();
}

/// The prompt has been waiting for `time`.
pub(crate) fn waited(time: Duration) {
    if time < IDLE_AFTER {
        return;
    }
    if let Some(hooks) = waiting().take() {
        notify(&hooks, "idle_prompt", "ene is waiting for your input");
    }
}

impl LiveCli {
    /// After a turn: the `Notification` hooks run when the user does not
    /// come back to the prompt for a minute.
    pub(crate) fn watch_for_idleness(&self) {
        if TURN_ENDED.swap(false, Ordering::Relaxed) {
            *waiting() = self.hooks_for(runtime::HookEvent::Notification);
        }
    }

    /// After a REPL turn: while a `Stop` hook objects, the agent goes on, a
    /// limited number of times. Esc stops the hook or the extra turn.
    pub(crate) fn stop_hook_rounds(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        for round in 0..runtime::MAX_STOP_HOOK_ROUNDS {
            if self.last_turn_was_stopped() || self.turn_failure.is_some() {
                break;
            }
            if self.hooks_for(runtime::HookEvent::Stop).is_none() {
                break;
            }
            let abort = runtime::HookAbortSignal::new();
            let keys = runtime::turn_keys::TurnKeyWatcher::start(abort.clone());
            let reason = self.stop_hook(round > 0, Some(&abort));
            drop(keys);
            let Some(reason) = reason else { break };
            self.run_turn_inner(&reason)?;
            self.lean_gate_rounds()?;
        }
        Ok(())
    }
}
