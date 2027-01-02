//! Working alone or with helpers: the `execution` setting and `/mode`.
//!
//! Without the setting nothing here has an effect: the model starts
//! sub-agents as it sees fit. With a [`Mode`], helpers start only as far as
//! it allows, each within [`Limits`]; `auto` follows the rules of
//! [`crate::strategy`], judged after each of the model's replies. The
//! network's advice is recorded beside them and never followed.
//!
//! This only observes the turn loop and answers two questions: may this
//! helper start ([`admit`]), and may this call run ([`refuse_call`]). It
//! starts nothing, asks nobody and spends nothing.
//!
//! A *task* is the work on one message of the user, through compactions and
//! messages sent meanwhile. Helpers still running when the next one starts
//! are carried over.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::checks::{CheckKind, CheckStatus};
use crate::strategy::{self, Hysteresis, Network, Snapshot, Strategy};
use crate::turn_guards::{edited_paths, EDIT_TOOLS};
use crate::HookAbortSignal;

/// Calls the shares and failure counts look back on.
const WINDOW: usize = 16;
const PROGRESS_WINDOW: usize = 8;
/// Kept free for a helper's next request while its use is not known yet.
const RESERVED_TOKENS: u64 = 1024;

/// What the user asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Fixed(Strategy),
    /// As the rules advise, starting alone.
    Auto,
}

impl Mode {
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        if name == "auto" {
            return Some(Self::Auto);
        }
        let fixed = Strategy::ALL.into_iter().find(|s| s.name() == name)?;
        Some(Self::Fixed(fixed))
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Fixed(strategy) => strategy.name(),
            Self::Auto => "auto",
        }
    }
}

/// What helpers are held to while a mode is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub concurrent: usize,
    pub per_task: usize,
    /// 1: helpers start none of their own.
    pub depth: usize,
    pub timeout: Duration,
    pub tool_calls: u32,
    /// New tokens (not read from a cache) of all helpers of a task together.
    pub tokens: u64,
    /// Helpers with a worktree of their own may edit and run commands.
    pub writes: bool,
    pub other_providers: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            concurrent: 3,
            per_task: 6,
            depth: 1,
            timeout: Duration::from_secs(180),
            tool_calls: 16,
            tokens: 200_000,
            writes: false,
            other_providers: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// There is an `execution` setting.
    pub present: bool,
    pub mode: Option<Mode>,
    /// Record what the network would advise.
    pub shadow: bool,
    /// Record the sixteen numbers too.
    pub keep_numbers: bool,
    pub limits: Limits,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            present: false,
            mode: None,
            shadow: true,
            keep_numbers: false,
            limits: Limits::default(),
        }
    }
}

impl Settings {
    /// From the `execution` object of the settings; what it does not say,
    /// or says wrongly, keeps its default (the settings check reports it).
    #[must_use]
    pub fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value.filter(|value| value.is_object()) else {
            return Self::default();
        };
        let number = |key: &str| value[key].as_u64().filter(|number| *number > 0);
        let size = |key: &str| number(key).and_then(|number| usize::try_from(number).ok());
        let yes = |key: &str| value[key].as_bool().unwrap_or(false);
        let usual = Limits::default();
        Self {
            present: true,
            mode: value["mode"].as_str().and_then(Mode::parse),
            shadow: value["advisor"].as_str() != Some("off"),
            keep_numbers: yes("storeNumericExperience"),
            limits: Limits {
                concurrent: size("maxConcurrentWorkers").unwrap_or(usual.concurrent),
                per_task: size("maxTotalWorkersPerTask").unwrap_or(usual.per_task),
                depth: size("maxChildDepth").unwrap_or(usual.depth),
                timeout: number("childTimeoutSeconds").map_or(usual.timeout, Duration::from_secs),
                tool_calls: number("childMaxToolCalls")
                    .and_then(|number| u32::try_from(number).ok())
                    .unwrap_or(usual.tool_calls),
                tokens: number("maxAggregateWorkerTokens").unwrap_or(usual.tokens),
                writes: yes("workerWrites"),
                other_providers: yes("crossProviderWorkers"),
            },
        }
    }

    /// Those in force in the current directory. The user's own `execution`
    /// counts alone when there is one, so a project cannot loosen it; a
    /// project's holds helpers to more than no setting does.
    /// `ENE_EXECUTION_MODE` wins over the setting's mode.
    fn load() -> Self {
        let value = crate::read_user_setting_value("execution").or_else(|| {
            let cwd = std::env::current_dir().ok()?;
            let config = crate::ConfigLoader::default_for(cwd).load().ok()?;
            serde_json::from_str::<Value>(&config.get("execution")?.render()).ok()
        });
        let mut settings = Self::from_value(value.as_ref());
        if let Some(mode) = std::env::var("ENE_EXECUTION_MODE")
            .ok()
            .and_then(|name| Mode::parse(&name))
        {
            settings.mode = Some(mode);
        }
        settings
    }
}

/// A part of the task, from the model's task list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unit {
    pub id: String,
    /// Units that must be done first.
    pub after: Vec<String>,
    /// The files and folders that are its own.
    pub paths: Vec<String>,
    pub done: bool,
}

