use std::env;
use std::io;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command as TokioCommand;
use tokio::runtime::Builder;
use tokio::time::timeout;

use crate::lane_events::{LaneEvent, ShipMergeMethod, ShipProvenance};
use crate::sandbox::{
    build_linux_sandbox_command, resolve_sandbox_status_for_request, FilesystemIsolationMode,
    SandboxStatus,
};
use crate::ConfigLoader;

/// Input schema for the built-in bash execution tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BashCommandInput {
    pub command: String,
    pub timeout: Option<u64>,
    pub description: Option<String>,
    #[serde(rename = "run_in_background")]
    pub run_in_background: Option<bool>,
    #[serde(rename = "dangerouslyDisableSandbox")]
    pub dangerously_disable_sandbox: Option<bool>,
    #[serde(rename = "namespaceRestrictions")]
    pub namespace_restrictions: Option<bool>,
    #[serde(rename = "isolateNetwork")]
    pub isolate_network: Option<bool>,
    #[serde(rename = "filesystemMode")]
    pub filesystem_mode: Option<FilesystemIsolationMode>,
    #[serde(rename = "allowedMounts")]
    pub allowed_mounts: Option<Vec<String>>,
}

/// Output returned from a bash tool invocation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BashCommandOutput {
    pub stdout: String,
    pub stderr: String,
    #[serde(rename = "rawOutputPath")]
    pub raw_output_path: Option<String>,
    pub interrupted: bool,
    #[serde(rename = "isImage")]
    pub is_image: Option<bool>,
    #[serde(rename = "backgroundTaskId")]
    pub background_task_id: Option<String>,
    #[serde(rename = "backgroundedByUser")]
    pub backgrounded_by_user: Option<bool>,
    #[serde(rename = "assistantAutoBackgrounded")]
    pub assistant_auto_backgrounded: Option<bool>,
    #[serde(rename = "dangerouslyDisableSandbox")]
    pub dangerously_disable_sandbox: Option<bool>,
    #[serde(rename = "returnCodeInterpretation")]
    pub return_code_interpretation: Option<String>,
    #[serde(rename = "noOutputExpected")]
    pub no_output_expected: Option<bool>,
    #[serde(rename = "structuredContent")]
    pub structured_content: Option<Vec<serde_json::Value>>,
    #[serde(rename = "persistedOutputPath")]
    pub persisted_output_path: Option<String>,
    #[serde(rename = "persistedOutputSize")]
    pub persisted_output_size: Option<u64>,
    #[serde(rename = "sandboxStatus")]
    pub sandbox_status: Option<SandboxStatus>,
}

thread_local! {
    // The model cannot supply this authorization in JSON. ConversationRuntime
    // installs it only after the explicit host permission check, and the shell
    // consumes it once before spawning, on the same execution thread.
    static HOST_APPROVAL: std::cell::RefCell<Option<(BashCommandInput, std::path::PathBuf)>> = const { std::cell::RefCell::new(None) };
}

/// While it lives, an approved call to run a command outside the sandbox
/// may do so (once, for that exact command, on this thread).
pub struct HostExecutionScope;

impl HostExecutionScope {
    #[must_use]
    pub fn for_authorized_call(tool_name: &str, input: &str) -> Self {
        let grant = if crate::permissions::is_host_execution_request(tool_name, input) {
            serde_json::from_str::<BashCommandInput>(input)
                .ok()
                .zip(env::current_dir().ok())
        } else {
            None
        };
        HOST_APPROVAL.with(|approval| *approval.borrow_mut() = grant);
        Self
    }
}

impl Drop for HostExecutionScope {
    fn drop(&mut self) {
        HOST_APPROVAL.with(|approval| *approval.borrow_mut() = None);
    }
}

fn consume_host_approval(input: &BashCommandInput, cwd: &std::path::Path) -> bool {
    HOST_APPROVAL.with(|approval| {
        approval
            .borrow_mut()
            .take()
            .is_some_and(|(approved, approved_cwd)| approved == *input && approved_cwd == cwd)
    })
}

/// Executes a shell command with the requested sandbox settings.
pub fn execute_bash(input: BashCommandInput) -> io::Result<BashCommandOutput> {
    let cwd = env::current_dir()?;
    // Rules of Engagement: refuse a command that reaches an out-of-scope
    // target before it runs (only when an engagement.json is present).
    if let Some(engagement) = crate::engagement::Engagement::load(&cwd) {
        if let Err(reason) = engagement.check(&input.command) {
            return Ok(scope_denied_output(&reason, &input));
        }
    }
    // With the sandbox switched off in settings every command already runs on
    // the host, so asking to leave the sandbox needs no separate approval.
    if input.dangerously_disable_sandbox == Some(true)
        && configured_sandbox_enabled(&cwd)
        && !consume_host_approval(&input, &cwd)
    {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,
            "host execution requires explicit approval for this exact command; ordinary Bash approvals do not authorize disabling the sandbox"));
    }
    let mut sandbox_status = sandbox_status_for_input(&input, &cwd)?;
    crate::sandbox_ask::before(&input.command, &cwd, &mut sandbox_status);

    if input.run_in_background.unwrap_or(false) {
        let command = prepare_command(&input.command, &cwd, &sandbox_status)?;
        let job_id =
            crate::background_jobs::global_background_jobs().start(command, &input.command)?;

        return Ok(BashCommandOutput {
            stdout: format!(
                "Started background job {job_id}. Use BashOutput(bash_id=\"{job_id}\") to read its output and KillShell(shell_id=\"{job_id}\") to stop it."
            ),
            stderr: String::new(),
            raw_output_path: None,
            interrupted: false,
            is_image: None,
            background_task_id: Some(job_id),
            backgrounded_by_user: Some(false),
            assistant_auto_backgrounded: Some(false),
            dangerously_disable_sandbox: input.dangerously_disable_sandbox,
            return_code_interpretation: None,
            no_output_expected: Some(true),
            structured_content: None,
            persisted_output_path: None,
            persisted_output_size: None,
            sandbox_status: Some(sandbox_status),
        });
    }

    let abort = TURN_ABORT.with(|signal| signal.borrow().clone());
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let (output, moved) =
        runtime.block_on(execute_bash_async(input, sandbox_status, cwd, abort))?;
    if let Some(moved) = moved {
        // The runtime goes along: it reads the command's output.
        std::thread::spawn(move || runtime.block_on(moved.follow()));
    }
    Ok(output)
}

/// A foreground command that was moved to the background while it ran.
struct MovedCommand {
    child: tokio::process::Child,
    output: [SharedBuf; 2],
    readers: [tokio::task::JoinHandle<()>; 2],
    job: crate::background_jobs::AdoptedJob,
}

impl MovedCommand {
    /// Hands its output to the job until it exits.
    async fn follow(mut self) {
        let status = loop {
            let ended = timeout(Duration::from_millis(200), self.child.wait()).await;
            self.pass_output();
            if let Ok(status) = ended {
                break status;
            }
        };
        let [stdout, stderr] = &mut self.readers;
        let _ = timeout(OUTPUT_GRACE, async {
            let _ = stdout.await;
            let _ = stderr.await;
        })
        .await;
        self.pass_output();
        self.job
            .finish(status.ok().and_then(|status| status.code()));
    }

    fn pass_output(&mut self) {
        for (stream, buf) in self.output.iter().enumerate() {
            self.job.append(stream, &taken(buf));
        }
    }
}

/// The result for a command the Rules-of-Engagement scope refused to run.
fn scope_denied_output(reason: &str, input: &BashCommandInput) -> BashCommandOutput {
    BashCommandOutput {
        stdout: String::new(),
        stderr: format!(
            "[ene] Refused by the Rules of Engagement: {reason}. The command was not run. \
             Stay within the authorised scope in engagement.json, or adjust that file if the \
             target is in fact in scope."
        ),
        raw_output_path: None,
        interrupted: true,
        is_image: None,
        background_task_id: None,
        backgrounded_by_user: None,
        assistant_auto_backgrounded: None,
        dangerously_disable_sandbox: input.dangerously_disable_sandbox,
        return_code_interpretation: Some("blocked".to_string()),
        no_output_expected: None,
        structured_content: None,
        persisted_output_path: None,
        persisted_output_size: None,
        sandbox_status: None,
    }
}

