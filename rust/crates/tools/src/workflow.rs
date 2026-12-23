//! `Workflow`: a Python script that runs sub-agents in the background, in
//! phases and in parallel, while the conversation goes on.
//!
//! The script runs as an `ExecuteCode` script does (same sandbox, same
//! read-only tools). Each agent's result is written to a journal in the
//! run's folder, `~/.ene/workflow-runs/<id>/`. Resuming runs the script
//! again from the top: `agent()` calls that finished before answer from the
//! journal at once, so only the rest runs.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use runtime::{HookAbortSignal, PermissionMode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::code_exec::{self, Script};
use super::{AgentInput, ToolSpec};

/// Agents of one workflow that run at the same time; the rest wait.
const MAX_PARALLEL: usize = 6;
/// Agents one workflow may start, so a loop cannot run on for ever.
const MAX_AGENTS: usize = 500;
const MAX_CALLS: usize = 5_000;
const MAX_SECS: u64 = 24 * 60 * 60;
const LOG_LINES: usize = 200;

pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "Workflow",
        description: "Run a Python 3 script that orchestrates many sub-agents in the background. It returns a run id at once; you are notified with what the script printed when it ends, and the user watches it with /workflows. Use it only for work that needs several agents in steps (review every module, then verify each finding), or when the user asks for a workflow; for one agent use Agent. In the script (already imported): agent(prompt, label=None, subagent_type=None, model=None, schema=None) runs a sub-agent and returns its report (with schema, a JSON schema, the parsed JSON object), raising ToolError when it fails; parallel([lambda: ..., ...]) runs functions at the same time and returns their results in order, None for one that failed; pipeline(items, stage1, stage2, ...) takes each item through the stages on its own; phase('Title') names the step the next agents belong to; log('text') shows a line to the user; args is the value passed in `args`. The read-only tools of ExecuteCode (read_file, glob_search, grep_search, ...) work too. Print the final result. In lambdas inside a loop bind the variable: lambda f=f: agent(...). Give `script`, or `name` for a saved one (.ene/workflows/<name>.py or ~/.ene/workflows/<name>.py), or `resume` with the id of a stopped or failed run: agents that finished do not run again. The script must make the same agent calls each time, so do not put times or random values in prompts.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "description": { "type": "string", "description": "What it does, in a few words" },
                "script": { "type": "string", "description": "The Python 3 script (with resume: replaces the run's script)" },
                "name": { "type": "string", "description": "A saved workflow to run" },
                "args": { "description": "Any JSON value, `args` in the script" },
                "resume": { "type": "string", "description": "Id of a run to continue" }
            },
            "additionalProperties": false
        }),
        required_permission: PermissionMode::DangerFullAccess,
    }]
}

#[derive(Debug, Default, Deserialize)]
struct Input {
    description: Option<String>,
    script: Option<String>,
    name: Option<String>,
    args: Option<Value>,
    resume: Option<String>,
}

pub(crate) fn execute(name: &str, input: &Value) -> Option<Result<String, String>> {
    (name == "Workflow").then(|| {
        let input: Input =
            serde_json::from_value(input.clone()).map_err(|error| error.to_string())?;
        let id = match &input.resume {
            Some(id) => resume(id, input.script.as_deref())?,
            None => start_input(input)?,
        };
        Ok(format!(
            "Workflow {id} runs in the background. You are notified when it ends; do not wait or poll for it. The user can watch it with /workflows and stop it with /workflows stop {id}."
        ))
    })
}

/// One agent of a run, for the view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRow {
    /// The sub-agent's id (`/tasks stop <id>`), once it has started.
    pub id: Option<String>,
    pub label: String,
    pub phase: String,
    /// `waiting`, `running`, `done`, `failed`, or `kept` (from the journal).
    pub status: String,
    pub seconds: u64,
    #[serde(skip)]
    since: Option<std::time::Instant>,
}

