//! Turns on the Infinity engine (the default; `ENE_ENGINE=legacy` opts out).
//!
//! The session stays ene's: each turn seeds the engine's root thread with
//! the session's messages and appends what the turn added, so checkpoints,
//! `/undo`, `--resume`, compaction and learning work as with the classic
//! loop. Within the turn the engine runs slow tools in the background, lets
//! the model fan work out to child threads, sends prompts typed meanwhile
//! straight to the running thread, and stops on Esc / Ctrl+C.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use ene_engine::{AgentEvent, Engine, EngineConfig, EngineEvent, ToolActivity, TurnControl};

use runtime::turn_guards::COMPACTED_CONTINUE_PROMPT;

#[allow(clippy::wildcard_imports)]
use crate::*;
use ene_session::turns::{take_raw_result, TurnRecovery, ENGINE_TOOLS, RAW_RESULTS};

impl LiveCli {
    /// One REPL turn on the engine; see the module docs.
    pub(crate) fn run_engine_turn(
        &mut self,
        input: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let goes_on = std::mem::take(&mut self.goes_on);
        self.recover_inflight()?;
        ene_session::spending::begin_message(goes_on);
        runtime::memory_provenance::begin_turn(self.runtime.session_mut());
        let mut recovery = TurnRecovery::default();
        let mut sent = input.to_string();
        while let Some(next) = self.run_engine_turn_attempt(&sent, input, &mut recovery, goes_on)? {
            sent = next;
        }
        Ok(())
    }

