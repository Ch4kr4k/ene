//! `ene desktop-agent`: runs one ene session for the desktop app
//! (`ene-desktop`) over JSON lines instead of a terminal.
//!
//! The app starts one agent per open chat, in that chat's working directory,
//! optionally with `--resume <session.jsonl>`, or with `--incognito` to keep
//! nothing on disk. Commands arrive on stdin, one
//! JSON object per line:
//!
//! - `{"cmd":"prompt","text":"..."}` runs a turn; during one it is queued
//!   (a terminal slash command such as `/undo` or `/compact` runs as in the
//!   REPL instead, after the running turn, its output sent as a `notice`)
//!   for the model's next step (`queued` event), and `/btw <question>` is
//!   answered at once without entering the conversation (`btw` event)
//! - `{"cmd":"cancel"}` stops the running turn (like Esc in the REPL)
//! - `{"cmd":"permission","id":N,"decision":"allow"|"always"|"deny"}`
//! - `{"cmd":"answer","id":N,"text":"..."}` answers an `AskUserQuestion`
//! - `{"cmd":"model","model":"..."}` switches the model for later turns
//!
//! Events go to stdout, one JSON object per line with an `ev` field:
//! `ready`, `turn_start`, `text`, `thinking`, `tool_call`, `tool_result`,
//! `permission`, `question`, `turn_end`, `context`, `model`, `error`, and
//! `progress` (`done`/`total` prompt tokens a local server has read). Other
//! stdout lines (ene's own notices) are not JSON events; the app ignores
//! them. Everything else (settings, sandbox, permission rules, sessions,
//! `/model` aliases) is the same as in the terminal REPL. `turn_end` has a
//! `status`: `done`, `stopped` (by the user) or `error`, after an `error`
//! event that says why.
//!
//! `ene acp serve` runs the same agent for an editor, speaking the Agent
//! Client Protocol instead (see [`acp`]).

mod acp;

use std::collections::BTreeSet;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;

use ene_session::approvals;
use ene_session::front_end::{self, Activity, FrontEnd, ToolOutput};
use serde_json::{json, Value};

use crate::terminal::Terminal;
use crate::{
    known_context_window, resolve_model_alias_with_config, resolve_repl_model,
    tool_result_for_model, AllowedToolSet, LiveCli, PermissionMode,
};

/// Set while this process runs as a desktop agent; the stream and tool hooks
/// below do nothing otherwise.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Whether the current turn has sent any reply text.
static TEXT_SENT: AtomicBool = AtomicBool::new(false);
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
/// An incognito chat: nothing is saved to disk.
static INCOGNITO: AtomicBool = AtomicBool::new(false);
/// Where event lines go: a copy of the stdout the agent started with, so
/// that a slash command's captured output ([`capture_output`]) never takes
/// an event with it. Writers hold the lock for a line at a time.
static OUT: Mutex<Option<std::fs::File>> = Mutex::new(None);
/// Stops the running turn; set while a turn runs.
static CURRENT_ABORT: Mutex<Option<runtime::HookAbortSignal>> = Mutex::new(None);
/// Set while a turn runs on the engine: tool results are then sent from the
/// engine's own reports (which include denied calls and hook feedback), not
/// from the CLI executor.
static ENGINE_TURN: AtomicBool = AtomicBool::new(false);
/// Answers to permission requests and questions, read by the turn thread.
static REPLIES: Mutex<Option<mpsc::Receiver<Reply>>> = Mutex::new(None);

/// What the model should know about the app it is talking through.
const DESKTOP_PROMPT: &str = "# Desktop app\nThe user is chatting through ene's desktop app, which renders your replies as Markdown with syntax-highlighted code blocks (always tag them with a language) and shows images. Images the user attaches are sent to you with their message. The app asks the user before risky commands.";

/// Longest tool output sent to the app for display.
const MAX_TOOL_OUTPUT_CHARS: usize = 20_000;

enum Command {
    Prompt(String),
    Model(String),
    /// Edit-and-resend: drop the conversation from the n-th typed prompt
    /// (0-based) on; the edited prompt follows as a new `prompt`.
    Rewind(usize),
}

enum Reply {
    Permission { id: u64, decision: String },
    Answer { id: u64, text: String },
    Cancel,
}

/// What the app's stop button ends (`None`: nothing runs).
fn set_current_abort(abort: Option<runtime::HookAbortSignal>) {
    *CURRENT_ABORT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = abort;
}

/// Shows `text` in the chat as a notice.
fn notice(text: &str) {
    emit(&json!({"ev": "notice", "text": text}));
}

fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn emit(event: &Value) {
    if acp::is_active() {
        acp::translate(event);
        return;
    }
    let line = event.to_string();
    let mut out = OUT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(out) = out.as_mut() {
        let _ = writeln!(out, "{line}");
        return;
    }
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// Whether a turn is running, so prompts that arrive meanwhile are queued
/// for it instead of waiting for it to end.
static TURN_RUNNING: AtomicBool = AtomicBool::new(false);

/// A piece of the reply as it streams.
pub(crate) fn emit_text(text: &str) {
    if is_active() && !text.is_empty() {
        TEXT_SENT.store(true, Ordering::Relaxed);
        emit(&json!({"ev": "text", "text": text}));
    }
}

/// How far the local server has read the prompt, so the app can show
/// progress during a cold start (about two minutes on a 32k window).
fn emit_prompt_progress(done: u64, total: u64) {
    if is_active() {
        emit(&json!({"ev": "progress", "done": done, "total": total}));
    }
}

pub(crate) fn emit_thinking(text: &str) {
    if is_active() && !text.is_empty() {
        emit(&json!({"ev": "thinking", "text": text}));
    }
}

/// A tool call the model made, once its input is complete.
pub(crate) fn emit_tool_call(id: &str, name: &str, input: &str) {
    if is_active() {
        emit(&json!({"ev": "tool_call", "id": id, "name": name, "input": input}));
    }
}

/// A finished tool call, as the user would read it (bash output as plain
/// text, not the JSON envelope). Results arrive in the order of the calls.
/// Called by the CLI executor; an engine turn reports results itself.
fn emit_tool_result(name: &str, output: &str, is_error: bool) {
    if !ENGINE_TURN.load(Ordering::SeqCst) {
        send_tool_result(name, output, is_error);
    }
}

fn send_tool_result(name: &str, output: &str, is_error: bool) {
    if is_active() {
        emit(&tool_result_event(name, output, is_error));
    }
}

fn tool_result_event(name: &str, output: &str, is_error: bool) -> Value {
    let text = if is_error {
        output.to_string()
    } else {
        tool_result_for_model(name, output.to_string())
    };
    let text = if text.chars().count() > MAX_TOOL_OUTPUT_CHARS {
        let cut: String = text.chars().take(MAX_TOOL_OUTPUT_CHARS).collect();
        format!("{cut}\n… (output cut for display)")
    } else {
        text
    };
    json!({"ev": "tool_result", "name": name, "output": text, "is_error": is_error})
}

/// Puts each tool result after its call. The engine reports the two on
/// separate channels, so a quick tool's result can come first; the app pairs
/// them by name in order and would drop it.
#[derive(Default)]
struct ResultOrder {
    /// Calls shown whose result has not come.
    open: Vec<String>,
    /// Results that came before their call.
    early: Vec<(String, Value)>,
}

impl ResultOrder {
    /// A call was shown; returns its result if that came already.
    fn called(&mut self, name: &str) -> Option<Value> {
        match self.early.iter().position(|(early, _)| early == name) {
            Some(index) => Some(self.early.remove(index).1),
            None => {
                self.open.push(name.to_string());
                None
            }
        }
    }

    /// A result came; returns it if its call was shown, else keeps it.
    fn finished(&mut self, name: &str, result: Value) -> Option<Value> {
        match self.open.iter().position(|open| open == name) {
            Some(index) => {
                self.open.remove(index);
                Some(result)
            }
            None => {
                self.early.push((name.to_string(), result));
                None
            }
        }
    }
}

/// Diff lines shown for one edit in the app.
const EDIT_DIFF_MAX_LINES: usize = 400;

/// What the app shows for a finished write or edit: the change summary and
/// the unified diff (the model gets a one-line summary). `None` for other
/// tools or output that isn't a file change.
fn edit_diff(name: &str, raw: &str) -> Option<String> {
    if !matches!(name, "write_file" | "Write" | "edit_file" | "Edit") {
        return None;
    }
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let path = parsed
        .get("filePath")
        .or_else(|| parsed.get("path"))
        .and_then(Value::as_str)?;
    let mut hunks = parsed
        .get("structuredPatch")
        .map(crate::diff_view::Hunk::from_structured_patch)
        .unwrap_or_default();
    if parsed.get("type").and_then(Value::as_str) == Some("create") {
        let content = parsed
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        hunks = vec![crate::diff_view::Hunk {
            old_start: 0,
            new_start: 1,
            lines: content.lines().map(|line| format!("+{line}")).collect(),
        }];
    }
    if hunks.iter().all(|hunk| hunk.lines.is_empty()) {
        return None;
    }
    let (added, removed) = crate::diff_view::line_counts(&hunks);
    Some(format!(
        "{}\n{}",
        crate::diff_view::change_summary(added, removed),
        crate::diff_view::unified_text(path, &hunks, EDIT_DIFF_MAX_LINES)
    ))
}

/// Files larger than this are not sent whole to an editor.
const FILE_CHANGE_MAX_BYTES: usize = 1024 * 1024;

/// A finished write or edit as ACP's `diff` content: the file's text before
/// (`null` when it was created) and after, so an editor can show and revert
/// it. `None` for other tools and for very large files.
fn file_change(name: &str, raw: &str) -> Option<Value> {
    if !matches!(name, "write_file" | "Write" | "edit_file" | "Edit") {
        return None;
    }
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let text = |key: &str| parsed.get(key).and_then(Value::as_str);
    let path = text("filePath")?;
    let old = text("originalFile");
    // A write reports the new text; an edit only what it replaced.
    let new = match text("content") {
        Some(content) => content.to_string(),
        None => {
            old?;
            std::fs::read_to_string(path).ok()?
        }
    };
    if old.map_or(0, str::len).max(new.len()) > FILE_CHANGE_MAX_BYTES {
        return None;
    }
    Some(json!({"type": "diff", "path": path, "oldText": old, "newText": new}))
}

/// Waits for the reply to request `id`; `None` when the turn was cancelled
/// or the app went away.
fn wait_reply(id: u64) -> Option<Reply> {
    let guard = REPLIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let receiver = guard.as_ref()?;
    loop {
        match receiver.recv() {
            Ok(Reply::Cancel) | Err(_) => return None,
            Ok(reply @ Reply::Permission { id: reply_id, .. })
            | Ok(reply @ Reply::Answer { id: reply_id, .. })
                if reply_id == id =>
            {
                return Some(reply)
            }
            // A late answer to an older request.
            Ok(_) => {}
        }
    }
}

/// Drops replies left over from an earlier turn (a cancel sent while idle).
fn drain_replies() {
    let guard = REPLIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(receiver) = guard.as_ref() {
        while receiver.try_recv().is_ok() {}
    }
}

/// `AskUserQuestion` in the app: shows the question with its options and
/// returns the answer in the same shape as the terminal picker.
fn ask_user(input: &Value) -> Result<String, String> {
    if acp::is_active() {
        // ACP has no way to ask; the model decides and says so.
        return serde_json::to_string_pretty(&json!({
            "question": input.get("question"),
            "answer": null,
            "status": "cancelled",
            "note": "The editor cannot show questions. Choose a sensible default and say which.",
        }))
        .map_err(|error| error.to_string());
    }
    let question = input
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let options = input
        .get("options")
        .and_then(Value::as_array)
        .map(|options| {
            options
                .iter()
                .filter_map(|option| {
                    option
                        .as_str()
                        .or_else(|| option.get("label").and_then(Value::as_str))
                        .map(str::to_string)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let id = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    emit(&json!({
        "ev": "question",
        "id": id,
        "question": question,
        "header": input.get("header"),
        "options": options,
        "multi_select": input.get("multiSelect").or_else(|| input.get("multi_select")),
    }));
    let value = match wait_reply(id) {
        Some(Reply::Answer { text, .. }) => json!({
            "question": question,
            "answer": text,
            "status": "answered",
        }),
        _ => json!({
            "question": question,
            "answer": null,
            "status": "cancelled",
            "note": "The user dismissed the question.",
        }),
    };
    serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
}

/// Asks the app to approve a tool call, honoring "always" answers given
/// earlier in this session.
struct DesktopPermissionPrompter;

/// The app or editor as the chat's front end.
struct App;

impl FrontEnd for App {
    fn is_app(&self) -> bool {
        true
    }

    fn someone_is_here(&self) -> bool {
        true
    }

    fn notice(&self, text: &str) {
        notice(text);
    }

    fn message(&self, message: runtime::live_sessions::Received) {
        notice(&crate::session_hooks::message_lines(&message).join("\n"));
    }

    /// The app answers approvals itself (and remembers "always").
    fn prompter(&self, _mode: PermissionMode) -> Box<dyn runtime::PermissionPrompter + Send> {
        Box::new(DesktopPermissionPrompter)
    }

    fn ask_user(&self, input: &Value) -> Result<String, String> {
        ask_user(input)
    }

    fn tool_result(&self, name: &str, output: &str, is_error: bool) {
        emit_tool_result(name, output, is_error);
    }

    fn prompt_progress(&self, done: u64, total: u64) {
        emit_prompt_progress(done, total);
    }

    // The agent has no screen of its own; these behave as in a terminal
    // session without one.
    fn log(&self, text: &str) {
        Terminal.log(text);
    }

    fn model_switched(&self, text: &str, retrying: bool) {
        Terminal.model_switched(text, retrying);
    }

    fn working(&self, what: &str) {
        Terminal.working(what);
    }

    fn working_done(&self) {
        Terminal.working_done();
    }

    fn activity(&self, activity: Activity<'_>) {
        Terminal.activity(activity);
    }

    fn activity_done(&self) {
        Terminal.activity_done();
    }

    fn show_tool_output(&self, output: ToolOutput<'_>) {
        Terminal.show_tool_output(output);
    }

    fn files_changed(&self) {
        Terminal.files_changed();
    }

    fn learned(&self) {
        Terminal.learned();
    }

    fn draws_images(&self) -> bool {
        Terminal.draws_images()
    }

    fn plugins_loaded(&self, plugins: &plugins::PluginRegistry) {
        Terminal.plugins_loaded(plugins);
    }

    fn sign_in(&self, server: &str) -> bool {
        Terminal.sign_in(server)
    }

    fn side_exchanges(&self) -> Vec<(String, String)> {
        Terminal.side_exchanges()
    }

    fn ask_secret(&self, prompt: &str) -> Option<String> {
        Terminal.ask_secret(prompt)
    }
}

impl runtime::PermissionPrompter for DesktopPermissionPrompter {
    fn decide(
        &mut self,
        request: &runtime::PermissionRequest,
    ) -> runtime::PermissionPromptDecision {
        if approvals::is_approved(request) {
            return runtime::PermissionPromptDecision::Allow;
        }
        let id = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        emit(&json!({
            "ev": "permission",
            "id": id,
            "tool": request.tool_name,
            "input": request.input,
            "command": approvals::command_of(request),
            "reason": request.reason,
            "host": runtime::is_host_execution_request(&request.tool_name, &request.input),
            "deletes": approvals::deleted_paths(request),
            "scope": approvals::approval_scope(request),
            "yes_lasts": approvals::yes_lasts(request),
        }));
        match wait_reply(id) {
            Some(Reply::Permission { decision, .. })
                if matches!(decision.as_str(), "allow" | "always") =>
            {
                approvals::approve(request, decision == "always");
                runtime::PermissionPromptDecision::Allow
            }
            _ => runtime::PermissionPromptDecision::Deny {
                reason: "The user declined this in the ene desktop app.".to_string(),
            },
        }
    }
}

/// Reads commands from stdin until it closes. `cancel` and replies are
/// handled here, while a turn runs; prompts and model switches go to the
/// turn loop.
fn spawn_command_reader(commands: mpsc::Sender<Command>, replies: mpsc::Sender<Reply>) {
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let field = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default();
            let id = value.get("id").and_then(Value::as_u64).unwrap_or_default();
            let sent = match field("cmd") {
                "prompt" => {
                    let text = field("text").to_string();
                    if let Some(choice) = text.trim().strip_prefix("/fallback") {
                        // Settings command: handled here, not sent to the model.
                        let message = if choice.trim().is_empty() {
                            format!(
                                "Fallback model: {}. Set one with /fallback <model>, or /fallback off.",
                                crate::fallback_models_for("")
                                    .first()
                                    .map_or("off", String::as_str)
                            )
                        } else {
                            crate::apply_fallback_setting(choice).unwrap_or_else(|error| {
                                format!("Could not set the fallback: {error}")
                            })
                        };
                        emit(&json!({"ev": "info", "text": message}));
                        true
                    } else if let Some(question) = crate::turn_keys::btw_question(&text) {
                        // A side question: answered at once, beside any
                        // running turn, and not added to the conversation.
                        let question = question.to_string();
                        std::thread::spawn(move || {
                            let answer = crate::side_answer_from_last_request(&question)
                                .unwrap_or_else(|error| {
                                    format!("(could not answer the side question: {error})")
                                });
                            emit(&json!({"ev": "btw", "question": question, "answer": answer}));
                        });
                        true
                    } else if TURN_RUNNING.load(Ordering::SeqCst)
                        && desktop_slash_command(&text).is_some()
                    {
                        // A command, not words for the model: it runs when
                        // the turn is over.
                        emit(&json!({
                            "ev": "info",
                            "text": format!("{} runs when this turn is over", text.trim()),
                        }));
                        commands.send(Command::Prompt(text)).is_ok()
                    } else if TURN_RUNNING.load(Ordering::SeqCst) {
                        // Sent while the agent works: it reaches the model
                        // before its next step, as in the terminal.
                        crate::turn_keys::queue_for_running_turn(&text);
                        emit(&json!({"ev": "queued", "text": text}));
                        true
                    } else {
                        commands.send(Command::Prompt(text)).is_ok()
                    }
                }
                "model" => commands
                    .send(Command::Model(field("model").to_string()))
                    .is_ok(),
                "rewind" => commands
                    .send(Command::Rewind(
                        usize::try_from(value.get("prompt").and_then(Value::as_u64).unwrap_or(0))
                            .unwrap_or(usize::MAX),
                    ))
                    .is_ok(),
                "cancel" => {
                    if let Some(signal) = CURRENT_ABORT
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_ref()
                    {
                        signal.abort();
                    }
                    replies.send(Reply::Cancel).is_ok()
                }
                "permission" => replies
                    .send(Reply::Permission {
                        id,
                        decision: field("decision").to_string(),
                    })
                    .is_ok(),
                "answer" => replies
                    .send(Reply::Answer {
                        id,
                        text: field("text").to_string(),
                    })
                    .is_ok(),
                // Background shells and monitors run outside any turn, so
                // the app stops them directly, even while a turn runs.
                "stop_background" => {
                    let jobs = runtime::global_background_jobs();
                    match value.get("id").and_then(Value::as_str) {
                        Some(id) => {
                            let _ = jobs.kill(id);
                        }
                        None => jobs.kill_all(),
                    }
                    true
                }
                "shutdown" => false,
                _ => true,
            };
            if !sent {
                break;
            }
        }
        // The app is gone: stop whatever runs.
        if let Some(signal) = CURRENT_ABORT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            signal.abort();
        }
        let _ = replies.send(Reply::Cancel);
    });
}

/// `ene acp serve`: the agent for an editor, over the Agent Client
/// Protocol, in the directory the editor's `session/new` or `session/load`
/// names.
pub(crate) fn run_acp(
    model: String,
    allowed_tools: Option<AllowedToolSet>,
    permission_mode: PermissionMode,
) -> Result<(), Box<dyn std::error::Error>> {
    acp::take_stdout()?;
    let Some(opening) = acp::handshake() else {
        return Ok(());
    };
    std::env::set_current_dir(&opening.cwd)?;
    let resume = opening.load.clone();
    let result = run_with(
        model,
        allowed_tools,
        permission_mode,
        resume,
        false,
        Some(opening),
    );
    acp::remove_images();
    result
}

/// Keeps a copy of stdout for events (see [`OUT`]).
#[cfg(unix)]
fn keep_stdout() -> io::Result<()> {
    use std::os::fd::AsFd;
    io::stdout().flush()?;
    let copy = io::stdout().as_fd().try_clone_to_owned()?;
    *OUT.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::fs::File::from(copy));
    Ok(())
}