/// A run as saved in its folder and shown to the user.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub description: String,
    pub cwd: PathBuf,
    /// `running`, `done`, `failed` or `stopped`.
    pub status: String,
    pub started: u64,
    pub ended: Option<u64>,
    /// The ene process it runs in.
    pid: u32,
    pub phase: String,
    pub agents: Vec<AgentRow>,
    pub log: VecDeque<String>,
    pub output: String,
}

impl Run {
    /// How long it has run, in seconds.
    #[must_use]
    pub fn seconds(&self) -> u64 {
        self.ended.unwrap_or_else(now).saturating_sub(self.started)
    }
}

struct Active {
    run: Mutex<Run>,
    abort: HookAbortSignal,
    folder: PathBuf,
    /// Results of the runs before this one, by agent call.
    kept: Mutex<HashMap<String, VecDeque<Value>>>,
    slots: Mutex<usize>,
    freed: Condvar,
}

static ACTIVE: Mutex<BTreeMap<String, Arc<Active>>> = Mutex::new(BTreeMap::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

fn runs_folder() -> PathBuf {
    runtime::default_config_home().join("workflow-runs")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
}

/// The folders saved workflows are looked up in: the project's, then the
/// user's.
fn saved_folders() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        folders.push(cwd.join(".ene").join("workflows"));
    }
    folders.push(runtime::default_config_home().join("workflows"));
    folders
}

/// Names of the saved workflows.
#[must_use]
pub fn saved() -> Vec<String> {
    let mut names: Vec<String> = saved_folders()
        .iter()
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            (path.extension()? == "py")
                .then(|| Some(path.file_stem()?.to_str()?.to_string()))
                .flatten()
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

fn start_input(input: Input) -> Result<String, String> {
    let (script, title) = match (input.script, input.name) {
        (Some(script), None) => (script, "workflow".to_string()),
        (None, Some(name)) => {
            if !valid_name(&name) {
                return Err(format!("not a workflow name: {name}"));
            }
            let script = saved_script(&name).ok_or_else(|| {
                format!(
                    "no saved workflow `{name}`; there are: {}",
                    saved().join(", ")
                )
            })?;
            (script, name)
        }
        _ => return Err("give one of script, name or resume".to_string()),
    };
    start(
        &script,
        &input.description.unwrap_or(title),
        &input.args.unwrap_or(Value::Null),
    )
}

/// The script a `Workflow` call would run, for its approval prompt.
#[must_use]
pub fn script_of(input: &Value) -> Option<String> {
    let input: Input = serde_json::from_value(input.clone()).ok()?;
    input.script.or_else(|| {
        if let Some(id) = input.resume.filter(|id| valid_name(id)) {
            return std::fs::read_to_string(runs_folder().join(id).join("script.py")).ok();
        }
        saved_script(&input.name?)
    })
}

fn saved_script(name: &str) -> Option<String> {
    saved_folders()
        .iter()
        .filter(|_| valid_name(name))
        .find_map(|folder| std::fs::read_to_string(folder.join(format!("{name}.py"))).ok())
}

/// Starts the saved workflow `name` (the CLI's `/workflows run`).
pub fn start_saved(name: &str, args: &str) -> Result<String, String> {
    start_input(Input {
        name: Some(name.to_string()),
        args: (!args.is_empty()).then(|| {
            serde_json::from_str(args).unwrap_or_else(|_| Value::String(args.to_string()))
        }),
        ..Input::default()
    })
}

fn start(script: &str, description: &str, args: &Value) -> Result<String, String> {
    let root = runs_folder();
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let mut number = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis());
    // `create_dir` fails for a taken id, so two agents cannot share one.
    let (id, folder) = loop {
        let id = format!("wf-{:06x}", number & 0xff_ffff);
        let folder = root.join(&id);
        match std::fs::create_dir(&folder) {
            Ok(()) => break (id, folder),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error.to_string()),
        }
    };
    let save = |name: &str, text: &str| {
        std::fs::write(folder.join(name), text).map_err(|error| error.to_string())
    };
    save("script.py", script)?;
    save("args.json", &args.to_string())?;
    let run = Run {
        id: id.clone(),
        description: description.chars().take(80).collect(),
        cwd: std::env::current_dir().map_err(|error| error.to_string())?,
        ..Run::default()
    };
    launch(run, folder)?;
    Ok(id)
}

