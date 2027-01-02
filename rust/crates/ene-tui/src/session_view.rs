//! What the commands about the session show (`/usage`, `/context`,
//! `/status`, …), from a copy of it: the REPL's own at the prompt, and while
//! a reply runs, when the turn has the session, the one from its start with
//! the model calls made since.

use std::sync::Mutex;

use runtime::{estimate_session_tokens, TokenUsage, UsageTracker};

use crate::live_reports::turned_off_features;
use crate::repl_commands::{context_breakdown, copy_to_clipboard, message_text};
#[allow(clippy::wildcard_imports)]
use crate::*;
use ene_session::chat::compaction_generation;

#[derive(Clone)]
pub(crate) struct SessionView {
    pub(crate) model: String,
    pub(crate) session: runtime::Session,
    pub(crate) session_id: String,
    pub(crate) session_path: PathBuf,
    pub(crate) permission_mode: PermissionMode,
    pub(crate) reasoning_effort: Option<String>,
    pub(crate) advisor: Option<String>,
    pub(crate) output_style: Option<String>,
    /// MCP servers that did not connect.
    pub(crate) failed_servers: usize,
    system_prompt: Vec<String>,
    allowed_tools: Option<AllowedToolSet>,
    prompt_history: Vec<PromptHistoryEntry>,
    /// See [`runtime::UsageTracker::context_tokens`].
    context_tokens: Option<u32>,
    /// Usage of the calls since the copy was made.
    since: Vec<TokenUsage>,
    /// Characters received of the reply being written now.
    writing: Option<usize>,
}

/// See [`SessionView::figures`].
pub(crate) struct Figures {
    pub(crate) model: String,
    pub(crate) window: Option<u32>,
    pub(crate) compact_at: u32,
    /// Estimated: what, how many tokens, and a detail.
    pub(crate) breakdown: Vec<(&'static str, usize, String)>,
    pub(crate) total: TokenUsage,
    pub(crate) last: TokenUsage,
    pub(crate) turns: u32,
    pub(crate) messages: usize,
    pub(crate) calls: Vec<TokenUsage>,
}

/// The session at the start of the running turn.
static IN_TURN: Mutex<Option<SessionView>> = Mutex::new(None);

fn in_turn() -> std::sync::MutexGuard<'static, Option<SessionView>> {
    IN_TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A turn starts from this session.
pub(crate) fn turn_starts(view: SessionView) {
    *in_turn() = Some(view);
}

/// A model call of the running turn finished.
pub(crate) fn add_call(usage: TokenUsage) {
    if let Some(view) = in_turn().as_mut() {
        view.since.push(usage);
        view.writing = None;
    }
}

/// `chars` more of the running turn's reply came; 0 as its call starts.
pub(crate) fn note_writing(chars: usize) {
    if let Some(view) = in_turn().as_mut() {
        *view.writing.get_or_insert(0) += chars;
    }
}

/// Runs `show` on the running turn's session; false when there is none.
pub(crate) fn during_turn(show: impl FnOnce(&SessionView)) -> bool {
    in_turn().as_ref().map(show).is_some()
}

impl LiveCli {
    pub(crate) fn view(&self) -> SessionView {
        SessionView {
            model: self.model.clone(),
            session: self.runtime.session().clone(),
            session_id: self.session.id.clone(),
            session_path: self.session.path.clone(),
            permission_mode: self.permission_mode,
            reasoning_effort: self.reasoning_effort.clone(),
            advisor: self.advisor.clone(),
            output_style: self.output_style.as_ref().map(|style| style.name.clone()),
            failed_servers: self
                .runtime
                .mcp_state
                .as_ref()
                .and_then(|state| state.try_lock().ok()?.pending_servers())
                .map_or(0, |servers| servers.len()),
            system_prompt: self.effective_system_prompt(),
            allowed_tools: self.allowed_tools.clone(),
            prompt_history: self.prompt_history.clone(),
            context_tokens: self.runtime.usage().context_tokens(),
            since: Vec::new(),
            writing: None,
        }
    }
}

impl SessionView {
    fn calls(&self) -> Vec<TokenUsage> {
        self.session
            .messages
            .iter()
            .filter_map(|message| message.usage)
            .chain(self.since.iter().copied())
            .collect()
    }