#[cfg(not(unix))]
fn keep_stdout() -> io::Result<()> {
    Ok(())
}

/// Runs the agent until stdin closes.
pub(crate) fn run(
    model: String,
    allowed_tools: Option<AllowedToolSet>,
    permission_mode: PermissionMode,
    resume: Option<String>,
    incognito: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    keep_stdout()?;
    run_with(
        model,
        allowed_tools,
        permission_mode,
        resume,
        incognito,
        None,
    )
}

/// [`run`]; with `acp_session`, the editor's `session/new` or
/// `session/load` to answer once the session exists, and the editor's
/// protocol in place of the app's.
fn run_with(
    model: String,
    allowed_tools: Option<AllowedToolSet>,
    permission_mode: PermissionMode,
    resume: Option<String>,
    incognito: bool,
    acp_session: Option<acp::Opening>,
) -> Result<(), Box<dyn std::error::Error>> {
    ACTIVE.store(true, Ordering::Relaxed);
    front_end::set(std::sync::Arc::new(App));
    INCOGNITO.store(incognito, Ordering::Relaxed);
    let resolved_model = resolve_repl_model(model)?;
    crate::provider_client::require_credentials(&resolved_model)?;
    let mut cli = LiveCli::new(resolved_model, true, allowed_tools, permission_mode)?;
    if incognito {
        // LiveCli::new saved an empty session file; drop it and stop saving.
        if let Some(rt) = cli.runtime.runtime.as_mut() {
            rt.session_mut().clear_persistence();
        }
        let _ = std::fs::remove_file(&cli.session.path);
    }
    if let Some(session) = resume {
        let fresh = cli.session.path.clone();
        if let Err(error) = cli.resume_session(Some(session.clone())) {
            // The editor asked for a session ene does not have here.
            if let Some(opening) = &acp_session {
                acp::session_load_failed(&opening.request, &session, &error.to_string());
                let _ = std::fs::remove_file(&fresh);
                return Ok(());
            }
            return Err(error);
        }
        // LiveCli::new saved an empty session; resuming made it unused.
        if cli.session.path != fresh {
            let _ = std::fs::remove_file(&fresh);
        }
    }
    cli.system_prompt.push(
        if acp_session.is_some() {
            acp::ACP_PROMPT
        } else {
            DESKTOP_PROMPT
        }
        .to_string(),
    );
    // The terminal's version (built with no terminal here) says pictures
    // are not drawn; the app draws them.
    cli.system_prompt
        .retain(|section| !section.starts_with("# What you can do"));
    cli.system_prompt.push(crate::capabilities_prompt(true));
    // Files changed by each request are snapshotted, as in the terminal, so
    // `/undo` and `/rewind` work in the app too; an incognito chat keeps
    // nothing.
    cli.checkpoints_enabled = !incognito;
    let (command_tx, command_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    *REPLIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reply_rx);
    if let Some(opening) = &acp_session {
        if opening.load.is_some() {
            acp::session_loaded(
                &opening.request,
                &cli.session.id,
                &cli.runtime.session().messages,
            );
        } else {
            acp::session_created(&opening.request, &cli.session.id);
        }
        acp::spawn_reader(command_tx, reply_tx);
    } else {
        spawn_command_reader(command_tx, reply_tx);
    }
    emit(&json!({
        "ev": "ready",
        "session_id": cli.session.id,
        "session_path": (!incognito).then_some(&cli.session.path),
        "incognito": incognito,
        "model": cli.model,
        "cwd": std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        "permission_mode": cli.permission_mode.as_str(),
    }));
    cli.emit_context();
    cli.session_started_if_new();
    if acp_session.is_none() {
        spawn_background_reporter();
    }
    loop {
        let command = match command_rx.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok(command) => command,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Queued in the moment the last turn ended.
                if let Some(queued) = crate::turn_keys::take_queued() {
                    run_turns(&mut cli, &queued);
                }
                // A background job finished or a monitor saw something while
                // the chat was idle: let the agent react, as the REPL does.
                if runtime::global_background_jobs().has_notices() {
                    emit(&json!({"ev": "wake"}));
                    cli.run_desktop_turn(crate::BACKGROUND_WAKE_PROMPT);
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match command {
            Command::Prompt(text) if desktop_slash_command(&text).is_some() => {
                cli.run_desktop_slash_command(&text);
                acp::finish_prompt(false);
            }
            Command::Prompt(text) => {
                let status = run_turns(&mut cli, &text);
                acp::finish_prompt(status == "error");
            }
            Command::Model(model) => {
                cli.model = resolve_model_alias_with_config(&model);
                runtime::model_server::ensure_for_model(&cli.model);
                // As in the terminal: the model picked last is the default.
                let _ = crate::setup_wizard::save_settings_field("model", &cli.model);
                emit(&json!({"ev": "model", "model": cli.model}));
                cli.emit_context();
            }
            Command::Rewind(prompt) => cli.rewind_to_prompt(prompt),
        }
    }
    cli.session_ended("exit");
    // Closing the chat ends what it left running in the background.
    runtime::global_background_jobs().kill_all();
    cli.runtime.shutdown_plugins()?;
    Ok(())
}

/// A turn, and one for each message sent after its last step.
///
/// Returns how the last one ended, as its `turn_end` event says it.
fn run_turns(cli: &mut LiveCli, text: &str) -> &'static str {
    TURN_RUNNING.store(true, Ordering::SeqCst);
    let mut status = cli.run_desktop_turn(text);
    while let Some(queued) = crate::turn_keys::take_queued() {
        status = cli.run_desktop_turn(&queued);
    }
    TURN_RUNNING.store(false, Ordering::SeqCst);
    status
}

