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
        self.step_reasoning_effort(crate::turn_keys::take_effort_steps());
        self.adopt_autonomous();
        if let Err(error) = self.cycle_permission_mode_by(crate::turn_keys::take_mode_presses()) {
            eprintln!("error: {error}");
        }
        if crate::settings_screen::take_changed_in_turn() {
            if let Err(error) = self.refresh_settings() {
                eprintln!("error: {error}");
            }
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
        schema: Option<&serde_json::Value>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match (output_format, schema) {
            (CliOutputFormat::Json, _) if compact => self.run_prompt_compact_json(input, schema),
            (CliOutputFormat::Json, _) => self.run_prompt_json(input, schema),
            (CliOutputFormat::Text, Some(schema)) => self.run_prompt_schema(input, schema),
            (CliOutputFormat::Text, None) if compact => self.run_prompt_compact(input),
            (CliOutputFormat::Text, None) => self.run_turn(input),
        }
    }

    /// `prompt` with its context, and what `--json-schema` asks of the answer.
    fn one_shot_prompt(&self, input: &str, schema: Option<&serde_json::Value>) -> String {
        let prompt = self.with_context(input);
        match schema {
            Some(schema) => limits::ask_for_json(&prompt, schema),
            None => prompt,
        }
    }

    /// The JSON value the answer in `summary` holds for `--json-schema`. An
    /// answer that does not match goes back to the model a few times.
    fn structured_answer(
        &mut self,
        summary: &mut runtime::TurnSummary,
        schema: &serde_json::Value,
    ) -> Result<Result<serde_json::Value, String>, Box<dyn std::error::Error>> {
        let mut tries_left = SCHEMA_RETRIES;
        loop {
            let problem = match limits::check_json(&final_assistant_text(summary), schema) {
                Ok(value) => return Ok(Ok(value)),
                Err(problem) => problem,
            };
            if tries_left == 0 || limits::reached().is_some() {
                return Ok(Err(problem));
            }
            tries_left -= 1;
            let mut next = self.run_quiet_turn(&limits::ask_again(&problem))?;
            turns::prepend_run(&mut next, summary.clone());
            *summary = next;
        }
    }

    /// `--json-schema` with text output: only the JSON value is printed.
    fn run_prompt_schema(
        &mut self,
        input: &str,
        schema: &serde_json::Value,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let prompt = self.one_shot_prompt(input, Some(schema));
        let (mut summary, _) = self.run_quiet_turns(&prompt)?;
        match self.structured_answer(&mut summary, schema)? {
            Ok(value) => {
                println!("{value}");
                Ok(())
            }
            Err(problem) => Err(Outcome::of(Some(&problem)).message.into()),
        }
    }

    /// The turn for `prompt`, and one more each time background work it
    /// started (shell jobs, sub-agents) reports back, as in the REPL. Also
    /// the answers of the turns before the last.
    fn run_quiet_turns(
        &mut self,
        prompt: &str,
    ) -> Result<(runtime::TurnSummary, Vec<String>), Box<dyn std::error::Error>> {
        let mut summary = self.run_quiet_turn(prompt)?;
        let mut earlier_results = Vec::new();
        let deadline = std::time::Instant::now() + background_wait_limit();
        while limits::reached().is_none() {
            let Some(notices) = wait_for_background_notices(deadline) else {
                break;
            };
            earlier_results.push(final_assistant_text(&summary));
            let compacted = summary.auto_compaction;
            summary = self.run_quiet_turn(&Chat::with_job_notices(&notices))?;
            summary.auto_compaction = compacted
                .into_iter()
                .chain(summary.auto_compaction)
                .reduce(runtime::AutoCompactionEvent::and);
        }
        Ok((summary, earlier_results))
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
        schema: Option<&serde_json::Value>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let prompt = self.one_shot_prompt(input, schema);
        let mut summary = self.run_quiet_turn(&prompt)?;
        let structured = match schema {
            Some(schema) => Some(self.structured_answer(&mut summary, schema)?),
            None => None,
        };
        let mut report = json!({
                "message": final_assistant_text(&summary),
                "compact": true,
                "model": self.model,
                "usage": {
                    "input_tokens": summary.usage.input_tokens,
                    "output_tokens": summary.usage.output_tokens,
                    "cache_creation_input_tokens": summary.usage.cache_creation_input_tokens,
                    "cache_read_input_tokens": summary.usage.cache_read_input_tokens,
                },
        });
        let outcome = add_outcome(&mut report, structured);
        println!("{report}");
        outcome
    }

    pub(crate) fn run_prompt_json(
        &mut self,
        input: &str,
        schema: Option<&serde_json::Value>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let prompt = self.one_shot_prompt(input, schema);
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
        let (mut summary, earlier_results) = self.run_quiet_turns(&prompt)?;
        let structured = match schema {
            Some(schema) => Some(self.structured_answer(&mut summary, schema)?),
            None => None,
        };
        let checks = session_checks();
        let checks = checks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut report = json!({
            "message": final_assistant_text(&summary),
            "earlier_results": earlier_results,
            "model": self.model,
            "iterations": summary.iterations,
            "auto_compaction": summary.auto_compaction.map(|event| json!({
                "count": event.count,
                "removed_messages": event.removed_message_count,
                "pruned_tool_results": event.pruned_tool_results,
                "notice": auto_compaction_notice(&event),
            })),
            "verification": checks.verdict(),
            "checks": checks.latest(),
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
        if runtime::execution::mode().is_some() {
            report["execution"] = runtime::execution::status();
        }
        if stream {
            report["type"] = json!("result");
            report["subtype"] = json!("success");
            report["is_error"] = json!(self.turn_failure.is_some());
            report["result"] = report["message"].clone();
            report["session_id"] = json!(self.session.id);
        }
        let outcome = add_outcome(&mut report, structured);
        println!("{report}");
        outcome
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

/// How often an answer that does not match `--json-schema` goes back.
const SCHEMA_RETRIES: usize = 3;

/// A failure the JSON report on stdout already describes: ene exits with
/// code 1 and prints nothing more.
#[derive(Debug)]
pub(crate) struct ReportedFailure(String);

impl std::fmt::Display for ReportedFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ReportedFailure {}

/// Why a prompt that ran did not succeed.
struct Outcome {
    subtype: &'static str,
    message: String,
}

impl Outcome {
    /// A reached limit explains a missing answer, so it comes first.
    fn of(problem: Option<&str>) -> Self {
        limits::reached().map_or_else(
            || Self {
                subtype: "error_max_structured_output_retries",
                message: format!(
                    "json_schema_mismatch: the answer does not match --json-schema: {}",
                    problem.unwrap_or_default()
                ),
            },
            |limit| Self {
                subtype: limit.subtype(),
                message: limit.to_string(),
            },
        )
    }
}

/// Adds to a JSON report what `--json-schema` and the limits came to.
fn add_outcome(
    report: &mut serde_json::Value,
    structured: Option<Result<serde_json::Value, String>>,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(spent) = limits::spent() {
        report["budget_spent_usd"] = json!(spent);
    }
    let mut problem = None;
    match structured {
        Some(Ok(value)) => report["structured_output"] = value,
        Some(Err(reason)) => problem = Some(reason),
        None => {}
    }
    if problem.is_none() && limits::reached().is_none() {
        return Ok(());
    }
    let outcome = Outcome::of(problem.as_deref());
    report["subtype"] = json!(outcome.subtype);
    report["is_error"] = json!(true);
    report["error"] = json!(outcome.message);
    Err(Box::new(ReportedFailure(outcome.message)))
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