    /// Everything the next request would send, estimated.
    pub(crate) fn estimated_context(&self) -> usize {
        context_breakdown(&self.system_prompt, &self.tools(), &self.session)
            .iter()
            .map(|(_, tokens, _)| *tokens)
            .sum()
    }

    /// What the call running now has used so far, estimated: what goes in
    /// and what came out. Its real numbers come when it ends.
    fn running_call(&self) -> Option<(usize, usize)> {
        let out = self.writing? / 4;
        let sent = match self.since.last() {
            // The last call's context, with its reply.
            Some(last) => [
                last.input_tokens,
                last.cache_creation_input_tokens,
                last.cache_read_input_tokens,
                last.output_tokens,
            ]
            .iter()
            .map(|tokens| *tokens as usize)
            .sum(),
            None => self.estimated_context(),
        };
        Some((sent, out))
    }

    /// The tool definitions sent with each request.
    fn tools(&self) -> Vec<ToolDefinition> {
        crate::current_tool_registry()
            .map(|registry| {
                crate::sent_tool_definitions(&registry, &self.model, self.allowed_tools.as_ref())
            })
            // Those Claude has not loaded are sent but take no context.
            .map(|mut tools| {
                tools.retain(|tool| !api::is_deferred_tool(tool));
                tools
            })
            .unwrap_or_default()
    }

    fn tracker(&self) -> UsageTracker {
        let mut tracker = UsageTracker::new();
        for usage in self.calls() {
            tracker.record(usage);
        }
        tracker
    }

    /// `/stats`.
    pub(crate) fn stats(&self) {
        println!(
            "{}\n\n{}",
            format_cost_report(Some(&self.model), self.tracker().cumulative_usage()),
            step_stats::report()
        );
    }

    /// `/inspect`.
    pub(crate) fn inspect(&self, args: Option<&str>) {
        let args = args.unwrap_or_default().trim();
        match crate::inspect::run(args, &self.session_id) {
            Ok(report) => println!("{report}"),
            Err(usage) => println!("{usage}"),
        }
        if args.is_empty() {
            let window = crate::known_context_window(&self.model)
                .map_or_else(|| "?".to_string(), |window| window.to_string());
            println!(
                "  {:<14} ~{} of {window} tokens; /context says with what",
                "Context",
                self.estimated_context()
            );
            println!(
                "  {:<14} not known: providers say so only when it is used up",
                "Quota left"
            );
        }
    }

    /// `/session list`.
    pub(crate) fn sessions(&self) -> Result<(), Box<dyn std::error::Error>> {
        println!("{}", render_session_list(&self.session_id)?);
        Ok(())
    }

    /// The session with the `/btw` chat's `exchanges` after it, saved as one
    /// of its own; its id.
    pub(crate) fn fork_with(
        &self,
        exchanges: &[crate::turn_keys::side::Exchange],
    ) -> Result<String, Box<dyn std::error::Error>> {
        let mut forked = self.session.fork(Some("btw".to_string()));
        for exchange in exchanges {
            forked.push_user_text(exchange.question.clone())?;
            forked.push_message(ConversationMessage::assistant(vec![ContentBlock::Text {
                text: exchange.answer.clone().unwrap_or_default(),
            }]))?;
        }
        let handle = create_managed_session_handle(&forked.session_id)?;
        let forked = forked.with_persistence_path(handle.path.clone());
        forked.save_to_path(&handle.path)?;
        Ok(handle.id)
    }