/// Continues a run that was stopped, failed, or ended with its ene.
pub fn resume(id: &str, script: Option<&str>) -> Result<String, String> {
    let mut run = find(id).ok_or_else(|| format!("no workflow `{id}`"))?;
    if run.status == "running" {
        return Err(format!("workflow {id} is running"));
    }
    if std::env::current_dir().ok().as_ref() != Some(&run.cwd) {
        return Err(format!(
            "workflow {id} belongs to {}; resume it there",
            run.cwd.display()
        ));
    }
    let folder = runs_folder().join(id);
    if let Some(script) = script {
        std::fs::write(folder.join("script.py"), script).map_err(|error| error.to_string())?;
    }
    run.agents.clear();
    run.log.clear();
    run.output.clear();
    run.phase.clear();
    launch(run, folder)?;
    Ok(id.to_string())
}

fn launch(mut run: Run, folder: PathBuf) -> Result<(), String> {
    let script =
        std::fs::read_to_string(folder.join("script.py")).map_err(|error| error.to_string())?;
    let args = std::fs::read_to_string(folder.join("args.json")).unwrap_or_default();
    run.status = "running".to_string();
    run.started = now();
    run.ended = None;
    run.pid = std::process::id();
    let id = run.id.clone();
    let active = Arc::new(Active {
        run: Mutex::new(run),
        abort: HookAbortSignal::new(),
        kept: Mutex::new(read_journal(&folder.join("journal.jsonl"))),
        folder,
        slots: Mutex::new(MAX_PARALLEL),
        freed: Condvar::new(),
    });
    active.save();
    lock(&ACTIVE).insert(id.clone(), Arc::clone(&active));
    std::thread::Builder::new()
        .name(format!("ene-{id}"))
        .spawn(move || active.run_script(&script, &args))
        .map(drop)
        .map_err(|error| error.to_string())
}

/// Finished agent calls and their results, in order.
fn read_journal(path: &Path) -> HashMap<String, VecDeque<Value>> {
    let mut kept: HashMap<String, VecDeque<Value>> = HashMap::new();
    for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
        // A line cut short by a crash is left out: that agent runs again.
        let Ok(mut entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let result = entry["result"].take();
        if let Some(key) = entry["key"].as_str() {
            kept.entry(key.to_string()).or_default().push_back(result);
        }
    }
    kept
}

#[derive(Deserialize)]
struct AgentCall {
    prompt: String,
    label: Option<String>,
    subagent_type: Option<String>,
    model: Option<String>,
    phase: Option<String>,
}

impl Active {
    fn save(&self) {
        let text = serde_json::to_string(&*lock(&self.run)).unwrap_or_default();
        // Written beside and renamed, so a reader never sees half of it.
        let part = self.folder.join("run.json.part");
        if std::fs::write(&part, text).is_ok() {
            let _ = std::fs::rename(part, self.folder.join("run.json"));
        }
    }