thread_local! {
    /// The abort signal of the turn running tools on this thread.
    static TURN_ABORT: std::cell::RefCell<Option<crate::HookAbortSignal>> =
        const { std::cell::RefCell::new(None) };
}

/// While it lives, shell commands run on this thread stop when `signal`
/// is aborted (Esc or Ctrl+C in the REPL, Stop in the desktop app).
pub struct TurnAbortScope(Option<crate::HookAbortSignal>);

impl TurnAbortScope {
    #[must_use]
    pub fn enter(signal: &crate::HookAbortSignal) -> Self {
        Self(TURN_ABORT.with(|current| current.replace(Some(signal.clone()))))
    }
}

impl Drop for TurnAbortScope {
    fn drop(&mut self) {
        let previous = self.0.take();
        TURN_ABORT.with(|current| *current.borrow_mut() = previous);
    }
}

/// Whether the turn running tools on this thread was stopped (Esc,
/// Ctrl+C, Stop), for tools that run long processes of their own.
#[must_use]
pub fn turn_aborted() -> bool {
    TURN_ABORT.with(|signal| {
        signal
            .borrow()
            .as_ref()
            .is_some_and(crate::HookAbortSignal::is_aborted)
    })
}

/// The abort signal of the turn running tools on this thread, for work
/// that starts a turn of its own (a sub-agent stops with its parent).
#[must_use]
pub fn current_turn_abort() -> Option<crate::HookAbortSignal> {
    TURN_ABORT.with(|signal| signal.borrow().clone())
}

/// The no-output (idle) ceiling, in milliseconds, for a foreground command
/// that did not set its own `timeout`. Without any deadline such a command can
/// hang the turn for ever — a scanner or brute force wedged on an unresponsive
/// target, a server started in the foreground — because nothing is in state
/// `T`, so [`stopped_too_long`] never fires. The ceiling is the backstop; it is
/// measured from the command's last byte of output (see [`output_idle_for`]),
/// so a job that keeps printing is never cut off. Long silent jobs should use
/// `run_in_background` or set an explicit `timeout`. `ENE_BASH_MAX_SECS`
/// overrides the default; `0` removes the ceiling (the old behaviour). An
/// explicit `timeout` always wins and stays a hard wall-clock limit.
fn default_command_ceiling_ms() -> Option<u64> {
    const DEFAULT_SECS: u64 = 600;
    let secs = match std::env::var("ENE_BASH_MAX_SECS") {
        Ok(value) => value.trim().parse::<u64>().unwrap_or(DEFAULT_SECS),
        Err(_) => DEFAULT_SECS,
    };
    (secs > 0).then_some(secs * 1000)
}

/// How long a foreground command with no `timeout` of its own may print
/// nothing before it goes on as a background job, so the turn can go on too.
/// `ENE_BASH_BACKGROUND_SECS` overrides it; `0` never moves a command.
fn background_after() -> Option<Duration> {
    const DEFAULT_SECS: u64 = 120;
    let secs = std::env::var("ENE_BASH_BACKGROUND_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SECS);
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// Resolves once `stdout` and `stderr` together have gone `idle` without a
/// single new byte: the progress-aware safety deadline for a foreground
/// command with no `timeout` of its own (see [`default_command_ceiling_ms`]).
/// Any new output resets the clock, so a command that keeps printing runs on
/// and only a genuinely stalled one trips it.
async fn output_idle_for(stdout: &SharedBuf, stderr: &SharedBuf, idle: Duration) {
    let poll = idle
        .min(Duration::from_millis(250))
        .max(Duration::from_millis(10));
    let total = || {
        let out = stdout.lock().map(|buf| buf.len()).unwrap_or(0);
        let err = stderr.lock().map(|buf| buf.len()).unwrap_or(0);
        out + err
    };
    let mut last_len = total();
    let mut last_change = std::time::Instant::now();
    loop {
        tokio::time::sleep(poll).await;
        let now_len = total();
        if now_len != last_len {
            last_len = now_len;
            last_change = std::time::Instant::now();
        } else if last_change.elapsed() >= idle {
            return;
        }
    }
}

/// Why a command was ended early.
enum Ended {
    /// It ran past its deadline: the explicit `timeout`, or — when it set none
    /// — ene's [`default_command_ceiling_ms`] safety ceiling.
    Timeout,
    Stopped,
    /// Its whole process group sat stopped (SIGTTIN/SIGTTOU/SIGSTOP, state
    /// `T`) long enough to count as wedged — almost always a program waiting
    /// to read from a terminal ene does not provide. ene killed it rather
    /// than wait forever on a command with no timeout.
    StuckStopped,
}

/// Resolves when `abort` is set; never without one.
pub(crate) async fn aborted(abort: Option<crate::HookAbortSignal>) {
    let Some(abort) = abort else {
        return std::future::pending().await;
    };
    while !abort.is_aborted() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Resolves once the command's whole process group has sat *stopped* (every
/// live member in state `T`) without interruption for [`STUCK_GRACE`]. That
/// is the signature of a program wedged on a terminal read it can never
/// satisfy (a passphrase prompt with no TTY, a write blocked by SIGTTOU): it
/// makes no progress and never exits, so a command with no timeout would hang
/// the turn forever. `setsid` prevents the common case up front; this is the
/// backstop for what slips through (background jobs, platforms without
/// `setsid`, the write side). It never fires on a running or sleeping group,
/// so a long build or a genuine wait is untouched. Linux only (reads /proc);
/// elsewhere it waits forever and changes nothing.
#[cfg(target_os = "linux")]
async fn stopped_too_long(pid: Option<u32>) {
    const POLL: Duration = Duration::from_secs(1);
    /// How long the group must stay fully stopped before ene gives up on it.
    const STUCK_GRACE: Duration = Duration::from_secs(10);
    let Some(pgid) = pid.and_then(|pid| i32::try_from(pid).ok()) else {
        return std::future::pending().await;
    };
    let mut stopped_since: Option<std::time::Instant> = None;
    loop {
        tokio::time::sleep(POLL).await;
        if group_fully_stopped(pgid) {
            let since = stopped_since.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() >= STUCK_GRACE {
                return;
            }
        } else {
            stopped_since = None;
        }
    }
}

#[cfg(not(target_os = "linux"))]
async fn stopped_too_long(_pid: Option<u32>) {
    std::future::pending().await
}

/// Whether every live member of process group `pgid` is stopped (state `T`),
/// and there is at least one. A mix of states, or any runnable/sleeping
/// member, means the group is still doing something and returns `false`.
#[cfg(target_os = "linux")]
fn group_fully_stopped(pgid: i32) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    let mut found = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.parse::<i32>().is_err() {
            continue; // not a pid directory
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue; // the process is gone, or not ours to read
        };
        // Fields after the final ')' are space-separated and free of the comm
        // field's parentheses: state (3), ppid (4), pgrp (5), ...
        let Some(after_comm) = stat.rsplit_once(')').map(|(_, rest)| rest.trim_start()) else {
            continue;
        };
        let mut fields = after_comm.split_whitespace();
        let state = fields.next();
        let _ppid = fields.next();
        let pgrp = fields.next().and_then(|value| value.parse::<i32>().ok());
        if pgrp != Some(pgid) {
            continue;
        }
        found = true;
        if state != Some("T") {
            return false;
        }
    }
    found
}

/// Signals the command's whole process group (the shell and everything it
/// started), so a stopped command does not leave children running.
#[cfg(unix)]
pub(crate) fn signal_group(pid: Option<u32>, kill: bool) {
    let Some(pid) = pid
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(rustix::process::Pid::from_raw)
    else {
        return;
    };
    let signal = if kill {
        rustix::process::Signal::KILL
    } else {
        rustix::process::Signal::TERM
    };
    let _ = rustix::process::kill_process_group(pid, signal);
}

#[cfg(not(unix))]
pub(crate) fn signal_group(_pid: Option<u32>, _kill: bool) {}

/// Detect git push to main and emit ship provenance event
fn detect_and_emit_ship_prepared(command: &str) {
    let trimmed = command.trim();
    // Simple detection: git push with main/master
    if trimmed.contains("git push") && (trimmed.contains("main") || trimmed.contains("master")) {
        // Emit ship.prepared event
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let provenance = ShipProvenance {
            source_branch: get_current_branch().unwrap_or_else(|| "unknown".to_string()),
            base_commit: get_head_commit().unwrap_or_default(),
            commit_count: 0, // Would need to calculate from range
            commit_range: "unknown..HEAD".to_string(),
            merge_method: ShipMergeMethod::DirectPush,
            actor: get_git_actor().unwrap_or_else(|| "unknown".to_string()),
            pr_number: None,
        };
        let _event = LaneEvent::ship_prepared(format!("{now}"), &provenance);
        // Log to stderr as interim routing before event stream integration
        eprintln!(
            "[ship.prepared] branch={} -> main, commits={}, actor={}",
            provenance.source_branch, provenance.commit_count, provenance.actor
        );
    }
}

fn get_current_branch() -> Option<String> {
    let output = crate::git_command(std::path::Path::new("."), &["branch", "--show-current"])
        .output()
        .ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        None
    }
}

