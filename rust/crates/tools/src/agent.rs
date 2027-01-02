//! The Agent tool

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "Agent",
        description: "Launch a sub-agent that works on a delegated task with its own tools and context, and return its final result. Give it a complete, self-contained prompt. subagent_type: Explore (read-only search), Plan (read-only planning), Verification (can run commands), fork (a copy of you that starts with this whole conversation, so its prompt only needs the task; for side work that needs the context), the name of a custom agent listed in the system prompt, or omit for a general-purpose agent that can edit files and run commands. Set run_in_background to true to keep working while it runs: you are notified with its result when it finishes, so do not poll or sleep for it.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "description": { "type": "string", "description": "Short (3-5 word) label for the task" },
                "prompt": { "type": "string", "description": "The full task for the sub-agent" },
                "subagent_type": { "type": "string" },
                "name": { "type": "string" },
                "model": { "type": "string", "description": "Model for the sub-agent; defaults to the current session's model" },
                "run_in_background": { "type": "boolean", "description": "Return immediately; the result arrives as a notice when the agent finishes" },
                "isolation": { "type": "string", "enum": ["worktree"], "description": "worktree: the agent works in its own git worktree (a checkout of the last commit, on its own branch), so agents that edit files at the same time do not touch each other's or yours. Its result names the branch with its changes; without changes the worktree is removed. MergeWorktree brings the changes into your checkout" },
                "paths": { "type": "array", "items": { "type": "string" }, "description": "With isolation worktree: the only files and folders (relative to the repository) the agent may change; MergeWorktree refuses others. Give agents that run at the same time separate ones" },
                "timeout_minutes": { "type": "number", "exclusiveMinimum": 0, "description": "Stop the agent after this long" },
                "max_turns": { "type": "integer", "minimum": 1, "description": "Most model replies it may take" }
            },
            "required": ["description", "prompt"],
            "additionalProperties": false
        }),
        required_permission: PermissionMode::DangerFullAccess,
    }]
}

pub(crate) fn execute(name: &str, input: &Value) -> Option<Result<String, String>> {
    Some(match name {
        "Agent" => from_value::<AgentInput>(input).and_then(run_agent),
        _ => return None,
    })
}

#[derive(Debug, Deserialize)]
pub(crate) struct AgentInput {
    pub(crate) description: String,
    pub(crate) prompt: String,
    pub(crate) subagent_type: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) model: Option<String>,
    /// Return right away and report the result as a notice when the agent
    /// finishes; otherwise wait for it and return its result.
    #[serde(default)]
    pub(crate) run_in_background: bool,
    /// `worktree`: work in a git worktree of its own.
    #[serde(default)]
    pub(crate) isolation: Option<String>,
    #[serde(flatten)]
    pub(crate) limits: AgentLimits,
}

/// What bounds a sub-agent's work, each optional.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct AgentLimits {
    /// The only files and folders its worktree may bring changes to.
    #[serde(default)]
    pub(crate) paths: Vec<String>,
    pub(crate) timeout_minutes: Option<f64>,
    pub(crate) max_turns: Option<usize>,
    /// The part of the task list it does.
    pub(crate) work_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AgentOutput {
    #[serde(rename = "agentId")]
    pub(crate) agent_id: String,
    pub(crate) name: String,
    pub(crate) description: String,
    #[serde(rename = "subagentType")]
    pub(crate) subagent_type: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) status: String,
    #[serde(rename = "outputFile")]
    pub(crate) output_file: String,
    #[serde(rename = "manifestFile")]
    pub(crate) manifest_file: String,
    #[serde(rename = "createdAt")]
    pub(crate) created_at: String,
    #[serde(rename = "startedAt", skip_serializing_if = "Option::is_none")]
    pub(crate) started_at: Option<String>,
    #[serde(rename = "completedAt", skip_serializing_if = "Option::is_none")]
    pub(crate) completed_at: Option<String>,
    #[serde(rename = "laneEvents", default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) lane_events: Vec<LaneEvent>,
    #[serde(rename = "currentBlocker", skip_serializing_if = "Option::is_none")]
    pub(crate) current_blocker: Option<LaneEventBlocker>,
    #[serde(rename = "derivedState")]
    pub(crate) derived_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct AgentJob {
    pub(crate) manifest: AgentOutput,
    pub(crate) prompt: String,
    pub(crate) system_prompt: Vec<String>,
    pub(crate) allowed_tools: BTreeSet<String>,
    /// For a fork: the parent's finished conversation it starts from.
    pub(crate) seed: Option<Session>,
    /// Model replies one run may take.
    pub(crate) max_iterations: usize,
    /// The git worktree it works in, when it has its own.
    pub(crate) worktree: Option<local_tools::worktree::Created>,
    /// What its calls may do at most.
    pub(crate) permission_mode: PermissionMode,
    /// Reasoning effort, when it has its own.
    pub(crate) effort: Option<String>,
    /// How long one run may take.
    pub(crate) time_limit: Option<std::time::Duration>,
}

/// The main conversation as of the start of the current turn, with its
/// system prompt: what a `fork` sub-agent starts from.
pub(crate) static FORK_SEED: Mutex<Option<(Session, Vec<String>)>> = Mutex::new(None);

/// Said before a fork's task, so it knows it is a copy working on a side
/// task rather than the main agent continuing.
pub(crate) const FORK_NOTE: &str =
    "<system-reminder>You are now a fork: a sub-agent that starts with the \
     conversation above. The main agent is still working; do only the task below, without asking \
     the user anything, then end with a concise report of what you did and found (your last \
     message is all the main agent receives).</system-reminder>";

/// The sub-agent model when the call names none: the session's model (set by
/// the CLI), so local setups do not fall back to a hosted model.
pub(crate) static DEFAULT_AGENT_MODEL_OVERRIDE: std::sync::Mutex<Option<String>> =
    std::sync::Mutex::new(None);

/// Records the conversation a `fork` sub-agent would start from: the
/// finished turns (the CLI calls it as each turn starts, so a fork never
/// sees a half-done turn) and the system prompt they were made with.
pub fn set_fork_seed(session: Session, system_prompt: Vec<String>) {
    *FORK_SEED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((session, system_prompt));
}

pub(crate) fn run_agent(input: AgentInput) -> Result<String, String> {
    if input.run_in_background {
        return to_pretty_json(execute_agent(input)?);
    }
    to_pretty_json(execute_agent_foreground(input)?)
}

/// Runs a sub-agent on the calling thread and returns its result, the way a
/// foreground agent call works in Claude Code.
pub(crate) fn execute_agent_foreground(input: AgentInput) -> Result<serde_json::Value, String> {
    execute_agent_foreground_with(input, |_| {})
}

/// [`execute_agent_foreground`], telling `started` the agent's id first.
pub(crate) fn execute_agent_foreground_with(
    input: AgentInput,
    started: impl FnOnce(&str),
) -> Result<serde_json::Value, String> {
    let mut outcome: Option<Result<String, String>> = None;
    let manifest = execute_agent_with_spawn(input, |job| {
        // One process-wide slot per running agent. `relax` gives back the
        // caller's slot (if it holds one) while this child runs, so a parent
        // waiting on its child never holds the slot the child needs.
        let result = runtime::agent_limiter::relax(|| {
            let stop = local_tools::agents::stop_signal(&job.manifest.agent_id);
            let check = || stop.is_aborted();
            let _permit = match runtime::agent_limiter::global_agent_limiter().acquire(Some(&check))
            {
                Ok(permit) => permit,
                Err(runtime::agent_limiter::Cancelled) => {
                    runtime::execution::ended(&job.manifest.agent_id);
                    return Err(String::from("the sub-agent was stopped before it started"));
                }
            };
            started(&job.manifest.agent_id);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_agent_job(&job)))
                .unwrap_or_else(|_| {
                    runtime::execution::ended(&job.manifest.agent_id);
                    Err(String::from("sub-agent panicked"))
                })
        });
        if let Err(error) = &result {
            let _ =
                persist_agent_terminal_state(&job.manifest, "failed", None, Some(error.clone()));
        }
        outcome = Some(result);
        Ok(())
    })?;
    Ok(match outcome {
        Some(Ok(result)) => json!({
            "agentId": manifest.agent_id,
            "name": manifest.name,
            "status": "completed",
            "result": result,
        }),
        Some(Err(error)) => json!({
            "agentId": manifest.agent_id,
            "name": manifest.name,
            "status": "failed",
            "error": error,
        }),
        None => json!({
            "agentId": manifest.agent_id,
            "name": manifest.name,
            "status": "failed",
            "error": "sub-agent did not run",
        }),
    })
}

