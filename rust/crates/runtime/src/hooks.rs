use std::ffi::OsStr;
use std::fmt::Write as FmtWrite;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::{
    HookKind, HookOnFailure, RuntimeFeatureConfig, RuntimeHookCommand, RuntimeHookConfig,
};
use crate::hook_kinds::{self, Waited};
use crate::permissions::PermissionOverride;

const HOOK_PREVIEW_CHAR_LIMIT: usize = 160;
/// How long `SessionEnd` hooks may keep ene from closing.
const SESSION_END_LIMIT: Duration = Duration::from_secs(30);
/// How long a `Notification` hook may run.
const NOTIFICATION_LIMIT: Duration = Duration::from_secs(30);
/// Times in a row a `Stop` or `SubagentStop` hook may send the agent back to
/// work before it is allowed to finish, so a check that can never pass does
/// not run forever.
pub const MAX_STOP_HOOK_ROUNDS: usize = 8;

pub type HookPermissionDecision = PermissionOverride;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    UserPromptSubmit,
    Interrupt,
    PreSkillShellCommand,
    /// A session began: started, resumed, cleared.
    SessionStart,
    /// A session is over.
    SessionEnd,
    /// The agent is about to finish its turn.
    Stop,
    /// A sub-agent is about to finish.
    SubagentStop,
    /// The conversation is about to be compacted.
    PreCompact,
    /// ene waits for the user.
    Notification,
    /// The user is about to be asked to approve a tool call.
    PermissionRequest,
}

/// What `PermissionRequest` hooks decided about a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionAnswer {
    /// Nothing: the user is asked.
    Ask,
    Allow,
    Deny(String),
    /// A hook failed, with what it said; the user is asked.
    Failed(String),
}

impl HookEvent {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::Interrupt => "Interrupt",
            Self::PreSkillShellCommand => "PreSkillShellCommand",
            Self::SessionStart => "SessionStart",
            Self::SessionEnd => "SessionEnd",
            Self::Stop => "Stop",
            Self::SubagentStop => "SubagentStop",
            Self::PreCompact => "PreCompact",
            Self::Notification => "Notification",
            Self::PermissionRequest => "PermissionRequest",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookProgressEvent {
    Started {
        event: HookEvent,
        tool_name: String,
        command: String,
    },
    Completed {
        event: HookEvent,
        tool_name: String,
        command: String,
    },
    Cancelled {
        event: HookEvent,
        tool_name: String,
        command: String,
    },
}

pub trait HookProgressReporter {
    fn on_event(&mut self, event: &HookProgressEvent);
}

#[derive(Debug, Clone, Default)]
pub struct HookAbortSignal {
    aborted: Arc<AtomicBool>,
}

impl HookAbortSignal {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRunResult {
    denied: bool,
    failed: bool,
    cancelled: bool,
    messages: Vec<String>,
    permission_override: Option<PermissionOverride>,
    permission_reason: Option<String>,
    updated_input: Option<String>,
}

impl HookRunResult {
    #[must_use]
    pub fn allow(messages: Vec<String>) -> Self {
        Self {
            denied: false,
            failed: false,
            cancelled: false,
            messages,
            permission_override: None,
            permission_reason: None,
            updated_input: None,
        }
    }

    #[must_use]
    pub fn is_denied(&self) -> bool {
        self.denied
    }

