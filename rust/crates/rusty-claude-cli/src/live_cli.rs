//! LiveCli

#[allow(clippy::wildcard_imports)]
use super::*;

/// Commands that take the name of a theme, an output style, a skill or an
/// agent, with each name. The files are read once a minute at most.
fn named_arguments(cwd: &Path) -> Vec<String> {
    type Cached = (std::time::Instant, PathBuf, Vec<String>);
    static CACHE: std::sync::Mutex<Option<Cached>> = std::sync::Mutex::new(None);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, dir, names)) = cache.as_ref() {
        if dir == cwd && at.elapsed() < std::time::Duration::from_secs(60) {
            return names.clone();
        }
    }
    let mut names: Vec<String> = render::ThemeName::ALL
        .iter()
        .map(|theme| format!("/theme {}", theme.as_str()))
        .collect();
    for style in crate::claude_commands::output_style_names(cwd) {
        names.push(format!("/output-style {style}"));
    }
    for (skill, _, _) in commands::skill_inventory(cwd).unwrap_or_default() {
        names.push(format!("/skills show {skill}"));
    }
    for agent in commands::custom_agents(cwd) {
        names.push(format!("/agents show {}", agent.name));
    }
    *cache = Some((std::time::Instant::now(), cwd.to_path_buf(), names.clone()));
    names
}

impl LiveCli {
    pub(crate) fn new(
        model: String,
        enable_tools: bool,
        allowed_tools: Option<AllowedToolSet>,
        permission_mode: PermissionMode,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        // Start the model's local server first: the prompt asks it for its
        // context size.
        runtime::model_server::ensure_for_model(&model);
        // A session in this project, for memory activity ranking.
        runtime::record_session(&env::current_dir().unwrap_or_default());
        let system_prompt = build_system_prompt(&model)?;
        let session_state = new_cli_session()?;
        let session = create_managed_session_handle(&session_state.session_id)?;
        let runtime = build_runtime(
            session_state.with_persistence_path(session.path.clone()),
            &session.id,
            model.clone(),
            true,
            allowed_tools.clone(),
            permission_mode,
        )?;
        let cli = Self {
            model,
            allowed_tools,
            permission_mode,
            system_prompt,
            runtime,
            session,
            prompt_history: Vec::new(),
            reasoning_effort: None,
            plan_mode_previous: None,
            snapshots: None,
            checkpoints_enabled: false,
            turn_failure: None,
            last_failed_prompt: None,
            pending_attachments: Vec::new(),
            last_btw: None,
            goal: None,
            last_goal_met: None,
            goal_session: String::new(),
            goal_fresh: false,
            output_style: claude_commands::saved_output_style(),
            advisor: None,
        };
        cli.persist_session()?;
        remember_workspace();
        Ok(cli)
    }

    pub(crate) fn set_reasoning_effort(&mut self, effort: Option<String>) {
        if let Some(locked) = locked_effort_level() {
            if effort.as_deref().is_some_and(|wanted| wanted != locked) {
                eprintln!("Reasoning effort is locked to {locked} (lockedEffortLevel).");
            }
            self.reasoning_effort = Some(locked);
            return;
        }
        self.reasoning_effort = effort;
    }

    /// Shift+Up/Down presses: `steps` efforts up, or down when negative.
    pub(crate) fn step_reasoning_effort(&mut self, steps: i32) {
        if steps == 0 {
            return;
        }
        let now = self.reasoning_effort.clone().unwrap_or_default();
        self.set_reasoning_effort(Some(runtime::turn_keys::effort_after(&now, steps)));
        self.refresh_footer_status();
    }

    pub(crate) fn startup_banner(&self) -> String {
        let cwd = env::current_dir().map_or_else(
            |_| "<unknown>".to_string(),
            |path| path.display().to_string(),
        );
        let provider = provider_label(detect_provider_kind(&self.model));
        let dim = runtime::turn_keys::DIM_SGR;
        // The mascot, and beside it the name and version, then what it
        // runs with.
        let beside = [
            format!(
                "\x1b[1mEne\x1b[0m {dim}v{}\x1b[0m",
                env!("CARGO_PKG_VERSION")
            ),
            format!("{dim}{} · {provider}\x1b[0m", self.model),
            format!("{dim}{cwd}\x1b[0m"),
            format!(
                "{dim}Type \x1b[0m/help{dim} for commands · Tab for workflow completions\x1b[0m"
            ),
        ];
        crate::mascot::still(&beside)
    }

