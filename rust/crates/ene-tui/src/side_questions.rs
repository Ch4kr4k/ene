//! Side questions (/btw) during a turn, instruction-file changes and time notices.

#[allow(clippy::wildcard_imports)]
use super::*;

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
    if settings_screen::Tab::of(&command).is_some_and(settings_screen::show_during_turn) {
        return true;
    }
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
        SlashCommand::Mode { args } => {
            println!(
                "{}",
                ene_session::execution::run(args.as_deref().unwrap_or_default())
            );
            Ok(())
        }
        SlashCommand::Agents { args } if args.as_deref().map(str::trim) == Some("stop") => {
            println!("{}", ene_session::execution::stop_agents());
            Ok(())
        }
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
            println!(
                "{}",
                learning::run_command(args.as_deref(), &runtime::Session::new())
            );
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
        SlashCommand::Inspect { args } => {
            return in_turn(|view| view.inspect(args.as_deref()));
        }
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
    crate::turn_keys::side::enable(crate::turn_keys::side::Handlers {
        ask: answer_side_question_now,
        act: side_chat_action,
        markdown: |text| TerminalRenderer::new().markdown_to_ansi(text),
    });
}

/// Ctrl+X c/f/s in the `/btw` chat; what to say about it.
fn side_chat_action(action: crate::turn_keys::side::Action) -> String {
    use crate::turn_keys::side::{exchanges, Action};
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
            crate::turn_keys::submit(&format!(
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
        if crate::turn_keys::side::enabled() {
            crate::turn_keys::side::answered(&question, answer);
        } else {
            crate::turn_keys::push_side_answer(question, answer);
        }
    });
}

impl LiveCli {
    /// At the prompt: side questions are answered from the session as it is
    /// now (the last request does not have the reply to it), also before the
    /// first message.
    pub(crate) fn refresh_side_context(&self) {
        if !crate::turn_keys::side::enabled() {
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
