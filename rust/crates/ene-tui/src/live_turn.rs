//! Running turns: preparing the runtime for a prompt, the watched attempt
//! and its retries (stop, LeanGate, compaction on overflow), one-shot
//! prompt modes (`-p`, `--compact`, JSON), and the prompt-backed commands
//! (`/bughunter`, `/ultraplan`, `/commit`, `/pr`, …).

#[allow(clippy::wildcard_imports)]
use crate::*;

impl LiveCli {
    /// Runs one request, wrapped in a checkpoint (REPL only) and prefixed
    /// with notices about background jobs that exited since the last turn.
    pub(crate) fn run_turn(&mut self, input: &str) -> Result<(), Box<dyn std::error::Error>> {
        let prompt = self.with_context(input);
        self.run_prepared_turn(input, &prompt, true)
    }

    /// [`Self::run_turn`] for `prompt`, which is `input` with its context.
    /// `stop_hooks`: whether the user's `Stop` hooks have a say in its end.
    fn run_prepared_turn(
        &mut self,
        input: &str,
        prompt: &str,
        stop_hooks: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // A learning review still running would hold a one-slot local
        // server; the user's turn comes first.
        learning::cancel();
        terminal::print_learning_notices();
        step_stats::begin_turn();
        // What a `fork` sub-agent starts from: the finished turns.
        tools::set_fork_seed(
            self.runtime.session().clone(),
            self.effective_system_prompt(),
        );
        session_view::turn_starts(self.view());
        self.begin_checkpoint(input);
        let _ = tools::leangate::take_edited_files();
        let mut result = self.run_turn_inner(prompt);
        if result.is_ok() {
            result = self.lean_gate_rounds();
        }
        if result.is_ok() && !self.last_turn_was_stopped() {
            if let Some(report) = image_check(self.runtime.session()) {
                println!(
                    "  {TOOL_DIM_STYLE}⎿ Some images in the reply do not load; ene asks for working ones{STYLE_RESET}"
                );
                result = self.run_turn_inner(&report);
            }
        }
        if result.is_ok() && stop_hooks {
            result = self.stop_hook_rounds();
        }
        self.finish_checkpoint();
        // Shell commands and sub-agents change files too.
        diff_panel::refresh();
        // Shift+Tab pressed while the turn ran: switch modes now it is over.
        self.step_reasoning_effort(runtime::turn_keys::take_effort_steps());
        if let Err(error) = self.cycle_permission_mode_by(runtime::turn_keys::take_mode_presses()) {
            eprintln!("error: {error}");
        }
        self.last_failed_prompt = result.is_err().then(|| input.to_string());
        result
    }

    /// LeanGate after a turn: while the files the turn edited have type
    /// errors, the agent gets them back and continues, a few rounds at most.
    /// Skipped when the user stopped the turn.
    pub(crate) fn lean_gate_rounds(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        for _ in 0..LEAN_GATE_ROUNDS {
            let edited = tools::leangate::take_edited_files();
            if edited.is_empty() || self.last_turn_was_stopped() {
                break;
            }
            let Some(report) = tools::leangate::completion_check(&edited) else {
                break;
            };
            println!(
                "  {TOOL_DIM_STYLE}⎿ LeanGate: the edited files have type errors; ene fixes them before finishing{STYLE_RESET}"
            );
            self.run_turn_inner(&report)?;
        }
        let _ = tools::leangate::take_edited_files();
        Ok(())
    }

    /// On the way out of a substantial session, one turn that saves what it
    /// learned (decisions, facts, mistakes, preferences) to auto memory.
    /// Esc skips it; `"memoryReflectOnExit": false` or `ENE_MEMORY_REFLECT=0`
    /// turns it off.
    pub(crate) fn reflect_before_exit(&mut self) {
        if self.runtime.usage().turns() < REFLECT_MIN_TURNS
            || std::env::var("ENE_MEMORY_REFLECT")
                .is_ok_and(|v| matches!(v.as_str(), "0" | "false" | "off"))
        {
            return;
        }
        let cwd = env::current_dir().unwrap_or_default();
        let config = runtime::ConfigLoader::default_for(&cwd).load().ok();
        let memory_on = config.as_ref().is_none_or(runtime::memory_enabled);
        let reflect_on = config
            .as_ref()
            .and_then(|config| config.get("memoryReflectOnExit"))
            .and_then(|value| value.as_bool())
            .unwrap_or(true);
        if !memory_on || !reflect_on {
            return;
        }
        let Some(prompt) = repl_commands::prompt_for_command("reflect", None) else {
            return;
        };
        println!(
            "  {TOOL_DIM_STYLE}⎿ Saving what this session learned to memory (Esc skips)…{STYLE_RESET}"
        );
        if let Err(error) = self.run_prepared_turn(&prompt, &prompt, false) {
            eprintln!("reflection skipped: {error}");
        }
    }