/// Checks that the units' order can be followed.
fn check_order(units: &[Unit]) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    for unit in units {
        if !ids.insert(unit.id.as_str()) {
            return Err(format!("two tasks have the id `{}`", unit.id));
        }
    }
    for unit in units {
        if let Some(unknown) = unit.after.iter().find(|id| !ids.contains(id.as_str())) {
            return Err(format!(
                "task `{}` comes after `{unknown}`, which is not in the list",
                unit.id
            ));
        }
    }
    // Take away what depends on nothing left until nothing is left.
    let mut left = units.iter().collect::<Vec<_>>();
    while !left.is_empty() {
        let waiting = left
            .iter()
            .map(|unit| unit.id.as_str())
            .collect::<BTreeSet<_>>();
        let before = left.len();
        left.retain(|unit| unit.after.iter().any(|id| waiting.contains(id.as_str())));
        if left.len() == before {
            return Err(format!(
                "these tasks wait for each other: {}",
                waiting.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    Ok(())
}

fn overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|a| {
        b.iter().any(|b| {
            let (a, b) = (Path::new(a), Path::new(b));
            a.starts_with(b) || b.starts_with(a)
        })
    })
}

/// A call that ended.
#[derive(Debug, Clone, Copy, Default)]
struct Done {
    repeated: bool,
    failed_build: bool,
    failed_check: bool,
    /// What the error says, as a hash.
    error: Option<u64>,
    progress: bool,
}

#[derive(Debug)]
struct Task {
    started: Instant,
    calls: u64,
    window: VecDeque<Done>,
    /// What each call last returned, and how many edits there were then.
    seen: HashMap<u64, (u64, u64)>,
    edits: u64,
    files: BTreeSet<String>,
    tokens: u64,
    compactions: u64,
    units: Vec<Unit>,
    checks: u64,
    /// Helpers started.
    started_helpers: usize,
    /// Calls when the last decision was made.
    judged: Option<u64>,
}

impl Default for Task {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            calls: 0,
            window: VecDeque::new(),
            seen: HashMap::new(),
            edits: 0,
            files: BTreeSet::new(),
            tokens: 0,
            compactions: 0,
            units: Vec::new(),
            checks: 0,
            started_helpers: 0,
            judged: None,
        }
    }
}

/// A helper, from its admission on.
#[derive(Debug)]
struct Helper {
    work: Option<String>,
    paths: Vec<String>,
    tokens: u64,
    calls: u32,
    running: bool,
    stop: HookAbortSignal,
    /// Why ene stopped it.
    stopped: Option<String>,
}

/// What a helper that wants to start is.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// The unit it does, when the model named one.
    pub work: Option<String>,
    pub paths: Vec<String>,
    /// How many helpers it is below the conversation (1 for its own).
    pub depth: usize,
    /// It asked for a model of another provider.
    pub other_provider: Option<String>,
    pub own_worktree: bool,
}

/// What an admitted helper is held to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub timeout: Duration,
    pub read_only: bool,
}

/// One judgement.
#[derive(Debug, Clone, PartialEq)]
struct Decision {
    rules: Strategy,
    scores: [f64; 3],
    network: Option<Strategy>,
    /// The most the limits and the task list allow.
    allowed: Strategy,
    used: Strategy,
    reason: &'static str,
}

#[derive(Debug, Default)]
struct State {
    settings: Settings,
    /// From `/mode`, over the setting.
    asked: Option<Mode>,
    policy: Hysteresis,
    task: Task,
    helpers: BTreeMap<String, Helper>,
    window_tokens: u64,
    context_tokens: u64,
    quota: Option<f64>,
    last: Option<Decision>,
    agreed: (u64, u64),
    note: Option<String>,
}

impl State {
    fn mode(&self) -> Option<Mode> {
        self.asked.or(self.settings.mode)
    }

    /// How helpers may be used now; `None` without a mode.
    fn strategy(&self) -> Option<Strategy> {
        Some(match self.mode()? {
            Mode::Fixed(strategy) => strategy,
            Mode::Auto => self.policy.current,
        })
    }

    fn running(&self) -> usize {
        self.helpers
            .values()
            .filter(|helper| helper.running)
            .count()
    }

    fn helper_tokens(&self) -> u64 {
        self.helpers.values().map(|helper| helper.tokens).sum()
    }

    /// Whether another helper fits into the task's token limit.
    fn tokens_left(&self) -> bool {
        let reserved = RESERVED_TOKENS * (self.running() as u64 + 1);
        self.helper_tokens() + reserved <= self.settings.limits.tokens
    }

    fn begin_task(&mut self) {
        self.helpers.retain(|_, helper| helper.running);
        self.task = Task::default();
        self.policy = Hysteresis::default();
        self.last = None;
        self.note = None;
    }

    /// Units that could be handed on now: nothing before them is open, no
    /// helper has them, and their paths are theirs alone.
    fn ready(&self) -> usize {
        let units = &self.task.units;
        let done = |id: &String| units.iter().any(|unit| unit.id == *id && unit.done);
        let taken = self.helpers.values().filter(|helper| helper.running);
        let taken = taken.collect::<Vec<_>>();
        let mut chosen: Vec<&Unit> = Vec::new();
        for unit in units
            .iter()
            .filter(|unit| !unit.done && !unit.paths.is_empty())
        {
            let free = !taken.iter().any(|helper| {
                helper.work.as_deref() == Some(&unit.id) || overlap(&helper.paths, &unit.paths)
            });
            if free
                && unit.after.iter().all(done)
                && !chosen
                    .iter()
                    .any(|other| overlap(&other.paths, &unit.paths))
            {
                chosen.push(unit);
            }
        }
        chosen.len()
    }