/// Tells the app which background shells and monitors are running, each
/// time that changes, so it can show them with a way to stop them.
fn spawn_background_reporter() {
    std::thread::spawn(|| {
        let mut last: Option<Vec<String>> = None;
        loop {
            let running: Vec<runtime::JobSummary> = runtime::global_background_jobs()
                .list()
                .into_iter()
                .filter(|job| job.state == runtime::JobState::Running)
                .collect();
            let ids: Vec<String> = running.iter().map(|job| job.id.clone()).collect();
            if last.as_ref() != Some(&ids) {
                let jobs: Vec<Value> = running
                    .iter()
                    .map(|job| json!({"id": job.id, "command": job.command, "seconds": job.elapsed_secs}))
                    .collect();
                emit(&json!({"ev": "background", "jobs": jobs}));
                last = Some(ids);
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
}

/// A prompt the user typed, as the app lists them: a user message with
/// text that is not the "stopped" marker (tool results are user messages
/// too, without text).
/// Terminal slash commands the app runs itself: ones that print a result
/// and need no keyboard (a picker would read the app's command pipe).
const DESKTOP_SLASH_COMMANDS: &[&str] = &[
    "help",
    "status",
    "compact",
    "cost",
    "context",
    "memory",
    "diff",
    "undo",
    "rewind",
    "version",
    "stats",
    "inspect",
    "mode",
    "files",
    "doctor",
    "skills",
    "agents",
    "mcp",
    "config",
    "plan",
    "effort",
    "fast",
    "autocompact",
    "fallback",
    "recap",
    "goal",
    "export",
    "sandbox",
    "permissions",
    "autonomous",
    "background",
    "stop",
    "reload-skills",
    "reload-plugins",
    "usage",
];

/// The command word of `text` when it is one the app runs itself.
fn desktop_slash_command(text: &str) -> Option<&str> {
    let word = text.trim().strip_prefix('/')?.split_whitespace().next()?;
    // `/btw` is answered at once by the reader thread; never a command here.
    DESKTOP_SLASH_COMMANDS.contains(&word).then_some(word)
}

/// What `run` prints to stdout and stderr while it runs. The agent's stdout
/// is the app's event stream, so a REPL command's output is caught and sent
/// as one event instead. A reader thread drains the pipe while `run` runs,
/// so long output cannot fill it and block.
#[cfg(unix)]
fn capture_output(run: impl FnOnce()) -> String {
    use nix::unistd::{close, dup, dup2, pipe};
    use std::io::Read;
    use std::os::fd::AsRawFd;
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    let Ok((read_end, write_end)) = pipe() else {
        run();
        return String::new();
    };
    let (Ok(saved_out), Ok(saved_err)) = (dup(1), dup(2)) else {
        run();
        return String::new();
    };
    let _ = dup2(write_end.as_raw_fd(), 1);
    let _ = dup2(write_end.as_raw_fd(), 2);
    drop(write_end);
    let mut reader = std::fs::File::from(read_end);
    let collector = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = reader.read_to_string(&mut text);
        text
    });
    run();
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    // Restoring 1 and 2 closes the pipe's last write ends: the reader sees
    // the end and returns.
    let _ = dup2(saved_out, 1);
    let _ = dup2(saved_err, 2);
    let _ = close(saved_out);
    let _ = close(saved_err);
    collector.join().unwrap_or_default()
}

#[cfg(not(unix))]
fn capture_output(run: impl FnOnce()) -> String {
    run();
    String::new()
}

/// `text` without terminal colour codes.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn is_typed_prompt(message: &runtime::ConversationMessage) -> bool {
    message.role == runtime::MessageRole::User
        && message.blocks.iter().any(|block| {
            matches!(block, runtime::ContentBlock::Text { text }
                if !text.trim().is_empty() && text.trim() != "[Request interrupted by user]")
        })
}

impl LiveCli {
    /// Cuts the conversation just before the `prompt`-th typed prompt and
    /// saves it, so an edited prompt replaces that one and what followed.
    fn rewind_to_prompt(&mut self, prompt: usize) {
        let cut = self
            .runtime
            .session()
            .messages
            .iter()
            .enumerate()
            .filter(|(_, message)| is_typed_prompt(message))
            .nth(prompt)
            .map(|(index, _)| index);
        let Some(cut) = cut else {
            emit(&json!({"ev": "error", "message": "could not find that message to edit"}));
            return;
        };
        self.runtime.session_mut().messages.truncate(cut);
        if !INCOGNITO.load(Ordering::Relaxed) {
            if let Err(error) = self.persist_session() {
                emit(
                    &json!({"ev": "error", "message": format!("could not save the session: {error}")}),
                );
            }
        }
        self.emit_context();
    }

    /// One turn for the app: the same runtime as a REPL turn, with approvals
    /// and questions answered in the app and the reply streamed as events.
    /// A turn from the app, then LeanGate: while the files it edited have
    /// type errors, the agent is asked to fix them (a few rounds at most).
    fn run_desktop_turn(&mut self, input: &str) -> &'static str {
        crate::learning::cancel();
        let _ = tools::leangate::take_edited_files();
        self.begin_checkpoint(input);
        let mut status = self.run_desktop_turn_once(input, true);
        for _ in 0..crate::LEAN_GATE_ROUNDS {
            let edited = tools::leangate::take_edited_files();
            if status != "done" || edited.is_empty() {
                break;
            }
            let Some(report) = tools::leangate::completion_check(&edited) else {
                break;
            };
            emit(
                &json!({"ev": "notice", "text": "LeanGate: the edited files have type errors; ene fixes them before finishing"}),
            );
            status = self.run_desktop_turn_once(&report, false);
        }
        for round in 0..runtime::MAX_STOP_HOOK_ROUNDS {
            if status != "done" {
                break;
            }
            // The app's stop button ends a hook that takes long.
            let abort = runtime::HookAbortSignal::new();
            set_current_abort(Some(abort.clone()));
            let reason = self.stop_hook(round > 0, Some(&abort));
            set_current_abort(None);
            let Some(reason) = reason else { break };
            status = self.run_desktop_turn_once(&reason, false);
        }
        self.finish_checkpoint();
        status
    }

    /// A terminal slash command typed in the app (`/undo`, `/compact`,
    /// `/cost`, …): run as in the REPL, with what it prints shown in the
    /// chat. They used to go to the model as plain text.
    fn run_desktop_slash_command(&mut self, text: &str) {
        let parsed = crate::SlashCommand::parse(text.trim());
        let (output, changed) = match parsed {
            Ok(Some(command)) => {
                let mut changed = false;
                let output = capture_output(|| match self.handle_repl_command(command) {
                    Ok(result) => changed = result,
                    Err(error) => eprintln!("error: {error}"),
                });
                (output, changed)
            }
            Ok(None) => (String::new(), false),
            Err(error) => (error.to_string(), false),
        };
        if changed && !INCOGNITO.load(Ordering::Relaxed) {
            if let Err(error) = self.persist_session() {
                emit(
                    &json!({"ev": "error", "message": format!("could not save the session: {error}")}),
                );
            }
        }
        let shown = strip_ansi(output.trim());
        emit(&json!({
            "ev": "notice",
            "text": if shown.is_empty() { format!("{} done", text.trim()) } else { shown },
        }));
        self.emit_context();
    }

    /// One turn. With `check_images`, the reply's images are checked before
    /// the turn ends, so the app shows ene still working; ones that do not
    /// load go back to the model in one more turn (it had guessed addresses
    /// that did not exist).
    fn run_desktop_turn_once(&mut self, input: &str, check_images: bool) -> &'static str {
        drain_replies();
        TEXT_SENT.store(false, Ordering::Relaxed);
        emit(&json!({"ev": "turn_start"}));
        let status = self.desktop_engine_attempt(input);
        if INCOGNITO.load(Ordering::Relaxed) {
            // Nothing is saved.
        } else if let Err(error) = self.persist_session() {
            emit(
                &json!({"ev": "error", "message": format!("could not save the session: {error}")}),
            );
        }
        if check_images && status == "done" {
            if let Some(report) = crate::image_check(self.runtime.session()) {
                emit(
                    &json!({"ev": "notice", "text": "Some images in the reply do not load; ene asks for working ones"}),
                );
                return self.run_desktop_turn_once(&report, false);
            }
        }
        emit(&json!({"ev": "turn_end", "status": status}));
        self.emit_context();
        status
    }

    /// A turn on the Infinity engine: the session's messages seed the root
    /// thread and what the turn added is appended, as in the REPL.
    fn desktop_engine_attempt(&mut self, input: &str) -> &'static str {
        let goes_on = std::mem::take(&mut self.goes_on);
        if let Err(error) = self.recover_inflight() {
            emit(&json!({"ev": "error", "message": error.to_string()}));
        }
        ene_session::spending::begin_message(goes_on);
        runtime::memory_provenance::begin_turn(self.runtime.session_mut());
        let mut recovery = ene_session::turns::TurnRecovery::default();
        let mut sent = self.with_context(input);
        loop {
            match self.desktop_engine_run(&sent, input, &mut recovery, goes_on) {
                Ok(status) => return status,
                Err(next) => sent = next,
            }
        }
    }

    /// One run of a turn: `prompt` is sent, `input` is what the user asked.
    /// `Err` is what to send next when it stopped for a full context.
    fn desktop_engine_run(
        &mut self,
        prompt: &str,
        input: &str,
        recovery: &mut ene_session::turns::TurnRecovery,
        goes_on: bool,
    ) -> Result<&'static str, String> {
        let mut config = match self.engine_config() {
            Ok(config) => config,
            Err(error) => {
                emit(&json!({"ev": "error", "message": error.to_string()}));
                return Ok("error");
            }
        };
        config.compact_at = self.compact_at(recovery);
        let abort = runtime::HookAbortSignal::new();
        set_current_abort(Some(abort.clone()));
        ENGINE_TURN.store(true, Ordering::SeqCst);
        let control = ene_engine::TurnControl {
            abort: Some(abort),
            queued_prompts: Some(Box::new(crate::turn_keys::take_queued_for_running_turn)),
            attachments: crate::repl_commands::attached_images(input),
            // One root thread id per session keeps a local server's prompt
            // cache from turn to turn.
            thread_id: Some(self.session.id.clone()),
            checkpoint: Some(self.inflight_checkpoint()),
            goes_on,
        };
        let history = self.runtime.session().messages.clone();
        let mut view = EngineView::default();
        let result =
            ene_engine::Engine::new(config)
                .run_turn_blocking(&history, prompt, control, |event| view.show(event));
        ENGINE_TURN.store(false, Ordering::SeqCst);
        set_current_abort(None);
        if !matches!(&result, Ok(outcome) if outcome.failed.is_some()) {
            view.show_failure();
        }
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                emit(&json!({"ev": "error", "message": error.to_string()}));
                return Ok("error");
            }
        };
        if !TEXT_SENT.load(Ordering::Relaxed) {
            emit_text(&outcome.summary.final_text);
        }
        let added = outcome.messages.len();
        for message in outcome.messages.iter().cloned() {
            if let Err(error) = self.runtime.session_mut().push_message(message) {
                emit(&json!({"ev": "error", "message": error.to_string()}));
            }
        }
        runtime::memory_provenance::record_in(self.runtime.session_mut());
        self.clear_inflight();
        // Every request of the run, also of one that was stopped or failed.
        let used = |count: fn(&runtime::TokenUsage) -> u32| {
            let usages = outcome.messages.iter().filter_map(|m| m.usage.as_ref());
            usages.map(|usage| u64::from(count(usage))).sum::<u64>()
        };
        emit(&json!({
            "ev": "usage",
            "input_tokens": used(|u| u.input_tokens + u.cache_creation_input_tokens),
            "cached_tokens": used(|u| u.cache_read_input_tokens),
            "output_tokens": used(|u| u.output_tokens),
        }));
        // Learning keeps things on disk; an incognito chat leaves nothing.
        let learns = !INCOGNITO.load(Ordering::Relaxed);
        if outcome.context_full.is_some() && learns {
            // Before run_on compacts the session: the review reads it whole.
            let messages = &self.runtime.session().messages;
            crate::learning::at_pause(messages, &messages[messages.len().saturating_sub(added)..]);
        }
        if outcome.interrupted {
            // Keep what the turn did, as the REPL does after Esc.
            let _ = self
                .runtime
                .session_mut()
                .push_user_text("[Request interrupted by user]");
            return Ok("stopped");
        }
        if let Some(next) = self.run_on(prompt, input, &outcome, recovery) {
            if let Some(event) = next.compaction {
                emit(&json!({"ev": "notice", "text": crate::auto_compaction_notice(&event)}));
            }
            return Err(next.input);
        }
        let messages = &self.runtime.session().messages;
        if learns {
            crate::learning::after_turn(
                messages,
                &messages[messages.len().saturating_sub(added)..],
            );
        }
        if let Some(event) = self.after_engine_turn(input, &outcome) {
            emit(&json!({"ev": "notice", "text": crate::auto_compaction_notice(&event)}));
        }
        if let Some(error) = &outcome.failed {
            emit(&json!({"ev": "error", "message": error}));
            return Ok("error");
        }
        Ok("done")
    }

    /// How full the context window is, for the app's status bar.
    fn emit_context(&self) {
        let tokens = self.context_in_use();
        emit(&json!({
            "ev": "context",
            "tokens": tokens,
            "window": known_context_window(&self.model),
        }));
    }
}