    /// `/context`: what fills the context window.
    pub(crate) fn context(&self) {
        let session = &self.session;
        let estimated = self.estimated_context();
        let window = crate::known_context_window(&self.model);
        println!("Context");
        println!("  Messages         {}", session.messages.len());
        match window {
            Some(window) => {
                #[allow(clippy::cast_precision_loss)]
                let percent = estimated as f64 / f64::from(window) * 100.0;
                println!("  Estimated tokens ~{estimated} of {window} ({percent:.1}%)");
            }
            None => println!("  Estimated tokens ~{estimated} (context window unknown)"),
        }
        if let Some(tokens) = self.context_tokens {
            println!("  Last request     {tokens} tokens (counted by the provider)");
        }
        println!("  Compactions      {}", compaction_generation(session));
        if let Some(threshold) = crate::window_auto_compaction_threshold(&self.model) {
            println!("  Auto-compact at  ~{threshold} tokens");
        }
        let breakdown = context_breakdown(&self.system_prompt, &self.tools(), session);
        println!("Where it goes (estimated, ~4 characters a token)");
        for (label, tokens, detail) in &breakdown {
            println!("  {label:<16} ~{tokens:<7} {detail}");
        }
        let added = tools::additional_workspace_roots();
        if !added.is_empty() {
            println!("  Extra dirs       {}", added.len());
        }
        println!("Use /compact to summarise older messages, /context clear to start fresh.");
    }

    /// What the Usage tab of the settings screen shows.
    pub(crate) fn figures(&self) -> Figures {
        let tracker = self.tracker();
        Figures {
            model: self.model.clone(),
            window: crate::known_context_window(&self.model),
            compact_at: crate::effective_auto_compaction_threshold(&self.model),
            breakdown: context_breakdown(&self.system_prompt, &self.tools(), &self.session),
            total: tracker.cumulative_usage(),
            last: tracker.current_turn_usage(),
            turns: tracker.turns(),
            messages: self.session.messages.len(),
            calls: self.calls(),
        }
    }

    /// `/usage`: token usage and cost for the session, and graphs of it and
    /// of the last two weeks.
    pub(crate) fn usage(&self) {
        let tracker = self.tracker();
        let total = tracker.cumulative_usage();
        let last = tracker.current_turn_usage();
        let running = self.running_call();
        let graphs = crate::usage_graph::report(&self.model, &self.calls());
        // A reply may be streaming: its words wait until all of this is out.
        let _whole = io::stdout().lock();
        println!("Usage");
        println!("  Provider         {}", provider_label(&self.model));
        println!("  Model            {}", self.model);
        println!("  Turns            {}", tracker.turns());
        println!("  Input tokens     {}", total.input_tokens);
        println!("  Output tokens    {}", total.output_tokens);
        println!("  Cache create     {}", total.cache_creation_input_tokens);
        println!("  Cache read       {}", total.cache_read_input_tokens);
        if total.input_tokens + total.cache_read_input_tokens > 0 {
            let hit = f64::from(total.cache_read_input_tokens)
                / f64::from(total.input_tokens + total.cache_read_input_tokens)
                * 100.0;
            println!("  Cache hit rate   {hit:.1}%");
        }
        println!(
            "  Last turn        {} in / {} out",
            last.input_tokens, last.output_tokens
        );
        if let Some((sent, out)) = running {
            println!("  Running call     ~{sent} in / ~{out} out so far (estimated)");
        }
        println!(
            "  Estimated cost   {}",
            crate::cost::describe(Some(&self.model), total)
        );
        if !graphs.is_empty() {
            println!("\n{graphs}");
        }
    }

    pub(crate) fn cost(&self) {
        let cumulative = self.tracker().cumulative_usage();
        println!("{}", format_cost_report(Some(&self.model), cumulative));
    }

    pub(crate) fn status(&self) {
        let tracker = self.tracker();
        let cumulative = tracker.cumulative_usage();
        let latest = tracker.current_turn_usage();
        println!(
            "{}",
            format_status_report(
                &self.model,
                StatusUsage {
                    message_count: self.session.messages.len(),
                    turns: tracker.turns(),
                    latest,
                    cumulative,
                    estimated_tokens: estimate_session_tokens(&self.session),
                },
                self.permission_mode.as_str(),
                &status_context(Some(&self.session_path)).expect("status context should load"),
                None, // #148: REPL /status doesn't carry flag provenance
                None,
            )
        );
        if let Ok(cwd) = env::current_dir() {
            let broken = commands::broken_definition_files(&cwd);
            if !broken.is_empty() {
                println!("\nBroken definition files (not loaded)");
                for (path, reason) in broken {
                    println!("  {}  {reason}", path.display());
                }
            }
            let off = turned_off_features(&cwd);
            if !off.is_empty() {
                println!("\nTurned off");
                for (feature, by) in off {
                    println!("  {feature:<28} {by}");
                }
            }
        }
    }

