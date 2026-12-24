//! Background tasks, workers, teams and cron entries.

#[allow(clippy::wildcard_imports)]
use super::*;

#[derive(Debug, Deserialize)]
pub(crate) struct TaskCreateInput {
    pub(crate) prompt: String,
    #[serde(default)]
    pub(crate) description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TaskIdInput {
    pub(crate) task_id: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TaskUpdateInput {
    pub(crate) task_id: String,
    pub(crate) message: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WorkerCreateInput {
    pub(crate) cwd: String,
    #[serde(default)]
    pub(crate) trusted_roots: Vec<String>,
    #[serde(default = "default_auto_recover_prompt_misdelivery")]
    pub(crate) auto_recover_prompt_misdelivery: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WorkerIdInput {
    pub(crate) worker_id: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WorkerObserveCompletionInput {
    pub(crate) worker_id: String,
    pub(crate) finish_reason: String,
    pub(crate) tokens_output: u64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WorkerObserveInput {
    pub(crate) worker_id: String,
    pub(crate) screen_text: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WorkerSendPromptInput {
    pub(crate) worker_id: String,
    #[serde(default)]
    pub(crate) prompt: Option<String>,
    #[serde(default)]
    pub(crate) task_receipt: Option<WorkerTaskReceipt>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TeamCreateInput {
    pub(crate) name: String,
    pub(crate) tasks: Vec<Value>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TeamDeleteInput {
    pub(crate) team_id: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CronCreateInput {
    /// Claude Code calls it `cron`; ene's older name was `schedule`.
    #[serde(alias = "cron")]
    pub(crate) schedule: String,
    pub(crate) prompt: String,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default = "default_true")]
    pub(crate) recurring: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CronDeleteInput {
    #[serde(alias = "id")]
    pub(crate) cron_id: String,
}

pub(crate) fn global_team_registry() -> &'static TeamRegistry {
    use std::sync::OnceLock;
    static REGISTRY: OnceLock<TeamRegistry> = OnceLock::new();
    REGISTRY.get_or_init(TeamRegistry::new)
}

pub(crate) fn global_cron_registry() -> &'static CronRegistry {
    use std::sync::OnceLock;
    static REGISTRY: OnceLock<CronRegistry> = OnceLock::new();
    REGISTRY.get_or_init(CronRegistry::new)
}

pub(crate) fn global_task_registry() -> &'static TaskRegistry {
    use std::sync::OnceLock;
    static REGISTRY: OnceLock<TaskRegistry> = OnceLock::new();
    REGISTRY.get_or_init(TaskRegistry::new)
}

pub(crate) fn global_worker_registry() -> &'static WorkerRegistry {
    use std::sync::OnceLock;
    static REGISTRY: OnceLock<WorkerRegistry> = OnceLock::new();
    REGISTRY.get_or_init(WorkerRegistry::new)
}

pub(crate) const fn default_auto_recover_prompt_misdelivery() -> bool {
    true
}

pub(crate) fn default_true() -> bool {
    true
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_task_create(input: TaskCreateInput) -> Result<String, String> {
    let registry = global_task_registry();
    let task = registry.create(&input.prompt, input.description.as_deref());
    to_pretty_json(json!({
        "task_id": task.task_id,
        "status": task.status,
        "prompt": task.prompt,
        "description": task.description,
        "task_packet": task.task_packet,
        "created_at": task.created_at
    }))
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_task_packet(input: TaskPacket) -> Result<String, String> {
    let registry = global_task_registry();
    let task = registry
        .create_from_packet(input)
        .map_err(|error| error.to_string())?;

    to_pretty_json(json!({
        "task_id": task.task_id,
        "status": task.status,
        "prompt": task.prompt,
        "description": task.description,
        "task_packet": task.task_packet,
        "created_at": task.created_at
    }))
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_task_get(input: TaskIdInput) -> Result<String, String> {
    let registry = global_task_registry();
    match registry.get(&input.task_id) {
        Some(task) => to_pretty_json(json!({
            "task_id": task.task_id,
            "status": task.status,
            "prompt": task.prompt,
            "description": task.description,
            "task_packet": task.task_packet,
            "created_at": task.created_at,
            "updated_at": task.updated_at,
            "messages": task.messages,
            "team_id": task.team_id
        })),
        None => Err(format!("task not found: {}", input.task_id)),
    }
}

pub(crate) fn run_task_list(_input: Value) -> Result<String, String> {
    let registry = global_task_registry();
    let tasks: Vec<_> = registry
        .list(None)
        .into_iter()
        .map(|t| {
            json!({
                "task_id": t.task_id,
                "status": t.status,
                "prompt": t.prompt,
                "description": t.description,
                "task_packet": t.task_packet,
                "created_at": t.created_at,
                "updated_at": t.updated_at,
                "team_id": t.team_id
            })
        })
        .collect();
    // Background shells, monitors and sub-agents are tasks too: TaskStop,
    // TaskOutput and SendMessage take their ids.
    let background: Vec<_> = runtime::global_background_jobs()
        .list()
        .into_iter()
        .map(|job| {
            json!({
                "task_id": job.id,
                "status": job.state.to_string(),
                "command": job.command,
                "elapsed_secs": job.elapsed_secs,
            })
        })
        .collect();
    let agents = local_tools::agents::rows();
    let workflows: Vec<_> = crate::workflow::runs()
        .into_iter()
        .filter(|run| run.status == "running")
        .map(|run| {
            json!({
                "task_id": run.id,
                "status": run.status,
                "description": run.description,
                "phase": run.phase,
                "agents": run.agents.len(),
                "elapsed_secs": run.seconds(),
            })
        })
        .collect();
    to_pretty_json(json!({
        "count": tasks.len() + background.len(),
        "tasks": tasks,
        "background": background,
        "agents": agents,
        "workflows": workflows,
    }))
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_task_stop(input: TaskIdInput) -> Result<String, String> {
    // Background shells and monitors are tasks too (Claude Code's TaskStop
    // stops whatever background work has the id).
    if let Ok(read) = runtime::global_background_jobs().kill(&input.task_id) {
        return to_pretty_json(json!({
            "task_id": read.id,
            "status": read.state.to_string(),
            "message": "Background task stopped",
            "output": read.output,
        }));
    }
    if input.task_id.starts_with("wf-") {
        crate::workflow::stop(&input.task_id)?;
        return to_pretty_json(json!({
            "task_id": input.task_id,
            "status": "stopped",
            "message": "Workflow and its agents stopped",
        }));
    }
    let registry = global_task_registry();
    match registry.stop(&input.task_id) {
        Ok(task) => to_pretty_json(json!({
            "task_id": task.task_id,
            "status": task.status,
            "message": "Task stopped"
        })),
        Err(e) => Err(e),
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_task_update(input: TaskUpdateInput) -> Result<String, String> {
    let registry = global_task_registry();
    match registry.update(&input.task_id, &input.message) {
        Ok(task) => to_pretty_json(json!({
            "task_id": task.task_id,
            "status": task.status,
            "message_count": task.messages.len(),
            "last_message": input.message
        })),
        Err(e) => Err(e),
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_task_output(input: TaskIdInput) -> Result<String, String> {
    if let Ok(read) = runtime::global_background_jobs().read_new(&input.task_id, Duration::ZERO) {
        return to_pretty_json(json!({
            "task_id": read.id,
            "status": read.state.to_string(),
            "output": read.output,
            "has_output": !read.output.is_empty()
        }));
    }
    let registry = global_task_registry();
    match registry.output(&input.task_id) {
        Ok(output) => to_pretty_json(json!({
            "task_id": input.task_id,
            "output": output,
            "has_output": !output.is_empty()
        })),
        Err(e) => Err(e),
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_worker_create(input: WorkerCreateInput) -> Result<String, String> {
    // Merge config-level trusted_roots with per-call overrides.
    // Config provides the default allowlist; per-call roots add on top.
    let merged_roots: Vec<String> = ConfigLoader::default_for(&input.cwd)
        .load()
        .ok()
        .map_or_else(
            || input.trusted_roots.clone(),
            |config| config.trusted_roots_with_overrides(&input.trusted_roots),
        );
    let worker = global_worker_registry().create(
        &input.cwd,
        &merged_roots,
        input.auto_recover_prompt_misdelivery,
    );
    to_pretty_json(worker)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_worker_get(input: WorkerIdInput) -> Result<String, String> {
    global_worker_registry().get(&input.worker_id).map_or_else(
        || Err(format!("worker not found: {}", input.worker_id)),
        to_pretty_json,
    )
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_worker_observe(input: WorkerObserveInput) -> Result<String, String> {
    let worker = global_worker_registry().observe(&input.worker_id, &input.screen_text)?;
    to_pretty_json(worker)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_worker_resolve_trust(input: WorkerIdInput) -> Result<String, String> {
    let worker = global_worker_registry().resolve_trust(&input.worker_id)?;
    to_pretty_json(worker)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_worker_await_ready(input: WorkerIdInput) -> Result<String, String> {
    let snapshot: WorkerReadySnapshot = global_worker_registry().await_ready(&input.worker_id)?;
    to_pretty_json(snapshot)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_worker_send_prompt(input: WorkerSendPromptInput) -> Result<String, String> {
    let worker = global_worker_registry().send_prompt(
        &input.worker_id,
        input.prompt.as_deref(),
        input.task_receipt,
    )?;
    to_pretty_json(worker)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_worker_restart(input: WorkerIdInput) -> Result<String, String> {
    let worker = global_worker_registry().restart(&input.worker_id)?;
    to_pretty_json(worker)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_worker_terminate(input: WorkerIdInput) -> Result<String, String> {
    let worker = global_worker_registry().terminate(&input.worker_id)?;
    to_pretty_json(worker)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_worker_observe_completion(
    input: WorkerObserveCompletionInput,
) -> Result<String, String> {
    let worker = global_worker_registry().observe_completion(
        &input.worker_id,
        &input.finish_reason,
        input.tokens_output,
    )?;
    to_pretty_json(worker)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_team_create(input: TeamCreateInput) -> Result<String, String> {
    let task_ids: Vec<String> = input
        .tasks
        .iter()
        .filter_map(|t| t.get("task_id").and_then(|v| v.as_str()).map(str::to_owned))
        .collect();
    let team = global_team_registry().create(&input.name, task_ids);
    // Register team assignment on each task
    for task_id in &team.task_ids {
        let _ = global_task_registry().assign_team(task_id, &team.team_id);
    }
    to_pretty_json(json!({
        "team_id": team.team_id,
        "name": team.name,
        "task_count": team.task_ids.len(),
        "task_ids": team.task_ids,
        "status": team.status,
        "created_at": team.created_at
    }))
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_team_delete(input: TeamDeleteInput) -> Result<String, String> {
    match global_team_registry().delete(&input.team_id) {
        Ok(team) => to_pretty_json(json!({
            "team_id": team.team_id,
            "name": team.name,
            "status": team.status,
            "message": "Team deleted"
        })),
        Err(e) => Err(e),
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_cron_create(input: CronCreateInput) -> Result<String, String> {
    let task = runtime::scheduler::global_scheduler().add_cron(
        &input.schedule,
        &input.prompt,
        input.recurring,
    )?;
    to_pretty_json(json!({
        "cron_id": task.id,
        "schedule": task.expression,
        "prompt": task.prompt,
        "description": input.description,
        "recurring": task.recurring,
        "next_run": task.next_run.to_rfc3339(),
        "message": "Scheduled. It runs when the session is idle at that time (local time), and stays scheduled after this session closes: the next session in this folder takes it over.",
    }))
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_cron_delete(input: CronDeleteInput) -> Result<String, String> {
    let task = runtime::scheduler::global_scheduler().delete(&input.cron_id)?;
    to_pretty_json(json!({
        "cron_id": task.id,
        "schedule": task.expression,
        "status": "deleted",
        "message": "Scheduled task removed"
    }))
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_cron_list(_input: Value) -> Result<String, String> {
    let entries: Vec<_> = runtime::scheduler::global_scheduler()
        .list()
        .into_iter()
        .map(|task| {
            json!({
                "cron_id": task.id,
                "schedule": task.expression,
                "prompt": task.prompt,
                "recurring": task.recurring,
                "run_count": task.runs,
                "next_run": task.next_run.to_rfc3339(),
            })
        })
        .collect();
    to_pretty_json(json!({
        "crons": entries,
        "count": entries.len()
    }))
}