fn get_head_commit() -> Option<String> {
    let output = crate::git_command(std::path::Path::new("."), &["rev-parse", "--short", "HEAD"])
        .output()
        .ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        None
    }
}

fn get_git_actor() -> Option<String> {
    let name = crate::git_command(std::path::Path::new("."), &["config", "user.name"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())?;
    Some(name)
}

async fn execute_bash_async(
    input: BashCommandInput,
    sandbox_status: SandboxStatus,
    cwd: std::path::PathBuf,
    abort: Option<crate::HookAbortSignal>,
) -> io::Result<(BashCommandOutput, Option<MovedCommand>)> {
    // Detect and emit ship provenance for git push operations
    detect_and_emit_ship_prepared(&input.command);

    let mut command = prepare_tokio_command(&input.command, &cwd, &sandbox_status)?;
    // Give the command its own process group so stop_group/KillShell reach
    // everything it starts. When prepare_command wrapped it in `setsid` the new
    // session already is that group (and the leader keeps our child's pid, so
    // group signalling still works) — calling process_group(0) on top would
    // make `setsid` a group leader and force it to fork, so we skip it there.
    #[cfg(unix)]
    if setsid_bin().is_none() {
        command.process_group(0);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    // The command may outlive this thread (see `MovedCommand`).
    let runtime = tokio::runtime::Handle::current();
    let mut child = crate::spawner::spawn_lasting(move || {
        let _runtime = runtime.enter();
        command.spawn()
    })?;
    let started = std::time::Instant::now();
    let pid = child.id();
    // The output is read on its own tasks, and the command counts as done
    // when the shell exits, not when its output closes: a program started
    // in the background (`./server &`) keeps the pipes open for as long as
    // it runs, and waiting for them hung the turn for hours.
    let (stdout_buf, stdout_reader) = drain(child.stdout.take());
    let (stderr_buf, stderr_reader) = drain(child.stderr.take());
    // An explicit timeout is a hard wall-clock limit. With none, a command
    // still gets a safety deadline so it can never hang the turn for ever —
    // but a progress-aware one: it fires only after the command has produced
    // no output for the ceiling, so a long job that is still writing (a build,
    // a scan printing hits) runs on, while one truly wedged (asleep on an
    // unresponsive target, nothing in state `T`) is stopped.
    let ceiling_ms = default_command_ceiling_ms();
    let idle_stdout = stdout_buf.clone();
    let idle_stderr = stderr_buf.clone();
    let deadline = async {
        match input.timeout {
            Some(timeout_ms) => tokio::time::sleep(Duration::from_millis(timeout_ms)).await,
            None => match ceiling_ms {
                Some(idle_ms) => {
                    output_idle_for(&idle_stdout, &idle_stderr, Duration::from_millis(idle_ms))
                        .await;
                }
                None => std::future::pending().await,
            },
        }
    };
    let background_after = background_after().filter(|_| input.timeout.is_none());
    let quiet = async {
        match background_after {
            Some(after) => output_idle_for(&stdout_buf, &stderr_buf, after).await,
            None => std::future::pending().await,
        }
    };
    let ended = tokio::select! {
        status = child.wait() => Some((status?, None)),
        () = deadline => Some((stop_group(pid, &mut child).await?, Some(Ended::Timeout))),
        () = aborted(abort) => Some((stop_group(pid, &mut child).await?, Some(Ended::Stopped))),
        () = stopped_too_long(pid) => Some((stop_group(pid, &mut child).await?, Some(Ended::StuckStopped))),
        () = quiet => None,
    };
    let Some((status, ended)) = ended else {
        let job = crate::background_jobs::global_background_jobs().adopt(
            pid.unwrap_or_default(),
            &input.command,
            started,
        );
        let output = moved_output(
            &input,
            job.id(),
            background_after.unwrap_or_default(),
            (&taken(&stdout_buf), &taken(&stderr_buf)),
            sandbox_status,
        );
        let moved = MovedCommand {
            child,
            output: [stdout_buf, stderr_buf],
            readers: [stdout_reader, stderr_reader],
            job,
        };
        return Ok((output, Some(moved)));
    };
    if let (Some(Ended::Timeout), Some(timeout_ms)) = (&ended, input.timeout) {
        return Ok((timeout_output(&input, timeout_ms, sandbox_status), None));
    }
    let output_closed = timeout(OUTPUT_GRACE, async {
        let _ = stdout_reader.await;
        let _ = stderr_reader.await;
    })
    .await
    .is_ok();
    let interrupted = ended.is_some();
    let stdout = truncate_output(&String::from_utf8_lossy(&taken(&stdout_buf)));
    let mut stderr = truncate_output(&String::from_utf8_lossy(&taken(&stderr_buf)));
    if !output_closed {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str(BACKGROUND_HOLDS_OUTPUT_NOTE);
    }
    if interrupted {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        let note = match &ended {
            Some(Ended::StuckStopped) => {
                "[ene] This command sat stopped (SIGTTIN/SIGTTOU) and made no progress, \
                 so ene killed it. It was almost certainly waiting to read from a terminal \
                 that is not available here (e.g. a password prompt). Re-run it \
                 non-interactively: pass the secret with a flag, a file, or stdin, or use a \
                 tool that does not prompt. For ssh/scp or git over ssh, set \
                 ENE_SSH_PASSWORD=… on the command and ene answers the password prompt \
                 for you; for sudo, run `sudo -A …` with ENE_SUDO_PASSWORD=… set."
                    .to_string()
            }
            // Reached only without an explicit timeout (that case returned
            // above): the progress-aware safety ceiling tripped.
            Some(Ended::Timeout) => format!(
                "[ene] This command produced no output for {}s and had not finished, so ene \
                 stopped it — it was most likely wedged (e.g. a scan or brute force stalled on \
                 an unresponsive target), and the turn would otherwise have hung. If it is meant \
                 to run long, start it with run_in_background and poll its output; or pass an \
                 explicit timeout for a longer foreground wait. (A command that keeps printing \
                 is never cut off; set ENE_BASH_MAX_SECS to change the idle ceiling, 0 to \
                 remove it.)",
                ceiling_ms.unwrap_or(0) / 1000
            ),
            _ => "[ene] The user stopped this command.".to_string(),
        };
        stderr.push_str(&note);
    }
    if sandbox_status.active {
        if let Some(note) = hidden_device_note(&input.command) {
            if !stderr.is_empty() && !stderr.ends_with('\n') {
                stderr.push('\n');
            }
            stderr.push_str(&note);
        }
    }
    let asked = crate::sandbox_ask::after(&input.command, &stderr, &cwd, &sandbox_status);
    if let Some(note) = &asked {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str(note);
    }
    if sandbox_status.active && status.code() != Some(0) && asked.is_none() {
        if let Some(note) = sandbox_block_note(&stderr) {
            if !stderr.is_empty() && !stderr.ends_with('\n') {
                stderr.push('\n');
            }
            stderr.push_str(note);
        }
    }
    if status.code() != Some(0) {
        if let Some(note) = no_terminal_note(&stdout, &stderr) {
            if !stderr.is_empty() && !stderr.ends_with('\n') {
                stderr.push('\n');
            }
            stderr.push_str(note);
        }
    }
    let no_output_expected = Some(stdout.trim().is_empty() && stderr.trim().is_empty());
    let return_code_interpretation = status.code().and_then(|code| {
        if code == 0 {
            None
        } else {
            Some(format!("exit_code:{code}"))
        }
    });

    let output = BashCommandOutput {
        stdout,
        stderr,
        raw_output_path: None,
        interrupted,
        is_image: None,
        background_task_id: None,
        backgrounded_by_user: None,
        assistant_auto_backgrounded: None,
        dangerously_disable_sandbox: input.dangerously_disable_sandbox,
        return_code_interpretation,
        no_output_expected,
        structured_content: None,
        persisted_output_path: None,
        persisted_output_size: None,
        sandbox_status: Some(sandbox_status),
    };
    Ok((output, None))
}

/// The result of a command that goes on as background job `job`, with what
/// it had printed (`printed`: stdout, stderr).
fn moved_output(
    input: &BashCommandInput,
    job: &str,
    quiet_for: Duration,
    printed: (&[u8], &[u8]),
    sandbox_status: SandboxStatus,
) -> BashCommandOutput {
    let mut stderr = truncate_output(&String::from_utf8_lossy(printed.1));
    if !stderr.is_empty() && !stderr.ends_with('\n') {
        stderr.push('\n');
    }
    stderr.push_str(&format!(
        "[ene] This command has not finished and printed nothing for {}s, so it now runs in the \
         background as {job}: nothing was lost, and you are notified when it exits. Go on with \
         other work, or wait for it with BashOutput(bash_id=\"{job}\"). If it is a search or a \
         script of yours that may take far too long, stop it with KillShell(shell_id=\"{job}\") \
         and use a faster method.",
        quiet_for.as_secs()
    ));
    BashCommandOutput {
        stdout: truncate_output(&String::from_utf8_lossy(printed.0)),
        stderr,
        raw_output_path: None,
        interrupted: false,
        is_image: None,
        background_task_id: Some(job.to_string()),
        backgrounded_by_user: Some(false),
        assistant_auto_backgrounded: Some(true),
        dangerously_disable_sandbox: input.dangerously_disable_sandbox,
        return_code_interpretation: None,
        no_output_expected: Some(false),
        structured_content: None,
        persisted_output_path: None,
        persisted_output_size: None,
        sandbox_status: Some(sandbox_status),
    }
}

/// Asks the command's process group to end, then kills it if it has not
/// within three seconds, and returns how the shell exited.
async fn stop_group(
    pid: Option<u32>,
    child: &mut tokio::process::Child,
) -> io::Result<std::process::ExitStatus> {
    signal_group(pid, false);
    if let Ok(result) = timeout(Duration::from_secs(3), child.wait()).await {
        return result;
    }
    signal_group(pid, true);
    child.wait().await
}

/// How long the output may stay open after the shell has exited.
const OUTPUT_GRACE: Duration = Duration::from_secs(1);

const BACKGROUND_HOLDS_OUTPUT_NOTE: &str = "[ene] The command finished, but a program it started in the background (`&`) still holds its output open, so ene stopped reading it; the program keeps running. To start a long-running program, use run_in_background, or redirect its output: `prog > /tmp/prog.log 2>&1 &`.";

type SharedBuf = std::sync::Arc<std::sync::Mutex<Vec<u8>>>;

/// Reads `pipe` to its end on a task, into a buffer that can be taken
/// before the end comes.
fn drain<R>(pipe: Option<R>) -> (SharedBuf, tokio::task::JoinHandle<()>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    use tokio::io::AsyncReadExt;
    let buf = SharedBuf::default();
    let sink = buf.clone();
    let reader = tokio::spawn(async move {
        let Some(mut pipe) = pipe else { return };
        let mut chunk = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            if let Ok(mut sink) = sink.lock() {
                sink.extend_from_slice(&chunk[..n]);
            }
        }
    });
    (buf, reader)
}

fn taken(buf: &SharedBuf) -> Vec<u8> {
    buf.lock()
        .map(|mut buf| std::mem::take(&mut *buf))
        .unwrap_or_default()
}

fn timeout_output(
    input: &BashCommandInput,
    timeout_ms: u64,
    sandbox_status: SandboxStatus,
) -> BashCommandOutput {
    let is_test = is_test_command(&input.command);
    let return_code_interpretation = if is_test { "test.hung" } else { "timeout" };
    BashCommandOutput {
        stdout: String::new(),
        stderr: format!("Command exceeded timeout of {timeout_ms} ms"),
        raw_output_path: None,
        interrupted: true,
        is_image: None,
        background_task_id: None,
        backgrounded_by_user: None,
        assistant_auto_backgrounded: None,
        dangerously_disable_sandbox: input.dangerously_disable_sandbox,
        return_code_interpretation: Some(String::from(return_code_interpretation)),
        no_output_expected: Some(true),
        structured_content: Some(vec![test_timeout_provenance(
            &input.command,
            timeout_ms,
            is_test,
        )]),
        persisted_output_path: None,
        persisted_output_size: None,
        sandbox_status: Some(sandbox_status),
    }
}

fn is_test_command(command: &str) -> bool {
    let normalized = command
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    normalized.contains("cargo test")
        || normalized.contains("cargo nextest")
        || normalized.contains("npm test")
        || normalized.contains("pnpm test")
        || normalized.contains("yarn test")
        || normalized.contains("pytest")
}

fn test_timeout_provenance(
    command: &str,
    timeout_ms: u64,
    classified_as_test_hang: bool,
) -> serde_json::Value {
    json!({
        "event": if classified_as_test_hang { "test.hung" } else { "command.timeout" },
        "failureClass": if classified_as_test_hang { "test_hang" } else { "timeout" },
        "data": {
            "command": command,
            "timeoutMs": timeout_ms,
            "provenance": "bash.timeout",
            "classification": if classified_as_test_hang { "test.hung" } else { "timeout" }
        }
    })
}

/// Whether the settings ask for the shell sandbox (the default). Settings
/// that cannot be read count as enabled, so an error never skips approval.
pub fn configured_sandbox_enabled(cwd: &std::path::Path) -> bool {
    ConfigLoader::default_for(cwd)
        .load()
        .map_or(true, |config| {
            config
                .sandbox()
                .resolve_request(None, None, None, None, None)
                .enabled
        })
}

fn sandbox_status_for_input(
    input: &BashCommandInput,
    cwd: &std::path::Path,
) -> io::Result<SandboxStatus> {
    let config = ConfigLoader::default_for(cwd)
        .load()
        .map_err(|error| io::Error::other(format!("cannot load sandbox settings: {error}")))?
        .sandbox()
        .clone();
    let baseline = config.resolve_request(None, None, None, None, None);
    validate_sandbox_overrides(input, &baseline)?;
    // `sandbox.excludedCommands` run on the host, as the user configured;
    // ordinary Bash permissions still apply to them.
    let excluded = config.excludes(&input.command).then_some(false);
    let request = config.resolve_request(
        excluded.or(input.dangerously_disable_sandbox.map(|disabled| !disabled)),
        input.namespace_restrictions,
        input.isolate_network,
        input.filesystem_mode,
        input.allowed_mounts.clone(),
    );
    Ok(resolve_sandbox_status_for_request(&request, cwd))
}

fn validate_sandbox_overrides(
    input: &BashCommandInput,
    baseline: &crate::sandbox::SandboxRequest,
) -> io::Result<()> {
    if !baseline.enabled || input.dangerously_disable_sandbox == Some(true) {
        return Ok(());
    }
    let weaker_filesystem = match input.filesystem_mode {
        Some(FilesystemIsolationMode::Off) => {
            baseline.filesystem_mode != FilesystemIsolationMode::Off
        }
        Some(FilesystemIsolationMode::AllowList) => {
            baseline.filesystem_mode == FilesystemIsolationMode::WorkspaceOnly
        }
        _ => false,
    };
    if (input.namespace_restrictions == Some(false) && baseline.namespace_restrictions)
        || (input.isolate_network == Some(false) && baseline.network_isolation)
        || weaker_filesystem
        || input
            .allowed_mounts
            .as_ref()
            .is_some_and(|mounts| *mounts != baseline.allowed_mounts)
    {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,
            "tool arguments cannot weaken configured sandbox protections or change allowedMounts; request explicit host approval with dangerouslyDisableSandbox=true"));
    }
    Ok(())
}

