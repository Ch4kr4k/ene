//! Side questions (/btw) during a turn, instruction-file changes and time notices.

#[allow(clippy::wildcard_imports)]
use super::*;

/// The last request a REPL turn sent to the model, and the client that sent
/// it: what a `/btw` asked during the turn is answered from.
pub(crate) static SIDE_CONTEXT: Mutex<Option<(ApiProviderClient, MessageRequest)>> =
    Mutex::new(None);

pub(crate) fn remember_for_side_questions(client: &ApiProviderClient, request: &MessageRequest) {
    *SIDE_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some((client.clone(), request.clone()));
}

/// A slash command typed while a reply runs (like Claude Code). The ones
/// that only show something or change the view run at once; the ones that
/// need the session (`/model`, `/compact`, `/cost`, …) return false and run
/// when the reply ends.
pub(crate) fn run_command_during_turn(line: &str) -> bool {
    let command = match SlashCommand::parse(line) {
        Ok(Some(command)) => command,
        Ok(None) => return false,
        Err(error) => {
            eprintln!("{error}");
            return true;
        }
    };
    let result: Result<(), Box<dyn std::error::Error>> = match command {
        SlashCommand::Help => {
            println!("{}", render_repl_help());
            Ok(())
        }
        SlashCommand::Keybindings => LiveCli::run_keybindings().map(drop),
        SlashCommand::Focus { mode } => LiveCli::run_focus(mode.as_deref()).map(drop),
        SlashCommand::DiffPanel { mode } => LiveCli::run_diff_panel(mode.as_deref()).map(drop),
        SlashCommand::Color { color } => LiveCli::run_color(color.as_deref()).map(drop),
        SlashCommand::ScrollSpeed { rows } => LiveCli::run_scroll_speed(rows.as_deref()).map(drop),
        SlashCommand::ListAgents => LiveCli::run_list_agents().map(drop),
        SlashCommand::Workflows { args } => {
            panes::run_workflows(args.as_deref());
            Ok(())
        }
        SlashCommand::Pane { args } => {
            panes::run_command(args.as_deref());
            Ok(())
        }
        SlashCommand::Stop { id } => LiveCli::run_stop(id.as_deref()).map(drop),
        SlashCommand::Tasks { args } => {
            LiveCli::run_tasks(args.as_deref());
            Ok(())
        }
        // `/learn now` reviews the conversation, so it waits for the reply.
        SlashCommand::Learn { ref args }
            if args.as_deref().is_some_and(|args| args.trim() == "now") =>
        {
            return false;
        }
        SlashCommand::Learn { args } => {
            println!("{}", learning::run_command(args.as_deref(), &[]));
            Ok(())
        }
        SlashCommand::Todos => {
            println!("{}", tools::render_todo_list());
            Ok(())
        }
        SlashCommand::Theme { name } => {
            LiveCli::run_theme(name.as_deref());
            Ok(())
        }
        SlashCommand::Hooks { .. } => LiveCli::run_hooks(),
        SlashCommand::Config { section } => LiveCli::print_config(section.as_deref()),
        SlashCommand::Diff { mode } => LiveCli::print_diff(mode.as_deref()),
        SlashCommand::Version => {
            LiveCli::print_version(CliOutputFormat::Text);
            Ok(())
        }
        SlashCommand::Sandbox => {
            LiveCli::print_sandbox_status();
            Ok(())
        }
        SlashCommand::Agents { args } => {
            LiveCli::print_agents(args.as_deref(), CliOutputFormat::Text)
        }
        SlashCommand::Skills { args }
            if matches!(
                classify_skills_slash_command(args.as_deref()),
                SkillSlashDispatch::Local
            ) =>
        {
            LiveCli::print_skills(args.as_deref(), CliOutputFormat::Text)
        }
        SlashCommand::Unknown(name) => {
            eprintln!("{}", format_unknown_slash_command(&name));
            Ok(())
        }
        // About the session, which the turn has: from a copy of it.
        SlashCommand::Usage { .. } => return in_turn(session_view::SessionView::usage),
        SlashCommand::Cost => return in_turn(session_view::SessionView::cost),
        SlashCommand::Stats => return in_turn(session_view::SessionView::stats),
        SlashCommand::Status => return in_turn(session_view::SessionView::status),
        SlashCommand::Files => return in_turn(session_view::SessionView::files),
        SlashCommand::Copy { target } => {
            return in_turn(|view| view.copy(target.as_deref()));
        }
        SlashCommand::History { count } => {
            return in_turn(|view| view.history(count.as_deref()));
        }
        SlashCommand::Context { action }
            if matches!(action.as_deref().map(str::trim), None | Some("" | "show")) =>
        {
            return in_turn(session_view::SessionView::context);
        }
        SlashCommand::Export { path } => {
            let mut result = Ok(());
            if !session_view::during_turn(|view| result = view.export(path.as_deref())) {
                return false;
            }
            result
        }
        SlashCommand::Session { action, .. }
            if matches!(action.as_deref(), None | Some("list")) =>
        {
            let mut result = Ok(());
            if !session_view::during_turn(|view| result = view.sessions()) {
                return false;
            }
            result
        }
        SlashCommand::Memory => LiveCli::show_memory("").map(drop),
        SlashCommand::LocalAction { name, ref args } => {
            let args = args.as_deref().unwrap_or_default().trim();
            match name {
                "/memory" => match LiveCli::show_memory(args) {
                    Ok(false) => return false,
                    result => result.map(drop),
                },
                "/permissions" if matches!(args, "" | "list") => LiveCli::show_permissions(),
                "/sandbox" if matches!(args, "" | "status") => {
                    LiveCli::print_sandbox_status();
                    Ok(())
                }
                "/help" => {
                    println!("{}", ::commands::render_slash_command_help_search(args));
                    Ok(())
                }
                "/changelog" | "/release-notes" => {
                    print!("{}", include_str!("../CHANGELOG.md"));
                    Ok(())
                }
                _ => return false,
            }
        }
        SlashCommand::ReleaseNotes => {
            print!("{}", include_str!("../CHANGELOG.md"));
            Ok(())
        }
        SlashCommand::Mcp { action, target }
            if matches!(action.as_deref(), None | Some("list" | "show")) =>
        {
            let args = [action, target]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            LiveCli::print_mcp(
                Some(args.as_str()).filter(|args| !args.is_empty()),
                CliOutputFormat::Text,
            )
        }
        SlashCommand::AddDir { path } => {
            LiveCli::run_add_dir(path.as_deref());
            Ok(())
        }
        // It starts programs to look at them: not on the key watcher's thread.
        SlashCommand::Doctor => {
            std::thread::spawn(|| {
                match render_doctor_report(
                    ConfigWarningMode::EmitStderr,
                    permission_mode_provenance_for_current_dir(),
                ) {
                    Ok(report) => println!("{}", report.render()),
                    Err(error) => eprintln!("error: {error}"),
                }
            });
            Ok(())
        }
        _ => return false,
    };
    if let Err(error) = result {
        eprintln!("error: {error}");
    }
    true
}