/// Sends an engine turn's events to the app: the root reply as `text` and
/// `thinking`, every thread's tool calls and results, and child threads'
/// replies as `notice`s labelled `[#n]`.
#[derive(Default)]
struct EngineView {
    results: ResultOrder,
    root: Option<String>,
    /// Child thread labels (`#1`, `#2`, …) by thread id.
    labels: std::collections::BTreeMap<String, String>,
    /// Child replies, sent whole when their completion finishes.
    child_text: std::collections::BTreeMap<String, String>,
    /// The root's last failed request, until it is known whether the turn
    /// ended on it: then it is the turn's `error`, else an `info`.
    failure: Option<String>,
}

impl EngineView {
    /// Shows a failure the turn did not end on.
    fn show_failure(&mut self) {
        if let Some(text) = self.failure.take() {
            emit(&json!({"ev": "info", "text": text}));
        }
    }

    fn show(&mut self, event: &ene_engine::EngineEvent) {
        use ene_engine::{AgentEvent, EngineEvent, ToolActivity};
        match event {
            EngineEvent::Lifecycle { thread, .. } => {
                // The first thread to go live is the root.
                self.root.get_or_insert_with(|| thread.clone());
            }
            EngineEvent::Agent {
                thread,
                root,
                event,
            } => match event {
                AgentEvent::TextChunk { text } if *root => {
                    self.show_failure();
                    emit_text(text);
                }
                AgentEvent::CompletionStarted if *root => self.show_failure(),
                AgentEvent::Info { text } if *root && text.starts_with("Error:") => {
                    self.show_failure();
                    self.failure = Some(text.clone());
                }
                AgentEvent::ThinkingChunk { text } if *root => emit_thinking(text),
                AgentEvent::TextChunk { text } => self
                    .child_text
                    .entry(thread.clone())
                    .or_default()
                    .push_str(text),
                AgentEvent::CompletionFinished { .. } if !*root => {
                    let text = self.child_text.remove(thread).unwrap_or_default();
                    if !text.trim().is_empty() {
                        let label = self.label(thread);
                        emit(
                            &json!({"ev": "notice", "text": format!("[{label}] {}", text.trim())}),
                        );
                    }
                }
                AgentEvent::ToolCall { name, args, .. } => self.tool_call(name, args),
                AgentEvent::Info { text } => emit(&json!({"ev": "info", "text": text})),
                _ => {}
            },
            // The page shows a message when it is sent.
            EngineEvent::PromptSent { .. } | EngineEvent::Tool(ToolActivity::Started { .. }) => {}
            EngineEvent::Tool(ToolActivity::Finished {
                name,
                input,
                output,
                is_error,
                ..
            }) => {
                // Taken for every call, so the store never fills up.
                let raw = ene_session::turns::take_raw_result(name, input);
                let raw = raw.filter(|_| !*is_error);
                let event = match raw.as_deref().and_then(|raw| edit_diff(name, raw)) {
                    Some(diff) => {
                        let mut event = json!({"ev": "tool_result", "name": name, "output": diff, "is_error": false});
                        event["change"] = raw
                            .as_deref()
                            .and_then(|raw| file_change(name, raw))
                            .unwrap_or_default();
                        event
                    }
                    None => tool_result_event(name, output, *is_error),
                };
                if let Some(event) = self.results.finished(name, event) {
                    emit(&event);
                }
            }
        }
    }