    fn run_script(self: Arc<Self>, script: &str, args: &str) {
        let handler = {
            let active = Arc::clone(&self);
            Arc::new(move |call: &str, input: &Value| active.answer(call, input))
        };
        let result = code_exec::run_script(Script {
            code: script,
            // A JSON string is a Python string too.
            helper: &format!("{HELPER}\nargs = _json.loads({} or 'null')\n", json!(args)),
            names: "'args', 'parallel', 'pipeline', 'phase', 'log'",
            timeout_secs: MAX_SECS,
            max_calls: MAX_CALLS,
            abort: Some(self.abort.clone()),
            handler: Some(handler),
        });
        let (status, output) = match result {
            _ if self.abort.is_aborted() => ("stopped", "Stopped.".to_string()),
            Ok(done) if done.ok => ("done", done.text),
            Ok(done) => ("failed", done.text),
            Err(error) => ("failed", error),
        };
        let notice = {
            let mut run = lock(&self.run);
            run.status = status.to_string();
            run.ended = Some(now());
            run.output = output;
            let finished = run
                .agents
                .iter()
                .filter(|agent| matches!(agent.status.as_str(), "done" | "kept"))
                .count();
            format!(
                "Workflow {} ({}) {} after {finished} of {} agents.{} Output:\n{}",
                run.id,
                run.description,
                match status {
                    "done" => "completed",
                    other => other,
                },
                run.agents.len(),
                if status == "done" {
                    String::new()
                } else {
                    format!(
                        " Workflow(resume=\"{}\") continues it without running finished agents again.",
                        run.id
                    )
                },
                super::truncate_for_notice(&run.output, 12_000)
            )
        };
        self.save();
        // The user stopped it: nothing to wake the conversation for.
        if status != "stopped" {
            runtime::global_background_jobs().push_notice(notice);
        }
    }

    /// A call from the script; `None` leaves it to the read-only tools.
    fn answer(&self, call: &str, input: &Value) -> Option<Result<String, String>> {
        let text = || input["text"].as_str().unwrap_or_default().to_string();
        match call {
            "Agent" => Some(
                serde_json::from_value(input.clone())
                    .map_err(|error| error.to_string())
                    .and_then(|call| self.agent(call)),
            ),
            "phase" => {
                lock(&self.run).phase = text();
                self.save();
                Some(Ok(String::new()))
            }
            "log" => {
                {
                    let log = &mut lock(&self.run).log;
                    log.push_back(text().chars().take(500).collect());
                    if log.len() > LOG_LINES {
                        log.pop_front();
                    }
                }
                self.save();
                Some(Ok(String::new()))
            }
            _ => None,
        }
    }

    fn agent(&self, call: AgentCall) -> Result<String, String> {
        // What decides the result; the label and phase may change.
        let key = json!([call.prompt, call.subagent_type, call.model]).to_string();
        let kept = lock(&self.kept).get_mut(&key).and_then(VecDeque::pop_front);
        let label = call.label.clone().unwrap_or_else(|| {
            let line = call.prompt.lines().next().unwrap_or_default();
            line.chars().take(60).collect()
        });
        let row = {
            let mut run = lock(&self.run);
            if run.agents.len() >= MAX_AGENTS {
                return Err(format!("more than {MAX_AGENTS} agents"));
            }
            let phase = call.phase.clone().unwrap_or_else(|| run.phase.clone());
            run.agents.push(AgentRow {
                id: None,
                label: label.clone(),
                phase,
                status: if kept.is_some() { "kept" } else { "waiting" }.to_string(),
                seconds: 0,
                since: None,
            });
            run.agents.len() - 1
        };
        self.save();
        if let Some(result) = kept {
            return Ok(result.as_str().unwrap_or_default().to_string());
        }
        let result = match self.wait_for_slot() {
            Ok(_slot) => self.run_agent(row, label, call),
            Err(error) => Err(error),
        };
        self.update(row, |agent| {
            agent.seconds = agent.since.map_or(0, |since| since.elapsed().as_secs());
            agent.status = if result.is_ok() { "done" } else { "failed" }.to_string();
        });
        if let Ok(text) = &result {
            self.keep(&key, text);
        }
        result
    }

    fn run_agent(&self, row: usize, label: String, call: AgentCall) -> Result<String, String> {
        let input = AgentInput {
            description: label,
            prompt: call.prompt,
            subagent_type: call.subagent_type,
            name: None,
            model: call.model,
            run_in_background: false,
            isolation: None,
        };
        let reply = super::execute_agent_foreground_with(input, |id| {
            self.update(row, |agent| {
                agent.id = Some(id.to_string());
                agent.status = "running".to_string();
                agent.since = Some(std::time::Instant::now());
            });
        })?;
        match reply["result"].as_str() {
            Some(text) => Ok(text.to_string()),
            None => Err(reply["error"]
                .as_str()
                .unwrap_or("the agent failed")
                .to_string()),
        }
    }