    /// One run of [`Self::run_engine_turn`]: `input` is sent, `request` is
    /// the user's prompt (kept through compaction). Returns what to send
    /// next when the turn stopped because its context was full.
    fn run_engine_turn_attempt(
        &mut self,
        input: &str,
        request: &str,
        recovery: &mut TurnRecovery,
        goes_on: bool,
    ) -> Result<Option<String>, Box<dyn std::error::Error>> {
        let mut config = self.engine_config()?;
        config.compact_at = self.compact_at(recovery);
        config.hook_progress = Some(Arc::new(show_hook_progress));
        let history = self.runtime.session().messages.clone();
        crate::turn_keys::set_activity_color(&render::activity_color(render::current_theme()));
        let abort = runtime::HookAbortSignal::new();
        let key_watcher = crate::turn_keys::TurnKeyWatcher::start(abort.clone());
        let control = TurnControl {
            abort: Some(abort),
            queued_prompts: Some(Box::new(crate::turn_keys::take_queued_for_running_turn)),
            attachments: self.pending_attachments.clone(),
            // One root thread id per session keeps the system prompt the same
            // from turn to turn, so a local server's prompt cache holds.
            thread_id: Some(self.session.id.clone()),
            checkpoint: Some(self.inflight_checkpoint()),
            goes_on,
        };
        let mut spinner = Spinner::new();
        let mut stdout = io::stdout();
        let started = std::time::Instant::now();
        RAW_RESULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        let mut view = TurnView {
            model: self.model.clone(),
            ..TurnView::default()
        };
        let result = Engine::new(config)
            .run_turn_blocking(&history, input, control, |event| view.show(event));
        view.flush();
        view.group.finish();
        crate::turn_keys::set_live_threads(0);
        drop(key_watcher);
        render::stop_thinking();
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                spinner.fail(
                    "request failed",
                    TerminalRenderer::new().color_theme(),
                    &mut stdout,
                )?;
                return Err(Box::new(error));
            }
        };
        if let Some(reason) = &outcome.blocked {
            self.clear_inflight();
            self.pending_attachments.clear();
            spinner.fail(
                "prompt blocked by a UserPromptSubmit hook",
                TerminalRenderer::new().color_theme(),
                &mut stdout,
            )?;
            eprintln!("{reason}");
            return Ok(None);
        }
        for message in outcome.messages.iter().cloned() {
            self.runtime.session_mut().push_message(message)?;
        }
        runtime::memory_provenance::record_in(self.runtime.session_mut());
        self.clear_inflight();
        if outcome.context_full.is_some() {
            // Before run_on compacts the session: the review reads it whole.
            let messages = &self.runtime.session().messages;
            learning::at_pause(
                messages,
                &messages[messages.len().saturating_sub(outcome.messages.len())..],
            );
        }
        if let Some(next) = self.run_on(input, request, &outcome, recovery) {
            self.drop_kept_attachments();
            if let Some(event) = next.compaction {
                println!("\n{}", auto_compaction_notice(&event));
                spinner.finish(
                    "context full: compacted the conversation, going on",
                    TerminalRenderer::new().color_theme(),
                    &mut stdout,
                )?;
            }
            self.persist_session()?;
            return Ok(Some(next.input));
        }
        self.pending_attachments.clear();
        let messages = &self.runtime.session().messages;
        learning::after_turn(
            messages,
            &messages[messages.len().saturating_sub(outcome.messages.len())..],
        );
        let compaction = self.after_engine_turn(request, &outcome);
        let threads = if outcome.summary.threads > 1 {
            format!(", {} threads", outcome.summary.threads)
        } else {
            String::new()
        };
        self.turn_failure.clone_from(&outcome.failed);
        if outcome.failed.is_some() {
            // The error itself is above.
            spinner.fail(
                "request failed",
                TerminalRenderer::new().color_theme(),
                &mut stdout,
            )?;
        } else {
            writeln!(
                stdout,
                "\n{}",
                turn_end_line(started.elapsed(), outcome.interrupted, &threads)
            )?;
        }
        println!();
        if let Some(event) = compaction {
            println!("{}", auto_compaction_notice(&event));
        }
        self.persist_session()?;
        Ok(None)
    }

    /// A prompt answered on the engine from a copy of the conversation; the
    /// session is left as it was (side questions, internal prompts).
    /// Without `enable_tools` no tools are offered or run. `progress` gets
    /// the steps of the run, as the classic loop reports them.
    pub(crate) fn run_engine_side_prompt(
        &self,
        prompt: &str,
        enable_tools: bool,
        progress: Option<&InternalPromptProgressReporter>,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let mut config = self.engine_config()?;
        if !enable_tools {
            config.offer_tools = false;
            config.allowed_tools = Some(std::collections::BTreeSet::new());
        }
        let history = self.runtime.session().messages.clone();
        let control = TurnControl {
            // The session's root thread id keeps the system prompt (and a
            // local server's prompt cache) the same as the main turns'.
            thread_id: Some(self.session.id.clone()),
            ..TurnControl::default()
        };
        let outcome =
            Engine::new(config).run_turn_blocking(&history, prompt, control, |event| {
                let Some(progress) = progress else { return };
                match event {
                    EngineEvent::Agent {
                        event: AgentEvent::CompletionStarted,
                        ..
                    } => progress.mark_model_phase(),
                    EngineEvent::Tool(ToolActivity::Started { name, .. }) => {
                        progress.mark_tool_phase(name, "");
                    }
                    _ => {}
                }
            })?;
        let text = outcome.summary.final_text.trim().to_string();
        if let Some(progress) = progress {
            progress.mark_text_phase(&text);
        }
        Ok(text)
    }
}

/// The line a turn ends with: `✻ Baked for 1m 4s · done 10:42 PM`.
fn turn_end_line(took: std::time::Duration, interrupted: bool, threads: &str) -> String {
    const VERBS: [&str; 8] = [
        "Baked",
        "Brewed",
        "Churned",
        "Cogitated",
        "Cooked",
        "Crunched",
        "Sautéed",
        "Worked",
    ];
    if interrupted {
        return format!(
            "{TOOL_DIM_STYLE}  ⎿  {STYLE_RESET}{TOOL_ERROR_STYLE}Interrupted{STYLE_RESET}\
             {TOOL_DIM_STYLE} · What should ene do instead?{STYLE_RESET}"
        );
    }
    let secs = took.as_secs().max(1);
    let time = match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, secs) => format!("{secs}s"),
        (0, mins, secs) => format!("{mins}m {secs}s"),
        (hours, mins, secs) => format!("{hours}h {mins}m {secs}s"),
    };
    let verb = VERBS[took.subsec_nanos() as usize % VERBS.len()];
    let now = chrono::Local::now().format("%-I:%M %p");
    format!("{TOOL_DIM_STYLE}✻ {verb} for {time}{threads} · done {now}{STYLE_RESET}")
}