    /// The longest chain among the open units, in steps between them.
    fn depth(&self) -> u64 {
        let open = self.task.units.iter().filter(|unit| !unit.done);
        let open = open.collect::<Vec<_>>();
        let mut length: HashMap<&str, u64> = HashMap::new();
        // Their order was checked: each round settles at least one more.
        for _ in &open {
            for unit in &open {
                let before = unit.after.iter().filter_map(|id| length.get(id.as_str()));
                let longest = before.max().map_or(0, |longest| longest + 1);
                // A dependency not reached yet counts in a later round.
                length.insert(&unit.id, longest);
            }
        }
        length.values().copied().max().unwrap_or(0)
    }

    #[allow(clippy::cast_precision_loss)]
    fn snapshot(&self) -> Snapshot {
        let task = &self.task;
        let count =
            |which: fn(&Done) -> bool| task.window.iter().filter(|done| which(done)).count() as u64;
        let errors = task.window.iter().filter_map(|done| done.error);
        let errors = errors.collect::<Vec<_>>();
        let distinct = errors.iter().collect::<BTreeSet<_>>().len();
        let share = |part: usize, of: usize| part as f64 / of.max(1) as f64;
        let recent = task.window.iter().rev().take(PROGRESS_WINDOW);
        let progress = recent.clone().filter(|done| done.progress).count();
        let modules = task
            .units
            .iter()
            .flat_map(|unit| &unit.paths)
            .map(|path| {
                let parts = path.split('/').filter(|part| *part != ".");
                parts.take(2).collect::<Vec<_>>()
            })
            .collect::<BTreeSet<_>>();
        let part = |value: usize, full: f64| (value as f64 / full).min(1.0);
        let (units, checks) = if task.units.is_empty() {
            (1, 0)
        } else {
            (task.units.len(), usize::try_from(task.checks).unwrap_or(0))
        };
        Snapshot {
            context_utilization: if self.window_tokens == 0 {
                0.0
            } else {
                (self.context_tokens as f64 / self.window_tokens as f64).min(1.0)
            },
            files_touched: task.files.len() as u64,
            independent_subtasks: self.ready() as u64,
            tool_calls: task.calls,
            repeated_calls: count(|done| done.repeated),
            compilation_failures: count(|done| done.failed_build),
            error_recurrence: share(errors.len() - distinct, errors.len()),
            tokens_consumed: task.tokens + self.helper_tokens(),
            remaining_quota: self.quota.map(|left| left.clamp(0.0, 1.0)),
            active_workers: self.running() as u64,
            dependency_depth: self.depth(),
            execution_seconds: task.started.elapsed().as_secs(),
            progress_rate: share(progress, recent.count()),
            compactions: task.compactions,
            verification_failures: count(|done| done.failed_check),
            estimated_complexity: 0.45 * part(units, 10.0)
                + 0.35 * part(modules.len().max(1), 6.0)
                + 0.20 * part(checks, 5.0),
        }
    }

    /// The most the limits and the task list leave room for, and whether a
    /// limit (not just a lack of work) rules helpers out.
    fn allowed(&self) -> (Strategy, bool, &'static str) {
        let limits = &self.settings.limits;
        if self.quota.is_some_and(|left| left <= 0.0) {
            return (Strategy::Direct, true, "the budget is used up");
        }
        if !self.tokens_left() {
            return (Strategy::Direct, true, "the helpers' tokens are used up");
        }
        let left = limits.per_task.saturating_sub(self.task.started_helpers);
        if left == 0 {
            return (Strategy::Direct, true, "the task had its number of helpers");
        }
        let slots = limits.concurrent.saturating_sub(self.running());
        match self.ready().min(left).min(slots) {
            0 => (
                Strategy::Direct,
                false,
                "no part of the work can be handed on now",
            ),
            1 => (Strategy::Coordinated, false, "one part can be handed on"),
            _ => (
                Strategy::Orchestrated,
                false,
                "several parts can be handed on",
            ),
        }
    }

    /// Judges the task as it stands after a reply of the model, when calls
    /// ended since the last time.
    fn judge(&mut self) -> Option<Value> {
        let watched = self.mode().is_some() || (self.settings.present && self.settings.shadow);
        if !watched || self.task.judged == Some(self.task.calls) {
            return None;
        }
        self.task.judged = Some(self.task.calls);
        let snapshot = self.snapshot();
        // Numbers that make no sense must not stop the work.
        let scaled = snapshot.normalized().ok()?;
        let (scores, rules) = strategy::rules(&scaled);
        let network = self
            .settings
            .shadow
            .then(|| network().ok()?.predict(&scaled))
            .flatten();
        let (allowed, barred, reason) = self.allowed();
        let before = self.strategy();
        if self.mode() == Some(Mode::Auto) {
            self.policy.step(rules.min(allowed), barred);
        }
        let used = self.strategy().unwrap_or_default();
        if let Some(advice) = network {
            self.agreed.0 += u64::from(advice.preferred == rules);
            self.agreed.1 += 1;
        }
        if before.is_some_and(|before| before != used) {
            self.note = Some(format!("[ene: {}]", self.advice_note(used, reason)));
        }
        let decision = Decision {
            rules,
            scores,
            network: network.map(|advice| advice.preferred),
            allowed,
            used,
            reason,
        };
        let mut event = json!({
            "mode": self.mode().map(Mode::name),
            "rules": rules.name(),
            "allowed": allowed.name(),
            "used": used.name(),
            "helpers": self.running(),
            "why": reason,
        });
        if let Some(advice) = network {
            event["network"] = advice.preferred.name().into();
        }
        if self.settings.keep_numbers {
            event["numbers"] = json!(snapshot.raw());
            event["scores"] = json!(scores);
        }
        self.last = Some(decision);
        Some(event)
    }

