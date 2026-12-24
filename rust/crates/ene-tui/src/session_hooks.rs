//! The session's own hooks (`SessionStart`, `SessionEnd`, `Stop`,
//! `PreCompact`; see [`runtime::HookRunner`]) and the saved memories that
//! go with a prompt. `SubagentStop` runs where sub-agents do, in the tools
//! crate.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[allow(clippy::wildcard_imports)]
use crate::*;

/// Whether `SessionStart` ran for the open session, so its end is reported
/// once, and never for a session that did not begin.
static OPEN: AtomicBool = AtomicBool::new(false);
/// What `SessionStart` hooks said, for the session's next prompt.
static CONTEXT: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The waiting `SessionStart` context as a notice for the next prompt.
pub(crate) fn take_context() -> Option<String> {
    let context = std::mem::take(
        &mut *CONTEXT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    (!context.is_empty()).then(|| format!("[SessionStart hook context]\n{}", context.join("\n")))
}

/// Shows a line about a hook: in the app as a notice, else dim on stderr
/// (stdout may be the JSON a script reads).
fn say(text: &str) {
    if desktop_agent::is_active() {
        desktop_agent::notice(text);
    } else {
        eprintln!("  {TOOL_DIM_STYLE}⎿ {text}{STYLE_RESET}");
    }
}

/// Messages from other sessions the user has not been shown yet.
static ARRIVED: Mutex<Vec<runtime::live_sessions::Received>> = Mutex::new(Vec::new());
/// How much of a message is shown; the agent gets all of it.
const MESSAGE_LINES: usize = 8;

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

/// `message` as shown, its first line saying whose it is. Another agent
/// wrote it, so nothing in it may reach the terminal as a control sequence.
fn message_lines(message: &runtime::live_sessions::Received) -> Vec<String> {
    let clean = |text: &str| -> String { text.chars().filter(|ch| !ch.is_control()).collect() };
    let mut lines = vec![format!(
        "message from {} ({})",
        clean(message.sender()),
        clean(&message.from.cwd)
    )];
    let text: Vec<&str> = message.text.trim().lines().collect();
    lines.extend(text.iter().take(MESSAGE_LINES).map(|line| clean(line)));
    if text.len() > MESSAGE_LINES {
        lines.push(format!("… {} more lines", text.len() - MESSAGE_LINES));
    }
    lines
}

/// Whether there is a user to answer: a terminal, or the app.
pub(crate) fn someone_is_here() -> bool {
    desktop_agent::is_active()
        || (io::stdin().is_terminal() && runtime::turn_keys::stdout_is_terminal())
}

/// Runs the `Notification` hooks, without waiting for them.
pub(crate) fn notify(hooks: &runtime::HookRunner, kind: &'static str, message: &str) {
    if !hooks.has(runtime::HookEvent::Notification) {
        return;
    }
    let (hooks, message) = (hooks.clone(), message.to_string());
    let _ = thread::Builder::new()
        .name("ene-notify".to_string())
        .spawn(move || {
            let result = hooks.run_notification(kind, &message);
            if result.is_failed() || result.is_cancelled() {
                debug!("Notification hook failed: {}", result.messages().join("; "));
            }
        });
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

/// Lets the user's `PermissionRequest` hooks answer before the user is
/// asked, and tells the `Notification` hooks when it comes to that.
pub(crate) struct HookedPrompter {
    inner: Box<dyn runtime::PermissionPrompter + Send>,
    hooks: runtime::HookRunner,
}

impl HookedPrompter {
    pub(crate) fn new(
        inner: Box<dyn runtime::PermissionPrompter + Send>,
        hooks: runtime::HookRunner,
    ) -> Self {
        Self { inner, hooks }
    }
}

impl runtime::PermissionPrompter for HookedPrompter {
    fn decide(
        &mut self,
        request: &runtime::PermissionRequest,
    ) -> runtime::PermissionPromptDecision {
        let command = serde_json::from_str::<Value>(&request.input)
            .ok()
            .and_then(|input| Some(input.get("command")?.as_str()?.to_string()));
        let approved = SESSION_APPROVALS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&permission_request_approval_key(
                request,
                command.as_deref(),
            ));
        if approved {
            return self.inner.decide(request);
        }
        let answer = self.hooks.run_permission_request(
            &request.tool_name,
            &request.input,
            request.reason.as_deref(),
            runtime::is_host_execution_request(&request.tool_name, &request.input),
            runtime::current_turn_abort().as_ref(),
        );
        match answer {
            runtime::PermissionAnswer::Allow => return runtime::PermissionPromptDecision::Allow,
            runtime::PermissionAnswer::Deny(reason) => {
                return runtime::PermissionPromptDecision::Deny {
                    reason: format!(
                        "tool '{}' denied by the user's PermissionRequest hook: {reason}",
                        request.tool_name
                    ),
                }
            }
            runtime::PermissionAnswer::Failed(error) => {
                say(&format!("PermissionRequest hook failed: {error}"));
            }
            runtime::PermissionAnswer::Ask => {}
        }
        if someone_is_here() {
            notify(
                &self.hooks,
                "permission_prompt",
                &format!("ene needs your approval for {}", request.tool_name),
            );
        }
        self.inner.decide(request)
    }
}

/// Passes messages from other ene sessions on to the agent, as notices: it
/// sees them at its next step, or at once when idle. The user is shown them
/// too ([`show_messages`]).
pub(crate) fn watch_messages() {
    let _ = thread::Builder::new()
        .name("ene-messages".to_string())
        .spawn(|| loop {
            thread::sleep(Duration::from_secs(1));
            for message in runtime::live_sessions::take_messages() {
                let notice = message.notice();
                if desktop_agent::is_active() {
                    desktop_agent::notice(&message_lines(&message).join("\n"));
                } else {
                    ARRIVED
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(message);
                }
                runtime::global_background_jobs().push_notice(notice);
            }
        });
}

impl LiveCli {
    /// Lets the user's other sessions find and message this one.
    pub(crate) fn announce_session(&self) {
        let session = runtime::live_sessions::LiveSession {
            id: self.session.id.clone(),
            cwd: env::current_dir().unwrap_or_default().display().to_string(),
            name: self.runtime.session().title.clone(),
        };
        if let Err(error) = runtime::live_sessions::announce(session) {
            debug!("not listed among the running sessions: {error}");
        }
    }

    /// After a turn: the `Notification` hooks run when the user does not
    /// come back to the prompt for a minute.
    pub(crate) fn watch_for_idleness(&self) {
        if TURN_ENDED.swap(false, Ordering::Relaxed) {
            *waiting() = self.hooks_for(runtime::HookEvent::Notification);
        }
    }

    /// The configured hooks, told which session they are for. `None` when
    /// there are none for `event`.
    fn hooks_for(&self, event: runtime::HookEvent) -> Option<runtime::HookRunner> {
        let cwd = env::current_dir().ok()?;
        let config = runtime::ConfigLoader::default_for(&cwd).load().ok()?;
        let hooks = self.hook_runner(config.feature_config());
        hooks.has(event).then_some(hooks)
    }

    /// The hooks in `config`, with this session's model, id and file.
    pub(crate) fn hook_runner(
        &self,
        config: &runtime::RuntimeFeatureConfig,
    ) -> runtime::HookRunner {
        runtime::HookRunner::from_feature_config(config)
            .with_model(&self.model)
            .with_session(&self.session.id, &self.session.path)
    }

    /// Runs the `SessionStart` hooks; what they print goes with the next
    /// prompt. `source`: `startup`, `resume` or `clear`.
    pub(crate) fn session_started(&self, source: &str) {
        OPEN.store(true, Ordering::SeqCst);
        // Meant for a session that is over.
        drop(take_context());
        let Some(hooks) = self.hooks_for(runtime::HookEvent::SessionStart) else {
            return;
        };
        let result = hooks.run_session_start(source);
        if result.is_failed() || result.is_denied() {
            say(&format!(
                "SessionStart hook failed: {}",
                result.messages().join("; ")
            ));
            return;
        }
        CONTEXT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(result.messages().iter().cloned());
    }

    /// Runs [`Self::session_started`] unless the session has begun already
    /// (resuming one at startup does).
    pub(crate) fn session_started_if_new(&self) {
        if !OPEN.load(Ordering::SeqCst) {
            self.session_started("startup");
        }
    }

    /// Runs the `SessionEnd` hooks, once per session. `reason`: `exit`,
    /// `clear`, `resume` or `other`.
    pub(crate) fn session_ended(&self, reason: &str) {
        if !OPEN.swap(false, Ordering::SeqCst) {
            return;
        }
        let Some(hooks) = self.hooks_for(runtime::HookEvent::SessionEnd) else {
            return;
        };
        let result = hooks.run_session_end(reason);
        if result.is_failed() || result.is_cancelled() {
            say(&format!(
                "SessionEnd hook failed: {}",
                result.messages().join("; ")
            ));
        }
    }

    /// Asks the `PreCompact` hooks; false when one forbids it.
    pub(crate) fn may_compact(&self, trigger: &str) -> bool {
        self.pre_compact(trigger, true)
    }

    /// Runs the `PreCompact` hooks before a compaction the turn cannot go
    /// on without, so none may forbid it.
    pub(crate) fn announce_forced_compaction(&self) {
        self.pre_compact("auto", false);
    }

    fn pre_compact(&self, trigger: &str, may_forbid: bool) -> bool {
        let Some(hooks) = self.hooks_for(runtime::HookEvent::PreCompact) else {
            return true;
        };
        let result = hooks.run_pre_compact(trigger);
        if result.is_denied() && may_forbid {
            say(&format!(
                "a PreCompact hook kept the conversation from being compacted: {}",
                result.messages().join("; ")
            ));
            return false;
        }
        if result.is_failed() {
            say(&format!(
                "PreCompact hook failed: {}",
                result.messages().join("; ")
            ));
        }
        true
    }

    /// Asks the `Stop` hooks whether the finished turn may end: what to send
    /// the agent when it has to go on. `active`: it already did for a hook.
    /// `abort` stops the hooks (and lets the turn end).
    pub(crate) fn stop_hook(
        &self,
        active: bool,
        abort: Option<&runtime::HookAbortSignal>,
    ) -> Option<String> {
        let hooks = self.hooks_for(runtime::HookEvent::Stop)?;
        let last = last_answer(self.runtime.session());
        runtime::turn_keys::begin_tool("Running the Stop hooks");
        let result = hooks.run_stop(&last, active, abort);
        runtime::turn_keys::end_tool();
        let said = result.messages().join("\n");
        if result.is_denied() {
            say(&format!(
                "a Stop hook sends ene back to work: {}",
                said.lines().next().unwrap_or_default()
            ));
            return Some(format!(
                "<system-reminder>\nA Stop hook of the user's does not let the turn end yet:\n{said}\n\nDo what it asks, then finish. If you cannot, say why.\n</system-reminder>"
            ));
        }
        if result.is_failed() {
            say(&format!("Stop hook failed: {said}"));
        }
        None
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

    /// [`Self::run_engine_turn_quiet`] with the `Stop` hooks: the summary
    /// covers the rounds they asked for.
    pub(crate) fn run_quiet_turn_to_stop(
        &mut self,
        input: &str,
    ) -> Result<runtime::TurnSummary, Box<dyn std::error::Error>> {
        let mut summary = self.run_engine_turn_quiet(input)?;
        for round in 0..runtime::MAX_STOP_HOOK_ROUNDS {
            let Some(reason) = self.stop_hook(round > 0, None) else {
                break;
            };
            let mut next = self.run_engine_turn_quiet(&reason)?;
            live_engine::prepend_run(&mut next, summary);
            summary = next;
        }
        Ok(summary)
    }

    /// `input` with what goes in front of it: notices, `SessionStart`
    /// context and the saved memories that match it.
    pub(crate) fn with_context(&self, input: &str) -> String {
        let input = match self.recalled_memories(input) {
            Some(memories) => format!("{memories}\n\n{input}"),
            None => input.to_string(),
        };
        Self::with_job_notices(&input)
    }

    fn recalled_memories(&self, input: &str) -> Option<String> {
        if !runtime::memory_recall::recall_enabled() {
            return None;
        }
        let cwd = env::current_dir().ok()?;
        let memory_on = runtime::ConfigLoader::default_for(&cwd)
            .load()
            .map_or(true, |config| runtime::memory_enabled(&config));
        if !memory_on {
            return None;
        }
        let found = runtime::memory_recall::recall(&cwd, input, &self.runtime.session().messages);
        let reminder = runtime::memory_recall::reminder(&found)?;
        for memory in &found {
            // Brought up counts as used: it stays among the active ones.
            runtime::touch_memory(&memory.path.to_string_lossy());
        }
        let names: Vec<&str> = found.iter().map(|memory| memory.name.as_str()).collect();
        say(&format!("recalled: {}", names.join(", ")));
        Some(reminder)
    }
}

/// The text of the agent's last reply in `session`.
fn last_answer(session: &runtime::Session) -> String {
    session
        .messages
        .iter()
        .rev()
        .find(|message| message.role == MessageRole::Assistant)
        .map(|message| {
            message
                .blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use runtime::live_sessions::{LiveSession, Received};

    #[test]
    fn a_message_is_shown_short_and_without_control_sequences() {
        let message = Received {
            from: LiveSession {
                id: "session-1".to_string(),
                cwd: "/work/api".to_string(),
                name: Some("api\x1b[2J".to_string()),
            },
            text: format!("done\x1b]0;x\x07\n{}", "more\n".repeat(20)),
        };
        let lines = super::message_lines(&message);
        assert_eq!(lines[0], "message from api[2J (/work/api)");
        assert_eq!(lines[1], "done]0;x");
        assert_eq!(lines.len(), 1 + super::MESSAGE_LINES + 1);
        assert_eq!(lines.last().unwrap(), "… 13 more lines");
    }
}