    fn update(&self, row: usize, change: impl FnOnce(&mut AgentRow)) {
        if let Some(agent) = lock(&self.run).agents.get_mut(row) {
            change(agent);
        }
        self.save();
    }

    fn keep(&self, key: &str, result: &str) {
        use std::io::Write as _;
        // One write per line; the lock keeps parallel agents' apart.
        let _one = lock(&self.kept);
        let line = format!("{}\n", json!({ "key": key, "result": result }));
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.folder.join("journal.jsonl"))
            .and_then(|mut file| file.write_all(line.as_bytes()));
    }

    fn wait_for_slot(&self) -> Result<Slot<'_>, String> {
        let mut free = lock(&self.slots);
        while *free == 0 {
            if self.abort.is_aborted() {
                break;
            }
            free = self
                .freed
                .wait_timeout(free, Duration::from_millis(200))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if self.abort.is_aborted() {
            return Err("the workflow was stopped".to_string());
        }
        *free -= 1;
        Ok(Slot(self))
    }
}

struct Slot<'a>(&'a Active);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *lock(&self.0.slots) += 1;
        self.0.freed.notify_one();
    }
}

/// All runs, newest first.
#[must_use]
pub fn runs() -> Vec<Run> {
    let mut runs: Vec<Run> = std::fs::read_dir(runs_folder())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| find(entry.file_name().to_str()?))
        .collect();
    runs.sort_by(|a, b| b.started.cmp(&a.started).then_with(|| b.id.cmp(&a.id)));
    runs
}

/// The run `id`, as it is now.
#[must_use]
pub fn find(id: &str) -> Option<Run> {
    if !valid_name(id) {
        return None;
    }
    if let Some(active) = lock(&ACTIVE).get(id) {
        let mut run = lock(&active.run).clone();
        for agent in &mut run.agents {
            if let ("running", Some(since)) = (agent.status.as_str(), agent.since) {
                agent.seconds = since.elapsed().as_secs();
            }
        }
        return Some(run);
    }
    let text = std::fs::read_to_string(runs_folder().join(id).join("run.json")).ok()?;
    let mut run: Run = serde_json::from_str(&text).ok()?;
    let elsewhere = run.pid != std::process::id()
        && (!cfg!(target_os = "linux") || Path::new("/proc").join(run.pid.to_string()).exists());
    if run.status == "running" && !elsewhere {
        // The ene it ran in is gone.
        run.status = "stopped".to_string();
        run.ended.get_or_insert(run.started);
    }
    Some(run)
}

/// Whether a workflow of this ene is running.
#[must_use]
pub fn any_running() -> bool {
    lock(&ACTIVE)
        .values()
        .any(|active| lock(&active.run).status == "running")
}

/// Stops a running workflow and its agents.
pub fn stop(id: &str) -> Result<(), String> {
    let active = lock(&ACTIVE).get(id).cloned();
    match active {
        Some(active) if lock(&active.run).status == "running" => {
            active.abort.abort();
            Ok(())
        }
        _ if find(id).is_some_and(|run| run.status == "running") => {
            Err(format!("workflow {id} runs in another ene"))
        }
        _ => Err(format!("workflow {id} is not running")),
    }
}