/// Shows something of the running turn's session; false when there is none.
fn in_turn(show: impl FnOnce(&session_view::SessionView)) -> bool {
    session_view::during_turn(show)
}

/// Turns the `/btw` chat on.
pub(crate) fn enable_side_chat() {
    runtime::turn_keys::side::enable(runtime::turn_keys::side::Handlers {
        ask: answer_side_question_now,
        act: side_chat_action,
        markdown: |text| TerminalRenderer::new().markdown_to_ansi(text),
    });
}

/// Ctrl+X c/f/s in the `/btw` chat; what to say about it.
fn side_chat_action(action: runtime::turn_keys::side::Action) -> String {
    use runtime::turn_keys::side::{exchanges, Action};
    let exchanges = exchanges();
    let Some(last) = exchanges.last() else {
        return "nothing is answered yet".to_string();
    };
    let answer = last.answer.clone().unwrap_or_default();
    match action {
        Action::Copy => match repl_commands::copy_to_clipboard(&answer) {
            Ok(_) => "copied the last answer".to_string(),
            Err(error) => format!("copy failed: {error}"),
        },
        Action::Fork => {
            let mut done = Err("no conversation yet".into());
            session_view::during_turn(|view| done = view.fork_with(&exchanges));
            match done {
                Ok(id) => format!("saved as a session: /resume {id}"),
                Err(error) => format!("could not fork: {error}"),
            }
        }
        Action::Send => {
            runtime::turn_keys::submit(&format!(
                "From a side question I asked (/btw), for the task:\nQ: {}\nA: {answer}",
                last.question
            ));
            "sent to the agent".to_string()
        }
    }
}

/// `/btw` typed while a turn runs: answered at once on its own thread from
/// the conversation as last sent to the model, without tools, while the
/// task goes on (as in Claude Code). The answer is printed as it arrives.
pub(crate) fn answer_side_question_now(question: String) {
    std::thread::spawn(move || {
        let answer = side_answer_from_last_request(&question)
            .unwrap_or_else(|error| format!("(could not answer the side question: {error})"));
        if runtime::turn_keys::side::enabled() {
            runtime::turn_keys::side::answered(&question, answer);
        } else {
            runtime::turn_keys::push_side_answer(question, answer);
        }
    });
}