    fn advice_note(&self, used: Strategy, reason: &str) -> String {
        match used {
            Strategy::Direct => format!("go on alone from here: {reason}"),
            Strategy::Coordinated => {
                "one helper at a time may now take a part of the task list (Agent with work_id)"
                    .to_string()
            }
            Strategy::Orchestrated => format!(
                "up to {} helpers at a time may now take parts of the task list that do not depend on each other (Agent with work_id and run_in_background)",
                self.settings.limits.concurrent
            ),
        }
    }

    fn admit(&mut self, id: &str, request: &Request) -> Result<Option<Grant>, String> {
        let Some(strategy) = self.strategy() else {
            return Ok(None);
        };
        let limits = &self.settings.limits;
        let mode = self.mode().map_or("", Mode::name);
        if strategy == Strategy::Direct {
            return Err(if self.mode() == Some(Mode::Auto) {
                "no helper now: this task is being done alone, by the rules of `/mode auto`. Go on yourself. Helpers become available when the task list (TodoWrite) has parts with an id, paths of their own and nothing open before them, and handing them on pays".to_string()
            } else {
                "no helpers: the user set the mode to direct. Do it yourself".to_string()
            });
        }
        if request.depth > limits.depth {
            return Err("a helper cannot start helpers of its own here; do it yourself or report what is left".to_string());
        }
        if let Some(model) = request
            .other_provider
            .as_ref()
            .filter(|_| !limits.other_providers)
        {
            return Err(format!("helpers use the session's provider in {mode} mode, and {model} is another's (execution.crossProviderWorkers); leave model out"));
        }
        if self.task.started_helpers >= limits.per_task {
            return Err(format!("no more helpers for this task: {} were started (execution.maxTotalWorkersPerTask). Go on yourself", self.task.started_helpers));
        }
        if !self.tokens_left() {
            return Err(format!("no more helpers for this task: they used {} of {} tokens (execution.maxAggregateWorkerTokens). Go on yourself", self.helper_tokens(), limits.tokens));
        }
        if self.quota.is_some_and(|left| left <= 0.0) {
            return Err("no helper: the budget is used up".to_string());
        }
        let mut paths = request.paths.clone();
        if let Some(work) = &request.work {
            if let Some((id, helper)) = self
                .helpers
                .iter()
                .find(|(_, helper)| helper.work.as_ref() == Some(work) && helper.stopped.is_none())
            {
                return Err(format!(
                    "`{work}` was already given to agent {id}, which {}. Nothing was started; use SendMessage to tell it more",
                    if helper.running { "is working on it" } else { "has finished" }
                ));
            }
            if let Some(unit) = self.task.units.iter().find(|unit| unit.id == *work) {
                let open = unit.after.iter().filter(|id| {
                    !self
                        .task
                        .units
                        .iter()
                        .any(|unit| unit.id == **id && unit.done)
                });
                let open = open.map(String::as_str).collect::<Vec<_>>();
                if !open.is_empty() {
                    return Err(format!(
                        "`{work}` comes after {}, which is not done",
                        open.join(", ")
                    ));
                }
                if paths.is_empty() {
                    paths.clone_from(&unit.paths);
                }
            }
        }
        let read_only = !(limits.writes && request.own_worktree);
        if !read_only {
            let other = self
                .helpers
                .iter()
                .find(|(_, helper)| helper.running && overlap(&helper.paths, &paths));
            if let Some((other, _)) = other {
                return Err(format!("its paths overlap with those of agent {other}, which is still working; wait for it or give it separate ones"));
            }
        }
        let timeout = limits.timeout;
        self.task.started_helpers += 1;
        self.helpers.insert(
            id.to_string(),
            Helper {
                work: request.work.clone(),
                paths,
                tokens: 0,
                calls: 0,
                running: true,
                stop: HookAbortSignal::default(),
                stopped: None,
            },
        );
        Ok(Some(Grant { timeout, read_only }))
    }

    fn refuses_other_agents(&self) -> Option<String> {
        let limits = &self.settings.limits;
        let strategy = self.strategy()?;
        if strategy == Strategy::Direct {
            return Some(
                "no helpers now: this task is being done alone. Do it yourself".to_string(),
            );
        }
        (!(limits.other_providers && limits.writes)).then(|| {
            "not started: in an execution mode another program's agent needs execution.crossProviderWorkers and execution.workerWrites, as it uses its own provider and edits files".to_string()
        })
    }

    fn resume(&mut self, id: &str) -> Result<(), String> {
        let Some(strategy) = self.strategy() else {
            return Ok(());
        };
        if strategy == Strategy::Direct {
            return Err("no helpers in direct mode: the message was not sent".to_string());
        }
        if !self.tokens_left() {
            return Err(
                "the helpers of this task used up their tokens: the message was not sent"
                    .to_string(),
            );
        }
        if let Some(helper) = self.helpers.get_mut(id) {
            (helper.running, helper.calls, helper.stopped) = (true, 0, None);
        }
        Ok(())
    }

    /// Stops the running helpers; their ids.
    fn stop_all(&mut self, why: &str) -> Vec<String> {
        let mut stopped = Vec::new();
        for (id, helper) in &mut self.helpers {
            if helper.running && helper.stopped.is_none() {
                helper.stopped = Some(why.to_string());
                helper.stop.abort();
                stopped.push(id.clone());
            }
        }
        stopped
    }