    /// One turn on the engine (see `live_engine.rs`).
    pub(crate) fn run_turn_inner(&mut self, input: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.run_engine_turn(input)
    }

    pub(crate) fn run_turn_with_output(
        &mut self,
        input: &str,
        output_format: CliOutputFormat,
        compact: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match output_format {
            CliOutputFormat::Json if compact => self.run_prompt_compact_json(input),
            CliOutputFormat::Text if compact => self.run_prompt_compact(input),
            CliOutputFormat::Text => self.run_turn(input),
            CliOutputFormat::Json => self.run_prompt_json(input),
        }
    }

    /// A turn nothing is drawn of; with `--output-format stream-json` its
    /// messages are printed as they come.
    fn run_quiet_turn(
        &mut self,
        input: &str,
    ) -> Result<runtime::TurnSummary, Box<dyn std::error::Error>> {
        if !crate::stream_json::requested() {
            return self.chat.run_quiet_turn_to_stop(input, None);
        }
        let session = self.session.id.clone();
        self.chat.run_quiet_turn_to_stop(
            input,
            Some(&|| {
                let mut messages = crate::stream_json::Messages::new(&session);
                Box::new(move |added| messages.update(added))
            }),
        )
    }

    pub(crate) fn run_prompt_compact(
        &mut self,
        input: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let prompt = self.with_context(input);
        let summary = self.run_quiet_turn(&prompt)?;
        let final_text = final_assistant_text(&summary);
        println!("{final_text}");
        Ok(())
    }

    pub(crate) fn run_prompt_compact_json(
        &mut self,
        input: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let prompt = self.with_context(input);
        let summary = self.run_quiet_turn(&prompt)?;
        println!(
            "{}",
            json!({
                "message": final_assistant_text(&summary),
                "compact": true,
                "model": self.model,
                "usage": {
                    "input_tokens": summary.usage.input_tokens,
                    "output_tokens": summary.usage.output_tokens,
                    "cache_creation_input_tokens": summary.usage.cache_creation_input_tokens,
                    "cache_read_input_tokens": summary.usage.cache_read_input_tokens,
                },
            })
        );
        Ok(())
    }

    pub(crate) fn run_prompt_json(
        &mut self,
        input: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let prompt = self.with_context(input);
        let stream = crate::stream_json::requested();
        if stream {
            crate::stream_json::emit(&json!({
                "type": "system",
                "subtype": "init",
                "session_id": self.session.id,
                "cwd": env::current_dir()?.display().to_string(),
                "model": self.model,
                "permission_mode": self.permission_mode.as_str(),
            }));
        }
        let mut summary = self.run_quiet_turn(&prompt)?;
        // Background work the turn started (shell jobs, sub-agents) reports
        // back with a notice; each one starts another turn, as in the REPL.
        // The answers of the turns before the last are `earlier_results`.
        let mut earlier_results = Vec::new();
        let deadline = std::time::Instant::now() + background_wait_limit();
        while let Some(notices) = wait_for_background_notices(deadline) {
            earlier_results.push(final_assistant_text(&summary));
            summary = self.run_quiet_turn(&Chat::with_job_notices(&notices))?;
        }
        let mut report = json!({
            "message": final_assistant_text(&summary),
            "earlier_results": earlier_results,
            "model": self.model,
            "iterations": summary.iterations,
            "auto_compaction": summary.auto_compaction.map(|event| json!({
                "removed_messages": event.removed_message_count,
                "notice": auto_compaction_notice(&event),
            })),
            "tool_uses": collect_tool_uses(&summary),
            "tool_results": collect_tool_results(&summary),
            "prompt_cache_events": collect_prompt_cache_events(&summary),
            "usage": {
                "input_tokens": summary.usage.input_tokens,
                "output_tokens": summary.usage.output_tokens,
                "cache_creation_input_tokens": summary.usage.cache_creation_input_tokens,
                "cache_read_input_tokens": summary.usage.cache_read_input_tokens,
            },
            "estimated_cost": cost::Price::of(&self.model).dollars(summary.usage).map(format_usd),
        });
        if stream {
            report["type"] = json!("result");
            report["subtype"] = json!("success");
            report["is_error"] = json!(self.turn_failure.is_some());
            report["result"] = report["message"].clone();
            report["session_id"] = json!(self.session.id);
        }
        println!("{report}");
        Ok(())
    }