/// The `●` in the margin of a reply.
fn reply_bullet() -> String {
    match render::current_theme() {
        render::ThemeName::None => "● ".to_string(),
        render::ThemeName::Light | render::ThemeName::SolarizedLight => {
            "\x1b[38;2;0;0;0m●\x1b[39m ".to_string()
        }
        _ => "\x1b[38;2;255;255;255m●\x1b[39m ".to_string(),
    }
}

/// Prints a tool call at the window's edge, as [`print_foldable`] does.
fn print_call(render: impl Fn() -> String) {
    let (mut brief, full) = foldable(render);
    // A path written out in full is not worth a hint.
    if full.as_deref().is_some_and(|full| !full.contains('\n')) && !brief.contains('…') {
        if let Some(plain) = brief.find(EXPAND_HINT).and_then(|at| brief.get(..at)) {
            brief = plain
                .trim_end_matches(TOOL_DIM_STYLE)
                .trim_end()
                .to_string();
        }
    }
    let mut out = io::stdout();
    let _ = writeln!(out).and_then(|()| write_folded(&mut out, &brief, full.as_deref()));
}

/// Prints a resumed session's conversation as it looked when it was held.
pub(crate) fn show_conversation(messages: &[runtime::ConversationMessage]) {
    use runtime::{ContentBlock, MessageRole};
    /// More would only be scrolled past, and takes a while to colour.
    const MOST: usize = 200;
    let hidden = messages.len().saturating_sub(MOST);
    if hidden > 0 {
        println!("{TOOL_DIM_STYLE}  … {hidden} earlier messages{STYLE_RESET}");
    }
    let colored = render::current_theme() != render::ThemeName::None;
    let width = render::output_cols().unwrap_or(80);
    let renderer = TerminalRenderer::new();
    let mut view = TurnView::default();
    let mut calls: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    for (index, message) in messages.iter().enumerate() {
        let shown = index >= hidden;
        if message.role == MessageRole::User && shown {
            let text: Vec<&str> = message
                .blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            let text = typed_text(&text.join("\n"));
            if !text.is_empty() {
                view.group.finish();
                println!("\n{}", input::submitted_rows("❯ ", &text, width, colored));
            }
            continue;
        }
        for block in &message.blocks {
            match block {
                ContentBlock::Text { text } if shown && message.role == MessageRole::Assistant => {
                    if let Some(rendered) = view.markdown.push(&renderer, text) {
                        view.write(&rendered);
                    }
                    view.flush();
                }
                ContentBlock::ToolUse { id, name, input } => {
                    calls.insert(id, (name, input));
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    tool_name,
                    output,
                    is_error,
                } if shown => {
                    let (name, input) = calls
                        .get(tool_use_id.as_str())
                        .copied()
                        .unwrap_or((tool_name, "{}"));
                    view.show_tool(None, name, input, output, output, *is_error);
                }
                _ => {}
            }
        }
    }
    view.group.finish();
    println!();
}

/// What the user typed of a message: without the reminders and attached
/// files ene added for the model.
fn typed_text(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("<system-reminder>") {
        out.push_str(before);
        rest = after
            .split_once("</system-reminder>")
            .map_or("", |(_, after)| after);
    }
    out.push_str(rest);
    let kept: Vec<&str> = out
        .lines()
        .take_while(|line| !line.ends_with(" (attached with @):"))
        .collect();
    kept.join("\n").trim().to_string()
}

#[cfg(test)]
mod typed_text_tests {
    #[test]
    fn only_what_was_typed_is_left() {
        let sent = "<system-reminder>date</system-reminder>\nread @a.txt\nplease\n\na.txt (attached with @):\n```\nsecret\n```";
        assert_eq!(super::typed_text(sent), "read @a.txt\nplease");
        assert_eq!(super::typed_text("<system-reminder>only"), "");
    }
}

/// Draws a turn's events: the root thread's reply streamed as markdown, one
/// block per finished tool call, child threads' replies under their label.
#[derive(Default)]
struct TurnView {
    markdown: MarkdownStreamState,
    /// Child thread labels (`#1`, `#2`, …) by thread id.
    labels: BTreeMap<String, String>,
    /// Child replies, shown whole when their completion finishes.
    child_text: BTreeMap<String, String>,
    /// Whether the root's current reply has shown text yet.
    streaming: bool,
    /// Child threads whose driver is running, for the status line.
    live_children: std::collections::BTreeSet<String>,
    root: Option<String>,
    /// The turn's model, for `/stats`.
    model: String,
    /// The writer of the reply being streamed. One per reply, as it keeps
    /// the column and the unfinished word: a new one per chunk put the left
    /// margin before every chunk (gaps between words) and wrapped mid-word.
    out: Option<render::MarginWriter<StopThinkingOnWrite<io::Stdout>>>,
    /// The reads, searches and commands shown as one line.
    group: tool_groups::ToolGroup,
}