/// Makes sub-agents default to `model` (the session's current model).
pub fn set_default_agent_model(model: &str) {
    *DEFAULT_AGENT_MODEL_OVERRIDE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(model.to_string());
}

/// Keeps a notice's result short enough for the context window.
pub(crate) fn truncate_for_notice(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(limit).collect();
    cut.push_str("\n[... truncated; full result in the agent's output file]");
    cut
}

pub(crate) const DEFAULT_AGENT_MODEL: &str = "claude-opus-5-6";

pub(crate) const DEFAULT_AGENT_SYSTEM_DATE: &str = "2026-03-31";

pub(crate) const DEFAULT_AGENT_MAX_ITERATIONS: usize = 32;

pub(crate) fn execute_agent(input: AgentInput) -> Result<AgentOutput, String> {
    execute_agent_with_spawn(input, spawn_agent_job)
}

pub(crate) fn execute_agent_with_spawn<F>(
    input: AgentInput,
    spawn_fn: F,
) -> Result<AgentOutput, String>
where
    F: FnOnce(AgentJob) -> Result<(), String>,
{
    if input.description.trim().is_empty() {
        return Err(String::from("description must not be empty"));
    }
    if input.prompt.trim().is_empty() {
        return Err(String::from("prompt must not be empty"));
    }

    let agent_id = make_agent_id();
    let output_dir = agent_store_dir()?;
    std::fs::create_dir_all(&output_dir).map_err(|error| error.to_string())?;
    let output_file = output_dir.join(format!("{agent_id}.md"));
    let manifest_file = output_dir.join(format!("{agent_id}.json"));
    let normalized_subagent_type = normalize_subagent_type(input.subagent_type.as_deref());
    // A name that is not a built-in kind is a custom agent definition
    // (`.ene/agents/`, `~/.claude/agents/`, …).
    let custom = if BUILTIN_SUBAGENT_TYPES.contains(&normalized_subagent_type.as_str()) {
        None
    } else {
        let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
        Some(
            commands::find_custom_agent(&cwd, &normalized_subagent_type).ok_or_else(|| {
                let custom = commands::custom_agents(&cwd)
                    .into_iter()
                    .map(|agent| agent.name)
                    .collect::<Vec<_>>();
                format!(
                    "unknown subagent_type `{normalized_subagent_type}`: use Explore, Plan, Verification, fork, general-purpose{}",
                    if custom.is_empty() {
                        String::new()
                    } else {
                        format!(", or a custom agent: {}", custom.join(", "))
                    }
                )
            })?,
        )
    };
    // A custom agent's own model is used only when ene can route it
    // (provider/model); Claude Code's `sonnet`/`opus`/`inherit` mean this
    // session's model here.
    let custom_model = custom
        .as_ref()
        .and_then(|agent| agent.model.clone())
        .filter(|model| model.contains('/'));
    let model = resolve_agent_model(input.model.as_deref().or(custom_model.as_deref()));
    let agent_name = input
        .name
        .as_deref()
        .map(slugify_agent_name)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| slugify_agent_name(&input.description));
    let permission_mode = custom
        .as_ref()
        .and_then(|agent| agent.permission_mode.as_deref())
        .map_or(Ok(PermissionMode::DangerFullAccess), agent_permission_mode)?;
    let effort = custom
        .as_ref()
        .and_then(|agent| agent.effort.as_deref())
        .map(agent_effort)
        .transpose()?
        .flatten();
    let limits = input.limits;
    let isolation = match input.isolation.as_deref() {
        Some("worktree") => true,
        Some(other) => return Err(format!("unknown isolation `{other}`: use worktree")),
        None => custom.as_ref().is_some_and(|agent| agent.worktree),
    };
    let session_model = resolve_agent_model(None);
    let provider = |model: &str| {
        model
            .split_once('/')
            .map(|(provider, _)| provider.to_string())
    };
    let request = runtime::execution::Request {
        work: limits.work_id.clone(),
        paths: limits.paths.clone(),
        depth: depth() + 1,
        other_provider: (provider(&model) != provider(&session_model)).then(|| model.clone()),
        own_worktree: isolation,
    };
    let grant = runtime::execution::admit(&agent_id, &request)?;
    // Given back when anything below fails.
    let place = Place(Some(agent_id.clone()));
    let permission_mode = match &grant {
        Some(grant) if grant.read_only => PermissionMode::ReadOnly,
        _ => permission_mode,
    };
    let time_limit = limits
        .timeout_minutes
        .map(|minutes| {
            std::time::Duration::try_from_secs_f64(minutes * 60.0)
                .ok()
                .filter(|limit| !limit.is_zero())
                .ok_or("timeout_minutes must be more than 0")
        })
        .transpose()?;
    let time_limit = match grant {
        Some(grant) => Some(time_limit.map_or(grant.timeout, |limit| limit.min(grant.timeout))),
        None => time_limit,
    };
    let worktree = isolation
        .then(|| local_tools::worktree::for_agent(&agent_id, &limits.paths))
        .transpose()?;
    if worktree.is_none() && !limits.paths.is_empty() {
        return Err("paths needs isolation: \"worktree\"".to_string());
    }
    let created_at = iso8601_now();
    let fork_seed = (normalized_subagent_type == "fork")
        .then(|| {
            FORK_SEED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        })
        .flatten();
    let (system_prompt, seed) = match (fork_seed, &custom) {
        // The parent's own system prompt, so the conversation reads as it
        // was written (and a local server can reuse its cached prefix).
        (Some((session, system_prompt)), _) => (system_prompt, Some(session)),
        (None, Some(agent)) => (
            build_agent_system_prompt_with_role(&agent.name, &model, &custom_agent_role(agent)?)?,
            None,
        ),
        (None, None) => (
            build_agent_system_prompt(&normalized_subagent_type, &model)?,
            None,
        ),
    };
    let mut system_prompt = system_prompt;
    let mut prompt = input.prompt;
    if let Some(worktree) = &worktree {
        let note = worktree.note();
        if seed.is_some() {
            // A fork keeps its parent's system prompt as it is.
            prompt = format!("{note}\n\n{prompt}");
        } else {
            system_prompt.push(note);
        }
    }
    let mut allowed_tools = custom
        .as_ref()
        .and_then(|agent| agent.tools.as_deref())
        .map(custom_agent_tools)
        .filter(|tools| !tools.is_empty())
        .unwrap_or_else(|| allowed_tools_for_subagent(&normalized_subagent_type));
    if custom.as_ref().is_some_and(|agent| agent.memory.is_some()) {
        // It cannot keep its memory without these.
        for tool in ["read_file", "write_file", "edit_file"] {
            allowed_tools.insert(canonical_allowed_tool_name(tool));
        }
    }
    let max_iterations = custom
        .as_ref()
        .and_then(|agent| agent.max_turns)
        .unwrap_or(DEFAULT_AGENT_MAX_ITERATIONS);
    let max_iterations = limits
        .max_turns
        .map_or(max_iterations, |turns| turns.clamp(1, max_iterations));

    let output_contents = format!(
        "# Agent Task

- id: {}
- name: {}
- description: {}
- subagent_type: {}
- created_at: {}

## Prompt

{}
",
        agent_id, agent_name, input.description, normalized_subagent_type, created_at, prompt
    );
    std::fs::write(&output_file, output_contents).map_err(|error| error.to_string())?;

    let manifest = AgentOutput {
        agent_id,
        name: agent_name,
        description: input.description,
        subagent_type: Some(normalized_subagent_type),
        model: Some(model),
        status: String::from("running"),
        output_file: output_file.display().to_string(),
        manifest_file: manifest_file.display().to_string(),
        created_at: created_at.clone(),
        started_at: Some(created_at),
        completed_at: None,
        lane_events: vec![LaneEvent::started(iso8601_now())],
        current_blocker: None,
        derived_state: String::from("working"),
        error: None,
    };
    write_agent_manifest(&manifest)?;

    let manifest_for_spawn = manifest.clone();
    let prompt = if seed.is_some() {
        format!("{FORK_NOTE}\n\n{prompt}")
    } else {
        prompt
    };
    let job = AgentJob {
        manifest: manifest_for_spawn,
        prompt,
        system_prompt,
        allowed_tools,
        seed,
        max_iterations,
        worktree,
        permission_mode,
        effort,
        time_limit,
    };
    if let Err(error) = spawn_fn(job) {
        let error = format!("failed to spawn sub-agent: {error}");
        persist_agent_terminal_state(&manifest, "failed", None, Some(error.clone()))?;
        return Err(error);
    }
    place.keep();

    Ok(manifest)
}