    fn label(&mut self, thread: &str) -> String {
        let next = self.labels.len() + 1;
        self.labels
            .entry(thread.to_string())
            .or_insert_with(|| format!("#{next}"))
            .clone()
    }

    /// A call as the app lists it: a batch as its calls; the engine's thread
    /// tools, which report no result of their own, as done at once.
    fn tool_call(&mut self, name: &str, args: &Value) {
        if name == ene_engine::batch::BATCH_TOOL {
            for call in ene_engine::batch::unpack_calls(args) {
                emit_tool_call(&call.id, &call.name, &call.input.to_string());
                if let Some(result) = self.results.called(&call.name) {
                    emit(&result);
                }
            }
            return;
        }
        let id = format!("call-{}", NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed));
        emit_tool_call(&id, name, &args.to_string());
        if ene_session::turns::ENGINE_TOOLS.contains(&name) {
            send_tool_result(name, "", false);
        } else if let Some(result) = self.results.called(name) {
            emit(&result);
        }
    }
}

#[cfg(test)]
mod edit_diff_tests {
    use super::{edit_diff, file_change, ResultOrder};

    #[test]
    fn a_result_that_comes_before_its_call_waits_for_it() {
        let mut order = ResultOrder::default();
        let result = serde_json::json!({"output": "x"});
        assert_eq!(order.finished("write_file", result.clone()), None);
        assert_eq!(order.called("bash"), None);
        assert_eq!(order.called("write_file"), Some(result.clone()));
        assert_eq!(order.finished("bash", result.clone()), Some(result));
        assert!(order.open.is_empty() && order.early.is_empty());
    }