    #[must_use]
    pub fn is_failed(&self) -> bool {
        self.failed
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    #[must_use]
    pub fn messages(&self) -> &[String] {
        &self.messages
    }

    #[must_use]
    pub fn permission_override(&self) -> Option<PermissionOverride> {
        self.permission_override
    }

    #[must_use]
    pub fn permission_decision(&self) -> Option<HookPermissionDecision> {
        self.permission_override
    }

    #[must_use]
    pub fn permission_reason(&self) -> Option<&str> {
        self.permission_reason.as_deref()
    }

    #[must_use]
    pub fn updated_input(&self) -> Option<&str> {
        self.updated_input.as_deref()
    }

    #[must_use]
    pub fn updated_input_json(&self) -> Option<&str> {
        self.updated_input()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HookRunner {
    config: RuntimeHookConfig,
    /// The session's model, sent to hooks as `model`.
    model: Option<String>,
    /// The session's id and file, sent as `session_id`, `transcript_path`.
    session: Option<(String, String)>,
}

/// What one hook run is about: the event, the name matchers are tested
/// against (`None`: matchers are ignored), extra environment and the JSON
/// sent on stdin.
struct HookCall<'a> {
    event: HookEvent,
    subject: &'a str,
    match_subject: bool,
    env: Vec<(&'static str, String)>,
    payload: Value,
}

impl HookRunner {
    #[must_use]
    pub fn new(config: RuntimeHookConfig) -> Self {
        Self {
            config,
            model: None,
            session: None,
        }
    }

    /// Sends `model` to every hook (the `model` field of its input).
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into()).filter(|model: &String| !model.is_empty());
        self
    }

    /// Sends the session's `id` and file to every hook (`session_id` and
    /// `transcript_path`).
    #[must_use]
    pub fn with_session(mut self, id: impl Into<String>, transcript: &std::path::Path) -> Self {
        self.session = Some((id.into(), transcript.display().to_string()));
        self
    }

    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// Whether any hook is configured for `event`.
    #[must_use]
    pub fn has(&self, event: HookEvent) -> bool {
        !self.entries(event).is_empty()
    }

    fn entries(&self, event: HookEvent) -> &[RuntimeHookCommand] {
        match event {
            HookEvent::PreToolUse => self.config.pre_tool_use_entries(),
            HookEvent::PostToolUse => self.config.post_tool_use_entries(),
            HookEvent::PostToolUseFailure => self.config.post_tool_use_failure_entries(),
            HookEvent::UserPromptSubmit => self.config.user_prompt_submit_entries(),
            HookEvent::Interrupt => self.config.interrupt_entries(),
            HookEvent::PreSkillShellCommand => self.config.pre_skill_shell_command_entries(),
            HookEvent::SessionStart
            | HookEvent::SessionEnd
            | HookEvent::Stop
            | HookEvent::SubagentStop
            | HookEvent::PreCompact
            | HookEvent::Notification
            | HookEvent::PermissionRequest => self.config.session_event_entries(event.as_str()),
        }
    }

    /// Runs the `UserPromptSubmit` hooks before `prompt` is sent. A denied
    /// result blocks the prompt; the messages of an allowed one are context
    /// to send with it. `attachments` describes files and images sent with
    /// the prompt (`{"type": "image", "path": ...}`).
    #[must_use]
    pub fn run_user_prompt_submit(&self, prompt: &str, attachments: &[Value]) -> HookRunResult {
        let mut payload = json!({
            "hook_event_name": HookEvent::UserPromptSubmit.as_str(),
            "prompt": prompt,
            "attachments": attachments,
        });
        self.add_model(&mut payload);
        self.run_call(
            HookCall {
                event: HookEvent::UserPromptSubmit,
                subject: "prompt",
                match_subject: false,
                env: vec![("HOOK_PROMPT", prompt.to_string())],
                payload,
            },
            None,
            None,
        )
    }

    /// Runs the `Interrupt` hooks after the user stopped a turn. `reason`
    /// says how (`"user"` for Esc or Ctrl+C).
    #[must_use]
    pub fn run_interrupt(&self, reason: &str) -> HookRunResult {
        let mut payload = json!({
            "hook_event_name": HookEvent::Interrupt.as_str(),
            "reason": reason,
        });
        self.add_model(&mut payload);
        self.run_call(
            HookCall {
                event: HookEvent::Interrupt,
                subject: reason,
                match_subject: false,
                env: vec![("HOOK_INTERRUPT_REASON", reason.to_string())],
                payload,
            },
            None,
            None,
        )
    }

    /// Runs the `PreSkillShellCommand` hooks before a skill's inline shell
    /// command runs. Matchers are tested against the skill's name. A denied
    /// result means the command must not run.
    #[must_use]
    pub fn run_pre_skill_shell_command(&self, skill: &str, command: &str) -> HookRunResult {
        let mut payload = json!({
            "hook_event_name": HookEvent::PreSkillShellCommand.as_str(),
            "skill_name": skill,
            "command": command,
        });
        self.add_model(&mut payload);
        self.run_call(
            HookCall {
                event: HookEvent::PreSkillShellCommand,
                subject: skill,
                match_subject: true,
                env: vec![
                    ("HOOK_SKILL_NAME", skill.to_string()),
                    ("HOOK_SKILL_COMMAND", command.to_string()),
                ],
                payload,
            },
            None,
            None,
        )
    }

    /// Runs the `SessionStart` hooks. `source` is `startup`, `resume` or
    /// `clear` and what matchers are tested against. The messages of the
    /// result are context for the session's first prompt.
    #[must_use]
    pub fn run_session_start(&self, source: &str) -> HookRunResult {
        self.run_session_event(
            HookEvent::SessionStart,
            source,
            json!({ "source": source }),
            None,
        )
    }

    /// Runs the `SessionEnd` hooks. `reason` is `exit`, `clear`, `resume`
    /// (another session was opened) or `other`; matchers are tested against
    /// it. A hook still running after [`SESSION_END_LIMIT`] is stopped, so
    /// it cannot keep ene from closing.
    #[must_use]
    pub fn run_session_end(&self, reason: &str) -> HookRunResult {
        if !self.has(HookEvent::SessionEnd) {
            return HookRunResult::allow(Vec::new());
        }
        let limit = abort_after(SESSION_END_LIMIT);
        self.run_session_event(
            HookEvent::SessionEnd,
            reason,
            json!({ "reason": reason }),
            Some(&limit),
        )
    }

    /// Runs the `Stop` hooks when the agent is done with a turn. A denied
    /// result means it must go on, for the reason in the messages.
    /// `active` says the turn already goes on because of a `Stop` hook.
    #[must_use]
    pub fn run_stop(
        &self,
        last_message: &str,
        active: bool,
        abort: Option<&HookAbortSignal>,
    ) -> HookRunResult {
        self.run_session_event(
            HookEvent::Stop,
            "stop",
            json!({
                "stop_hook_active": active,
                "last_assistant_message": last_message,
            }),
            abort,
        )
    }

    /// [`Self::run_stop`] for a sub-agent of kind `agent_type`, which
    /// matchers are tested against.
    #[must_use]
    pub fn run_subagent_stop(
        &self,
        agent_id: &str,
        agent_type: &str,
        last_message: &str,
        active: bool,
        abort: Option<&HookAbortSignal>,
    ) -> HookRunResult {
        self.run_session_event(
            HookEvent::SubagentStop,
            agent_type,
            json!({
                "agent_id": agent_id,
                "agent_type": agent_type,
                "stop_hook_active": active,
                "last_assistant_message": last_message,
            }),
            abort,
        )
    }

    /// Runs the `PreCompact` hooks. `trigger` is `manual` (`/compact`) or
    /// `auto` (the context is full); matchers are tested against it.
    #[must_use]
    pub fn run_pre_compact(&self, trigger: &str) -> HookRunResult {
        self.run_session_event(
            HookEvent::PreCompact,
            trigger,
            json!({ "trigger": trigger }),
            None,
        )
    }

    /// Runs the `Notification` hooks: ene waits for the user. `kind` is
    /// `permission_prompt`, `question` or `idle_prompt`; matchers are
    /// tested against it. A hook still running after
    /// [`NOTIFICATION_LIMIT`] is stopped.
    #[must_use]
    pub fn run_notification(&self, kind: &str, message: &str) -> HookRunResult {
        if !self.has(HookEvent::Notification) {
            return HookRunResult::allow(Vec::new());
        }
        self.run_session_event(
            HookEvent::Notification,
            kind,
            json!({
                "notification_type": kind,
                "title": "ene",
                "message": message,
            }),
            Some(&abort_after(NOTIFICATION_LIMIT)),
        )
    }

    /// Asks the `PermissionRequest` hooks about a call the user would be
    /// asked to approve; matchers are tested against the tool's name.
    /// `host`: the command runs outside the sandbox. A hook may refuse such
    /// a command but not approve it: only the user can.
    #[must_use]
    pub fn run_permission_request(
        &self,
        tool_name: &str,
        tool_input: &str,
        reason: Option<&str>,
        host: bool,
        abort: Option<&HookAbortSignal>,
    ) -> PermissionAnswer {
        if !self.has(HookEvent::PermissionRequest) {
            return PermissionAnswer::Ask;
        }
        let input = serde_json::from_str::<Value>(tool_input).unwrap_or_else(|_| json!(tool_input));
        let result = self.run_session_event(
            HookEvent::PermissionRequest,
            tool_name,
            json!({
                "tool_name": tool_name,
                "tool_input": input,
                "reason": reason,
                "outside_sandbox": host,
            }),
            abort,
        );
        let said = || {
            result
                .permission_reason()
                .map_or_else(|| result.messages().join("; "), str::to_string)
        };
        if result.is_denied() || result.permission_override() == Some(PermissionOverride::Deny) {
            PermissionAnswer::Deny(said())
        } else if result.is_failed() {
            PermissionAnswer::Failed(said())
        } else if result.permission_override() == Some(PermissionOverride::Allow)
            && !host
            && !result.is_cancelled()
        {
            PermissionAnswer::Allow
        } else {
            PermissionAnswer::Ask
        }
    }

    /// Runs the hooks of a session event; `fields` are its own.
    fn run_session_event(
        &self,
        event: HookEvent,
        subject: &str,
        mut fields: Value,
        abort: Option<&HookAbortSignal>,
    ) -> HookRunResult {
        if !self.has(event) {
            return HookRunResult::allow(Vec::new());
        }
        fields["hook_event_name"] = json!(event.as_str());
        self.add_model(&mut fields);
        self.run_call(
            HookCall {
                event,
                subject,
                match_subject: event != HookEvent::Stop,
                env: vec![("HOOK_SUBJECT", subject.to_string())],
                payload: fields,
            },
            abort,
            None,
        )
    }

    /// Adds what every event carries: the model, the session, the folder.
    fn add_model(&self, payload: &mut Value) {
        let Some(object) = payload.as_object_mut() else {
            return;
        };
        if let Some(model) = &self.model {
            object.insert("model".to_string(), json!(model));
        }
        if let Some((id, transcript)) = &self.session {
            object.insert("session_id".to_string(), json!(id));
            object.insert("transcript_path".to_string(), json!(transcript));
        }
        if let Ok(cwd) = std::env::current_dir() {
            object.insert("cwd".to_string(), json!(cwd));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_tool_event(
        &self,
        event: HookEvent,
        tool_name: &str,
        tool_input: &str,
        tool_output: Option<&str>,
        is_error: bool,
        abort_signal: Option<&HookAbortSignal>,
        reporter: Option<&mut dyn HookProgressReporter>,
    ) -> HookRunResult {
        let mut payload = hook_payload(event, tool_name, tool_input, tool_output, is_error);
        self.add_model(&mut payload);
        let mut env = vec![
            ("HOOK_TOOL_NAME", tool_name.to_string()),
            ("HOOK_TOOL_INPUT", tool_input.to_string()),
            (
                "HOOK_TOOL_IS_ERROR",
                if is_error { "1" } else { "0" }.to_string(),
            ),
        ];
        if let Some(tool_output) = tool_output {
            env.push(("HOOK_TOOL_OUTPUT", tool_output.to_string()));
        }
        self.run_call(
            HookCall {
                event,
                subject: tool_name,
                match_subject: true,
                env,
                payload,
            },
            abort_signal,
            reporter,
        )
    }

    #[must_use]
    pub fn from_feature_config(feature_config: &RuntimeFeatureConfig) -> Self {
        Self::new(feature_config.hooks().clone())
    }

    #[must_use]
    pub fn run_pre_tool_use(&self, tool_name: &str, tool_input: &str) -> HookRunResult {
        self.run_pre_tool_use_with_context(tool_name, tool_input, None, None)
    }

    #[must_use]
    pub fn run_pre_tool_use_with_context(
        &self,
        tool_name: &str,
        tool_input: &str,
        abort_signal: Option<&HookAbortSignal>,
        reporter: Option<&mut dyn HookProgressReporter>,
    ) -> HookRunResult {
        self.run_tool_event(
            HookEvent::PreToolUse,
            tool_name,
            tool_input,
            None,
            false,
            abort_signal,
            reporter,
        )
    }

    #[must_use]
    pub fn run_pre_tool_use_with_signal(
        &self,
        tool_name: &str,
        tool_input: &str,
        abort_signal: Option<&HookAbortSignal>,
    ) -> HookRunResult {
        self.run_pre_tool_use_with_context(tool_name, tool_input, abort_signal, None)
    }

    #[must_use]
    pub fn run_post_tool_use(
        &self,
        tool_name: &str,
        tool_input: &str,
        tool_output: &str,
        is_error: bool,
    ) -> HookRunResult {
        self.run_post_tool_use_with_context(
            tool_name,
            tool_input,
            tool_output,
            is_error,
            None,
            None,
        )
    }

    #[must_use]
    pub fn run_post_tool_use_with_context(
        &self,
        tool_name: &str,
        tool_input: &str,
        tool_output: &str,
        is_error: bool,
        abort_signal: Option<&HookAbortSignal>,
        reporter: Option<&mut dyn HookProgressReporter>,
    ) -> HookRunResult {
        self.run_tool_event(
            HookEvent::PostToolUse,
            tool_name,
            tool_input,
            Some(tool_output),
            is_error,
            abort_signal,
            reporter,
        )
    }

    #[must_use]
    pub fn run_post_tool_use_with_signal(
        &self,
        tool_name: &str,
        tool_input: &str,
        tool_output: &str,
        is_error: bool,
        abort_signal: Option<&HookAbortSignal>,
    ) -> HookRunResult {
        self.run_post_tool_use_with_context(
            tool_name,
            tool_input,
            tool_output,
            is_error,
            abort_signal,
            None,
        )
    }

    #[must_use]
    pub fn run_post_tool_use_failure(
        &self,
        tool_name: &str,
        tool_input: &str,
        tool_error: &str,
    ) -> HookRunResult {
        self.run_post_tool_use_failure_with_context(tool_name, tool_input, tool_error, None, None)
    }

    #[must_use]
    pub fn run_post_tool_use_failure_with_context(
        &self,
        tool_name: &str,
        tool_input: &str,
        tool_error: &str,
        abort_signal: Option<&HookAbortSignal>,
        reporter: Option<&mut dyn HookProgressReporter>,
    ) -> HookRunResult {
        self.run_tool_event(
            HookEvent::PostToolUseFailure,
            tool_name,
            tool_input,
            Some(tool_error),
            true,
            abort_signal,
            reporter,
        )
    }

    #[must_use]
    pub fn run_post_tool_use_failure_with_signal(
        &self,
        tool_name: &str,
        tool_input: &str,
        tool_error: &str,
        abort_signal: Option<&HookAbortSignal>,
    ) -> HookRunResult {
        self.run_post_tool_use_failure_with_context(
            tool_name,
            tool_input,
            tool_error,
            abort_signal,
            None,
        )
    }

    fn run_call(
        &self,
        call: HookCall<'_>,
        abort_signal: Option<&HookAbortSignal>,
        mut reporter: Option<&mut dyn HookProgressReporter>,
    ) -> HookRunResult {
        let event = call.event;
        let subject = call.subject;
        let commands = self.entries(event);
        if commands.is_empty() {
            return HookRunResult::allow(Vec::new());
        }

        if abort_signal.is_some_and(HookAbortSignal::is_aborted) {
            return HookRunResult {
                denied: false,
                failed: false,
                cancelled: true,
                messages: vec![format!(
                    "{} hook cancelled before execution",
                    event.as_str()
                )],
                permission_override: None,
                permission_reason: None,
                updated_input: None,
            };
        }

        let payload = call.payload.to_string();
        let mut result = HookRunResult::allow(Vec::new());

        for command in commands
            .iter()
            .filter(|command| !call.match_subject || command.matches_tool(subject))
        {
            let command_text = command.command();
            let progress = |kind: fn(HookEvent, String, String) -> HookProgressEvent| {
                kind(event, subject.to_string(), command_text.to_string())
            };
            if let Some(reporter) = reporter.as_deref_mut() {
                reporter.on_event(&progress(|event, tool_name, command| {
                    HookProgressEvent::Started {
                        event,
                        tool_name,
                        command,
                    }
                }));
            }
            let outcome = Self::run_hook(command, &call, &payload, abort_signal);
            if let Some(reporter) = reporter.as_deref_mut() {
                let event = if matches!(outcome, HookCommandOutcome::Cancelled { .. }) {
                    progress(|event, tool_name, command| HookProgressEvent::Cancelled {
                        event,
                        tool_name,
                        command,
                    })
                } else {
                    progress(|event, tool_name, command| HookProgressEvent::Completed {
                        event,
                        tool_name,
                        command,
                    })
                };
                reporter.on_event(&event);
            }

            match outcome {
                HookCommandOutcome::Allow { parsed } => {
                    merge_parsed_hook_output(&mut result, parsed);
                }
                HookCommandOutcome::Deny { parsed } => {
                    merge_parsed_hook_output(&mut result, parsed);
                    result.denied = true;
                    return result;
                }
                HookCommandOutcome::Failed { parsed } => {
                    merge_parsed_hook_output(&mut result, parsed);
                    match command.on_failure() {
                        HookOnFailure::Continue => {}
                        HookOnFailure::Block => {
                            result.denied = true;
                            return result;
                        }
                        HookOnFailure::Stop => {
                            result.failed = true;
                            return result;
                        }
                    }
                }
                HookCommandOutcome::Cancelled { message } => {
                    result.cancelled = true;
                    result.messages.push(message);
                    return result;
                }
            }
        }

        result
    }

    fn run_hook(
        hook: &RuntimeHookCommand,
        call: &HookCall<'_>,
        payload: &str,
        abort_signal: Option<&HookAbortSignal>,
    ) -> HookCommandOutcome {
        let (event, subject) = (call.event, call.subject);
        let limit = hook.timeout().unwrap_or(hook_kinds::REQUEST_LIMIT);
        let waited = match hook.kind() {
            HookKind::Command => return Self::run_command(hook, call, payload, abort_signal),
            HookKind::Background => {
                let child = hook_process(hook.command(), call).command;
                match hook_kinds::leave_running(child, payload, hook.timeout()) {
                    Ok(()) => Waited::Answer(String::new()),
                    Err(error) => Waited::Failed(error.to_string()),
                }
            }
            HookKind::Http(headers) => {
                hook_kinds::post(hook.command(), headers, payload, limit, abort_signal)
            }
            HookKind::Prompt(model) => {
                match hook_kinds::judge(
                    model.as_deref(),
                    hook.command(),
                    payload,
                    limit,
                    abort_signal,
                ) {
                    Ok(None) => Waited::Answer(String::new()),
                    Ok(Some(reason)) => {
                        return HookCommandOutcome::Deny {
                            parsed: ParsedHookOutput {
                                messages: vec![reason],
                                ..ParsedHookOutput::default()
                            },
                        }
                    }
                    Err(waited) => waited,
                }
            }
        };
        let name = clip_name(hook.command());
        match waited {
            Waited::Answer(answer) => {
                let parsed = parse_hook_output(event, subject, &name, &answer, "");
                if parsed.deny {
                    HookCommandOutcome::Deny { parsed }
                } else {
                    HookCommandOutcome::Allow { parsed }
                }
            }
            Waited::Failed(error) => HookCommandOutcome::Failed {
                parsed: ParsedHookOutput {
                    messages: vec![format!("{} hook `{name}` failed: {error}", event.as_str())],
                    ..ParsedHookOutput::default()
                },
            },
            Waited::Cancelled => HookCommandOutcome::Cancelled {
                message: format!(
                    "{} hook `{name}` cancelled while handling `{subject}`",
                    event.as_str()
                ),
            },
        }
    }

    fn run_command(
        hook: &RuntimeHookCommand,
        call: &HookCall<'_>,
        payload: &str,
        abort_signal: Option<&HookAbortSignal>,
    ) -> HookCommandOutcome {
        let command = hook.command();
        let event = call.event;
        let tool_name = call.subject;
        let mut child = hook_process(command, call);
        child.stdin(Stdio::piped());
        child.stdout(Stdio::piped());
        child.stderr(Stdio::piped());

        match child.output_with_stdin(payload.as_bytes(), abort_signal, hook.timeout()) {
            Ok(CommandExecution::TimedOut) => HookCommandOutcome::Failed {
                parsed: ParsedHookOutput {
                    messages: vec![format!(
                        "{} hook `{command}` stopped: it ran longer than its timeout",
                        event.as_str()
                    )],
                    ..ParsedHookOutput::default()
                },
            },
            Ok(CommandExecution::Finished(output)) => {
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let mut parsed = parse_hook_output(event, tool_name, command, &stdout, &stderr);
                // A hook that blocks often says why on stderr only.
                if output.status.code() == Some(2)
                    && parsed.messages.is_empty()
                    && !stderr.is_empty()
                {
                    parsed.messages.push(stderr.clone());
                }
                let primary_message = parsed.primary_message().map(ToOwned::to_owned);
                match output.status.code() {
                    Some(0) => {
                        if parsed.deny {
                            HookCommandOutcome::Deny { parsed }
                        } else {
                            HookCommandOutcome::Allow { parsed }
                        }
                    }
                    Some(2) => HookCommandOutcome::Deny {
                        parsed: parsed.with_fallback_message(
                            if call.match_subject && event != HookEvent::PreSkillShellCommand {
                                format!("{} hook denied tool `{tool_name}`", event.as_str())
                            } else {
                                format!("{} hook denied `{tool_name}`", event.as_str())
                            },
                        ),
                    },
                    Some(code) => HookCommandOutcome::Failed {
                        parsed: parsed.with_fallback_message(format_hook_failure(
                            command,
                            code,
                            primary_message.as_deref(),
                            stderr.as_str(),
                        )),
                    },
                    None => HookCommandOutcome::Failed {
                        parsed: parsed.with_fallback_message(format!(
                            "{} hook `{command}` terminated by signal while handling `{}`",
                            event.as_str(),
                            tool_name
                        )),
                    },
                }
            }
            Ok(CommandExecution::Cancelled) => HookCommandOutcome::Cancelled {
                message: format!(
                    "{} hook `{command}` cancelled while handling `{tool_name}`",
                    event.as_str()
                ),
            },
            Err(error) => HookCommandOutcome::Failed {
                parsed: ParsedHookOutput {
                    messages: vec![format!(
                        "{} hook `{command}` failed to start for `{}`: {error}",
                        event.as_str(),
                        tool_name
                    )],
                    ..ParsedHookOutput::default()
                },
            },
        }
    }
}

/// A signal that stops a hook after `limit`.
fn abort_after(limit: Duration) -> HookAbortSignal {
    let signal = HookAbortSignal::new();
    let expired = signal.clone();
    thread::spawn(move || {
        thread::sleep(limit);
        expired.abort();
    });
    signal
}

enum HookCommandOutcome {
    Allow { parsed: ParsedHookOutput },
    Deny { parsed: ParsedHookOutput },
    Failed { parsed: ParsedHookOutput },
    Cancelled { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ParsedHookOutput {
    messages: Vec<String>,
    deny: bool,
    permission_override: Option<PermissionOverride>,
    permission_reason: Option<String>,
    updated_input: Option<String>,
}

impl ParsedHookOutput {
    fn with_fallback_message(mut self, fallback: String) -> Self {
        if self.messages.is_empty() {
            self.messages.push(fallback);
        }
        self
    }

    fn primary_message(&self) -> Option<&str> {
        self.messages.first().map(String::as_str)
    }
}

fn merge_parsed_hook_output(target: &mut HookRunResult, parsed: ParsedHookOutput) {
    target.messages.extend(parsed.messages);
    // One hook's refusal is not undone by the next one's approval.
    if parsed.permission_override.is_some()
        && target.permission_override != Some(PermissionOverride::Deny)
    {
        target.permission_reason = None;
        target.permission_override = parsed.permission_override;
    }
    if parsed.permission_reason.is_some()
        && (target.permission_reason.is_none()
            || target.permission_override != Some(PermissionOverride::Deny))
    {
        target.permission_reason = parsed.permission_reason;
    }
    if parsed.updated_input.is_some() {
        target.updated_input = parsed.updated_input;
    }
}

fn parse_hook_output(
    event: HookEvent,
    tool_name: &str,
    command: &str,
    stdout: &str,
    stderr: &str,
) -> ParsedHookOutput {
    if stdout.is_empty() {
        return ParsedHookOutput::default();
    }

    let root = match serde_json::from_str::<Value>(stdout) {
        Ok(Value::Object(root)) => root,
        Ok(value) => {
            return ParsedHookOutput {
                messages: vec![format_invalid_hook_output(
                    event,
                    tool_name,
                    command,
                    &format!(
                        "expected top-level JSON object, got {}",
                        json_type_name(&value)
                    ),
                    stdout,
                    stderr,
                )],
                ..ParsedHookOutput::default()
            };
        }
        Err(error) if looks_like_json_attempt(stdout) => {
            return ParsedHookOutput {
                messages: vec![format_invalid_hook_output(
                    event,
                    tool_name,
                    command,
                    &error.to_string(),
                    stdout,
                    stderr,
                )],
                ..ParsedHookOutput::default()
            };
        }
        Err(_) => {
            return ParsedHookOutput {
                messages: vec![stdout.to_string()],
                ..ParsedHookOutput::default()
            };
        }
    };

    let mut parsed = ParsedHookOutput::default();

    if let Some(message) = root.get("systemMessage").and_then(Value::as_str) {
        parsed.messages.push(message.to_string());
    }
    if let Some(message) = root.get("reason").and_then(Value::as_str) {
        parsed.messages.push(message.to_string());
    }
    if root.get("continue").and_then(Value::as_bool) == Some(false)
        || root.get("decision").and_then(Value::as_str) == Some("block")
    {
        parsed.deny = true;
    }

    if let Some(Value::Object(specific)) = root.get("hookSpecificOutput") {
        if let Some(Value::String(additional_context)) = specific.get("additionalContext") {
            parsed.messages.push(additional_context.clone());
        }
        if let Some(decision) = specific.get("permissionDecision").and_then(Value::as_str) {
            parsed.permission_override = match decision {
                "allow" => Some(PermissionOverride::Allow),
                "deny" => Some(PermissionOverride::Deny),
                "ask" => Some(PermissionOverride::Ask),
                _ => None,
            };
        }
        if let Some(reason) = specific
            .get("permissionDecisionReason")
            .and_then(Value::as_str)
        {
            parsed.permission_reason = Some(reason.to_string());
        }
        // `PermissionRequest` hooks answer in this form.
        if let Some(decision) = specific.get("decision") {
            parsed.permission_override = match decision.get("behavior").and_then(Value::as_str) {
                Some("allow") => Some(PermissionOverride::Allow),
                Some("deny") => Some(PermissionOverride::Deny),
                _ => parsed.permission_override,
            };
            if let Some(message) = decision.get("message").and_then(Value::as_str) {
                parsed.permission_reason = Some(message.to_string());
            }
        }
        if let Some(updated_input) = specific.get("updatedInput") {
            parsed.updated_input = serde_json::to_string(updated_input).ok();
        }
    }

    if parsed.messages.is_empty() {
        parsed.messages.push(stdout.to_string());
    }

    parsed
}

fn hook_payload(
    event: HookEvent,
    tool_name: &str,
    tool_input: &str,
    tool_output: Option<&str>,
    is_error: bool,
) -> Value {
    match event {
        HookEvent::PostToolUseFailure => json!({
            "hook_event_name": event.as_str(),
            "tool_name": tool_name,
            "tool_input": parse_tool_input(tool_input),
            "tool_input_json": tool_input,
            "tool_error": tool_output,
            "tool_result_is_error": true,
        }),
        _ => json!({
            "hook_event_name": event.as_str(),
            "tool_name": tool_name,
            "tool_input": parse_tool_input(tool_input),
            "tool_input_json": tool_input,
            "tool_output": tool_output,
            "tool_result_is_error": is_error,
        }),
    }
}

fn parse_tool_input(tool_input: &str) -> Value {
    serde_json::from_str(tool_input).unwrap_or_else(|_| json!({ "raw": tool_input }))
}

fn format_invalid_hook_output(
    event: HookEvent,
    tool_name: &str,
    command: &str,
    detail: &str,
    stdout: &str,
    stderr: &str,
) -> String {
    let stdout_preview = bounded_hook_preview(stdout).unwrap_or_else(|| "<empty>".to_string());
    let stderr_preview = bounded_hook_preview(stderr).unwrap_or_else(|| "<empty>".to_string());
    let command_preview = bounded_hook_preview(command).unwrap_or_else(|| "<empty>".to_string());

    format!(
        "hook_invalid_json: phase={} tool={} command={} detail={} stdout_preview={} stderr_preview={}",
        event.as_str(),
        tool_name,
        command_preview,
        detail,
        stdout_preview,
        stderr_preview
    )
}

fn bounded_hook_preview(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut preview = String::new();
    for (count, ch) in trimmed.chars().enumerate() {
        if count == HOOK_PREVIEW_CHAR_LIMIT {
            preview.push('…');
            break;
        }
        match ch {
            '\n' => preview.push_str("\\n"),
            '\r' => preview.push_str("\\r"),
            '\t' => preview.push_str("\\t"),
            control if control.is_control() => {
                let _ = write!(&mut preview, "\\u{{{:x}}}", control as u32);
            }
            _ => preview.push(ch),
        }
    }
    Some(preview)
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn looks_like_json_attempt(value: &str) -> bool {
    matches!(value.trim_start().chars().next(), Some('{' | '['))
}

fn format_hook_failure(command: &str, code: i32, stdout: Option<&str>, stderr: &str) -> String {
    let mut message = format!("Hook `{command}` exited with status {code}");
    if let Some(stdout) = stdout.filter(|stdout| !stdout.is_empty()) {
        message.push_str(": ");
        message.push_str(stdout);
    } else if !stderr.is_empty() {
        message.push_str(": ");
        message.push_str(stderr);
    }
    message
}

/// `text` as an environment variable's value. Linux starts no program with a
/// variable over 128 KiB, or with a NUL in one: the end of a long text is left
/// out. The hook gets all of it on stdin.
fn env_value(text: &str) -> String {
    const LIMIT: usize = 100_000;
    let mut end = text.len().min(LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].replace('\0', "")
}

/// A prompt can be long; the first line names it well enough.
fn clip_name(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    match line.char_indices().nth(80) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_string(),
    }
}

fn hook_process(command: &str, call: &HookCall<'_>) -> CommandWithStdin {
    let mut child = shell_command(command);
    child.env("HOOK_EVENT", call.event.as_str());
    for (key, value) in &call.env {
        child.env(key, env_value(value));
    }
    child
}

fn shell_command(command: &str) -> CommandWithStdin {
    #[cfg(windows)]
    let command_builder = {
        let mut command_builder = Command::new("cmd");
        command_builder.arg("/C").arg(command);
        CommandWithStdin::new(command_builder)
    };

    #[cfg(not(windows))]
    let command_builder = {
        let mut command_builder = Command::new("sh");
        command_builder.arg("-lc").arg(command);
        CommandWithStdin::new(command_builder)
    };

    command_builder
}

struct CommandWithStdin {
    command: Command,
}

impl CommandWithStdin {
    fn new(command: Command) -> Self {
        Self { command }
    }

    fn stdin(&mut self, cfg: Stdio) -> &mut Self {
        self.command.stdin(cfg);
        self
    }

    fn stdout(&mut self, cfg: Stdio) -> &mut Self {
        self.command.stdout(cfg);
        self
    }

    fn stderr(&mut self, cfg: Stdio) -> &mut Self {
        self.command.stderr(cfg);
        self
    }

    fn env<K, V>(&mut self, key: K, value: V) -> &mut Self
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.command.env(key, value);
        self
    }

    fn output_with_stdin(
        &mut self,
        stdin: &[u8],
        abort_signal: Option<&HookAbortSignal>,
        limit: Option<Duration>,
    ) -> std::io::Result<CommandExecution> {
        let started = std::time::Instant::now();
        let mut child = self.command.spawn()?;
        // Written and read on threads: a hook that prints more than a pipe
        // holds, or does not read its input, would otherwise never end.
        if let Some(mut child_stdin) = child.stdin.take() {
            let input = stdin.to_vec();
            thread::spawn(move || {
                // Fails when the hook ends without reading it all.
                let _ = child_stdin.write_all(&input);
            });
        }
        let stdout = crate::child_wait::read_on_thread(child.stdout.take());
        let stderr = crate::child_wait::read_on_thread(child.stderr.take());

        loop {
            if abort_signal.is_some_and(HookAbortSignal::is_aborted) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(CommandExecution::Cancelled);
            }
            if limit.is_some_and(|limit| started.elapsed() >= limit) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(CommandExecution::TimedOut);
            }

            match child.try_wait()? {
                Some(status) => {
                    let read = |reader: Option<thread::JoinHandle<Vec<u8>>>| {
                        reader
                            .and_then(|reader| reader.join().ok())
                            .unwrap_or_default()
                    };
                    return Ok(CommandExecution::Finished(std::process::Output {
                        status,
                        stdout: read(stdout),
                        stderr: read(stderr),
                    }));
                }
                None => thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

enum CommandExecution {
    Finished(std::process::Output),
    Cancelled,
    TimedOut,
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use super::{
        HookAbortSignal, HookEvent, HookProgressEvent, HookProgressReporter, HookRunResult,
        HookRunner,
    };
    use crate::config::{
        HookKind, HookOnFailure, RuntimeFeatureConfig, RuntimeHookCommand, RuntimeHookConfig,
    };
    use crate::permissions::PermissionOverride;

    fn pre_tool_use(hooks: Vec<RuntimeHookCommand>) -> HookRunner {
        HookRunner::new(RuntimeHookConfig::from_hook_commands(
            hooks,
            Vec::new(),
            Vec::new(),
        ))
    }

    /// Answers one request with `status` and `body`; gives back the request.
    fn answering(status: &str, body: &str) -> (String, thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let answer = format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let served = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = String::new();
            let mut chunk = [0; 4096];
            while !request.trim_end().ends_with('}') {
                let read = socket.read(&mut chunk).unwrap();
                assert!(read > 0, "{request}");
                request.push_str(&String::from_utf8_lossy(&chunk[..read]));
            }
            socket.write_all(answer.as_bytes()).unwrap();
            request
        });
        (url, served)
    }

    fn http(url: String) -> RuntimeHookCommand {
        let headers = [("X-Team".to_string(), "blue".to_string())].into();
        RuntimeHookCommand::new(url)
            .with_kind(HookKind::Http(headers))
            .with_on_failure(HookOnFailure::Continue)
    }

    #[test]
    fn an_http_hook_gets_the_event_and_its_answer_counts() {
        let (url, served) = answering("200 OK", r#"{"decision":"block","reason":"not today"}"#);
        let result = pre_tool_use(vec![http(url)]).run_pre_tool_use("bash", r#"{"command":"ls"}"#);
        assert!(result.is_denied());
        assert_eq!(result.messages(), ["not today"]);
        let request = served.join().unwrap().to_lowercase();
        assert!(request.starts_with("post /hook "), "{request}");
        assert!(request.contains("x-team: blue"));
        assert!(request.contains(r#""tool_name":"bash""#));

        // An empty answer lets it pass; an error is reported and passes too.
        let (url, _served) = answering("204 No Content", "");
        assert_eq!(
            pre_tool_use(vec![http(url)]).run_pre_tool_use("bash", "{}"),
            HookRunResult::allow(Vec::new())
        );
        let (url, _served) = answering("500 Oops", "");
        let result = pre_tool_use(vec![http(url)]).run_pre_tool_use("bash", "{}");
        assert!(!result.is_denied() && !result.is_failed());
        assert!(result.messages()[0].contains("HTTP 500"), "{result:?}");
    }

    #[test]
    fn a_prompt_hook_asks_the_model() {
        crate::set_hook_asker(|question| {
            assert_eq!(question.model.as_deref(), Some("small"));
            Ok(if question.text.contains("rm -rf") {
                r#"{"ok": false, "reason": "it deletes"}"#.to_string()
            } else {
                r#"{"ok": true}"#.to_string()
            })
        });
        let hook = RuntimeHookCommand::new("Is this safe? $ARGUMENTS")
            .with_kind(HookKind::Prompt(Some("small".to_string())));
        let runner = pre_tool_use(vec![hook]);
        let refused = runner.run_pre_tool_use("bash", r#"{"command":"rm -rf x"}"#);
        assert!(refused.is_denied());
        assert_eq!(refused.messages(), ["it deletes"]);
        assert!(!runner
            .run_pre_tool_use("bash", r#"{"command":"ls"}"#)
            .is_denied());
    }

    #[cfg(unix)]
    #[test]
    fn a_background_hook_is_not_waited_for_and_a_timeout_ends_one() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let slow = format!("sleep 0.5; cat > '{}'; exit 2", out.display());
        let started = std::time::Instant::now();
        let hook = RuntimeHookCommand::new(slow).with_kind(HookKind::Background);
        let result = pre_tool_use(vec![hook]).run_pre_tool_use("bash", "{}");
        assert_eq!(result, HookRunResult::allow(Vec::new()));
        assert!(started.elapsed() < Duration::from_millis(450));
        let written = || std::fs::read_to_string(&out).unwrap_or_default();
        while !written().ends_with('}') && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(written().contains(r#""tool_name":"bash""#));

        let started = std::time::Instant::now();
        let hook =
            RuntimeHookCommand::new("exec sleep 20").with_timeout(Some(Duration::from_millis(300)));
        let result = pre_tool_use(vec![hook]).run_pre_tool_use("bash", "{}");
        assert!(result.is_failed(), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    struct RecordingReporter {
        events: Vec<HookProgressEvent>,
    }

    impl HookProgressReporter for RecordingReporter {
        fn on_event(&mut self, event: &HookProgressEvent) {
            self.events.push(event.clone());
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_hook_may_print_a_lot_and_ignore_its_input() {
        let runner = HookRunner::new(RuntimeHookConfig::new(
            vec![shell_snippet("head -c 300000 /dev/zero | tr '\\0' x")],
            Vec::new(),
            Vec::new(),
        ));
        let input = format!(r#"{{"text":"{}"}}"#, "y".repeat(300_000));
        let result = runner.run_pre_tool_use("Read", &input);
        assert!(result.messages().concat().len() >= 300_000);
    }

    #[test]
    fn allows_exit_code_zero_and_captures_stdout() {
        let runner = HookRunner::new(RuntimeHookConfig::new(
            vec![shell_snippet("printf 'pre ok'")],
            Vec::new(),
            Vec::new(),
        ));

        let result = runner.run_pre_tool_use("Read", r#"{"path":"README.md"}"#);

        assert_eq!(result, HookRunResult::allow(vec!["pre ok".to_string()]));
    }

    #[test]
    fn object_style_hook_matchers_filter_runtime_execution() {
        let runner = HookRunner::new(RuntimeHookConfig::from_hook_commands(
            vec![
                RuntimeHookCommand::new(shell_snippet("printf 'legacy'")),
                RuntimeHookCommand::with_matcher(
                    shell_snippet("printf 'bash only'"),
                    Some("Bash".to_string()),
                ),
                RuntimeHookCommand::with_matcher(
                    shell_snippet("printf 'read only'"),
                    Some("Read*".to_string()),
                ),
            ],
            Vec::new(),
            Vec::new(),
        ));

        let read_result = runner.run_pre_tool_use("ReadFile", r#"{"path":"README.md"}"#);
        let bash_result = runner.run_pre_tool_use("Bash", r#"{"command":"pwd"}"#);

        assert_eq!(
            read_result,
            HookRunResult::allow(vec!["legacy".to_string(), "read only".to_string()])
        );
        assert_eq!(
            bash_result,
            HookRunResult::allow(vec!["legacy".to_string(), "bash only".to_string()])
        );
    }

    #[test]
    fn denies_exit_code_two() {
        let runner = HookRunner::new(RuntimeHookConfig::new(
            vec![shell_snippet("printf 'blocked by hook'; exit 2")],
            Vec::new(),
            Vec::new(),
        ));

        let result = runner.run_pre_tool_use("Bash", r#"{"command":"pwd"}"#);

        assert!(result.is_denied());
        assert_eq!(result.messages(), &["blocked by hook".to_string()]);
    }

    #[test]
    fn propagates_other_non_zero_statuses_as_failures() {
        let runner = HookRunner::from_feature_config(&RuntimeFeatureConfig::default().with_hooks(
            RuntimeHookConfig::new(
                vec![shell_snippet("printf 'warning hook'; exit 1")],
                Vec::new(),
                Vec::new(),
            ),
        ));

        // given
        // when
        let result = runner.run_pre_tool_use("Edit", r#"{"file":"src/lib.rs"}"#);

        // then
        assert!(result.is_failed());
        assert!(result
            .messages()
            .iter()
            .any(|message| message.contains("warning hook")));
    }

    #[test]
    fn parses_pre_hook_permission_override_and_updated_input() {
        let runner = HookRunner::new(RuntimeHookConfig::new(
            vec![shell_snippet(
                r#"printf '%s' '{"systemMessage":"updated","hookSpecificOutput":{"permissionDecision":"allow","permissionDecisionReason":"hook ok","updatedInput":{"command":"git status"}}}'"#,
            )],
            Vec::new(),
            Vec::new(),
        ));

        let result = runner.run_pre_tool_use("bash", r#"{"command":"pwd"}"#);

        assert_eq!(
            result.permission_override(),
            Some(PermissionOverride::Allow)
        );
        assert_eq!(result.permission_reason(), Some("hook ok"));
        assert_eq!(result.updated_input(), Some(r#"{"command":"git status"}"#));
        assert!(result.messages().iter().any(|message| message == "updated"));
    }

    #[test]
    fn runs_post_tool_use_failure_hooks() {
        // given
        let runner = HookRunner::new(RuntimeHookConfig::new(
            Vec::new(),
            Vec::new(),
            vec![shell_snippet("printf 'failure hook ran'")],
        ));

        // when
        let result =
            runner.run_post_tool_use_failure("bash", r#"{"command":"false"}"#, "command failed");

        // then
        assert!(!result.is_denied());
        assert_eq!(result.messages(), &["failure hook ran".to_string()]);
    }

    #[test]
    fn stops_running_failure_hooks_after_failure() {
        // given
        let runner = HookRunner::new(RuntimeHookConfig::new(
            Vec::new(),
            Vec::new(),
            vec![
                shell_snippet("printf 'broken failure hook'; exit 1"),
                shell_snippet("printf 'later failure hook'"),
            ],
        ));

        // when
        let result =
            runner.run_post_tool_use_failure("bash", r#"{"command":"false"}"#, "command failed");

        // then
        assert!(result.is_failed());
        assert!(result
            .messages()
            .iter()
            .any(|message| message.contains("broken failure hook")));
        assert!(!result
            .messages()
            .iter()
            .any(|message| message == "later failure hook"));
    }

    #[test]
    fn executes_hooks_in_configured_order() {
        // given
        let runner = HookRunner::new(RuntimeHookConfig::new(
            vec![
                shell_snippet("printf 'first'"),
                shell_snippet("printf 'second'"),
            ],
            Vec::new(),
            Vec::new(),
        ));
        let mut reporter = RecordingReporter { events: Vec::new() };

        // when
        let result = runner.run_pre_tool_use_with_context(
            "Read",
            r#"{"path":"README.md"}"#,
            None,
            Some(&mut reporter),
        );

        // then
        assert_eq!(
            result,
            HookRunResult::allow(vec!["first".to_string(), "second".to_string()])
        );
        assert_eq!(reporter.events.len(), 4);
        assert!(matches!(
            &reporter.events[0],
            HookProgressEvent::Started {
                event: HookEvent::PreToolUse,
                command,
                ..
            } if command == "printf 'first'"
        ));
        assert!(matches!(
            &reporter.events[1],
            HookProgressEvent::Completed {
                event: HookEvent::PreToolUse,
                command,
                ..
            } if command == "printf 'first'"
        ));
        assert!(matches!(
            &reporter.events[2],
            HookProgressEvent::Started {
                event: HookEvent::PreToolUse,
                command,
                ..
            } if command == "printf 'second'"
        ));
        assert!(matches!(
            &reporter.events[3],
            HookProgressEvent::Completed {
                event: HookEvent::PreToolUse,
                command,
                ..
            } if command == "printf 'second'"
        ));
    }

    #[test]
    fn stops_running_hooks_after_failure() {
        // given
        let runner = HookRunner::new(RuntimeHookConfig::new(
            vec![
                shell_snippet("printf 'broken'; exit 1"),
                shell_snippet("printf 'later'"),
            ],
            Vec::new(),
            Vec::new(),
        ));

        // when
        let result = runner.run_pre_tool_use("Edit", r#"{"file":"src/lib.rs"}"#);

        // then
        assert!(result.is_failed());
        assert!(result
            .messages()
            .iter()
            .any(|message| message.contains("broken")));
        assert!(!result.messages().iter().any(|message| message == "later"));
    }

    #[test]
    fn malformed_nonempty_hook_output_reports_explicit_diagnostic_with_previews() {
        let runner = HookRunner::new(RuntimeHookConfig::new(
            vec![shell_snippet(
                "printf '{not-json\nsecond line'; printf 'stderr warning' >&2; exit 1",
            )],
            Vec::new(),
            Vec::new(),
        ));

        let result = runner.run_pre_tool_use("Edit", r#"{"file":"src/lib.rs"}"#);

        assert!(result.is_failed());
        let rendered = result.messages().join("\n");
        assert!(rendered.contains("hook_invalid_json:"));
        assert!(rendered.contains("phase=PreToolUse"));
        assert!(rendered.contains("tool=Edit"));
        assert!(rendered.contains("command=printf '{not-json"));
        assert!(rendered.contains("printf 'stderr warning' >&2; exit 1"));
        assert!(rendered.contains("detail=key must be a string"));
        assert!(rendered.contains("stdout_preview={not-json"));
        assert!(rendered.contains("second line stderr_preview=stderr warning"));
        assert!(rendered.contains("stderr_preview=stderr warning"));
    }

    #[test]
    fn abort_signal_cancels_long_running_hook_and_reports_progress() {
        let runner = HookRunner::new(RuntimeHookConfig::new(
            vec![shell_snippet("sleep 5")],
            Vec::new(),
            Vec::new(),
        ));
        let abort_signal = HookAbortSignal::new();
        let abort_signal_for_thread = abort_signal.clone();
        let mut reporter = RecordingReporter { events: Vec::new() };

        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            abort_signal_for_thread.abort();
        });

        let result = runner.run_pre_tool_use_with_context(
            "bash",
            r#"{"command":"sleep 5"}"#,
            Some(&abort_signal),
            Some(&mut reporter),
        );

        assert!(result.is_cancelled());
        assert!(reporter.events.iter().any(|event| matches!(
            event,
            HookProgressEvent::Started {
                event: HookEvent::PreToolUse,
                ..
            }
        )));
        assert!(reporter.events.iter().any(|event| matches!(
            event,
            HookProgressEvent::Cancelled {
                event: HookEvent::PreToolUse,
                ..
            }
        )));
    }

    #[test]
    fn user_prompt_submit_hooks_see_prompt_attachments_and_model() {
        let config = RuntimeHookConfig::default().with_lifecycle_hooks(
            vec![RuntimeHookCommand::new(shell_snippet(
                r#"cat > /dev/null; printf 'ctx for %s' "$HOOK_PROMPT""#,
            ))],
            Vec::new(),
            Vec::new(),
        );
        let runner = HookRunner::new(config).with_model("test-model");

        let result =
            runner.run_user_prompt_submit("hello", &[serde_json::json!({"type": "image"})]);

        assert!(!result.is_denied());
        assert_eq!(result.messages(), &["ctx for hello".to_string()]);
    }

    #[cfg(not(windows))]
    #[test]
    fn hook_payload_carries_model_and_attachments() {
        let config = RuntimeHookConfig::default().with_lifecycle_hooks(
            vec![RuntimeHookCommand::new(
                r#"python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["model"], d["attachments"][0]["path"])'"#,
            )],
            Vec::new(),
            Vec::new(),
        );
        let runner = HookRunner::new(config).with_model("m1");

        let result = runner.run_user_prompt_submit(
            "p",
            &[serde_json::json!({"type": "image", "path": "a.png"})],
        );

        assert_eq!(result.messages(), &["m1 a.png".to_string()]);
    }

    #[test]
    fn user_prompt_submit_block_denies_prompt() {
        let config = RuntimeHookConfig::default().with_lifecycle_hooks(
            vec![RuntimeHookCommand::new(shell_snippet(
                r#"printf '%s' '{"decision":"block","reason":"no secrets"}'"#,
            ))],
            Vec::new(),
            Vec::new(),
        );

        let result = HookRunner::new(config).run_user_prompt_submit("my password", &[]);

        assert!(result.is_denied());
        assert_eq!(result.messages(), &["no secrets".to_string()]);
    }

    #[test]
    fn interrupt_and_skill_shell_hooks_run() {
        let config = RuntimeHookConfig::default().with_lifecycle_hooks(
            Vec::new(),
            vec![RuntimeHookCommand::new(shell_snippet(
                r#"printf 'stopped by %s' "$HOOK_INTERRUPT_REASON""#,
            ))],
            vec![RuntimeHookCommand::with_matcher(
                shell_snippet("printf 'no'; exit 2"),
                Some("deploy*".to_string()),
            )],
        );
        let runner = HookRunner::new(config);

        assert_eq!(
            runner.run_interrupt("user").messages(),
            &["stopped by user".to_string()]
        );
        assert!(runner
            .run_pre_skill_shell_command("deploy-prod", "kubectl apply")
            .is_denied());
        assert!(!runner
            .run_pre_skill_shell_command("review", "git diff")
            .is_denied());
    }

    #[test]
    fn on_failure_continue_and_block() {
        use crate::config::HookOnFailure;
        let continuing = HookRunner::new(RuntimeHookConfig::from_hook_commands(
            vec![
                RuntimeHookCommand::new(shell_snippet("printf 'flaky'; exit 1"))
                    .with_on_failure(HookOnFailure::Continue),
                RuntimeHookCommand::new(shell_snippet("printf 'later'")),
            ],
            Vec::new(),
            Vec::new(),
        ));
        let result = continuing.run_pre_tool_use("Bash", "{}");
        assert!(!result.is_failed() && !result.is_denied());
        assert!(result.messages().iter().any(|message| message == "later"));

        let blocking = HookRunner::new(RuntimeHookConfig::from_hook_commands(
            vec![RuntimeHookCommand::new(shell_snippet("exit 1"))
                .with_on_failure(HookOnFailure::Block)],
            Vec::new(),
            Vec::new(),
        ));
        assert!(blocking.run_pre_tool_use("Bash", "{}").is_denied());
    }

    #[cfg(windows)]
    fn shell_snippet(script: &str) -> String {
        script.replace('\'', "\"")
    }

    #[cfg(not(windows))]
    fn shell_snippet(script: &str) -> String {
        script.to_string()
    }

    fn session_runner(event: &'static str, command: &str, matcher: Option<&str>) -> HookRunner {
        let mut config = RuntimeHookConfig::default();
        config.push_session_event(
            event,
            RuntimeHookCommand::with_matcher(command.to_string(), matcher.map(str::to_string)),
        );
        HookRunner::new(config)
    }

    #[cfg(unix)]
    #[test]
    fn a_stop_hook_sends_the_agent_back_with_its_reason_from_stderr() {
        let runner = session_runner("Stop", "echo 'tests fail' >&2; exit 2", None);
        let result = runner.run_stop("done", false, None);
        assert!(result.is_denied());
        assert_eq!(result.messages(), ["tests fail"]);
    }

    #[cfg(unix)]
    #[test]
    fn session_events_match_their_subject_and_carry_the_session() {
        let runner = session_runner("SessionStart", "cat", Some("resume"))
            .with_session("abc", std::path::Path::new("/s/abc.jsonl"));
        assert!(runner.run_session_start("startup").messages().is_empty());
        let result = runner.run_session_start("resume");
        let sent: serde_json::Value = serde_json::from_str(&result.messages()[0]).expect("json");
        assert_eq!(sent["hook_event_name"], "SessionStart");
        assert_eq!(sent["source"], "resume");
        assert_eq!(sent["session_id"], "abc");
        assert_eq!(sent["transcript_path"], "/s/abc.jsonl");
        assert!(sent["cwd"].is_string());
    }

    #[cfg(unix)]
    #[test]
    fn a_pre_compact_hook_may_block_one_trigger_only() {
        let runner = session_runner("PreCompact", "exit 2", Some("manual"));
        assert!(runner.run_pre_compact("manual").is_denied());
        assert!(!runner.run_pre_compact("auto").is_denied());
    }

    fn permission_answer(commands: &[&str], host: bool) -> super::PermissionAnswer {
        let hooks: Vec<String> = commands
            .iter()
            .map(|command| (*command).to_string())
            .collect();
        let config = serde_json::json!({ "hooks": { "PermissionRequest": hooks } });
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("settings.json"), config.to_string()).expect("write");
        let loaded = crate::ConfigLoader::new(dir.path().join("none"), dir.path())
            .load()
            .expect("config");
        HookRunner::from_feature_config(loaded.feature_config()).run_permission_request(
            "bash",
            r#"{"command":"rm x"}"#,
            None,
            host,
            None,
        )
    }

    #[test]
    fn permission_request_hooks_answer_for_the_user() {
        use super::PermissionAnswer::{Allow, Ask, Deny, Failed};
        let allow = r#"echo '{"hookSpecificOutput":{"decision":{"behavior":"allow"}}}'"#;
        let deny = r#"echo '{"hookSpecificOutput":{"decision":{"behavior":"deny","message":"not today"}}}'"#;
        assert_eq!(permission_answer(&[], false), Ask);
        assert_eq!(permission_answer(&["true"], false), Ask);
        assert_eq!(permission_answer(&[allow], false), Allow);
        assert_eq!(permission_answer(&[deny], false), Deny("not today".into()));
        // No hook undoes another's refusal.
        assert_eq!(
            permission_answer(&[deny, allow], false),
            Deny("not today".into())
        );
        assert_eq!(
            permission_answer(&["echo no >&2; exit 2"], false),
            Deny("no".into())
        );
        assert!(matches!(permission_answer(&["exit 1"], false), Failed(_)));
        // Leaving the sandbox stays the user's decision.
        assert_eq!(permission_answer(&[allow], true), Ask);
        assert_eq!(permission_answer(&[deny], true), Deny("not today".into()));
        // It sees the call.
        assert_eq!(
            permission_answer(&["grep -q '\"command\":\"rm x\"' && exit 2"], false),
            Deny("PermissionRequest hook denied tool `bash`".into())
        );
    }
}