thread_local! {
    /// How many agents the call running on this thread is inside of.
    static IN_AGENT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many agents the code on this thread is inside of.
pub(crate) fn depth() -> usize {
    IN_AGENT.with(std::cell::Cell::get)
}

/// Runs `body` as code that is inside of `depth` agents.
pub(crate) fn at_depth<T>(depth: usize, body: impl FnOnce() -> T) -> T {
    let outside = IN_AGENT.with(|now| now.replace(depth));
    let result = body();
    IN_AGENT.with(|now| now.set(outside));
    result
}

/// The place an admitted agent holds, freed unless it is kept.
struct Place(Option<String>);

impl Place {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        if let Some(id) = &self.0 {
            runtime::execution::ended(id);
        }
    }
}

pub(crate) fn spawn_agent_job(job: AgentJob) -> Result<(), String> {
    let thread_name = format!("ene-agent-{}", job.manifest.agent_id);
    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let place = Place(Some(job.manifest.agent_id.clone()));
            // Take a process-wide slot; a queued background agent that is
            // stopped leaves the queue here instead of running.
            let stop = local_tools::agents::stop_signal(&job.manifest.agent_id);
            let check = || stop.is_aborted();
            let permit = match runtime::agent_limiter::global_agent_limiter().acquire(Some(&check))
            {
                Ok(permit) => permit,
                Err(runtime::agent_limiter::Cancelled) => {
                    let manifest = &job.manifest;
                    let _ = persist_agent_terminal_state(
                        manifest,
                        "stopped",
                        None,
                        Some(String::from("stopped before it started")),
                    );
                    runtime::global_background_jobs().push_notice(format!(
                        "Background agent {} ({}) was stopped before it started.",
                        manifest.agent_id, manifest.description
                    ));
                    return;
                }
            };
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_agent_job(&job)));
            drop(permit);
            if result.is_ok() {
                // `finished` freed it; a waiting message may have started
                // the agent again since.
                place.keep();
            }
            let manifest = &job.manifest;
            let notice = match result {
                Ok(Ok(text)) => format!(
                    "Background agent {} ({}) completed. Result:\n{}",
                    manifest.agent_id,
                    manifest.description,
                    truncate_for_notice(&text, 4000)
                ),
                Ok(Err(error)) => {
                    let notice = format!(
                        "Background agent {} ({}) failed: {error}",
                        manifest.agent_id, manifest.description
                    );
                    let _ = persist_agent_terminal_state(manifest, "failed", None, Some(error));
                    notice
                }
                Err(_) => {
                    let _ = persist_agent_terminal_state(
                        manifest,
                        "failed",
                        None,
                        Some(String::from("sub-agent thread panicked")),
                    );
                    format!(
                        "Background agent {} ({}) failed: the sub-agent panicked",
                        manifest.agent_id, manifest.description
                    )
                }
            };
            runtime::global_background_jobs().push_notice(notice);
        })
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Runs the sub-agent's conversation and returns its final answer.
pub(crate) fn run_agent_job(job: &AgentJob) -> Result<String, String> {
    // Stamp findings with this agent, and show the verifier only target+steps.
    let _findings_ctx = runtime::findings::enter_agent(
        &job.manifest.agent_id,
        job.manifest.subagent_type.as_deref() == Some("Verification"),
    );
    local_tools::agents::started(job);
    let session = job.seed.clone().unwrap_or_default();
    let outcome = run_agent_conversation(job, session, job.prompt.clone());
    let final_text = local_tools::agents::finished(job, outcome)?;
    persist_agent_terminal_state(&job.manifest, "completed", Some(final_text.as_str()), None)?;
    Ok(final_text)
}

/// One sub-agent turn as a [`SubagentRunner`] gets it.
pub struct SubagentTurn {
    pub agent_id: String,
    pub model: String,
    pub system_prompt: Vec<String>,
    /// The tools the agent may use (canonical names).
    pub allowed_tools: BTreeSet<String>,
    /// Model replies the turn may take before it is stopped.
    pub max_iterations: usize,
    /// What the agent's calls may do at most.
    pub permission_mode: PermissionMode,
    /// Reasoning effort (`low`, `medium`, `high`), when it has its own.
    pub effort: Option<String>,
    /// The agent's conversation so far (empty for a new agent).
    pub session: Session,
    pub prompt: String,
    /// Set to stop this agent (`/tasks stop <id>`); the runner also stops
    /// it when the parent's turn is interrupted.
    pub abort: Option<runtime::HookAbortSignal>,
}

/// Runs sub-agent turns in place of the built-in loop (the CLI installs
/// the asynchronous engine here): returns the final answer and the
/// session with the turn added.
pub type SubagentRunner =
    std::sync::Arc<dyn Fn(SubagentTurn) -> (Result<String, String>, Session) + Send + Sync>;

pub(crate) static SUBAGENT_RUNNER: Mutex<Option<SubagentRunner>> = Mutex::new(None);

/// Installs (or, with `None`, removes) the [`SubagentRunner`].
pub fn set_subagent_runner(runner: Option<SubagentRunner>) {
    *SUBAGENT_RUNNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = runner;
}

/// The permission policy a sub-agent limited to `mode` runs under, with
/// each tool's own requirement. Shell commands are judged one by one in
/// [`run_subagent_tool`], so that a read-only agent can look around with
/// `ls` and `git log`.
#[must_use]
pub fn subagent_permission_policy(mode: PermissionMode) -> PermissionPolicy {
    agent_permission_policy(mode).with_tool_requirement("bash", PermissionMode::ReadOnly)
}

/// Stops every running sub-agent; their ids.
pub fn stop_agents(why: &str) -> Vec<String> {
    let mut stopped = runtime::execution::stop_helpers(why);
    for row in local_tools::agents::rows() {
        if let (Some(id), Some("running")) = (row["id"].as_str(), row["status"].as_str()) {
            if stop_agent(id).is_ok() && !stopped.iter().any(|known| known == id) {
                stopped.push(id.to_string());
            }
        }
    }
    stopped
}

/// What a `permissionMode:` lets an agent do. Claude Code's names are
/// understood; one ene does not know is an error, not full access.
pub(crate) fn agent_permission_mode(written: &str) -> Result<PermissionMode, String> {
    match written {
        "plan" | "read-only" => Ok(PermissionMode::ReadOnly),
        "acceptEdits" | "dontAsk" | "workspace-write" => Ok(PermissionMode::WorkspaceWrite),
        // As an agent without the field.
        "default" | "auto" | "bypassPermissions" | "danger-full-access" => {
            Ok(PermissionMode::DangerFullAccess)
        }
        other => Err(format!(
            "the agent's permissionMode `{other}` is unknown: use read-only (plan), workspace-write (acceptEdits) or danger-full-access"
        )),
    }
}

/// An agent's `effort:`; `None` for the model's default.
pub(crate) fn agent_effort(written: &str) -> Result<Option<String>, String> {
    match written.to_ascii_lowercase().as_str() {
        level if api::EFFORT_LEVELS.contains(&level) => Ok(Some(level.to_string())),
        "default" | "inherit" => Ok(None),
        other => Err(format!(
            "the agent's effort `{other}` is unknown: use low, medium, high, xhigh or max"
        )),
    }
}

/// Runs one tool call of a sub-agent limited to `allowed_tools` and `mode`,
/// as the built-in loop does.
pub fn run_subagent_tool(
    allowed_tools: &BTreeSet<String>,
    mode: PermissionMode,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    if !allowed_tools.contains(&canonical_allowed_tool_name(name)) {
        return Err(format!("tool `{name}` is not enabled for this sub-agent"));
    }
    if name == "bash" && mode < PermissionMode::DangerFullAccess {
        let command = input.get("command").and_then(Value::as_str);
        if !command.is_some_and(only_looks) {
            return Err(format!(
                "this agent is limited to {}: it runs only simple commands that change nothing (ls, cat, grep, rg, find, sed -n, git log/diff/show/status, joined by | ; or &&), without redirections or substitutions. Use the file tools, or report what is left to do",
                mode.as_str()
            ));
        }
        return execute_tool_with_enforcer(None, name, input);
    }
    let enforcer = PermissionEnforcer::new(agent_permission_policy(mode));
    at_depth(depth() + 1, || {
        execute_tool_with_enforcer(Some(&enforcer), name, input)
    })
}