impl TurnView {
    /// Writes a reply's text: a blank line and a `●` before its start.
    fn write(&mut self, text: &str) {
        let mut text = text;
        if self.out.is_none() {
            // The reply starts at its first word, not at blank lines.
            let rest = text.trim_start_matches(['\r', '\n']);
            let rest = rest.strip_prefix("\x1b[2K").unwrap_or(rest);
            text = rest.trim_start_matches('\n');
            if text.is_empty() {
                return;
            }
            self.group.finish();
            render::stop_thinking();
            println!();
        }
        let out = self.out.get_or_insert_with(|| {
            render::MarginWriter::for_stdout(StopThinkingOnWrite(io::stdout()))
                .with_bullet(reply_bullet())
        });
        // A failed write to the terminal only loses display, not the turn.
        let _ = write!(out, "{text}").and_then(|()| out.flush());
    }

    /// Writes out the root reply's buffered markdown; what is printed next
    /// (a tool block, a child's reply) starts a writer of its own.
    fn flush(&mut self) {
        if let Some(rendered) = self.markdown.flush(&TerminalRenderer::new()) {
            self.write(&rendered);
        }
        self.out = None;
    }

    fn label(&mut self, thread: &str) -> String {
        let next = self.labels.len() + 1;
        self.labels
            .entry(thread.to_string())
            .or_insert_with(|| format!("#{next}"))
            .clone()
    }

    fn show(&mut self, event: &EngineEvent) {
        match event {
            EngineEvent::Agent {
                thread,
                root: true,
                event,
            } => self.show_root(event),
            EngineEvent::Agent { thread, event, .. } => self.show_child(thread, event),
            EngineEvent::Lifecycle { thread, live } => {
                // The first thread to go live is the root.
                let root = self.root.get_or_insert_with(|| thread.clone());
                if thread != root {
                    if *live {
                        self.live_children.insert(thread.clone());
                    } else {
                        self.live_children.remove(thread);
                    }
                    crate::turn_keys::set_live_threads(self.live_children.len());
                }
            }
            EngineEvent::PromptSent { text } => {
                self.flush();
                self.group.finish();
                render::stop_thinking();
                crate::turn_keys::announce_sent_to_running_turn(text);
            }
            EngineEvent::Tool(ToolActivity::Started { .. }) => {}
            EngineEvent::Tool(ToolActivity::Finished {
                thread,
                name,
                input,
                output,
                is_error,
            }) => {
                self.flush();
                let child = self.labels.get(thread).cloned();
                let shown = take_raw_result(name, input)
                    .filter(|_| !*is_error)
                    .unwrap_or_else(|| output.clone());
                self.show_tool(child.as_deref(), name, input, output, &shown, *is_error);
                if matches!(
                    name.as_str(),
                    "write_file" | "Write" | "edit_file" | "Edit" | "NotebookEdit"
                ) {
                    diff_panel::refresh();
                }
                // `/btw` answers that came in while the tool ran.
                crate::turn_keys::print_side_answers();
                render::start_thinking("thinking");
            }
        }
    }

    /// A finished call: part of a group, or its call and result.
    fn show_tool(
        &mut self,
        child: Option<&str>,
        name: &str,
        input: &str,
        output: &str,
        shown: &str,
        is_error: bool,
    ) {
        // A background job's row stays its own: a click opens it.
        let kind = tool_groups::kind_of(name)
            .filter(|_| child.is_none() && !shown.contains("\"backgroundTaskId\":\""));
        if let Some(kind) = kind {
            self.group.add(kind, name, input, shown, is_error);
        } else {
            self.group.finish();
            print_call(|| {
                let call = format_tool_call_start(name, input);
                let call = tool_groups::with_outcome(&call, is_error);
                match child {
                    Some(label) => format!("{TOOL_DIM_STYLE}[{label}]{STYLE_RESET} {call}"),
                    None => call,
                }
            });
            if is_error || !matches!(name, "read_file" | "Read") {
                print_foldable(|| format_tool_result(name, shown, is_error));
            }
        }
        if let Some(images) = tool_result_images(output).filter(|_| !is_error) {
            self.group.finish();
            render::print_with_margins(&images);
        }
    }

