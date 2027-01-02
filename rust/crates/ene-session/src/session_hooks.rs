//! The session's own hooks (`SessionStart`, `SessionEnd`, `Stop`,
//! `PreCompact`; see [`runtime::HookRunner`]) and the saved memories that
//! go with a prompt. `SubagentStop` runs where sub-agents do, in the tools
//! crate.

#[allow(clippy::wildcard_imports)]
use crate::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether `SessionStart` ran for the open session, so its end is reported
/// once, and never for a session that did not begin.
static OPEN: AtomicBool = AtomicBool::new(false);

/// What `SessionStart` hooks said, for the session's next prompt.
static CONTEXT: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The waiting `SessionStart` context as a notice for the next prompt.
pub fn take_context() -> Option<String> {
    let context = std::mem::take(
        &mut *CONTEXT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    (!context.is_empty()).then(|| format!("[SessionStart hook context]\n{}", context.join("\n")))
}

/// Shows a line about a hook.
fn say(text: &str) {
    front().notice(text);
}

/// How much of a message is shown; the agent gets all of it.
const MESSAGE_LINES: usize = 8;

/// `message` as shown, its first line saying whose it is. Another agent
/// wrote it, so nothing in it may reach the terminal as a control sequence.
pub fn message_lines(message: &runtime::live_sessions::Received) -> Vec<String> {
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
pub fn someone_is_here() -> bool {
    front().someone_is_here()
}

/// Runs the `Notification` hooks, without waiting for them.
pub fn notify(hooks: &runtime::HookRunner, kind: &'static str, message: &str) {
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

/// Lets the user's `PermissionRequest` hooks answer before the user is
/// asked, and tells the `Notification` hooks when it comes to that.
pub struct HookedPrompter {
    inner: Box<dyn runtime::PermissionPrompter + Send>,
    hooks: runtime::HookRunner,
}

/// Passes messages from other ene sessions on to the agent, as notices: it
/// sees them at its next step, or at once when idle. The user is shown them
/// too ([`show_messages`]).
pub fn watch_messages() {
    let _ = thread::Builder::new()
        .name("ene-messages".to_string())
        .spawn(|| loop {
            thread::sleep(Duration::from_secs(1));
            for message in runtime::live_sessions::take_messages() {
                let notice = message.notice();
                front().message(message);
                runtime::global_background_jobs().push_notice(notice);
            }
        });
}

/// The text of the agent's last reply in `session`.
fn stop_harness() -> Option<Arc<ene_engine::Harness>> {
    ene_engine::Harness::configured()
        .filter(|harness| harness.has(ene_engine::harness::Stage::PreStop))
}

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

impl HookedPrompter {
    pub fn new(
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
        if crate::approvals::is_approved(request) {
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

impl Chat {
    /// Lets the user's other sessions find and message this one.
    pub fn announce_session(&self) {
        let session = runtime::live_sessions::LiveSession {
            id: self.session.id.clone(),
            cwd: env::current_dir().unwrap_or_default().display().to_string(),
            name: self.runtime.session().title.clone(),
        };
        if let Err(error) = runtime::live_sessions::announce(session) {
            debug!("not listed among the running sessions: {error}");
        }
    }

    /// The configured hooks, told which session they are for. `None` when
    /// there are none for `event`.
    pub fn hooks_for(&self, event: runtime::HookEvent) -> Option<runtime::HookRunner> {
        let cwd = env::current_dir().ok()?;
        let config = runtime::ConfigLoader::default_for(&cwd).load().ok()?;
        let hooks = self.hook_runner(config.feature_config());
        hooks.has(event).then_some(hooks)
    }

    /// The hooks in `config`, with this session's model, id and file.
    pub fn hook_runner(&self, config: &runtime::RuntimeFeatureConfig) -> runtime::HookRunner {
        runtime::HookRunner::from_feature_config(config)
            .with_model(&self.model)
            .with_session(&self.session.id, &self.session.path)
    }

    /// Runs the `SessionStart` hooks; what they print goes with the next
    /// prompt. `source`: `startup`, `resume` or `clear`.
    pub fn session_started(&self, source: &str) {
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
    pub fn session_started_if_new(&self) {
        if !OPEN.load(Ordering::SeqCst) {
            self.session_started("startup");
        }
    }

    /// Runs the `SessionEnd` hooks, once per session. `reason`: `exit`,
    /// `clear`, `resume` or `other`.
    pub fn session_ended(&self, reason: &str) {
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
    pub fn may_compact(&self, trigger: &str) -> bool {
        self.pre_compact(trigger, true)
    }

    /// Runs the `PreCompact` hooks before a compaction the turn cannot go
    /// on without, so none may forbid it.
    pub fn announce_forced_compaction(&self) {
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

    /// Whether anything has a say in the end of a turn.
    pub fn has_stop_hooks(&self) -> bool {
        stop_harness().is_some() || self.hooks_for(runtime::HookEvent::Stop).is_some()
    }

    /// Asks the `Stop` hooks, then the harness's `pre_stop`, whether the
    /// finished turn may end: what to send the agent when it has to go on.
    /// `active`: it already did for a hook. `abort` stops the hooks (and
    /// lets the turn end).
    pub fn stop_hook(
        &mut self,
        active: bool,
        abort: Option<&runtime::HookAbortSignal>,
    ) -> Option<String> {
        if !active {
            self.harness_holds = 0;
        }
        let reason = self.user_stop_hook(active, abort).or_else(|| {
            let aborted = abort.is_some_and(runtime::HookAbortSignal::is_aborted);
            (!aborted).then(|| self.harness_stop())?
        });
        self.goes_on = reason.is_some();
        reason
    }

    /// Asks the harness's `pre_stop` hook, which may hold a turn
    /// [`ene_engine::harness::MAX_HOLDS`] times.
    fn harness_stop(&mut self) -> Option<String> {
        let last = last_answer(self.runtime.session());
        let reason = stop_harness()?.pre_stop(&last, self.harness_holds)?;
        self.harness_holds += 1;
        say(&format!(
            "the harness sends ene back to work: {}",
            reason.lines().next().unwrap_or_default()
        ));
        Some(format!(
            "<system-reminder>\n[harness] The turn does not end yet:\n{reason}\n\nDo what it asks, then give your whole final answer again. If you cannot, say why.\n</system-reminder>"
        ))
    }

    fn user_stop_hook(
        &self,
        active: bool,
        abort: Option<&runtime::HookAbortSignal>,
    ) -> Option<String> {
        let hooks = self.hooks_for(runtime::HookEvent::Stop)?;
        let last = last_answer(self.runtime.session());
        front().activity(front_end::Activity::Named("Running the Stop hooks"));
        let result = hooks.run_stop(&last, active, abort);
        front().activity_done();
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

    /// [`Self::run_engine_turn_quiet`] with the `Stop` hooks: the summary
    /// covers the rounds they asked for.
    pub fn run_quiet_turn_to_stop(
        &mut self,
        input: &str,
        watch: Option<&dyn Fn() -> turns::RunWatcher>,
    ) -> Result<runtime::TurnSummary, Box<dyn std::error::Error>> {
        let mut summary = self.run_engine_turn_quiet(input, watch)?;
        for round in 0..runtime::MAX_STOP_HOOK_ROUNDS {
            if crate::limits::reached().is_some() {
                break;
            }
            let Some(reason) = self.stop_hook(round > 0, None) else {
                break;
            };
            let mut next = self.run_engine_turn_quiet(&reason, watch)?;
            turns::prepend_run(&mut next, summary);
            summary = next;
        }
        Ok(summary)
    }

    /// `input` with what goes in front of it: notices, `SessionStart`
    /// context and the saved memories that match it.
    pub fn with_context(&self, input: &str) -> String {
        let input = match self.recalled_memories(input) {
            Some(memories) => format!("{memories}\n\n{input}"),
            None => input.to_string(),
        };
        let input = match self.files_changed_meanwhile() {
            Some(notice) => format!("{notice}\n\n{input}"),
            None => input,
        };
        Self::with_job_notices(&input)
    }

    /// Once per session opened: files it changed that are no longer as its
    /// last compaction recorded them, so what it says of them is out of date.
    fn files_changed_meanwhile(&self) -> Option<String> {
        static CHECKED: Mutex<Option<String>> = Mutex::new(None);
        let session = self.runtime.session();
        let mut checked = CHECKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if checked.as_ref() == Some(&session.session_id) {
            return None;
        }
        *checked = Some(session.session_id.clone());
        let changed = session
            .task_state
            .as_ref()?
            .changed_since(&session.messages);
        (!changed.is_empty()).then(|| {
            format!(
                "<system-reminder>\nThese files were changed by someone else since you worked on \
                 them: {}. What the summary and earlier checks say about them may no longer \
                 hold: read them again before you build on it, and keep the changes.\n\
                 </system-reminder>",
                changed.join(", ")
            )
        })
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