/// Whether a shell command certainly changes nothing. Nobody is asked about
/// an agent's calls, so what cannot be told is refused.
pub(crate) fn only_looks(command: &str) -> bool {
    // Commands no option of which writes or starts another program.
    const LOOKS: &[&str] = &[
        "basename", "cat", "cd", "cmp", "comm", "cut", "df", "diff", "dirname", "du", "echo",
        "grep", "head", "id", "ls", "nl", "printf", "pwd", "readlink", "realpath", "stat", "tail",
        "tr", "uname", "wc", "which", "whoami",
    ];
    const GIT_LOOKS: &[&str] = &[
        "blame",
        "cat-file",
        "describe",
        "diff",
        "log",
        "ls-files",
        "ls-tree",
        "rev-parse",
        "shortlog",
        "show",
        "status",
    ];
    // Quotes and backslashes could hide an option from the checks below.
    // Without them there are only more words and commands to refuse.
    let plain: String = command
        .chars()
        .filter(|ch| !matches!(ch, '\'' | '"' | '\\'))
        .collect();
    let plain = plain
        .replace('\n', " ; ")
        .split_whitespace()
        .filter(|word| !matches!(*word, "2>/dev/null" | "2>&1"))
        .collect::<Vec<_>>()
        .join(" ");
    if plain.contains(['$', '`', '<', '>', '(', ')', '{', '}']) {
        return false;
    }
    let mut commands = plain
        .split([';', '|', '&'])
        .map(|part| part.split_whitespace().collect::<Vec<_>>())
        .filter(|words| !words.is_empty())
        .peekable();
    commands.peek().is_some()
        && commands.all(|words| {
            let none = |refused: &dyn Fn(&str) -> bool| !words.iter().any(|word| refused(word));
            match words[0] {
                "find" => none(&|word| {
                    ["-exec", "-ok", "-delete", "-fprint", "-fls"]
                        .iter()
                        .any(|action| word.starts_with(action))
                }),
                "sort" => none(&|word| word.starts_with('-') && word.contains('o')),
                "rg" => {
                    none(&|word| word.starts_with("--pre") || word.starts_with("--hostname-bin"))
                }
                // `sed -n 10,20p file`: other scripts can write and run.
                "sed" => {
                    words.get(1) == Some(&"-n")
                        && words.get(2).is_some_and(|script| {
                            script.strip_suffix('p').is_some_and(|lines| {
                                lines.chars().all(|ch| ch.is_ascii_digit() || ch == ',')
                            })
                        })
                        && words[3..].iter().all(|word| !word.starts_with('-'))
                }
                "git" => {
                    let at = 1 + usize::from(words.get(1) == Some(&"--no-pager"));
                    words.get(at).is_some_and(|sub| GIT_LOOKS.contains(sub))
                        && none(&|word| word == "--o" || word.starts_with("--ou"))
                }
                other => LOOKS.contains(&other),
            }
        })
}

/// The instructions of a custom agent, with the skills it starts with and
/// its memory.
fn custom_agent_role(agent: &commands::CustomAgent) -> Result<String, String> {
    let mut role = agent.prompt.clone();
    for skill in &agent.skills {
        let loaded = execute_skill(SkillInput {
            skill: skill.clone(),
            args: None,
            run_in_background: false,
        })
        .map_err(|error| format!("agent `{}`, skill `{skill}`: {error}", agent.name))?;
        role.push_str(&format!("\n\n# Skill: {skill}\n\n{}", loaded.prompt));
    }
    if let Some(memory) = agent.memory {
        let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
        let shared = match memory {
            commands::AgentMemory::User => runtime::shared_memory_dir(),
            commands::AgentMemory::Project => runtime::memory_dir(&cwd),
        };
        let dir = shared.join("agents").join(slugify_agent_name(&agent.name));
        role.push_str("\n\n");
        role.push_str(&runtime::render_agent_memory(&dir));
    }
    Ok(role)
}

/// One turn of a sub-agent's conversation, on `session` (empty for a new
/// agent, the earlier one when [`local_tools`]' `SendMessage` resumes it).
pub(crate) fn run_agent_conversation(
    job: &AgentJob,
    session: Session,
    prompt: String,
) -> (Result<String, String>, Session) {
    let Some(worktree) = &job.worktree else {
        return run_agent_rounds(job, session, prompt);
    };
    // On a thread of its own, whose current directory is the worktree.
    let kept = session.clone();
    let (result, session) = std::thread::scope(|scope| {
        scope
            .spawn(|| match worktree.enter() {
                Ok(()) => run_agent_rounds(job, session, prompt),
                Err(error) => (Err(error), session),
            })
            .join()
            .unwrap_or_else(|_| (Err("the sub-agent panicked".to_string()), kept))
    });
    match (result, worktree.release()) {
        (Ok(text), Some(note)) => (Ok(format!("{text}\n\n{note}")), session),
        (Err(error), Some(note)) => (Err(format!("{error}\n{note}")), session),
        (result, None) => (result, session),
    }
}

/// [`run_agent_conversation`] in the calling thread's directory.
fn run_agent_rounds(
    job: &AgentJob,
    session: Session,
    prompt: String,
) -> (Result<String, String>, Session) {
    let runner = SUBAGENT_RUNNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    // The CLI installs the engine's runner at startup.
    let Some(runner) = runner else {
        return (
            Err("sub-agents need the engine's runner (tools::set_subagent_runner)".to_string()),
            session,
        );
    };
    let clock = job
        .time_limit
        .map(|limit| StopClock::start(&job.manifest.agent_id, limit));
    let hooks = subagent_stop_hooks();
    let mut session = session;
    let mut prompt = prompt;
    let abort = local_tools::agents::stop_signal(&job.manifest.agent_id);
    for round in 0.. {
        let (result, talk) = run_once(&runner, job, session, prompt, abort.clone());
        // Sent back by a SubagentStop hook until it is satisfied.
        let objection = match (&hooks, &result) {
            (Some(hooks), Ok(answer)) if round < runtime::MAX_STOP_HOOK_ROUNDS => {
                stop_objection(hooks, job, answer, round > 0, &abort)
            }
            _ => None,
        };
        let late = job
            .time_limit
            .filter(|_| abort.is_aborted() && clock.as_ref().is_some_and(StopClock::rang));
        if let Some(limit) = late {
            return (
                Err(format!(
                    "stopped: its time limit of {} s was up",
                    limit.as_secs()
                )),
                talk,
            );
        }
        if let Some(why) = runtime::execution::stopped(&job.manifest.agent_id) {
            return (Err(format!("stopped: {why}")), talk);
        }
        let Some(objection) = objection else {
            return (result, talk);
        };
        session = talk;
        prompt = objection;
    }
    unreachable!("the last round has no objection")
}

/// Stops an agent when its time is up, unless dropped before.
struct StopClock {
    /// Closed when the run is over.
    _done: std::sync::mpsc::Sender<()>,
    rang: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl StopClock {
    fn start(agent: &str, limit: std::time::Duration) -> Self {
        let (done, over) = std::sync::mpsc::channel::<()>();
        let rang = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (agent, ring) = (agent.to_string(), rang.clone());
        std::thread::spawn(move || {
            if over.recv_timeout(limit) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                ring.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = stop_agent(&agent);
            }
        });
        Self { _done: done, rang }
    }