    #[test]
    fn a_file_change_has_the_text_before_and_after() {
        let created = serde_json::json!({
            "type": "create", "filePath": "/w/new.txt", "content": "a\n", "originalFile": null,
        });
        let change = file_change("write_file", &created.to_string()).expect("change");
        assert_eq!(change["type"], "diff");
        assert!(change["oldText"].is_null());
        assert_eq!(change["newText"], "a\n");

        // An edit's new text is read from the file.
        let path = std::env::temp_dir().join(format!("ene-file-change-{}", std::process::id()));
        std::fs::write(&path, "new\n").unwrap();
        let edited = serde_json::json!({"filePath": path, "originalFile": "old\n"}).to_string();
        let change = file_change("edit_file", &edited).expect("change");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(change["oldText"], "old\n");
        assert_eq!(change["newText"], "new\n");

        assert_eq!(file_change("bash", &edited), None);
        assert_eq!(file_change("edit_file", "not json"), None);
    }

    #[test]
    fn an_edit_shows_as_a_unified_diff() {
        let raw = serde_json::json!({
            "filePath": "src/a.rs",
            "structuredPatch": [{"oldStart": 3, "oldLines": 1, "newStart": 3, "newLines": 1,
                "lines": [" keep", "-old", "+new"]}],
        })
        .to_string();
        let diff = edit_diff("edit_file", &raw).expect("diff");
        assert!(
            diff.contains("--- a/src/a.rs\n+++ b/src/a.rs\n@@ -3,2 +3,2 @@\n keep\n-old\n+new\n"),
            "{diff}"
        );
    }

    #[test]
    fn a_new_file_shows_as_added_lines() {
        let raw = serde_json::json!({"type": "create", "filePath": "n.txt", "content": "a\nb\n"})
            .to_string();
        let diff = edit_diff("write_file", &raw).expect("diff");
        assert!(diff.contains("+a\n+b\n"), "{diff}");
    }

    #[test]
    fn other_tools_keep_their_output() {
        assert_eq!(edit_diff("bash", "{}"), None);
        assert_eq!(edit_diff("edit_file", "not json"), None);
    }
}