/// Stops every workflow when ene exits, waiting a moment for them to end
/// so that their scripts do not stay behind.
pub fn stop_all() {
    let running: Vec<_> = lock(&ACTIVE)
        .values()
        .filter(|active| lock(&active.run).status == "running")
        .cloned()
        .collect();
    for active in &running {
        active.abort.abort();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline
        && running
            .iter()
            .any(|active| lock(&active.run).status == "running")
    {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Saves a run's script as `~/.ene/workflows/<name>.py`.
pub fn save_as(id: &str, name: &str) -> Result<PathBuf, String> {
    if !valid_name(name) || !valid_name(id) {
        return Err("a name has only letters, digits, - and _".to_string());
    }
    let script = std::fs::read_to_string(runs_folder().join(id).join("script.py"))
        .map_err(|_| format!("no workflow `{id}`"))?;
    let folder = runtime::default_config_home().join("workflows");
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let path = folder.join(format!("{name}.py"));
    if path.exists() {
        return Err(format!("{} exists already", path.display()));
    }
    std::fs::write(&path, script).map_err(|error| error.to_string())?;
    Ok(path)
}

/// Added to the script's helper module.
const HELPER: &str = r#"
import threading as _threading
from concurrent.futures import ThreadPoolExecutor as _Pool

_here = _threading.local()


def phase(title):
    _here.phase = str(title)
    call("phase", text=str(title))


def log(*parts):
    call("log", text=" ".join(str(part) for part in parts))


def _run_agent(prompt, label, subagent_type, model):
    arguments = {"prompt": prompt, "label": label, "subagent_type": subagent_type,
                 "model": model, "phase": getattr(_here, "phase", None)}
    # A report that happens to be JSON stays the text the agent wrote.
    return call_text("Agent", **{k: v for k, v in arguments.items() if v is not None})


def agent(prompt, label=None, subagent_type=None, model=None, schema=None, description=None):
    label = label or description
    if schema is None:
        return _run_agent(prompt, label, subagent_type, model)
    asked = (prompt + "\n\nReply with only one JSON value that matches this JSON schema, "
             "with no other text:\n" + _json.dumps(schema, sort_keys=True))
    problem = ""
    for _ in range(3):
        report = _run_agent(asked + problem, label, subagent_type, model)
        try:
            return _checked(report, schema)
        except ValueError as error:
            problem = "\n\nAn earlier reply was refused: %s" % error
    raise ToolError("the agent's reply does not match the schema" + problem)


def _checked(report, schema):
    text = report.strip()
    if "```" in text:
        text = text.split("```")[1]
        text = text[4:] if text.startswith("json") else text
    start = min((i for i in (text.find("{"), text.find("[")) if i >= 0), default=0)
    value, _ = _json.JSONDecoder().raw_decode(text[start:].strip())
    kinds = {"object": dict, "array": list, "string": str, "boolean": bool}
    kind = kinds.get(schema.get("type"))
    if kind and not isinstance(value, kind):
        raise ValueError("not of type %s" % schema["type"])
    missing = [k for k in schema.get("required", []) if isinstance(value, dict) and k not in value]
    if missing:
        raise ValueError("missing " + ", ".join(missing))
    return value


def parallel(functions):
    functions = list(functions)
    if not all(callable(f) for f in functions):
        raise TypeError("parallel() takes functions: parallel([lambda: agent(...), ...])")
    current = getattr(_here, "phase", None)

    def run(function):
        _here.phase = current
        try:
            return function()
        except Exception as error:
            log("failed: %s" % error)
            return None

    if not functions:
        return []
    with _Pool(max_workers=min(len(functions), 64)) as pool:
        return list(pool.map(run, functions))


def pipeline(items, *stages):
    def through(item):
        for stage in stages:
            item = stage(item)
            if item is None:
                return None
        return item

    return parallel([lambda item=item: through(item) for item in items])
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_journal_keeps_repeated_calls_in_order_and_skips_a_cut_line() {
        let path = std::env::temp_dir().join(format!("ene-journal-{}", std::process::id()));
        std::fs::write(
            &path,
            "{\"key\":\"a\",\"result\":\"1\"}\n{\"key\":\"a\",\"result\":\"2\"}\n{\"key\":\"b\",\"res",
        )
        .expect("write");
        let kept = read_journal(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept["a"], [json!("1"), json!("2")]);
    }

    #[test]
    fn names_cannot_leave_their_folder() {
        for name in ["../x", "a/b", "", "a.b"] {
            assert!(!valid_name(name), "{name}");
            assert!(find(name).is_none());
        }
        assert!(valid_name("review-all_2"));
    }
}