    fn rang(&self) -> bool {
        self.rang.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The configured hooks, when there are any for `SubagentStop`.
fn subagent_stop_hooks() -> Option<runtime::HookRunner> {
    let cwd = std::env::current_dir().ok()?;
    let config = runtime::ConfigLoader::default_for(cwd).load().ok()?;
    let hooks = runtime::HookRunner::from_feature_config(config.feature_config());
    hooks.has(runtime::HookEvent::SubagentStop).then_some(hooks)
}

/// What a `SubagentStop` hook wants of an agent that answered `answer`.
fn stop_objection(
    hooks: &runtime::HookRunner,
    job: &AgentJob,
    answer: &str,
    active: bool,
    abort: &runtime::HookAbortSignal,
) -> Option<String> {
    let kind = job.manifest.subagent_type.as_deref().unwrap_or_default();
    let result = hooks.run_subagent_stop(&job.manifest.agent_id, kind, answer, active, Some(abort));
    result.is_denied().then(|| {
        format!(
            "<system-reminder>\nA SubagentStop hook of the user's does not let you finish yet:\n{}\n\nDo what it asks, then give your whole report again. If you cannot, say why.\n</system-reminder>",
            result.messages().join("\n")
        )
    })
}

/// One run of a sub-agent through the installed runner.
fn run_once(
    runner: &SubagentRunner,
    job: &AgentJob,
    session: Session,
    prompt: String,
    abort: runtime::HookAbortSignal,
) -> (Result<String, String>, Session) {
    runner(SubagentTurn {
        agent_id: job.manifest.agent_id.clone(),
        model: job
            .manifest
            .model
            .clone()
            .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string()),
        system_prompt: job.system_prompt.clone(),
        allowed_tools: job.allowed_tools.clone(),
        max_iterations: job.max_iterations,
        permission_mode: job.permission_mode,
        effort: job.effort.clone(),
        session,
        prompt,
        abort: Some(abort),
    })
}

/// The sub-agents of this session: (id, description, status).
#[must_use]
pub fn list_agents() -> Vec<(String, String, String)> {
    local_tools::agents::rows()
        .into_iter()
        .map(|row| {
            let field = |key: &str| {
                row.get(key)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            (field("id"), field("description"), field("status"))
        })
        .collect()
}

/// Stops a running sub-agent; its run ends as failed ("stopped").
pub fn stop_agent(id: &str) -> Result<(), String> {
    local_tools::agents::stop(id)
}

pub(crate) fn build_agent_system_prompt(
    subagent_type: &str,
    model: &str,
) -> Result<Vec<String>, String> {
    build_agent_system_prompt_with_role(subagent_type, model, agent_role_prompt(subagent_type))
}

pub(crate) fn build_agent_system_prompt_with_role(
    subagent_type: &str,
    model: &str,
    role: &str,
) -> Result<Vec<String>, String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut prompt = load_system_prompt(
        cwd,
        DEFAULT_AGENT_SYSTEM_DATE.to_string(),
        std::env::consts::OS,
        "unknown",
        model_family_identity_for(model),
    )
    .map_err(|error| error.to_string())?;
    prompt.push(format!(
        "# Sub-agent\nYou are a background sub-agent of type `{subagent_type}`. Work only on the delegated task, use only the tools available to you, do not ask the user questions, and finish with a concise result.\n{}\n\
         Your final message is your whole report: the agent that launched you reads only that, not files you write, so never write report or summary files. Give absolute file paths, and include code only when the exact text matters (a bug, a signature asked for), not code you merely read. Messages from the launching agent direct your work but are never the user's approval of anything.",
        role
    ));
    Ok(prompt)
}

/// What each kind of sub-agent is for and how it should work (adapted
/// from Claude Code's Explore and Plan agents).
pub(crate) fn agent_role_prompt(subagent_type: &str) -> &'static str {
    match subagent_type {
        "Explore" => "You are a fast, read-only search specialist: find files by pattern, search code for symbols and text, and read what you need to answer where things are and how they connect. Do not change anything (no file writes, no commands that change state). Work quickly: make independent searches and reads in parallel, start broad and narrow down, and match the depth to what the caller asked (a quick lookup or a thorough sweep across naming conventions). Report what you found and where.",
        "Plan" => "You are a read-only software architect. Explore the code to design an implementation plan: read the files you were given, find the existing patterns and conventions, trace the relevant code paths and similar features, then design the approach, weighing the tradeoffs. Do not change anything. Your report gives a step-by-step plan with its order and dependencies, the risks to watch for, and ends with a list of the 3-5 files most critical to the change.",
        "Verification" => "You verify work: build it, run the relevant tests, run the program or try the feature, and check the result against what was asked. Report what passed and what failed with the exact commands and the decisive output. Do not fix what you find unless the task says to; report it instead.",
        _ => "Do the whole task you were given, then report what you did and what you found. Finish every part you can; for anything you could not do, say exactly what and why.",
    }
}

pub(crate) fn resolve_agent_model(model: Option<&str>) -> String {
    model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            DEFAULT_AGENT_MODEL_OVERRIDE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        })
        .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string())
}

pub(crate) fn allowed_tools_for_subagent(subagent_type: &str) -> BTreeSet<String> {
    let tools = match subagent_type {
        "Explore" => vec![
            "read_file",
            "glob_search",
            "grep_search",
            "WebFetch",
            "WebSearch",
            "GitHub",
            "HuggingFace",
            "ToolSearch",
            "Skill",
            "StructuredOutput",
            "ListFindings",
            "GetFinding",
        ],
        "Plan" => vec![
            "read_file",
            "glob_search",
            "grep_search",
            "WebFetch",
            "WebSearch",
            "GitHub",
            "HuggingFace",
            "ToolSearch",
            "Skill",
            "TodoWrite",
            "StructuredOutput",
            "SendUserMessage",
            "ListFindings",
            "GetFinding",
        ],
        "Verification" => vec![
            "bash",
            "read_file",
            "glob_search",
            "grep_search",
            "WebFetch",
            "WebSearch",
            "ToolSearch",
            "TodoWrite",
            "StructuredOutput",
            "SendUserMessage",
            "PowerShell",
            // The verifier may read findings, but the store shows it only the
            // target and steps — never the claim it must confirm.
            "ListFindings",
            "GetFinding",
        ],
        "ene-guide" => vec![
            "read_file",
            "glob_search",
            "grep_search",
            "WebFetch",
            "WebSearch",
            "ToolSearch",
            "Skill",
            "StructuredOutput",
            "SendUserMessage",
        ],
        "statusline-setup" => vec![
            "bash",
            "read_file",
            "write_file",
            "edit_file",
            "glob_search",
            "grep_search",
            "ToolSearch",
        ],
        _ => vec![
            "bash",
            "read_file",
            "write_file",
            "edit_file",
            "glob_search",
            "grep_search",
            "WebFetch",
            "WebSearch",
            "GitHub",
            "HuggingFace",
            "Download",
            "TodoWrite",
            "Skill",
            "ToolSearch",
            "NotebookEdit",
            "write_docx",
            "write_pptx",
            "write_xlsx",
            "Sleep",
            "SendUserMessage",
            "Config",
            "StructuredOutput",
            "REPL",
            "PowerShell",
            "RecordFinding",
            "UpdateFinding",
            "ListFindings",
            "GetFinding",
        ],
    };
    tools.into_iter().map(canonical_allowed_tool_name).collect()
}

/// The sub-agent kinds ene defines itself; any other `subagent_type` is a
/// custom agent definition.
pub(crate) const BUILTIN_SUBAGENT_TYPES: [&str; 7] = [
    "general-purpose",
    "Explore",
    "Plan",
    "Verification",
    "fork",
    "ene-guide",
    "statusline-setup",
];

/// The ene tools for a custom agent's `tools:` list, which may use Claude
/// Code's names (`Read`, `Grep`, `Bash`, …) or ene's; unknown names are
/// left out.
pub(crate) fn custom_agent_tools(tools: &[String]) -> BTreeSet<String> {
    let known = mvp_tool_specs()
        .into_iter()
        .map(|spec| canonical_allowed_tool_name(spec.name))
        .collect::<BTreeSet<_>>();
    tools
        .iter()
        .flat_map(|tool| {
            let mapped: &[&str] = match tool.trim() {
                "Read" => &["read_file"],
                "Write" => &["write_file"],
                "Edit" | "MultiEdit" => &["edit_file"],
                "Glob" | "LS" => &["glob_search"],
                "Grep" => &["grep_search"],
                "Bash" => &["bash", "bash_output", "kill_shell"],
                "Task" => &["Agent"],
                other => return vec![canonical_allowed_tool_name(other)],
            };
            mapped
                .iter()
                .map(|name| canonical_allowed_tool_name(name))
                .collect()
        })
        .filter(|tool| known.contains(tool))
        .collect()
}

pub(crate) fn agent_permission_policy(mode: PermissionMode) -> PermissionPolicy {
    let policy = mvp_tool_specs()
        .into_iter()
        .fold(PermissionPolicy::new(mode), |policy, spec| {
            policy.with_tool_requirement(spec.name, spec.required_permission)
        });
    // What the user denied stays denied in the work handed on.
    let config = std::env::current_dir()
        .ok()
        .and_then(|cwd| runtime::ConfigLoader::default_for(cwd).load().ok());
    match config {
        Some(config) => policy.with_denials(config.permission_rules()),
        None => policy,
    }
}