    fn note_call(&mut self, thread: &str, tool: &str, input: &str, output: &str, failed: bool) {
        if self.helpers.contains_key(thread) {
            return;
        }
        let task = &mut self.task;
        task.calls += 1;
        let result = hash(&output);
        let mut done = Done {
            error: failed.then(|| signature(output)),
            ..Done::default()
        };
        let before = task.seen.insert(hash(&(tool, input)), (result, task.edits));
        done.repeated = before == Some((result, task.edits));
        if EDIT_TOOLS.contains(&tool) {
            if !failed {
                let paths = edited_paths(input);
                done.progress = !paths.is_empty();
                task.edits += u64::from(done.progress);
                task.files.extend(paths);
            }
        } else {
            let check = serde_json::from_str::<Value>(input)
                .ok()
                .filter(|_| tool.eq_ignore_ascii_case("bash"))
                .and_then(|input| crate::checks::outcome_of(input["command"].as_str()?, output));
            if let Some((kind, status)) = check {
                let lost = matches!(status, CheckStatus::Failed | CheckStatus::TimedOut);
                done.failed_check = lost;
                done.failed_build = lost && kind == CheckKind::Build;
                done.progress = status == CheckStatus::Passed && !done.repeated;
                if lost {
                    done.error = Some(signature(output));
                }
            } else {
                done.progress = !failed && !done.repeated;
            }
        }
        task.window.push_back(done);
        if task.window.len() > WINDOW {
            task.window.pop_front();
        }
    }

    fn note_usage(&mut self, thread: &str, context: u64, new: u64) {
        let limit = self.settings.limits.tokens;
        let Some(helper) = self.helpers.get_mut(thread) else {
            self.task.tokens += new;
            self.context_tokens = context;
            return;
        };
        helper.tokens += new;
        if self.mode().is_some() && self.helper_tokens() >= limit {
            self.stop_all(&format!(
                "the helpers of this task used up their {limit} tokens (execution.maxAggregateWorkerTokens)"
            ));
        }
    }

    fn refuse_call(&mut self, thread: &str) -> Option<String> {
        let limit = self.settings.limits.tool_calls;
        let limited = self.mode().is_some();
        let helper = self.helpers.get_mut(thread).filter(|_| limited)?;
        helper.calls += 1;
        (helper.calls > limit).then(|| {
            format!("Not run: you have made your {limit} tool calls (execution.childMaxToolCalls). Report now what you found and what is left.")
        })
    }

    fn status(&self) -> Value {
        let last = self.last.as_ref();
        json!({
            "mode": self.mode().map(Mode::name),
            "strategy": self.strategy().map(Strategy::name),
            "recommended": last.map(|last| last.rules.name()),
            "scores": last.map(|last| last.scores),
            "allowed": last.map(|last| last.allowed.name()),
            "reason": last.map(|last| last.reason),
            "observed_network": last.and_then(|last| last.network).map(Strategy::name),
            "network_agreed": self.agreed.0,
            "network_compared": self.agreed.1,
            "helpers_running": self.running(),
            "helpers_started": self.task.started_helpers,
            "helper_tokens": self.helper_tokens(),
        })
    }
}

/// What an error says, without the numbers that differ each time.
fn signature(output: &str) -> u64 {
    let lower = |line: &str| line.to_ascii_lowercase();
    let line = output
        .lines()
        .find(|line| {
            let line = lower(line);
            line.contains("error") || line.contains("fail")
        })
        .unwrap_or_else(|| output.lines().next().unwrap_or_default());
    let plain = lower(line)
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .collect::<String>();
    hash(&plain)
}

fn hash<T: Hash + ?Sized>(value: &T) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Read once. When the weights are unusable the rules go on without them,
/// and the event log says why, once.
fn network() -> Result<&'static Network, ()> {
    static NETWORK: OnceLock<Option<Network>> = OnceLock::new();
    NETWORK
        .get_or_init(|| match Network::shipped() {
            Ok(network) => Some(network),
            Err(error) => {
                crate::event_log::record("network_off", json!({ "error": error }));
                None
            }
        })
        .as_ref()
        .ok_or(())
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> MutexGuard<'static, State> {
    STATE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Fits the process's agent slots to what the mode allows at once.
fn fit_slots(state: &State) {
    let most = state.strategy().map(|strategy| match strategy {
        Strategy::Orchestrated => state.settings.limits.concurrent,
        _ => 1,
    });
    crate::agent_limiter::hold_to(most);
}

/// The user sent a message: what is measured starts over.
pub fn begin_task() {
    let settings = Settings::load();
    let mut state = state();
    state.settings = settings;
    state.begin_task();
    fit_slots(&state);
}

/// Tokens the conversation may fill before it is compacted.
pub fn set_window(tokens: u64) {
    state().window_tokens = tokens;
}

/// The share of the budget that is left, when there is one.
pub fn set_quota(left: Option<f64>) {
    state().quota = left;
}

/// The conversation was compacted.
pub fn compacted() {
    state().task.compactions += 1;
}

/// The model wrote its task list. An error when its order cannot be followed.
pub fn set_units(units: Vec<Unit>) -> Result<(), String> {
    check_order(&units)?;
    let checks = if units.is_empty() {
        0
    } else {
        std::env::current_dir().map_or(0, |dir| crate::checks::ci_recipes(&dir).len())
    };
    let mut state = state();
    state.task.units = units;
    state.task.checks = checks as u64;
    Ok(())
}

/// A call of `thread` ended with `output`.
pub fn note_call(thread: &str, tool: &str, input: &str, output: &str, failed: bool) {
    state().note_call(thread, tool, input, output, failed);
}