pub(crate) fn side_answer_from_last_request(question: &str) -> Result<String, String> {
    let (client, mut request) = SIDE_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .ok_or("nothing has been sent to the model yet")?;
    request.tools = None;
    request.tool_choice = None;
    request.stream = false;
    request.max_tokens = request.max_tokens.min(8_192);
    // The question goes in a message of its own, after a note that the task
    // is under way: appended to the task's last message, local models
    // carried on with the task (writing its tool call out as text).
    if request
        .messages
        .last()
        .is_some_and(|last| last.role == "user")
    {
        request.messages.push(InputMessage {
            role: "assistant".to_string(),
            content: vec![InputContentBlock::Text {
                text: "(Working on the task above; it is still running.)".to_string(),
            }],
        });
    }
    // A follow-up knows the side questions before it.
    for exchange in runtime::turn_keys::side::exchanges() {
        for (role, text) in [
            ("user", exchange.question),
            ("assistant", exchange.answer.unwrap_or_default()),
        ] {
            request.messages.push(InputMessage {
                role: role.to_string(),
                content: vec![InputContentBlock::Text { text }],
            });
        }
    }
    request.messages.push(InputMessage {
        role: "user".to_string(),
        content: vec![InputContentBlock::Text {
            text: claude_commands::btw_prompt(question),
        }],
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let model = request.model.clone();
    let answer = side_task_text(&runtime, request, Some((&model, &client)))?;
    let answer = without_tool_call_markup(&answer);
    if answer.is_empty() {
        return Err("the model did not answer it (it went on with the task instead)".to_string());
    }
    Ok(answer)
}

impl LiveCli {
    /// At the prompt: side questions are answered from the session as it is
    /// now (the last request does not have the reply to it), also before the
    /// first message.
    pub(crate) fn refresh_side_context(&self) {
        if !runtime::turn_keys::side::enabled() {
            return;
        }
        session_view::turn_starts(self.view());
        let Ok(client) = provider_client::turn_client(&self.model, &self.session.id) else {
            return;
        };
        let system = self.effective_system_prompt();
        remember_for_side_questions(
            &client,
            &MessageRequest {
                model: self.model.clone(),
                max_tokens: max_tokens_for_model(&self.model),
                messages: convert_messages(&self.runtime.session().messages),
                system: (!system.is_empty()).then(|| system.join("\n\n")),
                ..Default::default()
            },
        );
    }
}

/// The instruction files as the system prompt has them, to report edits.
pub(crate) static INSTRUCTION_WATCH: Mutex<Option<runtime::InstructionWatch>> = Mutex::new(None);

/// Starts watching the instruction files (at REPL start, when the system
/// prompt is built).
pub(crate) fn watch_instruction_files() {
    if let Ok(cwd) = env::current_dir() {
        *INSTRUCTION_WATCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(runtime::InstructionWatch::new(&cwd));
    }
}

/// A reminder about instruction files edited since the last turn.
pub(crate) fn instruction_changes() -> Option<String> {
    let cwd = env::current_dir().ok()?;
    INSTRUCTION_WATCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()?
        .changes(&cwd)
}

/// When the last user message was sent, and when the time was last told.
pub(crate) static TIME_TOLD: Mutex<(Option<SystemTime>, Option<SystemTime>)> =
    Mutex::new((None, None));

/// The time reminder for this user message, when the time was not told in
/// the last [`runtime::TIME_REMINDER_EVERY`].
pub(crate) fn time_notice() -> Option<String> {
    let mut told = TIME_TOLD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = SystemTime::now();
    let (last_message, last_told) = *told;
    told.0 = Some(now);
    let due = last_told
        .and_then(|at| at.elapsed().ok())
        .is_none_or(|since| since >= runtime::TIME_REMINDER_EVERY);
    if !due {
        return None;
    }
    told.1 = Some(now);
    Some(runtime::time_reminder(last_message))
}

/// Which subdirectories' instruction files this session has loaded (see
/// [`runtime::context_hints`]); kept across turns, which each get a new
/// runtime.
pub(crate) fn session_context_hints() -> Arc<Mutex<runtime::context_hints::ContextHints>> {
    static HINTS: OnceLock<Arc<Mutex<runtime::context_hints::ContextHints>>> = OnceLock::new();
    HINTS
        .get_or_init(|| {
            let cwd = env::current_dir().unwrap_or_default();
            Arc::new(Mutex::new(runtime::context_hints::ContextHints::new(&cwd)))
        })
        .clone()
}

/// Setting `verifyOnStop` (default on; `ENE_VERIFY_ON_STOP=0` turns it
/// off): a turn that edited code is reminded once to check it before it
/// ends.
pub(crate) fn verify_on_stop_enabled() -> bool {
    if let Ok(value) = env::var("ENE_VERIFY_ON_STOP") {
        return !matches!(value.trim(), "0" | "false" | "off" | "no");
    }
    runtime::read_user_setting_value("verifyOnStop")
        .and_then(|value| value.as_bool())
        .unwrap_or(true)
}

/// `text` without the tool calls a local model writes out as text
/// (`<tool_call>…</tool_call>`, `<function=…>…</function>`), trimmed.
pub(crate) fn without_tool_call_markup(text: &str) -> String {
    let mut out = text.to_string();
    for (open, close) in [
        ("<tool_call>", "</tool_call>"),
        ("<function=", "</function>"),
    ] {
        while let Some(start) = out.find(open) {
            let end = out[start..]
                .find(close)
                .map_or(out.len(), |end| start + end + close.len());
            out.replace_range(start..end, "");
        }
    }
    out.trim().to_string()
}