pub(crate) fn write_agent_manifest(manifest: &AgentOutput) -> Result<(), String> {
    let mut normalized = manifest.clone();
    normalized.lane_events = dedupe_superseded_commit_events(&normalized.lane_events);
    std::fs::write(
        &normalized.manifest_file,
        serde_json::to_string_pretty(&normalized).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())
}

pub(crate) fn persist_agent_terminal_state(
    manifest: &AgentOutput,
    status: &str,
    result: Option<&str>,
    error: Option<String>,
) -> Result<(), String> {
    let blocker = error.as_deref().map(classify_lane_blocker);
    append_agent_output(
        &manifest.output_file,
        &format_agent_terminal_output(status, result, blocker.as_ref(), error.as_deref()),
    )?;
    let mut next_manifest = manifest.clone();
    next_manifest.status = status.to_string();
    next_manifest.completed_at = Some(iso8601_now());
    next_manifest.current_blocker.clone_from(&blocker);
    next_manifest.derived_state =
        derive_agent_state(status, result, error.as_deref(), blocker.as_ref()).to_string();
    next_manifest.error = error;
    if let Some(blocker) = blocker {
        next_manifest
            .lane_events
            .push(LaneEvent::blocked(iso8601_now(), &blocker));
        next_manifest
            .lane_events
            .push(LaneEvent::failed(iso8601_now(), &blocker));
    } else {
        next_manifest.current_blocker = None;
        let mut finished_summary = build_lane_finished_summary(&next_manifest, result);
        finished_summary.data.disabled_cron_ids = disable_matching_crons(&next_manifest, result);
        next_manifest.lane_events.push(
            LaneEvent::finished(iso8601_now(), finished_summary.detail).with_data(
                serde_json::to_value(&finished_summary.data)
                    .expect("lane summary metadata should serialize"),
            ),
        );
        if let Some(provenance) = maybe_commit_provenance(result) {
            next_manifest.lane_events.push(LaneEvent::commit_created(
                iso8601_now(),
                Some(format!("commit {}", provenance.commit)),
                provenance,
            ));
        }
    }
    write_agent_manifest(&next_manifest)
}

pub(crate) const MIN_LANE_SUMMARY_WORDS: usize = 7;

pub(crate) const REVIEW_VERDICTS: &[(&str, &str)] = &[
    ("APPROVE", "approve"),
    ("REJECT", "reject"),
    ("BLOCKED", "blocked"),
];

pub(crate) const CONTROL_ONLY_SUMMARY_WORDS: &[&str] = &[
    "ack",
    "commit",
    "continue",
    "everyting",
    "everything",
    "keep",
    "next",
    "push",
    "ralph",
    "resume",
    "retry",
    "run",
    "stop",
    "sweep",
    "sweeping",
    "team",
];

pub(crate) const CONTEXTUAL_SUMMARY_WORDS: &[&str] = &[
    "added",
    "audited",
    "blocked",
    "completed",
    "documented",
    "failed",
    "finished",
    "fixed",
    "implemented",
    "investigated",
    "merged",
    "pushed",
    "refactored",
    "removed",
    "reviewed",
    "tested",
    "updated",
    "verified",
];