/// A reply of `thread` used `context` tokens of its window, `new` of them
/// (with the answer) not read from a cache.
pub fn note_usage(thread: &str, context: u64, new: u64) {
    state().note_usage(thread, context, new);
}

/// A reply of the conversation ended: the calls before it are in the
/// session, so this is where the task is judged.
pub fn judge(thread: &str) {
    let event = {
        let mut state = state();
        if state.helpers.contains_key(thread) {
            return;
        }
        let event = state.judge();
        if event.is_some() {
            fit_slots(&state);
        }
        event
    };
    if let Some(event) = event {
        crate::event_log::record("decision", event);
    }
}

/// What the model should hear with its next result, once.
pub fn take_note(thread: &str) -> Option<String> {
    let mut state = state();
    if state.helpers.contains_key(thread) {
        return None;
    }
    state.note.take()
}

/// Why a call of a helper is not run, if it is not.
#[must_use]
pub fn refuse_call(thread: &str) -> Option<String> {
    state().refuse_call(thread)
}

/// Asks for helper `id` to start and takes its place if it may. `None`
/// when no mode limits it. Each helper admitted must be [`ended`].
pub fn admit(id: &str, request: &Request) -> Result<Option<Grant>, String> {
    let result = state().admit(id, request);
    if let Err(reason) = &result {
        crate::event_log::record("helper_refused", json!({ "why": reason }));
    }
    result
}

/// Why another program's agent (`ExternalAgent`) may not start, if it may
/// not: it has its own provider and edits the project itself.
#[must_use]
pub fn refuses_other_agents() -> Option<String> {
    state().refuses_other_agents()
}

/// Asks for helper `id` to go on after a message.
pub fn resume(id: &str) -> Result<(), String> {
    state().resume(id)
}

/// The signal that stops helper `id`'s run, and whether ene used it already.
pub fn watch(id: &str, stop: HookAbortSignal) {
    if let Some(helper) = state().helpers.get_mut(id) {
        if helper.stopped.is_some() {
            stop.abort();
        }
        helper.stop = stop;
    }
}

/// Helper `id` ended, however; more than once does no harm.
pub fn ended(id: &str) {
    if let Some(helper) = state().helpers.get_mut(id) {
        helper.running = false;
    }
}

/// Why ene stopped helper `id`, if it did.
#[must_use]
pub fn stopped(id: &str) -> Option<String> {
    state().helpers.get(id)?.stopped.clone()
}

/// Stops every running helper; their ids.
pub fn stop_helpers(why: &str) -> Vec<String> {
    state().stop_all(why)
}

/// The mode in force, if any.
#[must_use]
pub fn mode() -> Option<Mode> {
    let state = state();
    state.mode()
}

/// Sets the mode for this session; `None` goes back to the setting.
/// Returns the helpers it stopped.
pub fn set_mode(mode: Option<Mode>) -> Vec<String> {
    let settings = Settings::load();
    let mut state = state();
    state.settings = settings;
    state.asked = mode;
    state.policy = Hysteresis::default();
    let stopped = if state.mode() == Some(Mode::Fixed(Strategy::Direct)) {
        state.stop_all("the user set the mode to direct")
    } else {
        Vec::new()
    };
    fit_slots(&state);
    let name = state.mode().map(Mode::name);
    drop(state);
    crate::event_log::record("mode", json!({ "mode": name, "stopped": stopped }));
    stopped
}

/// Where things stand, for reports in JSON.
#[must_use]
pub fn status() -> Value {
    state().status()
}

/// What the model is told of the mode, for its system prompt.
#[must_use]
pub fn prompt_section() -> Option<String> {
    let state = state();
    let limits = &state.settings.limits;
    let how = match state.mode()? {
        Mode::Fixed(Strategy::Direct) => return None,
        Mode::Fixed(Strategy::Coordinated) => "You do the work yourself. For a named question or check you may have one helper at a time (Agent).".to_string(),
        Mode::Fixed(Strategy::Orchestrated) => format!("Split the task where parts do not depend on each other and give them to helpers (Agent, run_in_background), up to {} at a time. You keep the plan, bring results together and check the whole.", limits.concurrent),
        Mode::Auto => "Start alone. ene tells you when helpers (Agent) become available for the task and when to go on alone again.".to_string(),
    };
    let writes = if limits.writes {
        "Helpers can only change files with isolation \"worktree\"; bring their changes in with MergeWorktree, one after the other."
    } else {
        "Helpers only read and report."
    };
    Some(format!(
        "# Helpers\n{how} In TodoWrite give parts that could be handed on an `id`, the `paths` that are theirs alone, and in `after` the ids of the parts that must be done first; pass that id as Agent's `work_id`. {writes} A helper has {} tool calls and {} seconds. Judge its report like any other source: what it says it checked is not checked until you have.",
        limits.tool_calls,
        limits.timeout.as_secs()
    ))
}