    /// The prompt of `/server:name args` when `server` is a connected MCP
    /// server (its prompts are skills), unless `disableDirectMcpSkills`.
    pub(crate) fn mcp_skill_prompt(
        &self,
        input: &str,
    ) -> Option<Result<String, Box<dyn std::error::Error>>> {
        let rest = input.strip_prefix('/')?;
        let (command, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let (server, name) = command.split_once(':')?;
        let mcp_state = self.runtime.mcp_state.as_ref()?;
        let mut state = mcp_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.server_names().iter().any(|known| known == server) {
            return None;
        }
        if direct_mcp_skills_disabled() {
            return Some(Err(
                "MCP skills are not offered as commands here (disableDirectMcpSkills)".into(),
            ));
        }
        Some(
            state
                .get_prompt(server, name, args)
                .map_err(|error| error.to_string().into()),
        )
    }

    pub(crate) fn repl_completion_candidates(
        &self,
    ) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let mut candidates = slash_command_completion_candidates_with_sessions(
            &self.model,
            Some(&self.session.id),
            list_managed_sessions()?
                .into_iter()
                .map(|session| session.id)
                .collect(),
        );
        // Values known without asking anyone: MCP servers from settings,
        // and model names once /model has fetched them.
        if let Ok(config) = ConfigLoader::default_for(env::current_dir()?).load() {
            for name in config.mcp().servers().keys() {
                for action in ["show", "enable", "disable", "reconnect", "login", "logout"] {
                    candidates.push(format!("/mcp {action} {name}"));
                }
            }
            for alias in config.aliases().keys() {
                candidates.push(format!("/model {alias}"));
                candidates.push(format!("/advisor {alias}"));
            }
        }
        if let Some(mcp_state) = self
            .runtime
            .mcp_state
            .as_ref()
            .filter(|_| !direct_mcp_skills_disabled())
        {
            // Asked once a minute at most; skipped while a tool holds the
            // servers.
            static CACHE: std::sync::Mutex<Option<(std::time::Instant, Vec<String>)>> =
                std::sync::Mutex::new(None);
            let mut cache = CACHE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stale = cache
                .as_ref()
                .is_none_or(|(at, _)| at.elapsed() > std::time::Duration::from_secs(60));
            if stale {
                if let Ok(mut state) = mcp_state.try_lock() {
                    let names = state
                        .list_prompts()
                        .iter()
                        .map(|skill| format!("/{}", skill.qualified()))
                        .collect();
                    *cache = Some((std::time::Instant::now(), names));
                }
            }
            if let Some((_, names)) = cache.as_ref() {
                candidates.extend(names.iter().cloned());
            }
        }
        for (_, models) in crate::model_reports::fetched_available_models() {
            for model in models {
                candidates.push(format!("/model {model}"));
                candidates.push(format!("/advisor {model}"));
            }
        }
        candidates.extend(named_arguments(&env::current_dir()?));
        candidates.sort();
        candidates.dedup();
        Ok(candidates)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn handle_repl_command(
        &mut self,
        command: SlashCommand,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let Some(command) = self.ask_for_argument(command)? else {
            return Ok(false);
        };
        Ok(match command {
            SlashCommand::LocalAction { name, args } => {
                self.run_local_action(name, args.as_deref())?
            }
            SlashCommand::Help => {
                println!("{}", render_repl_help());
                false
            }
            SlashCommand::Status => {
                self.print_status();
                false
            }
            SlashCommand::Bughunter { scope } => {
                self.run_bughunter(scope.as_deref())?;
                false
            }
            SlashCommand::Commit => {
                self.run_commit(None)?;
                false
            }
            SlashCommand::Pr { context } => {
                self.run_pr(context.as_deref())?;
                false
            }
            SlashCommand::Issue { context } => {
                self.run_issue(context.as_deref())?;
                false
            }
            SlashCommand::Ultraplan { task } => self.run_ultraplan(task.as_deref())?,
            SlashCommand::Teleport { target } => {
                Self::run_teleport(target.as_deref())?;
                false
            }
            SlashCommand::Btw { question } => self.run_btw(question.as_deref())?,
            SlashCommand::Fallback { model } => self.set_fallback(model)?,
            SlashCommand::Recap => self.run_recap()?,
            SlashCommand::Color { color } => Self::run_color(color.as_deref())?,
            SlashCommand::Advisor { model } => self.run_advisor(model.as_deref())?,
            SlashCommand::Fork { prompt } => self.run_fork(prompt.as_deref())?,
            SlashCommand::Report { kind, text } => self.run_report(kind, text.as_deref())?,
            SlashCommand::ReloadSkills => Self::run_reload_skills()?,
            SlashCommand::Keybindings => Self::run_keybindings()?,
            SlashCommand::Focus { mode } => Self::run_focus(mode.as_deref())?,
            SlashCommand::DiffPanel { mode } => Self::run_diff_panel(mode.as_deref())?,
            SlashCommand::Background { prompt } => self.run_background(prompt.as_deref())?,
            SlashCommand::ListAgents => Self::run_list_agents()?,
            SlashCommand::Workflows { args } => {
                panes::run_workflows(args.as_deref());
                false
            }
            SlashCommand::Pane { args } => {
                panes::run_command(args.as_deref());
                false
            }
            SlashCommand::Voice { mode } => {
                voice::run_command(mode.as_deref())?;
                false
            }
            SlashCommand::Stop { id } => Self::run_stop(id.as_deref())?,
            SlashCommand::ReloadPlugins => self.run_reload_plugins()?,
            SlashCommand::SkillDoctor => Self::run_skill_doctor()?,
            SlashCommand::TerminalSetup => self.run_local_action("/terminal-setup", None)?,
            SlashCommand::Powerup => Self::run_powerup()?,
            SlashCommand::Goal { condition } => self.run_goal(condition.as_deref())?,
            SlashCommand::Loop { args } => self.run_loop(&args)?,
            SlashCommand::Autocompact { value } => self.run_autocompact(value.as_deref())?,
            SlashCommand::Cd { path } => self.run_cd(&path)?,
            SlashCommand::Branch { name } => self.run_branch(name.as_deref())?,
            SlashCommand::OutputStyle { style } => self.run_output_style(style.as_deref())?,
            SlashCommand::Tui { mode } => Self::run_tui(mode.as_deref())?,
            SlashCommand::ScrollSpeed { rows } => Self::run_scroll_speed(rows.as_deref())?,
            SlashCommand::Prompted { name, args } => self.run_prompted(name, args.as_deref())?,
            SlashCommand::DebugToolCall => {
                self.run_debug_tool_call(None)?;
                false
            }
            SlashCommand::Sandbox => {
                Self::print_sandbox_status();
                false
            }
            SlashCommand::Compact => {
                self.compact()?;
                false
            }
            SlashCommand::Model { model } => self.set_model(model)?,
            SlashCommand::Permissions { mode } => self.set_permissions(mode)?,
            SlashCommand::Clear { confirm } => self.clear_session(confirm)?,
            SlashCommand::Cost => {
                self.print_cost();
                false
            }
            SlashCommand::Resume { session_path } => self.resume_session(session_path)?,
            SlashCommand::Config { section } => {
                Self::print_config(section.as_deref())?;
                false
            }
            SlashCommand::Mcp { action, target } => {
                let args = match (action.as_deref(), target.as_deref()) {
                    (None, None) => None,
                    (Some(action), None) => Some(action.to_string()),
                    (Some(action), Some(target)) => Some(format!("{action} {target}")),
                    (None, Some(target)) => Some(target.to_string()),
                };
                Self::print_mcp(args.as_deref(), CliOutputFormat::Text)?;
                false
            }
            SlashCommand::Memory => {
                self.run_local_action("/memory", None)?;
                false
            }
            SlashCommand::Init => {
                run_init(CliOutputFormat::Text)?;
                false
            }
            SlashCommand::Diff { mode } => {
                Self::print_diff(mode.as_deref())?;
                false
            }
            SlashCommand::Version => {
                Self::print_version(CliOutputFormat::Text);
                false
            }
            SlashCommand::Export { path } => {
                self.export_session(path.as_deref())?;
                false
            }
            SlashCommand::Session { action, target } => {
                self.handle_session_command(action.as_deref(), target.as_deref())?
            }
            SlashCommand::Plugins { action, target } => {
                self.handle_plugins_command(action.as_deref(), target.as_deref())?
            }
            SlashCommand::Agents { args } => {
                if let Err(error) = Self::print_agents(args.as_deref(), CliOutputFormat::Text) {
                    eprintln!("{error}");
                }
                false
            }
            SlashCommand::Skills { args } => {
                match classify_skills_slash_command(args.as_deref()) {
                    SkillSlashDispatch::Invoke(prompt) => self.run_turn(&prompt)?,
                    SkillSlashDispatch::Local => {
                        if let Err(error) =
                            Self::print_skills(args.as_deref(), CliOutputFormat::Text)
                        {
                            eprintln!("{error}");
                        }
                    }
                }
                false
            }
            SlashCommand::Doctor => {
                println!(
                    "{}",
                    render_doctor_report(
                        ConfigWarningMode::EmitStderr,
                        permission_mode_provenance_for_current_dir(),
                    )?
                    .render()
                );
                false
            }
            SlashCommand::Setup => {
                if let Err(e) = self.log_in() {
                    eprintln!("Setup wizard failed: {e}");
                }
                false
            }
            SlashCommand::History { count } => {
                self.print_prompt_history(count.as_deref());
                false
            }
            SlashCommand::Stats => {
                self.view().stats();
                false
            }
            SlashCommand::Exit => false,
            SlashCommand::Undo => self.run_undo()?,
            SlashCommand::Rewind { steps } => self.run_rewind(steps.as_deref())?,
            SlashCommand::Plan { mode } => self.run_plan(mode.as_deref())?,
            SlashCommand::Effort { level } => {
                self.run_effort(level.as_deref());
                false
            }
            SlashCommand::Theme { name } => {
                Self::run_theme(name.as_deref());
                false
            }
            SlashCommand::Usage { .. } => {
                self.run_usage();
                false
            }
            SlashCommand::Context { action } => self.run_context(action.as_deref())?,
            SlashCommand::Hooks { .. } => {
                Self::run_hooks()?;
                false
            }
            SlashCommand::Tasks { args } => {
                let listing = args
                    .as_deref()
                    .is_none_or(|args| matches!(args.trim(), "" | "list"));
                if args.as_deref().map(str::trim) == Some("stop goal") {
                    self.run_goal(Some("clear"))?;
                } else {
                    Self::run_tasks(args.as_deref());
                }
                if listing {
                    if let Some(goal) = &self.goal {
                        let goal: String = goal.chars().take(60).collect();
                        println!("  {:<10} {:<9} {:<10} {goal}", "goal", "goal", "active");
                    }
                }
                false
            }
            SlashCommand::Files => {
                self.run_files();
                false
            }
            SlashCommand::Copy { target } => {
                self.run_copy(target.as_deref());
                false
            }
            SlashCommand::Rename { name } => self.run_rename(name.as_deref())?,
            SlashCommand::AddDir { path } => {
                Self::run_add_dir(path.as_deref());
                false
            }
            SlashCommand::Retry => {
                report_repl_turn_error(self.run_retry());
                false
            }
            SlashCommand::Paste => {
                report_repl_turn_error(self.run_paste());
                false
            }
            SlashCommand::Image { path } => {
                self.run_image(path.as_deref());
                false
            }
            SlashCommand::Simplify { ref focus } => {
                let prompt = repl_commands::prompt_for_command("simplify", focus.as_deref())
                    .unwrap_or_default();
                report_repl_turn_error(self.run_turn(&prompt));
                false
            }
            SlashCommand::PrComments { ref pr } => {
                let prompt = repl_commands::prompt_for_command("pr-comments", pr.as_deref())
                    .unwrap_or_default();
                report_repl_turn_error(self.run_turn(&prompt));
                false
            }
            SlashCommand::Learn { args } => {
                println!(
                    "{}",
                    learning::run_command(args.as_deref(), &self.runtime.session().messages)
                );
                false
            }
            SlashCommand::Todos => {
                println!("{}", tools::render_todo_list());
                false
            }
            SlashCommand::Review { ref scope } | SlashCommand::SecurityReview { ref scope } => {
                let name = command.slash_name().trim_start_matches('/').to_string();
                let prompt =
                    repl_commands::prompt_for_command(&name, scope.as_deref()).unwrap_or_default();
                report_repl_turn_error(self.run_turn(&prompt));
                false
            }
            SlashCommand::ReleaseNotes => self.run_local_action("/changelog", None)?,
            SlashCommand::Summary => {
                let name = command.slash_name().trim_start_matches('/').to_string();
                let prompt = repl_commands::prompt_for_command(&name, None).unwrap_or_default();
                report_repl_turn_error(self.run_turn(&prompt));
                false
            }
            SlashCommand::Unknown(name) => {
                eprintln!("{}", format_unknown_slash_command(&name));
                false
            }
        })
    }

    /// `!command`: runs it in the user's own shell (not the tool sandbox:
    /// the user typed it), shows the output like a tool call, and adds both
    /// to the session so the next prompt can refer to them.
    pub(crate) fn run_shell_escape(
        &mut self,
        command: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if command.is_empty() {
            println!("  usage: !<shell command>   (runs it and adds the output to the context)");
            return Ok(());
        }
        let call = serde_json::json!({ "command": command }).to_string();
        render::print_with_margins(&format_tool_call_start("bash", &call));
        // stdin stays the terminal, so `sudo` can still ask for a password.
        let output = Command::new("bash")
            .arg("-c")
            .arg(command)
            .stdin(std::process::Stdio::inherit())
            .output()?;
        let result = serde_json::json!({
            "stdout": String::from_utf8_lossy(&output.stdout),
            "stderr": String::from_utf8_lossy(&output.stderr),
            "interrupted": output.status.code().is_none(),
            "returnCodeInterpretation": output
                .status
                .code()
                .filter(|code| *code != 0)
                .map(|code| format!("exit_code:{code}")),
        })
        .to_string();
        render::print_with_margins(&format_tool_result("bash", &result, false));
        let for_model = cap_tool_result_for_model(tool_result_for_model("bash", result));
        self.runtime.session_mut().push_user_text(format!(
            "I ran this shell command myself; use its output as context.\n$ {command}\n{for_model}"
        ))?;
        self.persist_session()
    }
}

/// `disableDirectMcpSkills`: MCP servers' prompts are not offered as
/// `/server:name` commands (the model can still load them as skills).
pub(crate) fn direct_mcp_skills_disabled() -> bool {
    env::current_dir()
        .ok()
        .and_then(|cwd| ConfigLoader::default_for(&cwd).load().ok())
        .and_then(|config| {
            config
                .get("disableDirectMcpSkills")
                .and_then(|value| value.as_bool())
        })
        == Some(true)
}

/// `lockedEffortLevel` (`low`, `medium` or `high`): every request uses it
/// and `/effort` cannot change it. Meant for a managed or user settings file.
pub(crate) fn locked_effort_level() -> Option<String> {
    let cwd = env::current_dir().ok()?;
    let config = ConfigLoader::default_for(&cwd).load().ok()?;
    let level = config
        .get("lockedEffortLevel")?
        .as_str()?
        .trim()
        .to_ascii_lowercase();
    matches!(level.as_str(), "low" | "medium" | "high").then_some(level)
}