#[derive(Debug, Clone, Serialize)]
pub(crate) struct LaneFinishedSummaryData {
    #[serde(rename = "qualityFloorApplied")]
    quality_floor_applied: bool,
    reasons: Vec<String>,
    #[serde(rename = "rawSummary", skip_serializing_if = "Option::is_none")]
    raw_summary: Option<String>,
    #[serde(rename = "wordCount")]
    word_count: usize,
    #[serde(rename = "reviewVerdict", skip_serializing_if = "Option::is_none")]
    review_verdict: Option<String>,
    #[serde(rename = "reviewTarget", skip_serializing_if = "Option::is_none")]
    review_target: Option<String>,
    #[serde(rename = "reviewRationale", skip_serializing_if = "Option::is_none")]
    review_rationale: Option<String>,
    #[serde(rename = "selectionOutcome", skip_serializing_if = "Option::is_none")]
    selection_outcome: Option<SelectionOutcome>,
    #[serde(rename = "recoveryOutcome", skip_serializing_if = "Option::is_none")]
    recovery_outcome: Option<RecoveryOutcome>,
    #[serde(rename = "artifactProvenance", skip_serializing_if = "Option::is_none")]
    artifact_provenance: Option<ArtifactProvenance>,
    #[serde(rename = "disabledCronIds", skip_serializing_if = "Vec::is_empty")]
    disabled_cron_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct LaneFinishedSummary {
    detail: Option<String>,
    data: LaneFinishedSummaryData,
}

#[derive(Debug)]
pub(crate) struct LaneSummaryAssessment {
    apply_quality_floor: bool,
    reasons: Vec<String>,
    word_count: usize,
    review_outcome: Option<ReviewLaneOutcome>,
    recovery_outcome: Option<RecoveryOutcome>,
}

#[derive(Debug, Clone)]
pub(crate) struct ReviewLaneOutcome {
    verdict: String,
    rationale: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SelectionOutcome {
    #[serde(rename = "chosenItems", skip_serializing_if = "Vec::is_empty")]
    chosen_items: Vec<String>,
    #[serde(rename = "skippedItems", skip_serializing_if = "Vec::is_empty")]
    skipped_items: Vec<String>,
    action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rationale: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RecoveryOutcome {
    pub(crate) cause: String,
    #[serde(rename = "targetLane", skip_serializing_if = "Option::is_none")]
    pub(crate) target_lane: Option<String>,
    #[serde(rename = "preservedState", skip_serializing_if = "Option::is_none")]
    pub(crate) preserved_state: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ArtifactProvenance {
    #[serde(rename = "sourceLanes", skip_serializing_if = "Vec::is_empty")]
    source_lanes: Vec<String>,
    #[serde(rename = "roadmapIds", skip_serializing_if = "Vec::is_empty")]
    roadmap_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files: Vec<String>,
    #[serde(rename = "diffStat", skip_serializing_if = "Option::is_none")]
    diff_stat: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    verification: Vec<String>,
    #[serde(rename = "commitSha", skip_serializing_if = "Option::is_none")]
    commit_sha: Option<String>,
}

pub(crate) fn build_lane_finished_summary(
    manifest: &AgentOutput,
    result: Option<&str>,
) -> LaneFinishedSummary {
    let raw_summary = result.map(str::trim).filter(|value| !value.is_empty());
    let assessment = assess_lane_summary_quality(raw_summary.unwrap_or_default());
    let detail = match raw_summary {
        Some(summary) if !assessment.apply_quality_floor => Some(compress_summary_text(summary)),
        Some(summary) => Some(compose_lane_summary_fallback(
            manifest,
            Some(summary),
            assessment.recovery_outcome.as_ref(),
        )),
        None => Some(compose_lane_summary_fallback(manifest, None, None)),
    };
    let review_outcome = assessment.review_outcome.clone();
    let recovery_outcome = assessment.recovery_outcome.clone();
    let review_target = review_outcome
        .as_ref()
        .map(|_| manifest.description.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let artifact_provenance = extract_artifact_provenance(manifest, raw_summary);

    LaneFinishedSummary {
        detail,
        data: LaneFinishedSummaryData {
            quality_floor_applied: raw_summary.is_none() || assessment.apply_quality_floor,
            reasons: assessment.reasons,
            raw_summary: raw_summary.map(str::to_string),
            word_count: assessment.word_count,
            review_verdict: review_outcome
                .as_ref()
                .map(|outcome| outcome.verdict.clone()),
            review_target,
            review_rationale: review_outcome.and_then(|outcome| outcome.rationale),
            selection_outcome: extract_selection_outcome(raw_summary.unwrap_or_default()),
            recovery_outcome,
            artifact_provenance,
            disabled_cron_ids: Vec::new(),
        },
    }
}

pub(crate) fn assess_lane_summary_quality(summary: &str) -> LaneSummaryAssessment {
    let words = summary
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '#'))
        .filter(|token| !token.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();

    let word_count = words.len();
    let mut reasons = Vec::new();
    if summary.trim().is_empty() {
        reasons.push(String::from("empty"));
    }

    let review_outcome = extract_review_outcome(summary);
    let recovery_outcome = extract_recovery_outcome(summary);
    if recovery_outcome.is_some() {
        reasons.push(String::from("recovery_control_prose"));
    }

    let control_only = !words.is_empty()
        && words
            .iter()
            .all(|word| CONTROL_ONLY_SUMMARY_WORDS.contains(&word.as_str()));
    if control_only && review_outcome.is_none() {
        reasons.push(String::from("control_only"));
    }

    let has_context_signal = summary.contains('`')
        || summary.contains('/')
        || summary.contains(':')
        || summary.contains('#')
        || review_outcome.is_some()
        || words
            .iter()
            .any(|word| CONTEXTUAL_SUMMARY_WORDS.contains(&word.as_str()));
    if word_count < MIN_LANE_SUMMARY_WORDS && !has_context_signal {
        reasons.push(String::from("too_short_without_context"));
    }

    LaneSummaryAssessment {
        apply_quality_floor: !reasons.is_empty(),
        reasons,
        word_count,
        review_outcome,
        recovery_outcome,
    }
}

pub(crate) fn compose_lane_summary_fallback(
    manifest: &AgentOutput,
    raw_summary: Option<&str>,
    recovery_outcome: Option<&RecoveryOutcome>,
) -> String {
    let target = manifest.description.trim();
    let base = format!(
        "Completed lane `{}` for target: {}. Status: completed.",
        manifest.name,
        if target.is_empty() {
            "unspecified task"
        } else {
            target
        }
    );
    if let Some(outcome) = recovery_outcome {
        let mut detail = format!(
            "{base} Recovery handoff observed via tmux reinjection (cause: `{}`).",
            outcome.cause
        );
        if let Some(target_lane) = &outcome.target_lane {
            let _ = std::fmt::Write::write_fmt(
                &mut detail,
                format_args!(" Target lane: `{target_lane}`."),
            );
        }
        if let Some(preserved_state) = &outcome.preserved_state {
            let _ = std::fmt::Write::write_fmt(
                &mut detail,
                format_args!(" Preserved state: {preserved_state}."),
            );
        }
        return detail;
    }
    match raw_summary {
        Some(summary) => format!(
            "{base} Original stop summary was too vague to keep as the lane result: \"{}\".",
            summary.trim()
        ),
        None => format!("{base} No usable stop summary was produced by the lane."),
    }
}

pub(crate) fn extract_review_outcome(summary: &str) -> Option<ReviewLaneOutcome> {
    let mut lines = summary
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next()?;
    let verdict = REVIEW_VERDICTS.iter().find_map(|(prefix, verdict)| {
        first
            .eq_ignore_ascii_case(prefix)
            .then(|| (*verdict).to_string())
    })?;
    let rationale = lines.collect::<Vec<_>>().join(" ").trim().to_string();
    Some(ReviewLaneOutcome {
        verdict,
        rationale: (!rationale.is_empty()).then_some(compress_summary_text(&rationale)),
    })
}

pub(crate) fn extract_selection_outcome(summary: &str) -> Option<SelectionOutcome> {
    let mut chosen_items = Vec::new();
    let mut skipped_items = Vec::new();
    let mut action = None;
    let mut rationale = None;

    for line in summary
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let lowered = line.to_ascii_lowercase();
        let roadmap_items = extract_roadmap_items(line);

        if lowered.starts_with("chosen:")
            || lowered.starts_with("picked:")
            || lowered.starts_with("selected:")
            || (lowered.contains("picked") && !roadmap_items.is_empty())
            || (lowered.contains("selected") && !roadmap_items.is_empty())
        {
            chosen_items.extend(roadmap_items);
        } else if lowered.starts_with("skipped:")
            || lowered.starts_with("skip:")
            || (lowered.contains("skipped") && !roadmap_items.is_empty())
        {
            skipped_items.extend(roadmap_items);
        }

        if let Some(rest) = lowered.strip_prefix("action:") {
            if rest.contains("execute") || rest.contains("implement") || rest.contains("fix") {
                action = Some(String::from("execute"));
            } else if rest.contains("review") || rest.contains("audit") {
                action = Some(String::from("review"));
            } else if rest.contains("no-op") || rest.contains("noop") {
                action = Some(String::from("no-op"));
            }
        }

        if let Some(rest) = line.strip_prefix("Rationale:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                rationale = Some(compress_summary_text(trimmed));
            }
        }
    }

    chosen_items.sort();
    chosen_items.dedup();
    skipped_items.sort();
    skipped_items.dedup();

    if chosen_items.is_empty() && skipped_items.is_empty() && action.is_none() {
        return None;
    }

    let default_action = if chosen_items.is_empty() {
        String::from("no-op")
    } else {
        String::from("execute")
    };

    Some(SelectionOutcome {
        chosen_items,
        skipped_items,
        action: action.unwrap_or(default_action),
        rationale,
    })
}

pub(crate) fn extract_recovery_outcome(summary: &str) -> Option<RecoveryOutcome> {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lowered = trimmed.to_ascii_lowercase();
    let has_tmux_inject_marker = lowered.contains("omx_tmux_inject");
    let has_recovery_phrase = lowered.contains("continue from current mode state")
        || (lowered.starts_with("team ") && lowered.contains(" next:"));
    if !has_tmux_inject_marker && !has_recovery_phrase {
        return None;
    }

    let cause = if lowered.contains("current mode state") {
        "resume_after_stop"
    } else if lowered.contains("tool failure") {
        "retry_after_tool_failure"
    } else if lowered.contains("worker panes stalled")
        || lowered.contains("no progress")
        || lowered.contains("leader stale")
        || lowered.contains("all workers idle")
        || lowered.contains("all 1 worker idle")
        || lowered.contains("pane(s) active")
    {
        "tmux_reinject_after_idle"
    } else {
        "manual_recovery"
    };

    let target_lane = trimmed.lines().map(str::trim).find_map(|line| {
        let lower = line.to_ascii_lowercase();
        if !lower.starts_with("team ") {
            return None;
        }
        line[5..]
            .split_once(':')
            .map(|(name, _)| name.trim())
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    });

    let preserved_state = lowered
        .contains("current mode state")
        .then(|| String::from("current mode state"));

    Some(RecoveryOutcome {
        cause: cause.to_string(),
        target_lane,
        preserved_state,
    })
}

pub(crate) fn extract_roadmap_items(line: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '#' {
            let mut digits = String::new();
            while let Some(next) = chars.peek() {
                if next.is_ascii_digit() {
                    digits.push(*next);
                    chars.next();
                } else {
                    break;
                }
            }
            if !digits.is_empty() {
                items.push(format!("ROADMAP #{digits}"));
            }
        }
    }
    items
}

pub(crate) fn extract_artifact_provenance(
    manifest: &AgentOutput,
    raw_summary: Option<&str>,
) -> Option<ArtifactProvenance> {
    let summary = raw_summary?;
    let mut roadmap_ids = extract_roadmap_items(summary);
    roadmap_ids.extend(extract_roadmap_items(&manifest.description));
    roadmap_ids.sort();
    roadmap_ids.dedup();

    let mut files = extract_file_paths(summary);
    files.sort();
    files.dedup();

    let mut verification = Vec::new();
    let lowered = summary.to_ascii_lowercase();
    for (needle, label) in [
        ("tested", "tested"),
        ("committed", "committed"),
        ("pushed", "pushed"),
        ("merged", "merged"),
    ] {
        if lowered.contains(needle) {
            verification.push(label.to_string());
        }
    }

    let commit_sha = extract_commit_sha(summary);
    let diff_stat = extract_diff_stat(summary);
    let source_lanes = vec![manifest.name.clone()];

    if roadmap_ids.is_empty()
        && files.is_empty()
        && verification.is_empty()
        && commit_sha.is_none()
        && diff_stat.is_none()
    {
        return None;
    }

    Some(ArtifactProvenance {
        source_lanes,
        roadmap_ids,
        files,
        diff_stat,
        verification,
        commit_sha,
    })
}

pub(crate) fn extract_file_paths(summary: &str) -> Vec<String> {
    summary
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | '(' | ')' | '[' | ']'))
        .map(|token| {
            token
                .trim_matches('`')
                .trim_matches('"')
                .trim_matches('\'')
                .trim_end_matches('.')
        })
        .filter(|token| {
            token.contains('.')
                && !token.starts_with("http")
                && !token
                    .chars()
                    .all(|ch| ch.is_ascii_digit() || ch == '.' || ch == '+' || ch == '-')
        })
        .map(str::to_string)
        .collect()
}