/// Whether the tools should offer what [`prompt_section`] speaks of.
#[must_use]
pub fn plans_helpers() -> bool {
    mode().is_some_and(|mode| mode != Mode::Fixed(Strategy::Direct))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Strategy::{Coordinated, Direct, Orchestrated};

    fn with(mode: &str) -> State {
        let settings = json!({ "mode": mode, "maxAggregateWorkerTokens": 10_000 });
        State {
            settings: Settings::from_value(Some(&settings)),
            ..State::default()
        }
    }

    fn unit(id: &str, after: &[&str], paths: &[&str]) -> Unit {
        let owned = |list: &[&str]| list.iter().map(ToString::to_string).collect();
        Unit {
            id: id.to_string(),
            after: owned(after),
            paths: owned(paths),
            done: false,
        }
    }

    fn work(id: &str) -> Request {
        Request {
            work: Some(id.to_string()),
            depth: 1,
            ..Request::default()
        }
    }

    /// A reply after one more call.
    fn step(state: &mut State) -> Strategy {
        let input = json!({ "path": state.task.calls.to_string() }).to_string();
        state.note_call("main", "read_file", &input, &input, false);
        state.judge().expect("judged");
        state.strategy().unwrap()
    }

    #[test]
    fn nothing_is_limited_without_a_mode() {
        let mut state = State::default();
        for id in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            assert_eq!(state.admit(id, &work("same")), Ok(None));
        }
        assert_eq!(state.refuse_call("a"), None);
        assert_eq!(state.judge(), None);
        assert_eq!(Settings::from_value(None).mode, None);
        // `/mode` observes the network unless the setting turned it off.
        for (setting, observed) in [(None, true), (Some(json!({"advisor": "off"})), false)] {
            let mut state = State {
                settings: Settings::from_value(setting.as_ref()),
                asked: Mode::parse("auto"),
                ..State::default()
            };
            step(&mut state);
            assert_eq!(state.last.unwrap().network.is_some(), observed);
        }
        assert_eq!(
            Settings::from_value(Some(&json!({"mode": "fast"}))).mode,
            None
        );
    }

    #[test]
    fn a_helper_gets_a_part_once_and_in_order() {
        let mut state = with("orchestrated");
        state.task.units = vec![unit("a", &[], &["a"]), unit("b", &["a"], &["b"])];
        let grant = state.admit("1", &work("a")).unwrap().unwrap();
        assert!(grant.read_only && grant.timeout == Duration::from_secs(180));
        let again = state.admit("2", &work("a")).unwrap_err();
        assert!(
            again.contains("agent 1") && again.contains("is working"),
            "{again}"
        );
        assert!(state
            .admit("2", &work("b"))
            .unwrap_err()
            .contains("comes after a"));
        state.task.units[0].done = true;
        assert!(state.admit("2", &work("b")).is_ok());
        // A finished part is not done twice either; a stopped one may be.
        state.helpers.get_mut("1").unwrap().running = false;
        assert!(state
            .admit("3", &work("a"))
            .unwrap_err()
            .contains("has finished"));
        state.helpers.get_mut("1").unwrap().stopped = Some("x".to_string());
        assert!(state.admit("3", &work("a")).is_ok());
        // Helpers of helpers, and another provider's model.
        let mut nested = work("n");
        nested.depth = 2;
        assert!(state.admit("4", &nested).is_err());
        let mut other = work("o");
        other.other_provider = Some("two/m".to_string());
        assert!(state.admit("4", &other).unwrap_err().contains("two/m"));
        assert!(state.refuses_other_agents().is_some());
        state.settings.limits.writes = true;
        state.settings.limits.other_providers = true;
        assert!(state.refuses_other_agents().is_none());
        assert!(State::default().refuses_other_agents().is_none());
        assert_eq!(state.task.started_helpers, 3);
    }

    #[test]
    fn writers_need_paths_of_their_own() {
        let mut state = with("orchestrated");
        state.settings.limits.writes = true;
        let writer = |path: &str| Request {
            paths: vec![path.to_string()],
            depth: 1,
            own_worktree: true,
            ..Request::default()
        };
        assert!(!state.admit("1", &writer("src")).unwrap().unwrap().read_only);
        assert!(state
            .admit("2", &writer("src/x.rs"))
            .unwrap_err()
            .contains("agent 1"));
        assert!(state.admit("2", &writer("srcs")).is_ok());
        // Without a worktree it only reads, so it is in nobody's way.
        let mut reader = writer("src");
        reader.own_worktree = false;
        assert!(state.admit("3", &reader).unwrap().unwrap().read_only);
    }

    #[test]
    fn helpers_share_their_limits() {
        let mut state = with("orchestrated");
        for id in ["1", "2", "3"] {
            state.admit(id, &work(id)).unwrap();
        }
        for _ in 0..16 {
            assert_eq!(state.refuse_call("1"), None);
        }
        assert!(state.refuse_call("1").unwrap().contains("16 tool calls"));
        assert_eq!(state.refuse_call("2"), None);
        assert_eq!(state.refuse_call("main"), None);
        // Room is kept for what the running ones have not reported.
        state.note_usage("1", 50_000, 6_500);
        assert!(state
            .admit("4", &work("4"))
            .unwrap_err()
            .contains("6500 of 10000"));
        state.note_usage("2", 9_000, 4_000);
        assert!(state.helpers["3"].stop.is_aborted());
        assert!(state.helpers["3"]
            .stopped
            .as_ref()
            .unwrap()
            .contains("10000 tokens"));
        // The conversation's own tokens are not the helpers'.
        state.note_usage("main", 90_000, 90_000);
        assert_eq!(state.helper_tokens(), 10_500);
        // The next task starts over but keeps who still runs.
        state.helpers.get_mut("1").unwrap().running = false;
        state.begin_task();
        assert_eq!(state.helpers.len(), 2);
        assert_eq!(state.task.started_helpers, 0);
    }

    #[test]
    fn a_task_has_a_number_of_helpers_and_a_budget() {
        let mut state = with("coordinated");
        for id in 0..6 {
            state.admit(&id.to_string(), &Request::default()).unwrap();
            state.helpers.get_mut(&id.to_string()).unwrap().running = false;
        }
        let full = state.admit("7", &Request::default()).unwrap_err();
        assert!(full.contains("6 were started"), "{full}");
        let mut state = with("coordinated");
        state.quota = Some(0.0);
        assert!(state.admit("1", &Request::default()).is_err());
        assert!(with("direct").admit("1", &Request::default()).is_err());
    }

    #[test]
    fn helpers_asking_at_once_share_the_last_places() {
        let state = Mutex::new(with("orchestrated"));
        let ask = &|id: usize| {
            let admitted = state
                .lock()
                .unwrap()
                .admit(&id.to_string(), &Request::default());
            admitted.is_ok()
        };
        let admitted = std::thread::scope(|scope| {
            let asking = (0..12).map(|id| scope.spawn(move || ask(id)));
            let asking = asking.collect::<Vec<_>>();
            asking
                .into_iter()
                .filter_map(|one| one.join().ok())
                .filter(|yes| *yes)
                .count()
        });
        assert_eq!(admitted, 6);
        assert_eq!(state.lock().unwrap().running(), 6);
    }

    #[test]
    fn auto_goes_up_step_by_step_and_only_with_parts_to_hand_on() {
        let mut state = with("auto");
        for _ in 0..10 {
            let failed = "error[E0308]: mismatched\n[exit code 101]";
            state.note_call(
                "main",
                "bash",
                r#"{"command":"cargo build"}"#,
                failed,
                false,
            );
            state.judge();
            assert_eq!(state.strategy(), Some(Direct));
        }
        let seen = state.snapshot();
        assert_eq!(
            (seen.compilation_failures, seen.verification_failures),
            (10, 10)
        );
        assert_eq!(seen.repeated_calls, 9);
        assert!((seen.error_recurrence - 0.9).abs() < 1e-9);
        assert!(state
            .admit("1", &work("a"))
            .unwrap_err()
            .contains("/mode auto"));
        state.task.units = (0..8)
            .map(|n| unit(&n.to_string(), &[], &[&format!("crates/{n}")]))
            .collect();
        assert_eq!(step(&mut state), Direct);
        assert_eq!(step(&mut state), Coordinated);
        assert!(state.note.take().unwrap().contains("one helper"));
        assert_eq!(step(&mut state), Coordinated);
        assert_eq!(step(&mut state), Orchestrated);
        // No new call, no new judgement.
        assert_eq!(state.judge(), None);
        for unit in &mut state.task.units {
            unit.done = true;
        }
        assert_eq!(step(&mut state), Orchestrated);
        assert_eq!(step(&mut state), Direct);
    }

    #[test]
    fn a_limit_ends_auto_at_once() {
        let mut state = with("auto");
        state.policy.current = Orchestrated;
        state.task.units = vec![unit("a", &[], &["a"]), unit("b", &[], &["b"])];
        state.quota = Some(0.0);
        assert_eq!(step(&mut state), Direct);
    }

    #[test]
    fn the_numbers_come_from_what_happened() {
        let mut state = with("auto");
        state.window_tokens = 1000;
        state.note_usage("main", 250, 100);
        state.task.units = vec![
            unit("a", &[], &["crates/a/x.rs"]),
            unit("b", &["a"], &["crates/b"]),
            unit("c", &["b"], &["crates/a/y.rs"]),
            unit("d", &[], &["crates/a"]),
            unit("e", &[], &[]),
        ];
        let edit = r#"{"path":"a.rs","old_string":"1","new_string":"2"}"#;
        state.note_call("main", "edit_file", edit, "ok", false);
        state.note_call("main", "read_file", r#"{"path":"b"}"#, "text", false);
        state.note_call("main", "read_file", r#"{"path":"b"}"#, "text", false);
        let seen = state.snapshot();
        assert!((seen.context_utilization - 0.25).abs() < 1e-9);
        assert_eq!((seen.files_touched, seen.tool_calls), (1, 3));
        assert_eq!((seen.repeated_calls, seen.tokens_consumed), (1, 100));
        assert!((seen.progress_rate - 2.0 / 3.0).abs() < 1e-9);
        // `d` shares crates/a with `a`, `e` names no paths.
        assert_eq!((seen.independent_subtasks, seen.dependency_depth), (1, 2));
        assert_eq!(seen.remaining_quota, None);
        // 5 of 10 parts, 2 of 6 modules (crates/a, crates/b), no checks.
        assert!((seen.estimated_complexity - (0.225 + 0.35 / 3.0)).abs() < 1e-9);
        // A helper's calls are not the conversation's.
        state.admit("1", &work("a")).unwrap_err();
        state.asked = Mode::parse("coordinated");
        state.admit("1", &work("a")).unwrap();
        state.note_call("1", "read_file", "{}", "x", false);
        assert_eq!(state.snapshot().tool_calls, 3);
        assert_eq!(state.snapshot().active_workers, 1);
    }

    #[test]
    fn a_plan_that_cannot_be_followed_is_refused() {
        let error = |units: &[Unit]| check_order(units).unwrap_err();
        let ring = [
            unit("a", &["b"], &[]),
            unit("b", &["a"], &[]),
            unit("c", &[], &[]),
        ];
        assert!(error(&ring).contains("wait for each other: a, b"));
        assert!(error(&[unit("a", &["x"], &[])]).contains("`x`"));
        assert!(error(&[unit("a", &[], &[]), unit("a", &[], &[])]).contains("two tasks"));
        assert!(check_order(&[unit("b", &["a"], &[]), unit("a", &[], &[])]).is_ok());
    }
}