/// The shell the model's commands run in: bash when it is installed, as
/// the tool's name promises (Claude Code runs bash too), else `sh`. On
/// systems where `sh` is dash, models' bash syntax (`<(...)`, `[[ ]]`,
/// arrays, `{a,b}`) failed: Qwen's `diff <(…)` got "Syntax error: \"(\"
/// unexpected".
#[must_use]
pub fn shell_program() -> &'static str {
    static SHELL: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    SHELL.get_or_init(|| {
        let on_path = std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("bash").is_file()));
        if on_path || std::path::Path::new("/bin/bash").is_file() {
            "bash"
        } else {
            "sh"
        }
    })
}

/// Path to the `setsid(1)` helper, if present, resolved once.
///
/// Running a command through `setsid` puts it in a brand-new session with no
/// controlling terminal. That matters because a program which reads a secret
/// straight from `/dev/tty` — `unzip -P`, `7z`, `gpg`, `ssh` with no askpass —
/// is, under a bare `process_group(0)`, a *background* process group on ene's
/// terminal: its `/dev/tty` read raises SIGTTIN, the process stops (state `T`),
/// `child.wait()` never returns, and a command with no timeout wedges the turn
/// forever (observed hanging `unzip` on an encrypted archive). With no
/// controlling terminal the `/dev/tty` open fails fast and the program errors
/// out instead of hanging. `setsid` is util-linux, effectively always present
/// on Linux/WSL; where it is missing (e.g. stock macOS) we fall back to the
/// plain process group and keep the previous behaviour.
#[cfg(unix)]
fn setsid_bin() -> Option<&'static str> {
    use std::sync::OnceLock;
    static SETSID: OnceLock<Option<&'static str>> = OnceLock::new();
    *SETSID.get_or_init(|| {
        for candidate in ["/usr/bin/setsid", "/bin/setsid"] {
            if std::path::Path::new(candidate).is_file() {
                return Some(candidate);
            }
        }
        // Fall back to a PATH lookup.
        if let Ok(path) = env::var("PATH") {
            for dir in env::split_paths(&path) {
                if dir.join("setsid").is_file() {
                    return Some("setsid");
                }
            }
        }
        None
    })
}