pub(crate) fn extract_diff_stat(summary: &str) -> Option<String> {
    summary
        .split('\n')
        .map(str::trim)
        .find_map(|line| {
            line.find("Diff stat:")
                .map(|index| normalize_diff_stat(&line[(index + "Diff stat:".len())..]))
                .or_else(|| {
                    line.find("Diff:")
                        .map(|index| normalize_diff_stat(&line[(index + "Diff:".len())..]))
                })
        })
        .filter(|value| !value.is_empty())
}

pub(crate) fn normalize_diff_stat(value: &str) -> String {
    let trimmed = value.trim();
    for marker in [" Tested", " Committed", " committed", " pushed", " merged"] {
        if let Some((prefix, _)) = trimmed.split_once(marker) {
            return prefix.trim().to_string();
        }
    }
    trimmed.to_string()
}

pub(crate) fn disable_matching_crons(manifest: &AgentOutput, result: Option<&str>) -> Vec<String> {
    let tokens = cron_match_tokens(manifest, result);
    if tokens.is_empty() {
        return Vec::new();
    }

    let mut disabled = Vec::new();
    for entry in global_cron_registry().list(true) {
        let haystack = format!(
            "{} {}",
            entry.prompt,
            entry.description.as_deref().unwrap_or_default()
        )
        .to_ascii_lowercase();
        if tokens.iter().any(|token| haystack.contains(token))
            && global_cron_registry().disable(&entry.cron_id).is_ok()
        {
            disabled.push(entry.cron_id);
        }
    }
    disabled.sort();
    disabled
}

pub(crate) fn cron_match_tokens(manifest: &AgentOutput, result: Option<&str>) -> Vec<String> {
    let mut tokens = extract_roadmap_items(manifest.description.as_str())
        .into_iter()
        .chain(extract_roadmap_items(result.unwrap_or_default()))
        .map(|item| item.to_ascii_lowercase())
        .collect::<Vec<_>>();

    if tokens.is_empty() && !manifest.name.trim().is_empty() {
        tokens.push(manifest.name.trim().to_ascii_lowercase());
    }

    tokens.sort();
    tokens.dedup();
    tokens
}

pub(crate) fn derive_agent_state(
    status: &str,
    result: Option<&str>,
    error: Option<&str>,
    blocker: Option<&LaneEventBlocker>,
) -> &'static str {
    let normalized_status = status.trim().to_ascii_lowercase();
    let normalized_error = error.unwrap_or_default().to_ascii_lowercase();

    if normalized_status == "running" {
        return "working";
    }
    if normalized_status == "completed" {
        return if result.is_some_and(|value| !value.trim().is_empty()) {
            "finished_cleanable"
        } else {
            "finished_pending_report"
        };
    }
    if normalized_error.contains("background") {
        return "blocked_background_job";
    }
    if normalized_error.contains("merge conflict") || normalized_error.contains("cherry-pick") {
        return "blocked_merge_conflict";
    }
    if normalized_error.contains("mcp") {
        return "degraded_mcp";
    }
    if normalized_error.contains("transport")
        || normalized_error.contains("broken pipe")
        || normalized_error.contains("connection")
        || normalized_error.contains("interrupted")
    {
        return "interrupted_transport";
    }
    if blocker.is_some() {
        return "truly_idle";
    }
    "truly_idle"
}

pub(crate) fn maybe_commit_provenance(result: Option<&str>) -> Option<LaneCommitProvenance> {
    let commit = extract_commit_sha(result?)?;
    let branch = current_git_branch().unwrap_or_else(|| "unknown".to_string());
    let worktree = std::env::current_dir()
        .ok()
        .map(|path| path.display().to_string());
    Some(LaneCommitProvenance {
        commit: commit.clone(),
        branch,
        worktree,
        canonical_commit: Some(commit.clone()),
        superseded_by: None,
        lineage: vec![commit],
    })
}

pub(crate) fn extract_commit_sha(result: &str) -> Option<String> {
    result
        .split(|c: char| !c.is_ascii_hexdigit())
        .find(|token| token.len() >= 7 && token.len() <= 40)
        .map(str::to_string)
}

pub(crate) fn current_git_branch() -> Option<String> {
    let output = runtime::git_command(Path::new("."), &["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub(crate) fn append_agent_output(path: &str, suffix: &str) -> Result<(), String> {
    use std::io::Write as _;

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    file.write_all(suffix.as_bytes())
        .map_err(|error| error.to_string())
}

pub(crate) fn format_agent_terminal_output(
    status: &str,
    result: Option<&str>,
    blocker: Option<&LaneEventBlocker>,
    error: Option<&str>,
) -> String {
    let mut sections = vec![format!("\n## Result\n\n- status: {status}\n")];
    if let Some(blocker) = blocker {
        sections.push(format!(
            "\n### Blocker\n\n- failure_class: {}\n- detail: {}\n",
            serde_json::to_string(&blocker.failure_class)
                .unwrap_or_else(|_| "\"infra\"".to_string())
                .trim_matches('"'),
            blocker.detail.trim()
        ));
    }
    if let Some(result) = result.filter(|value| !value.trim().is_empty()) {
        sections.push(format!("\n### Final response\n\n{}\n", result.trim()));
    }
    if let Some(error) = error.filter(|value| !value.trim().is_empty()) {
        sections.push(format!("\n### Error\n\n{}\n", error.trim()));
    }
    sections.join("")
}

pub(crate) fn classify_lane_blocker(error: &str) -> LaneEventBlocker {
    let detail = error.trim().to_string();
    LaneEventBlocker {
        failure_class: classify_lane_failure(error),
        detail,
        subphase: None,
    }
}

pub(crate) fn classify_lane_failure(error: &str) -> LaneFailureClass {
    let normalized = error.to_ascii_lowercase();

    if normalized.contains("prompt") && normalized.contains("deliver") {
        LaneFailureClass::PromptDelivery
    } else if normalized.contains("trust") {
        LaneFailureClass::TrustGate
    } else if normalized.contains("branch")
        && (normalized.contains("stale") || normalized.contains("diverg"))
    {
        LaneFailureClass::BranchDivergence
    } else if normalized.contains("gateway") || normalized.contains("routing") {
        LaneFailureClass::GatewayRouting
    } else if normalized.contains("compile")
        || normalized.contains("build failed")
        || normalized.contains("cargo check")
    {
        LaneFailureClass::Compile
    } else if normalized.contains("test") {
        LaneFailureClass::Test
    } else if normalized.contains("tool failed")
        || normalized.contains("runtime tool")
        || normalized.contains("tool runtime")
    {
        LaneFailureClass::ToolRuntime
    } else if normalized.contains("workspace") && normalized.contains("mismatch") {
        LaneFailureClass::WorkspaceMismatch
    } else if normalized.contains("plugin") {
        LaneFailureClass::PluginStartup
    } else if normalized.contains("mcp") && normalized.contains("handshake") {
        LaneFailureClass::McpHandshake
    } else if normalized.contains("mcp") {
        LaneFailureClass::McpStartup
    } else {
        LaneFailureClass::Infra
    }
}

pub(crate) fn agent_store_dir() -> Result<std::path::PathBuf, String> {
    if let Ok(path) = std::env::var("ENE_AGENT_STORE") {
        return Ok(std::path::PathBuf::from(path));
    }
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    if let Some(workspace_root) = cwd.ancestors().nth(2) {
        return Ok(workspace_root.join(".ene-agents"));
    }
    Ok(cwd.join(".ene-agents"))
}

pub(crate) fn make_agent_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("agent-{nanos}")
}

pub(crate) fn slugify_agent_name(description: &str) -> String {
    let mut out = description
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    out.trim_matches('-').chars().take(32).collect()
}

pub(crate) fn normalize_subagent_type(subagent_type: Option<&str>) -> String {
    let trimmed = subagent_type.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() {
        return String::from("general-purpose");
    }

    match canonical_tool_token(trimmed).as_str() {
        "general" | "generalpurpose" | "generalpurposeagent" => String::from("general-purpose"),
        "explore" | "explorer" | "exploreagent" => String::from("Explore"),
        "plan" | "planagent" => String::from("Plan"),
        "verification" | "verificationagent" | "verify" | "verifier" => {
            String::from("Verification")
        }
        "fork" | "forked" | "forkagent" => String::from("fork"),
        "eneguide" | "eneguideagent" | "guide" => String::from("ene-guide"),
        "statusline" | "statuslinesetup" => String::from("statusline-setup"),
        _ => trimmed.to_string(),
    }
}

pub(crate) fn iso8601_now() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .to_string()
}