    pub(crate) fn compact(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if !self.may_compact("manual") {
            return Ok(());
        }
        let result = self
            .runtime
            .compact_with_model_summary(CompactionConfig::default());
        let removed = result.removed_message_count;
        let kept = result.compacted_session.messages.len();
        let skipped = removed == 0;
        let runtime = build_runtime(
            result.compacted_session,
            &self.session.id,
            self.model.clone(),
            true,
            self.allowed_tools.clone(),
            self.permission_mode,
        )?;
        self.replace_runtime(runtime)?;
        self.persist_session()?;
        println!("{}", format_compact_report(removed, kept, skipped));
        Ok(())
    }

    pub(crate) fn run_internal_prompt_text_with_progress(
        &self,
        prompt: &str,
        enable_tools: bool,
        progress: Option<InternalPromptProgressReporter>,
    ) -> Result<String, Box<dyn std::error::Error>> {
        self.run_engine_side_prompt(prompt, enable_tools, progress.as_ref())
    }

    pub(crate) fn run_internal_prompt_text(
        &self,
        prompt: &str,
        enable_tools: bool,
    ) -> Result<String, Box<dyn std::error::Error>> {
        self.run_internal_prompt_text_with_progress(prompt, enable_tools, None)
    }

    pub(crate) fn run_bughunter(
        &self,
        scope: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        println!("{}", format_bughunter_report(scope));
        Ok(())
    }

    /// `/ultraplan <task>`: Claude Code drafted plans in the cloud; here a
    /// read-only planning turn researches with parallel explorers and
    /// writes the plan to `.ene/plans/`, without changing code.
    pub(crate) fn run_ultraplan(
        &mut self,
        task: Option<&str>,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let Some(task) = task.map(str::trim).filter(|task| !task.is_empty()) else {
            println!("usage: /ultraplan <task>   e.g. /ultraplan move the session store to SQLite");
            return Ok(false);
        };
        println!("{}", format_ultraplan_report(Some(task)));
        report_repl_turn_error(self.run_turn(&ultraplan_prompt(task)));
        Ok(true)
    }

    pub(crate) fn run_teleport(target: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
        let Some(target) = target.map(str::trim).filter(|value| !value.is_empty()) else {
            println!("Usage: /teleport <symbol-or-path>");
            return Ok(());
        };

        println!("{}", render_teleport_report(target)?);
        Ok(())
    }

    pub(crate) fn run_debug_tool_call(
        &self,
        args: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        validate_no_args("/debug-tool-call", args)?;
        println!("{}", render_last_tool_debug_report(self.runtime.session())?);
        Ok(())
    }

    pub(crate) fn run_commit(
        &mut self,
        args: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        validate_no_args("/commit", args)?;
        let status = git_output(&["status", "--short", "--branch"])?;
        let summary = parse_git_workspace_summary(Some(&status));
        let branch = parse_git_status_branch(Some(&status));
        if summary.is_clean() {
            println!("{}", format_commit_skipped_report());
            return Ok(());
        }

        println!(
            "{}",
            format_commit_preflight_report(branch.as_deref(), summary)
        );
        Ok(())
    }

    pub(crate) fn run_pr(&self, context: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
        let branch =
            resolve_git_branch_for(&env::current_dir()?).unwrap_or_else(|| "unknown".to_string());
        println!("{}", format_pr_report(&branch, context));
        Ok(())
    }

    pub(crate) fn run_issue(
        &self,
        context: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        println!("{}", format_issue_report(context));
        Ok(())
    }
}

/// How long `-p` waits for background work to report back:
/// `ENE_PRINT_BACKGROUND_WAIT_SECS` (default 600; 0 never waits).
fn background_wait_limit() -> Duration {
    Duration::from_secs(
        env::var("ENE_PRINT_BACKGROUND_WAIT_SECS")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(600),
    )
}

/// Waits until background work reports back (a notice is queued) and
/// returns a prompt for the next turn, or `None` once nothing is running and
/// nothing is queued, or at `deadline`.
fn wait_for_background_notices(deadline: std::time::Instant) -> Option<String> {
    let jobs = runtime::global_background_jobs();
    loop {
        if jobs.has_notices() {
            return Some("Background work you started has finished (see above). Continue the task with its results.".to_string());
        }
        let agents_running = tools::list_agents()
            .iter()
            .any(|(_, _, status)| status == "running");
        if (jobs.running_ids().is_empty() && !agents_running && !tools::workflow::any_running())
            || std::time::Instant::now() >= deadline
        {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