#[cfg(not(unix))]
fn setsid_bin() -> Option<&'static str> {
    None
}

fn prepare_command(
    command: &str,
    cwd: &std::path::Path,
    sandbox_status: &SandboxStatus,
) -> io::Result<Command> {
    // The program + args we actually want to run, before any setsid wrapper,
    // plus any environment the sandbox launcher needs.
    let (program, args, launcher_env): (
        std::ffi::OsString,
        Vec<std::ffi::OsString>,
        Vec<(String, String)>,
    ) = if let Some(launcher) = build_linux_sandbox_command(command, cwd, sandbox_status)? {
        (
            launcher.program.into(),
            launcher.args.into_iter().map(Into::into).collect(),
            launcher.env.into_iter().collect(),
        )
    } else {
        (
            shell_program().into(),
            vec!["-c".into(), command.into()],
            Vec::new(),
        )
    };

    // Detach from the controlling terminal via `setsid -w` when available, so a
    // /dev/tty passphrase prompt fails fast instead of stopping the child with
    // SIGTTIN and hanging the turn (see [`setsid_bin`]). `-w` makes setsid
    // propagate the program's exit status. Our spawned child is never a process
    // group leader, so setsid execs in place rather than forking, keeping the
    // program on our child's pid — group signalling (stop_group/KillShell) and
    // exit-code capture both keep working.
    let mut prepared = match setsid_bin() {
        Some(setsid) => {
            let mut prepared = Command::new(setsid);
            prepared.arg("-w").arg(program).args(args);
            prepared
        }
        None => {
            let mut prepared = Command::new(program);
            prepared.args(args);
            prepared
        }
    };
    prepared.envs(launcher_env);
    // No terminal to type an SSH key passphrase on: ssh asks through ene.
    prepared
        .current_dir(cwd)
        .stdin(Stdio::null())
        .envs(crate::askpass::child_env());
    Ok(prepared)
}