    pub(crate) fn history(&self, count: Option<&str>) {
        let limit = match parse_history_count(count) {
            Ok(limit) => limit,
            Err(message) => {
                eprintln!("{message}");
                return;
            }
        };
        let session_entries = &self.session.prompt_history;
        let entries = if session_entries.is_empty() {
            if self.prompt_history.is_empty() {
                collect_session_prompt_history(&self.session)
            } else {
                self.prompt_history
                    .iter()
                    .map(|entry| PromptHistoryEntry {
                        timestamp_ms: entry.timestamp_ms,
                        text: entry.text.clone(),
                    })
                    .collect()
            }
        } else {
            session_entries
                .iter()
                .map(|entry| PromptHistoryEntry {
                    timestamp_ms: entry.timestamp_ms,
                    text: entry.text.clone(),
                })
                .collect()
        };
        println!("{}", render_prompt_history_report(&entries, limit));
    }

    /// `/files`: files the model has read or changed in this conversation.
    pub(crate) fn files(&self) {
        let mut seen: Vec<(String, &'static str)> = Vec::new();
        for message in &self.session.messages {
            for block in &message.blocks {
                let ContentBlock::ToolUse { name, input, .. } = block else {
                    continue;
                };
                let action = match name.as_str() {
                    "read_file" => "read",
                    "write_file" | "write_docx" | "write_pptx" | "write_xlsx" => "written",
                    "edit_file" => "edited",
                    "NotebookEdit" => "edited",
                    _ => continue,
                };
                let Ok(value) = serde_json::from_str::<serde_json::Value>(input) else {
                    continue;
                };
                let Some(path) = ["path", "file_path", "notebook_path"]
                    .iter()
                    .find_map(|key| value.get(key).and_then(serde_json::Value::as_str))
                else {
                    continue;
                };
                match seen.iter_mut().find(|(p, _)| p == path) {
                    // A write or edit outranks a read.
                    Some(entry) if entry.1 == "read" => entry.1 = action,
                    Some(_) => {}
                    None => seen.push((path.to_string(), action)),
                }
            }
        }
        if seen.is_empty() {
            println!("No files in the conversation yet.");
            return;
        }
        println!("Files in context");
        for (path, action) in seen {
            println!("  {action:<8} {path}");
        }
    }

    /// `/copy [last|all]`: copy the last reply or the whole transcript.
    pub(crate) fn copy(&self, target: Option<&str>) {
        let session = &self.session;
        let text = match target.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
            None | Some("" | "last") => session
                .messages
                .iter()
                .rev()
                .find(|m| m.role == MessageRole::Assistant && !message_text(m).is_empty())
                .map(message_text)
                .unwrap_or_default(),
            Some("all") => session
                .messages
                .iter()
                .filter(|m| matches!(m.role, MessageRole::User | MessageRole::Assistant))
                .filter(|m| !message_text(m).trim().is_empty())
                .map(|m| {
                    let who = if m.role == MessageRole::User {
                        "User"
                    } else {
                        "Assistant"
                    };
                    format!("## {who}\n\n{}", message_text(m))
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
            Some(other) => {
                eprintln!("usage: /copy [last|all]  (got `{other}`)");
                return;
            }
        };
        if text.trim().is_empty() {
            println!("Nothing to copy yet.");
            return;
        }
        match copy_to_clipboard(&text) {
            Ok(method) => println!("Copied {} characters ({method}).", text.chars().count()),
            Err(error) => eprintln!("copy failed: {error}"),
        }
    }

    pub(crate) fn export(
        &self,
        requested_path: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let export_path = resolve_export_path(requested_path, &self.session)?;
        fs::write(&export_path, render_export_text(&self.session))?;
        println!(
            "Export\n  Result           wrote transcript\n  File             {}\n  Messages         {}",
            export_path.display(),
            self.session.messages.len(),
        );
        Ok(())
    }
}