    fn show_root(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::CompletionStarted => {
                step_stats::begin_step();
                crate::turn_keys::begin_model_request();
                render::start_thinking("thinking");
                self.streaming = false;
                session_view::note_writing(0);
            }
            AgentEvent::ThinkingChunk { text } => {
                step_stats::mark_first_token();
                session_view::note_writing(text.chars().count());
                crate::turn_keys::note_reasoning(text.chars().count());
            }
            AgentEvent::TextChunk { text } => {
                step_stats::mark_first_token();
                session_view::note_writing(text.chars().count());
                crate::turn_keys::note_text(text.chars().count());
                if !self.streaming {
                    self.streaming = true;
                    render::stop_thinking();
                }
                if let Some(rendered) = self.markdown.push(&TerminalRenderer::new(), text) {
                    self.write(&rendered);
                }
            }
            AgentEvent::CompletionFinished { usage } => {
                self.flush();
                let usage = usage.unwrap_or_default();
                let clamp = |value: u64| u32::try_from(value).unwrap_or(u32::MAX);
                let usage = runtime::TokenUsage {
                    input_tokens: clamp(
                        usage.input_tokens.saturating_sub(usage.cached_input_tokens),
                    ),
                    output_tokens: clamp(usage.output_tokens),
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: clamp(usage.cached_input_tokens),
                };
                step_stats::end_step(&self.model, usage);
                session_view::add_call(usage);
                session_hooks::show_messages();
            }
            AgentEvent::ToolCall { name, args, .. } if ENGINE_TOOLS.contains(&name.as_str()) => {
                self.flush();
                self.group.finish();
                print_call(|| format_tool_call_start(name, &args.to_string()));
            }
            AgentEvent::SubscriptionEvent { name, text } => {
                self.flush();
                println!(
                    "{TOOL_DIM_STYLE}  ↩ {name}: {}{STYLE_RESET}",
                    first_line(text)
                );
            }
            AgentEvent::Info { text } => {
                self.flush();
                println!("{TOOL_DIM_STYLE}  {text}{STYLE_RESET}");
            }
            _ => {}
        }
    }

    fn show_child(&mut self, thread: &str, event: &AgentEvent) {
        let label = self.label(thread);
        match event {
            AgentEvent::TextChunk { text } => self
                .child_text
                .entry(thread.to_string())
                .or_default()
                .push_str(text),
            AgentEvent::CompletionFinished { .. } => {
                let text = self.child_text.remove(thread).unwrap_or_default();
                if !text.trim().is_empty() {
                    self.flush();
                    self.group.finish();
                    let rendered = TerminalRenderer::new().markdown_to_ansi(text.trim());
                    println!("\n{TOOL_DIM_STYLE}[{label}]{STYLE_RESET}");
                    self.write(&rendered);
                    self.out = None;
                    println!();
                }
            }
            AgentEvent::ToolCall { name, args, .. } if ENGINE_TOOLS.contains(&name.as_str()) => {
                self.flush();
                self.group.finish();
                print_call(|| {
                    format!(
                        "{TOOL_DIM_STYLE}[{label}]{STYLE_RESET} {}",
                        format_tool_call_start(name, &args.to_string())
                    )
                });
            }
            _ => {}
        }
    }
}

/// A hook command starting or ending, as a dim line under the turn.
fn show_hook_progress(event: &runtime::HookProgressEvent) {
    let (state, event, tool, command) = match event {
        runtime::HookProgressEvent::Started {
            event,
            tool_name,
            command,
        } => ("", event, tool_name, command),
        runtime::HookProgressEvent::Completed {
            event,
            tool_name,
            command,
        } => ("done ", event, tool_name, command),
        runtime::HookProgressEvent::Cancelled {
            event,
            tool_name,
            command,
        } => ("cancelled ", event, tool_name, command),
    };
    eprintln!(
        "{TOOL_DIM_STYLE}[hook {state}{}] {tool}: {}{STYLE_RESET}",
        event.as_str(),
        first_line(command)
    );
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}