fn prepare_tokio_command(
    command: &str,
    cwd: &std::path::Path,
    sandbox_status: &SandboxStatus,
) -> io::Result<TokioCommand> {
    let prepared = prepare_command(command, cwd, sandbox_status)?;
    let mut command = TokioCommand::from(prepared);
    command.kill_on_drop(true);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::BashCommandInput;

    fn execute_bash(input: BashCommandInput) -> std::io::Result<super::BashCommandOutput> {
        let _scope = super::HostExecutionScope::for_authorized_call(
            "bash",
            &serde_json::to_string(&input).unwrap(),
        );
        super::execute_bash(input)
    }
    use crate::sandbox::FilesystemIsolationMode;

    fn host_input() -> BashCommandInput {
        serde_json::from_value(
            serde_json::json!({"command":"printf approved", "dangerouslyDisableSandbox":true}),
        )
        .unwrap()
    }

    /// Points `ENE_CONFIG_HOME` at an empty folder for the test's lifetime,
    /// so the user's own settings (say, the sandbox switched off) cannot leak in.
    struct IsolatedConfigHome {
        _lock: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
        dir: std::path::PathBuf,
    }

    impl IsolatedConfigHome {
        fn new() -> Self {
            let lock = crate::test_env_lock();
            let dir = std::env::temp_dir().join(format!(
                "ene-bash-config-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_nanos())
            ));
            std::fs::create_dir_all(dir.join(".ene")).unwrap();
            let previous = std::env::var_os("ENE_CONFIG_HOME");
            std::env::set_var("ENE_CONFIG_HOME", dir.join(".ene"));
            Self {
                _lock: lock,
                previous,
                dir,
            }
        }
    }

    impl Drop for IsolatedConfigHome {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var("ENE_CONFIG_HOME", value),
                None => std::env::remove_var("ENE_CONFIG_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn stopping_the_turn_ends_the_command_and_its_children() {
        let _config = IsolatedConfigHome::new();
        let marker = std::env::temp_dir().join(format!("ene-stop-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let input: BashCommandInput = serde_json::from_value(serde_json::json!({
            "command": format!("(sleep 3; touch {}) & sleep 30", marker.display()),
            "dangerouslyDisableSandbox": true
        }))
        .unwrap();
        let signal = crate::HookAbortSignal::new();
        let stopper = signal.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            stopper.abort();
        });
        let started = std::time::Instant::now();
        let output = {
            let _scope = super::TurnAbortScope::enter(&signal);
            execute_bash(input).expect("runs")
        };
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(output.interrupted);
        assert!(
            output.stderr.contains("The user stopped this command"),
            "{}",
            output.stderr
        );
        // The background child was in the same group and was stopped too.
        std::thread::sleep(std::time::Duration::from_secs(4));
        assert!(!marker.exists(), "child kept running after Stop");
    }

    #[test]
    fn a_program_left_running_in_the_background_does_not_hang_the_command() {
        let _config = IsolatedConfigHome::new();
        let input: BashCommandInput = serde_json::from_value(serde_json::json!({
            "command": "sleep 30 & echo started",
            "dangerouslyDisableSandbox": true
        }))
        .unwrap();
        let started = std::time::Instant::now();
        let output = execute_bash(input).expect("runs");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(output.stdout.trim(), "started");
        assert!(!output.interrupted);
        assert!(
            output.stderr.contains("still holds its output open"),
            "{}",
            output.stderr
        );
    }

    #[test]
    fn commands_run_in_bash_when_it_is_installed() {
        if super::shell_program() != "bash" {
            return;
        }
        let _config = IsolatedConfigHome::new();
        let input: BashCommandInput = serde_json::from_value(serde_json::json!({
            "command": "diff <(echo a) <(echo a) && [[ -n x ]] && echo {one,two}",
            "dangerouslyDisableSandbox": true
        }))
        .unwrap();
        let output = execute_bash(input).expect("runs");
        assert_eq!(output.stdout.trim(), "one two", "{}", output.stderr);
    }

    #[test]
    fn host_execution_requires_exact_single_use_approval() {
        let _config = IsolatedConfigHome::new();
        let input = host_input();
        assert_eq!(
            super::execute_bash(input.clone()).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let cwd = std::env::current_dir().unwrap();
        {
            let _scope = super::HostExecutionScope::for_authorized_call(
                "bash",
                &serde_json::to_string(&input).unwrap(),
            );
            let mut different = input.clone();
            different.command.push_str("; printf extra");
            assert!(!super::consume_host_approval(&different, &cwd));
            assert!(!super::consume_host_approval(&input, &cwd));
        }
        {
            let _scope = super::HostExecutionScope::for_authorized_call(
                "bash",
                &serde_json::to_string(&input).unwrap(),
            );
            assert!(!super::consume_host_approval(
                &input,
                &cwd.join("different")
            ));
        }
        {
            let _scope = super::HostExecutionScope::for_authorized_call(
                "bash",
                &serde_json::to_string(&input).unwrap(),
            );
            let output = super::execute_bash(input.clone()).unwrap();
            assert_eq!(output.stdout, "approved");
            assert!(!output.sandbox_status.unwrap().enabled);
            assert!(super::execute_bash(input.clone()).is_err());
        }
        {
            let _scope = super::HostExecutionScope::for_authorized_call(
                "bash",
                &serde_json::to_string(&input).unwrap(),
            );
        }
        assert!(super::execute_bash(input).is_err());
    }

    #[test]
    fn model_cannot_weaken_sandbox_with_tool_arguments() {
        let mut baseline =
            crate::sandbox::SandboxConfig::default().resolve_request(None, None, None, None, None);
        baseline.network_isolation = true;
        for change in [
            serde_json::json!({"namespaceRestrictions":false}),
            serde_json::json!({"isolateNetwork":false}),
            serde_json::json!({"filesystemMode":"off"}),
            serde_json::json!({"filesystemMode":"allow-list"}),
            serde_json::json!({"allowedMounts":["/"]}),
        ] {
            let mut value = serde_json::json!({"command":"true"});
            value
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            let input = serde_json::from_value(value).unwrap();
            assert!(super::validate_sandbox_overrides(&input, &baseline).is_err());
        }
    }

    #[test]
    fn executes_simple_command() {
        let output = execute_bash(BashCommandInput {
            command: String::from("printf 'hello'"),
            timeout: Some(1_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(false),
            namespace_restrictions: None,
            isolate_network: Some(false),
            filesystem_mode: Some(FilesystemIsolationMode::WorkspaceOnly),
            allowed_mounts: None,
        });
        let output = match output {
            Ok(output) => output,
            Err(error) if error.to_string().contains("sandbox unavailable") => {
                // Hosts without Bubblewrap/namespaces must fail closed.
                return;
            }
            Err(error) => panic!("bash command failed: {error}"),
        };

        assert_eq!(output.stdout, "hello");
        assert!(!output.interrupted);
        assert!(output.sandbox_status.is_some());
    }

    #[test]
    fn disables_sandbox_when_requested() {
        let output = execute_bash(BashCommandInput {
            command: String::from("printf 'hello'"),
            timeout: Some(1_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(true),
            namespace_restrictions: None,
            isolate_network: None,
            filesystem_mode: None,
            allowed_mounts: None,
        })
        .expect("bash command should execute");

        assert!(!output.sandbox_status.expect("sandbox status").enabled);
    }

    #[test]
    fn timed_out_test_command_is_classified_as_hung_test_with_provenance() {
        let output = execute_bash(BashCommandInput {
            command: String::from("sleep 1 # cargo test slow_case"),
            timeout: Some(1),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(true),
            namespace_restrictions: None,
            isolate_network: Some(false),
            filesystem_mode: Some(FilesystemIsolationMode::WorkspaceOnly),
            allowed_mounts: None,
        })
        .expect("bash command should return structured timeout");

        assert!(output.interrupted);
        assert_eq!(
            output.return_code_interpretation.as_deref(),
            Some("test.hung")
        );
        let structured = output.structured_content.expect("structured content");
        assert_eq!(structured[0]["event"], "test.hung");
        assert_eq!(structured[0]["data"]["provenance"], "bash.timeout");
    }

    #[test]
    fn prevents_stdin_hangs_by_redirecting_to_null() {
        let output = execute_bash(BashCommandInput {
            command: String::from("cat"),
            timeout: Some(2_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(true),
            namespace_restrictions: None,
            isolate_network: None,
            filesystem_mode: None,
            allowed_mounts: None,
        })
        .expect("bash command should execute cleanly");

        assert!(
            !output.interrupted,
            "Command hung and was cut off by the timeout!"
        );
    }

    #[test]
    fn reading_the_controlling_terminal_does_not_hang() {
        // A program that reads a passphrase straight from /dev/tty (unzip -P,
        // 7z, gpg) must not wedge the turn. With no controlling terminal the
        // open fails and the command returns at once, well inside the timeout;
        // the old bare process group let it SIGTTIN-stop and hang forever.
        let output = execute_bash(BashCommandInput {
            command: String::from("head -c 1 /dev/tty"),
            timeout: Some(5_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(true),
            namespace_restrictions: None,
            isolate_network: None,
            filesystem_mode: None,
            allowed_mounts: None,
        })
        .expect("bash command should execute cleanly");

        assert!(
            !output.interrupted,
            "A /dev/tty read hung until the timeout instead of failing fast"
        );
    }

    #[test]
    fn default_command_ceiling_reads_the_env() {
        let _lock = crate::test_env_lock();
        let previous = std::env::var_os("ENE_BASH_MAX_SECS");
        std::env::remove_var("ENE_BASH_MAX_SECS");
        assert_eq!(super::default_command_ceiling_ms(), Some(600_000));
        std::env::set_var("ENE_BASH_MAX_SECS", "5");
        assert_eq!(super::default_command_ceiling_ms(), Some(5_000));
        std::env::set_var("ENE_BASH_MAX_SECS", "0");
        assert_eq!(super::default_command_ceiling_ms(), None);
        std::env::set_var("ENE_BASH_MAX_SECS", "garbage");
        assert_eq!(super::default_command_ceiling_ms(), Some(600_000));
        match previous {
            Some(value) => std::env::set_var("ENE_BASH_MAX_SECS", value),
            None => std::env::remove_var("ENE_BASH_MAX_SECS"),
        }
    }

    fn ceiling_input(command: &str) -> BashCommandInput {
        BashCommandInput {
            command: command.to_string(),
            timeout: None,
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(true),
            namespace_restrictions: None,
            isolate_network: None,
            filesystem_mode: None,
            allowed_mounts: None,
        }
    }

    #[test]
    fn a_silent_never_exiting_foreground_command_hits_the_idle_ceiling() {
        // A command with no explicit timeout that produces no output and never
        // exits must be stopped, not hang the turn for ever. (The hydra/ssh
        // stall that motivated this: a process asleep on the network, so the
        // state-`T` backstop never fires.)
        let _lock = crate::test_env_lock();
        let previous = std::env::var_os("ENE_BASH_MAX_SECS");
        std::env::set_var("ENE_BASH_MAX_SECS", "1");
        let output =
            execute_bash(ceiling_input("sleep 30")).expect("bash command should execute cleanly");
        match &previous {
            Some(value) => std::env::set_var("ENE_BASH_MAX_SECS", value),
            None => std::env::remove_var("ENE_BASH_MAX_SECS"),
        }

        assert!(output.interrupted, "the ceiling did not stop the command");
        assert!(
            output.stderr.contains("no output"),
            "missing the idle-ceiling guidance: {}",
            output.stderr
        );
    }

    #[test]
    fn a_quiet_command_goes_on_in_the_background() {
        let _lock = crate::test_env_lock();
        let previous = std::env::var_os("ENE_BASH_BACKGROUND_SECS");
        std::env::set_var("ENE_BASH_BACKGROUND_SECS", "1");
        let output = execute_bash(ceiling_input("echo first; sleep 3; echo second; exit 4"));
        let endless = execute_bash(ceiling_input("sleep 60 & wait"));
        match &previous {
            Some(value) => std::env::set_var("ENE_BASH_BACKGROUND_SECS", value),
            None => std::env::remove_var("ENE_BASH_BACKGROUND_SECS"),
        }
        let output = output.expect("the command starts");
        assert_eq!(output.stdout.trim(), "first");
        assert!(!output.interrupted);
        assert!(
            output.stderr.contains("KillShell"),
            "it says how to stop it"
        );
        let id = output.background_task_id.expect("it is a job now");
        let jobs = crate::background_jobs::global_background_jobs();
        let state = |id: &str| jobs.peek(id, 1_000).expect("the job is listed");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while state(&id).0.state == crate::JobState::Running {
            assert!(std::time::Instant::now() < deadline, "it never ended");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let (job, printed) = state(&id);
        assert_eq!(job.state, crate::JobState::Exited(Some(4)));
        assert_eq!(printed.trim(), "second");

        // KillShell ends it and what it started.
        let id = endless.unwrap().background_task_id.expect("a job");
        let pid = i32::try_from(state(&id).0.pid).unwrap();
        let read = jobs.kill(&id).expect("it can be stopped");
        assert_eq!(read.state, crate::JobState::Killed);
        #[cfg(target_os = "linux")]
        {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let group = rustix::process::Pid::from_raw(pid).unwrap();
            assert!(rustix::process::test_kill_process_group(group).is_err());
        }
    }

    #[test]
    fn a_command_that_keeps_printing_is_not_cut_off_by_the_idle_ceiling() {
        // Progress-aware: output resets the idle clock, so a job still printing
        // runs to completion even though each quiet gap is under the ceiling.
        let _lock = crate::test_env_lock();
        let previous = std::env::var_os("ENE_BASH_MAX_SECS");
        std::env::set_var("ENE_BASH_MAX_SECS", "2");
        let output = execute_bash(ceiling_input(
            "for i in 1 2 3 4 5 6; do echo tick; sleep 0.5; done; echo done",
        ))
        .expect("bash command should execute cleanly");
        match &previous {
            Some(value) => std::env::set_var("ENE_BASH_MAX_SECS", value),
            None => std::env::remove_var("ENE_BASH_MAX_SECS"),
        }

        assert!(
            !output.interrupted,
            "a command printing every 0.5s was wrongly cut off by the 2s idle ceiling: {}",
            output.stderr
        );
        assert!(output.stdout.contains("done"), "command did not finish");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_sandboxed_job_outlives_the_thread_that_started_it() {
        // As the sandbox starts it; without user namespaces there is none.
        let sandboxed = || {
            let mut command = std::process::Command::new("bwrap");
            command.args(["--die-with-parent", "--dev-bind", "/", "/"]);
            command
        };
        if !sandboxed().arg("true").status().is_ok_and(|s| s.success()) {
            return;
        }
        let jobs = crate::background_jobs::global_background_jobs();
        let id = std::thread::spawn(move || {
            let mut command = sandboxed();
            command.args(["sleep", "30"]);
            let id = jobs.start(command, "sleep 30").expect("the job starts");
            // Time for bwrap to ask to be killed with its parent.
            std::thread::sleep(std::time::Duration::from_millis(700));
            id
        })
        .join()
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(700));
        let state = jobs.peek(&id, 0).expect("the job is listed").0.state;
        let _ = jobs.kill(&id);
        assert_eq!(state, crate::JobState::Running);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn group_fully_stopped_tracks_sigstop() {
        // The stuck-command backstop must see a process group as stopped only
        // while it actually is: true under SIGSTOP, false again after SIGCONT.
        use std::os::unix::process::CommandExt;
        use std::process::Command as StdCommand;

        let mut cmd = StdCommand::new("sh");
        cmd.arg("-c").arg("sleep 30");
        cmd.process_group(0); // pgid == child pid, like the real runner
        let mut child = cmd.spawn().expect("spawn sleeper");
        let pid = i32::try_from(child.id()).unwrap();
        let group = rustix::process::Pid::from_raw(pid).unwrap();

        assert!(
            !super::group_fully_stopped(pid),
            "a freshly spawned sleeper should not look stopped"
        );

        rustix::process::kill_process_group(group, rustix::process::Signal::STOP)
            .expect("send SIGSTOP");
        let mut stopped = false;
        for _ in 0..100 {
            if super::group_fully_stopped(pid) {
                stopped = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(stopped, "group did not register as stopped after SIGSTOP");

        rustix::process::kill_process_group(group, rustix::process::Signal::CONT).ok();
        let mut resumed = false;
        for _ in 0..100 {
            if !super::group_fully_stopped(pid) {
                resumed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(resumed, "group still looked stopped after SIGCONT");
    }

    #[cfg(unix)]
    #[test]
    fn command_is_wrapped_in_setsid_when_available() {
        // When setsid(1) is present the child must run under it, so it has no
        // controlling terminal (see setsid_bin). `-w` propagates the exit code.
        let Some(setsid) = super::setsid_bin() else {
            return; // platform without setsid keeps the plain process group
        };
        let prepared = super::prepare_command(
            "echo hi",
            std::path::Path::new("."),
            &super::SandboxStatus::default(),
        )
        .expect("prepare_command should succeed");

        assert_eq!(prepared.get_program(), std::ffi::OsStr::new(setsid));
        assert_eq!(prepared.get_args().next(), Some(std::ffi::OsStr::new("-w")));
    }
}

/// Maximum output bytes before truncation (16 KiB, matching upstream).
/// What the sandbox's minimal `/dev` (bwrap `--dev`) provides; every other
/// device node, such as `/dev/i2c-*`, `/dev/video*` or `/dev/ttyUSB*`, is
/// absent inside it even when it exists on the host.
const SANDBOX_DEV_ENTRIES: &[&str] = &[
    "null",
    "zero",
    "full",
    "random",
    "urandom",
    "tty",
    "console",
    "pts",
    "ptmx",
    "shm",
    "fd",
    "stdin",
    "stdout",
    "stderr",
    "core",
    "mqueue",
    "hugepages",
];

/// A note for a sandboxed command that names a host device the sandbox
/// hides, so the model does not conclude from `No such file or directory`
/// (or an empty glob) that the device is missing on the machine.
fn hidden_device_note(command: &str) -> Option<String> {
    let mut hidden: Vec<&str> = Vec::new();
    for (start, _) in command.match_indices("/dev/") {
        let rest = &command[start + "/dev/".len()..];
        let end = rest
            .find(|c: char| {
                !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '*' | '?' | '/'))
            })
            .unwrap_or(rest.len());
        let path = &rest[..end];
        // `/dev/pts/0` is provided, `/dev/i2c-1`, `/dev/i2c*` and `/dev/` are not.
        let first = path.split('/').next().unwrap_or("");
        let provided = SANDBOX_DEV_ENTRIES.contains(&first);
        if !provided {
            let shown = &command[start..start + "/dev/".len() + end];
            if !hidden.contains(&shown) {
                hidden.push(shown);
            }
        }
    }
    if hidden.is_empty() {
        return None;
    }
    Some(format!(
        "[sandbox] This command ran in ene's sandbox, whose /dev holds only basic devices (null, zero, random, tty, pts, shm). Host devices such as {} are hidden here even if they exist on the machine, so \"No such file or directory\" or an empty listing says nothing about the host. To check or use them, rerun the command with dangerouslyDisableSandbox=true (the user is asked to approve it).",
        hidden.join(", ")
    ))
}

/// A note for a sandboxed command that failed on a write the sandbox
/// refuses, so the model asks to rerun it on the host (as Claude Code does)
/// instead of working around it or giving up.
fn sandbox_block_note(stderr: &str) -> Option<&'static str> {
    let lower = stderr.to_lowercase();
    // sudo, su, doas and pkexec cannot gain root in the sandbox (no new
    // privileges), and the user namespace shows root's files as owned by
    // nobody, which reads like a broken install.
    const NO_ROOT_SIGNS: [&str; 5] = [
        "\"no new privileges\" flag",
        "owned by uid 65534",
        "effective uid is not 0",
        "must be setuid root",
        "not installed setuid",
    ];
    if NO_ROOT_SIGNS.iter().any(|sign| lower.contains(sign)) {
        return Some(
            "[sandbox] This command ran in ene's sandbox, where sudo, su, doas and pkexec cannot gain root (the sandbox sets \"no new privileges\" and shows root's files as owned by nobody, uid 65534). sudo is not broken on the machine. If the command is needed, rerun the same command with dangerouslyDisableSandbox=true: the user is asked to approve running it on the host, where sudo works.",
        );
    }
    let blocked = lower.contains("read-only file system")
        || lower.contains("operation not permitted")
        || (lower.contains("permission denied") && !lower.contains("permission denied (publickey"));
    blocked.then_some(
        "[sandbox] This command ran in ene's sandbox, where only the workspace (and /tmp) is writable and .git/hooks, .git/config, .envrc and ene's settings files are read-only, so this failure may come from the sandbox rather than the machine. If the command is needed, rerun the same command with dangerouslyDisableSandbox=true: the user is asked to approve running it on the host.",
    )
}

/// A note for a command that failed because it wanted a terminal to ask
/// the user something (`emerge --ask`, `sudo` asking for a password, ...).
/// Commands run with stdin closed and no terminal, so the model should
/// rerun them non-interactively; ene does the asking itself.
fn no_terminal_note(stdout: &str, stderr: &str) -> Option<&'static str> {
    const SIGNS: [&str; 7] = [
        "should only be used in a terminal",
        "not a terminal",
        "no tty present",
        "a terminal is required",
        "inappropriate ioctl for device",
        "input is not a terminal",
        "a password is required",
    ];
    let lower = format!("{stdout}\n{stderr}").to_lowercase();
    if lower.contains("permission denied (publickey") {
        return Some(
            "[ene] ssh could not use a key. When a key has a passphrase, ene asks the user for it on the terminal as ssh needs it, so a refusal here means they cancelled, mistyped it, or the key is not on the server. Do not start ssh-agent, pass the passphrase to ssh-add or write askpass scripts; ask the user to rerun it or to run `! ssh-add` themselves.",
        );
    }
    SIGNS.iter().any(|sign| lower.contains(sign)).then_some(
        "[ene] Commands run without a terminal, so they cannot prompt or read answers. Rerun it non-interactively: drop `--ask`/`-a` (emerge), add `-y`/`--yes`/`--noconfirm`, or use `sudo -n`. ene already asks the user before risky commands, so no extra confirmation step is needed.",
    )
}

const MAX_OUTPUT_BYTES: usize = 16_384;

/// Output over `MAX_OUTPUT_BYTES` keeps its start and end, and the whole of
/// it is saved to a file named in the note between them (see
/// [`crate::tool_spill`]).
fn truncate_output(s: &str) -> String {
    crate::tool_spill::spill_long(s, MAX_OUTPUT_BYTES, "bash")
}

#[cfg(test)]
mod truncation_tests {
    use super::*;

    #[test]
    fn notes_host_devices_the_sandbox_hides() {
        let note = super::hidden_device_note("ls -la /dev/i2c* && cat /dev/i2c-3 2>/dev/null")
            .expect("i2c devices are hidden in the sandbox");
        assert!(note.contains("/dev/i2c*, /dev/i2c-3"), "{note}");
        assert!(note.contains("dangerouslyDisableSandbox=true"));
        assert!(super::hidden_device_note("ls /dev/").is_some());
    }

    #[test]
    fn notes_commands_that_wanted_a_terminal() {
        let note = super::no_terminal_note(
            "",
            "!!! \"--ask\" should only be used in a terminal. Exiting.",
        )
        .expect("emerge --ask needs a terminal");
        assert!(note.contains("--ask"));
        assert_eq!(super::no_terminal_note("ok", "file not found"), None);
        let note = super::no_terminal_note("", "git@github.com: Permission denied (publickey).")
            .expect("ssh key refusals get a note");
        assert!(note.contains("Do not start ssh-agent"), "{note}");
    }

    #[test]
    fn no_device_note_for_devices_the_sandbox_provides() {
        assert_eq!(super::hidden_device_note("cargo build 2>/dev/null"), None);
        assert!(super::sandbox_block_note(
            "error: could not lock config file .git/config: Read-only file system"
        )
        .is_some());
        assert!(
            super::sandbox_block_note("touch: cannot touch '/etc/x': Permission denied").is_some()
        );
        assert!(
            super::sandbox_block_note("git@github.com: Permission denied (publickey).").is_none()
        );
        assert!(super::sandbox_block_note("error[E0425]: cannot find value").is_none());
        // What sudo prints inside bwrap: not a broken install, the sandbox.
        let note = super::sandbox_block_note(
            "sudo: /etc/sudo.conf is owned by uid 65534, should be 0\nsudo: The \"no new privileges\" flag is set, which prevents sudo from running as root.",
        )
        .expect("sudo failure gets a note");
        assert!(note.contains("sudo is not broken"));
        assert!(note.contains("dangerouslyDisableSandbox=true"));
        assert_eq!(
            super::sandbox_block_note("pkexec must be setuid root"),
            Some(note),
            "pkexec gets the same note"
        );
        assert_eq!(
            super::hidden_device_note("head -c8 /dev/urandom > /dev/stderr; tty </dev/pts/0"),
            None
        );
        assert_eq!(super::hidden_device_note("echo devices"), None);
    }

    #[test]
    fn short_output_unchanged() {
        let s = "hello world";
        assert_eq!(truncate_output(s), s);
    }

    #[test]
    fn long_output_truncated() {
        let s = "x".repeat(20_000);
        let result = truncate_output(&s);
        assert!(result.len() < 20_000);
        assert!(result.contains("bytes omitted here"));
    }

    #[test]
    fn exact_boundary_unchanged() {
        let s = "a".repeat(MAX_OUTPUT_BYTES);
        assert_eq!(truncate_output(&s), s);
    }

    #[test]
    fn one_over_boundary_truncated() {
        let s = "a".repeat(MAX_OUTPUT_BYTES + 1);
        let result = truncate_output(&s);
        assert!(result.contains("bytes omitted here"));
    }
}
