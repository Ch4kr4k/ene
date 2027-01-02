//! Tools from Claude Code's tool set that ene implements locally:
//! `Monitor`, `EnterWorktree`/`ExitWorktree`, `ScheduleWakeup`,
//! `ListAgents`/`SendMessage` (sub-agents of this session),
//! `PushNotification`, `ReportFindings`, `SendFeedback`, `SendUserFile`,
//! `EndConversation` and `WaitForMcpServers`. Where Claude Code reaches a
//! hosted service (Remote Control, phone push, claude.ai), these do the
//! local part only and say so in their descriptions.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use runtime::PermissionMode;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{to_pretty_json, ToolSpec};

/// The local tools' definitions.
#[allow(clippy::too_many_lines)]
pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "Monitor",
            description: "Watch something in the background and get each batch of new lines back as a notice, so you can react to log lines, file changes, test results or events while the conversation goes on (even while the user's prompt is idle), instead of polling. Give exactly one source: `command` (a shell command; filter it to the lines you would act on with grep --line-buffered, and cover failures as well as success: silence looks like still-running), `task_id` (a shell already started with bash run_in_background: its new output, without restarting it), or `websocket_url` (ws://host:port/path; each message is an event; `websocket_send` is sent first, e.g. a subscribe message). It stops after timeout_ms (default 5 minutes, at most 1 hour), on exit, or at more than 600 lines a minute; a watched task_id keeps running when the watching stops. Stop it early with TaskStop or KillShell.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command; each stdout/stderr line is an event." },
                    "task_id": { "type": "string", "description": "Id of a running background shell (bash run_in_background) to watch." },
                    "websocket_url": { "type": "string", "description": "ws://host:port/path to read messages from (plain ws only; for wss run `websocat` as the command)." },
                    "websocket_send": { "type": "string", "description": "Text message sent once after connecting." },
                    "description": { "type": "string", "description": "What is being watched, shown with every event." },
                    "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 3_600_000 }
                },
                "required": ["description"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "EnterWorktree",
            description: "Create an isolated git worktree under .ene/worktrees/ (on a new branch ene/<name>) and switch the session into it, or switch into an existing worktree of this repository by path. ExitWorktree returns to the original directory.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Name for a new worktree (letters, digits, -, _)." },
                    "path": { "type": "string", "description": "An existing worktree to switch into instead." }
                },
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "ExitWorktree",
            description: "Leave the worktree entered with EnterWorktree and return to the original directory. action \"keep\" (default) leaves the worktree on disk; \"remove\" deletes it and its branch, refusing when it has uncommitted changes unless discard_changes is true.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["keep", "remove"] },
                    "discard_changes": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "MergeWorktree",
            description: "Bring the changes of a finished sub-agent that worked with isolation \"worktree\" into this checkout, uncommitted, and remove its worktree. All or nothing: refused when the agent changed files outside of its paths, when a file it changed was changed here since it started, or when a change does not fit; the worktree then stays as it is. Merge agents one after the other, then run the project's checks on the result.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "agentId": { "type": "string", "description": "The agent's id or name." }
                },
                "required": ["agentId"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "ScheduleWakeup",
            description: "Pick when the next iteration of a self-paced /loop runs: delaySeconds from now (60-3600), with the same /loop prompt. Call it at the end of each iteration; call it with stop: true to end the loop. Match the delay to what you wait for (a CI run: one check when it should be done, not many short polls).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "delaySeconds": { "type": "number" },
                    "prompt": { "type": "string" },
                    "reason": { "type": "string", "description": "One short sentence on why this delay." },
                    "noop": { "type": "boolean" },
                    "stop": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "ListAgents",
            description: "List the agents you can message with SendMessage (sub-agents started in this session, with their id, name and status), the user's other running ene sessions (SendMessage reaches those too), plus background sessions and shells for reference.",
            input_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "SendMessage",
            description: "Send a message to a sub-agent of this session by its id or name. A finished agent is resumed with its earlier conversation and its reply arrives as a notice; a running agent gets the message when its current run ends. Also reaches the user's other ene sessions running now (ListAgents shows them under `ene_sessions`), whose agent reads it at its next step.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": "Id or name of an agent or ene session (ListAgents shows them)." },
                    "message": { "type": "string" },
                    "summary": { "type": "string", "description": "5-10 word preview." }
                },
                "required": ["to", "message"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "PushNotification",
            description: "Send a desktop notification (notify-send, osascript, or the terminal's own notification sequence) so a long task can reach the user when they step away. No phone push: that needs Anthropic's hosted Remote Control.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string" },
                    "title": { "type": "string" }
                },
                "required": ["message"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "ReportFindings",
            description: "Report code-review findings as a structured list so they are shown as one: file, summary and a concrete failure scenario per finding, most severe first. Use it only when the active review instructions say so.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "findings": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "file": { "type": "string" },
                                "line": { "type": "integer" },
                                "summary": { "type": "string" },
                                "short_summary": { "type": "string" },
                                "failure_scenario": { "type": "string" },
                                "category": { "type": "string" },
                                "verdict": { "type": "string", "enum": ["CONFIRMED", "PLAUSIBLE"] },
                                "outcome": { "type": "string", "enum": ["fixed", "skipped", "no_change_needed"] }
                            },
                            "required": ["file", "summary", "failure_scenario"]
                        }
                    },
                    "level": { "type": "string" }
                },
                "required": ["findings"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "SendFeedback",
            description: "Draft a feedback report about ene (a product problem, or your own behaviour in this session) and save it under ~/.ene/feedback/drafts for the user to review. Nothing is sent. details: short labelled bullets (What happened, What the user said, Repro, Evidence).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "type": { "type": "string", "enum": ["bug", "idea", "missing_capability"] },
                    "title": { "type": "string" },
                    "details": { "type": "string" },
                    "area": { "type": "string" },
                    "failure_mode": { "type": "string" },
                    "task_category": { "type": "string" }
                },
                "required": ["type", "title", "details"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "SendUserFile",
            description: "Hand files from the session to the user with an optional caption: they are listed for the user, and with display \"render\" (or unset, for images, PDFs and HTML) opened in the desktop's viewer.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "files": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                    "caption": { "type": "string" },
                    "display": { "type": "string", "enum": ["render", "attach"] }
                },
                "required": ["files"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "EndConversation",
            description: "End the session. Only for sustained abusive input directed at you, or when the user asks to see it demonstrated.",
            input_schema: json!({
                "type": "object",
                "properties": { "reason": { "type": "string" } },
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "WaitForMcpServers",
            description: "Wait for MCP servers that are still connecting, so a request can use their tools, and report each server's status.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "servers": { "type": "array", "items": { "type": "string" } },
                    "timeout_ms": { "type": "integer", "minimum": 0, "maximum": 120_000 }
                },
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
    ]
}

/// Runs a local tool; `None` when `name` is not one.
pub(crate) fn execute(
    enforcer: Option<&runtime::permission_enforcer::PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Option<Result<String, String>> {
    let parse = |input: &Value| input.clone();
    Some(match name {
        "Monitor" => from(parse(input)).and_then(monitor),
        "EnterWorktree" => from(parse(input)).and_then(worktree::enter),
        "ExitWorktree" => from(parse(input)).and_then(worktree::exit),
        "MergeWorktree" => from(parse(input)).and_then(|input| worktree::merge(enforcer, input)),
        "ScheduleWakeup" => from(parse(input)).and_then(schedule_wakeup),
        "ListAgents" => list_agents(),
        "SendMessage" => from(parse(input)).and_then(agents::send),
        "PushNotification" => from(parse(input)).and_then(push_notification),
        "ReportFindings" => from(parse(input)).and_then(report_findings),
        "SendFeedback" => from(parse(input)).and_then(send_feedback),
        "SendUserFile" => from(parse(input)).and_then(send_user_file),
        "EndConversation" => from(parse(input)).and_then(end_conversation),
        "WaitForMcpServers" => from(parse(input)).and_then(wait_for_mcp_servers),
        _ => return None,
    })
}

fn from<T: for<'de> Deserialize<'de>>(input: Value) -> Result<T, String> {
    serde_json::from_value(input).map_err(|error| error.to_string())
}

// ───────────────────────────── Monitor ─────────────────────────────

#[derive(Deserialize)]
struct MonitorInput {
    command: Option<String>,
    task_id: Option<String>,
    websocket_url: Option<String>,
    websocket_send: Option<String>,
    description: String,
    timeout_ms: Option<u64>,
}

fn monitor(input: MonitorInput) -> Result<String, String> {
    let timeout =
        Duration::from_millis(input.timeout_ms.unwrap_or(300_000).clamp(1_000, 3_600_000));
    let given = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
    let sources = [&input.command, &input.task_id, &input.websocket_url]
        .into_iter()
        .filter(|value| given(value))
        .count();
    if sources != 1 {
        return Err("give exactly one of command, task_id or websocket_url".to_string());
    }
    let jobs = runtime::global_background_jobs();
    if let Some(task_id) = input.task_id.as_deref().filter(|_| given(&input.task_id)) {
        let task_id = task_id.trim();
        jobs.attach_monitor(task_id, &input.description, timeout)?;
        return to_pretty_json(json!({
            "monitor_id": task_id,
            "description": input.description,
            "timeout_secs": timeout.as_secs(),
            "message": format!("Watching {task_id}: its new output arrives as notices. The shell keeps running after the watching stops; KillShell(\"{task_id}\") stops the shell."),
        }));
    }
    if let Some(url) = input
        .websocket_url
        .as_deref()
        .filter(|_| given(&input.websocket_url))
    {
        return monitor_websocket(
            url.trim(),
            input.websocket_send,
            &input.description,
            timeout,
        );
    }
    let command_text = input.command.unwrap_or_default();
    let mut command = Command::new(runtime::shell_program());
    command.arg("-c").arg(&command_text);
    let id = jobs
        .start_monitor(command, &command_text, &input.description, timeout)
        .map_err(|error| format!("could not start the monitor: {error}"))?;
    to_pretty_json(json!({
        "monitor_id": id,
        "description": input.description,
        "timeout_secs": timeout.as_secs(),
        "message": format!("Monitor {id} started. New output arrives as notices; stop it with TaskStop(\"{id}\")."),
    }))
}

/// `ws://host[:port]/path` as (host, port, path-with-query).
fn parse_ws_url(url: &str) -> Result<(String, u16, String), String> {
    let parsed =
        reqwest::Url::parse(url).map_err(|error| format!("invalid websocket_url: {error}"))?;
    match parsed.scheme() {
        "ws" => {}
        "wss" => {
            return Err(
                "wss:// is not supported directly; use command: \"websocat -t wss://…\" instead"
                    .to_string(),
            )
        }
        other => {
            return Err(format!(
                "websocket_url must start with ws:// (got {other}://)"
            ))
        }
    }
    let host = parsed
        .host_str()
        .ok_or("websocket_url has no host")?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let mut path = parsed.path().to_string();
    if let Some(query) = parsed.query() {
        path.push('?');
        path.push_str(query);
    }
    Ok((host, parsed.port().unwrap_or(80), path))
}

/// The WebSocket source: connects first (so a wrong address fails the call),
/// then relays each message as lines into a monitor feed until the socket
/// closes, the monitor is stopped, or it times out.
fn monitor_websocket(
    url: &str,
    send: Option<String>,
    description: &str,
    timeout: Duration,
) -> Result<String, String> {
    use std::io::Write as _;
    let (host, port, path) = parse_ws_url(url)?;
    // Short reads so a stopped monitor is noticed while the socket is idle.
    let mut socket = crate::browser::WebSocket::connect_to(
        &host,
        port,
        &path,
        Some(Duration::from_secs(2)),
        "the WebSocket server",
    )?;
    if let Some(message) = send.filter(|m| !m.is_empty()) {
        socket.send(&message)?;
    }
    let jobs = runtime::global_background_jobs();
    let (id, mut feed) = jobs
        .start_monitor_feed(url, description, timeout)
        .map_err(|error| format!("could not start the monitor: {error}"))?;
    let watched = id.clone();
    std::thread::spawn(move || loop {
        if !jobs.running_ids().contains(&watched) {
            return;
        }
        let line = match socket.wait_readable() {
            Ok(false) => continue,
            Ok(true) => match socket.receive() {
                Ok(message) => message,
                Err(error) => format!("[websocket: {error}]"),
            },
            Err(error) => format!("[websocket: {error}]"),
        };
        let closed = line.starts_with("[websocket: ");
        // A failed write means the monitor was stopped.
        if writeln!(feed, "{line}")
            .and_then(|()| feed.flush())
            .is_err()
            || closed
        {
            return; // dropping the feed ends the monitor
        }
    });
    to_pretty_json(json!({
        "monitor_id": id,
        "description": description,
        "timeout_secs": timeout.as_secs(),
        "message": format!("Monitor {id} connected to {url}. Each message arrives as a notice; stop it with TaskStop(\"{id}\")."),
    }))
}

#[cfg(test)]
mod monitor_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn ws_urls_parse_and_other_schemes_are_refused() {
        assert_eq!(
            parse_ws_url("ws://127.0.0.1:9000/events?topic=ci").unwrap(),
            (
                "127.0.0.1".to_string(),
                9000,
                "/events?topic=ci".to_string()
            )
        );
        assert_eq!(parse_ws_url("ws://example.com").unwrap().1, 80);
        assert!(parse_ws_url("wss://example.com")
            .unwrap_err()
            .contains("websocat"));
        assert!(parse_ws_url("http://example.com").is_err());
    }

    #[test]
    fn monitor_needs_exactly_one_source() {
        let input = |value: Value| from::<MonitorInput>(value).and_then(monitor);
        for value in [
            json!({"description": "x"}),
            json!({"description": "x", "command": "true", "task_id": "bg1"}),
        ] {
            assert!(input(value).unwrap_err().contains("exactly one"));
        }
        assert!(input(json!({"description": "x", "task_id": "bg-missing"}))
            .unwrap_err()
            .contains("no background shell"));
    }

    /// A one-connection WebSocket server: answers the handshake, reads the
    /// client's first (masked) frame, then sends `messages` as text frames.
    fn serve_once(messages: Vec<&'static str>) -> (u16, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
            }
            let mut writer = stream;
            // The accept key is not checked by the client.
            writer
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
                .unwrap();
            let mut head = [0u8; 2];
            reader.read_exact(&mut head).unwrap();
            let len = usize::from(head[1] & 0x7f);
            let mut mask = [0u8; 4];
            reader.read_exact(&mut mask).unwrap();
            let mut payload = vec![0u8; len];
            reader.read_exact(&mut payload).unwrap();
            let sent: Vec<u8> = payload
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ mask[i % 4])
                .collect();
            for message in messages {
                let mut frame = vec![0x81, u8::try_from(message.len()).unwrap()];
                frame.extend_from_slice(message.as_bytes());
                writer.write_all(&frame).unwrap();
            }
            writer.write_all(&[0x88, 0]).unwrap(); // close
            String::from_utf8(sent).unwrap()
        });
        (port, handle)
    }

    #[test]
    fn websocket_messages_become_monitor_notices() {
        let (port, server) = serve_once(vec!["build started", "build passed"]);
        let result = input_ok(json!({
            "description": "ci socket",
            "websocket_url": format!("ws://127.0.0.1:{port}/events"),
            "websocket_send": "subscribe ci",
            "timeout_ms": 20_000
        }));
        assert_eq!(server.join().expect("server"), "subscribe ci");
        let id = result["monitor_id"].as_str().expect("id").to_string();
        let jobs = runtime::global_background_jobs();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut seen = String::new();
        // Other tests share the global notices; keep only this monitor's.
        while std::time::Instant::now() < deadline
            && !(seen.contains("build passed") && seen.contains("ended"))
        {
            for notice in jobs.drain_notices() {
                if notice.contains(&format!("Monitor {id} ")) {
                    seen.push_str(&notice);
                    seen.push('\n');
                } else {
                    jobs.push_notice(notice);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            seen.contains("build started") && seen.contains("build passed"),
            "{seen}"
        );
        assert!(seen.contains("closed the connection"), "{seen}");
        assert!(seen.contains("ended"), "{seen}");
    }

    fn input_ok(value: Value) -> Value {
        let text = from::<MonitorInput>(value)
            .and_then(monitor)
            .expect("monitor");
        serde_json::from_str(&text).expect("json")
    }
}

// ───────────────────────────── worktrees ─────────────────────────────

pub(crate) mod worktree {
    use super::{git, json, to_pretty_json, Deserialize, Mutex, Path, PathBuf};

    /// The worktree session: where it started and the worktree entered.
    struct Entered {
        original: PathBuf,
        worktree: PathBuf,
        /// The worktree this session created, if it did.
        created: Option<Created>,
    }

    /// A worktree EnterWorktree made, with the branch made for it and the
    /// commit it started at: unchanged from that, it holds nothing to keep.
    #[derive(Clone)]
    pub(crate) struct Created {
        path: PathBuf,
        branch: String,
        base: String,
        repo: PathBuf,
        /// The only files and folders it may bring changes to; all when empty.
        paths: Vec<String>,
    }

    impl std::fmt::Debug for Created {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{} ({})", self.path.display(), self.branch)
        }
    }

    /// Makes worktree `name` of `repo` at its last commit, on a new branch.
    fn create(repo: &Path, name: &str) -> Result<Created, String> {
        let worktrees_dir = repo.join(".ene").join("worktrees");
        let path = worktrees_dir.join(name);
        let branch = format!("ene/{name}");
        std::fs::create_dir_all(&worktrees_dir).map_err(|error| error.to_string())?;
        let shown = path.display().to_string();
        git(repo, &["worktree", "add", "-b", &branch, &shown, "HEAD"])
            .map_err(|error| format!("git worktree add failed: {error}"))?;
        let base = git(&path, &["rev-parse", "HEAD"])
            .map(|out| out.trim().to_string())
            .unwrap_or_default();
        Ok(Created {
            path,
            branch,
            base,
            repo: repo.to_path_buf(),
            paths: Vec::new(),
        })
    }

    /// A worktree for a sub-agent to work in, limited to `paths`.
    pub(crate) fn for_agent(id: &str, paths: &[String]) -> Result<Created, String> {
        let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
        let repo = top_level(&cwd)?;
        let paths = paths
            .iter()
            .map(|path| {
                let path = Path::new(path.trim());
                let path = path.strip_prefix(&repo).unwrap_or(path);
                let path = path.strip_prefix(".").unwrap_or(path);
                let inside = path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)));
                if inside {
                    Ok(path.display().to_string())
                } else {
                    Err(format!("{} is not in the repository", path.display()))
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut created = create(&repo, id)?;
        created.paths = paths;
        Ok(created)
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct MergeInput {
        #[serde(rename = "agentId")]
        agent_id: String,
    }

    /// Brings a finished agent's changes into the checkout it came from.
    pub(crate) fn merge(
        enforcer: Option<&runtime::permission_enforcer::PermissionEnforcer>,
        input: MergeInput,
    ) -> Result<String, String> {
        // One at a time, so that each sees what the one before changed.
        static MERGING: Mutex<()> = Mutex::new(());
        let _one = MERGING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let worktree = super::agents::worktree_of(input.agent_id.trim())?;
        let files = worktree.merge(|file| {
            super::super::maybe_enforce_permission_check_with_mode(
                enforcer,
                "edit_file",
                &json!({ "path": file.display().to_string() }),
                runtime::PermissionMode::WorkspaceWrite,
            )
        })?;
        to_pretty_json(json!({
            "merged": !files.is_empty(),
            "files": files,
            "message": if files.is_empty() {
                "The agent changed nothing."
            } else {
                "The changes are in this checkout, not committed. Run the project's checks on the result."
            },
        }))
    }

    /// The paths a `git … -z` command printed.
    fn names(dir: &Path, args: &[&str]) -> Result<Vec<String>, String> {
        Ok(git(dir, args)?
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect())
    }

    impl Created {
        pub(super) fn merge(
            &self,
            may_edit: impl Fn(&Path) -> Result<(), String>,
        ) -> Result<Vec<String>, String> {
            if !self.path.is_dir() {
                return Ok(Vec::new());
            }
            let base = self.base.as_str();
            git(&self.path, &["add", "-A"])?;
            let diff = ["diff", "--cached", "--no-renames", "--no-ext-diff"];
            let changed = names(
                &self.path,
                &[&diff[..], &["--name-only", "-z", base]].concat(),
            )?;
            let listed = |files: &[&String]| {
                files
                    .iter()
                    .map(|file| file.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let stays = format!(
                "Nothing was merged; its changes stay in {} on branch {}.",
                self.path.display(),
                self.branch
            );
            let outside = changed
                .iter()
                .filter(|file| {
                    !self.paths.is_empty()
                        && !self
                            .paths
                            .iter()
                            .any(|path| Path::new(file).starts_with(path))
                })
                .collect::<Vec<_>>();
            if !outside.is_empty() {
                return Err(format!(
                    "the agent changed files outside of its paths ({}): {}. {stays}",
                    self.paths.join(", "),
                    listed(&outside)
                ));
            }
            // Committed, staged, edited or new here since the agent started.
            let mut here = names(
                &self.repo,
                &["diff", "--no-renames", "--name-only", "-z", base],
            )?;
            here.extend(names(
                &self.repo,
                &["ls-files", "--others", "--exclude-standard", "-z"],
            )?);
            let overlap = changed
                .iter()
                .filter(|file| here.contains(file))
                .collect::<Vec<_>>();
            if !overlap.is_empty() {
                return Err(format!(
                    "these files were changed here too since the agent started at {}: {}. {stays} Compare both (git diff {} in the worktree) and make the edits yourself, or have the agent start again.",
                    &base[..base.len().min(10)],
                    listed(&overlap),
                    &base[..base.len().min(10)]
                ));
            }
            for file in &changed {
                may_edit(&self.repo.join(file))
                    .map_err(|reason| format!("{file} may not be edited: {reason}. {stays}"))?;
            }
            if !changed.is_empty() {
                let patch = self.path.with_extension("patch");
                let to = patch.display().to_string();
                let output = format!("--output={to}");
                // Applies every file or none.
                let applied = git(
                    &self.path,
                    &[&diff[..], &["--binary", &output, base]].concat(),
                )
                .and_then(|_| git(&self.repo, &["apply", "--whitespace=nowarn", &to]));
                let _ = std::fs::remove_file(&patch);
                applied.map_err(|error| format!("{error}. {stays}"))?;
            }
            let path = self.path.display().to_string();
            if git(&self.repo, &["worktree", "remove", "--force", &path]).is_ok() {
                let _ = git(&self.repo, &["branch", "-D", &self.branch]);
            }
            Ok(changed)
        }
    }

    impl Created {
        pub(crate) fn note(&self) -> String {
            let limit = if self.paths.is_empty() {
                String::new()
            } else {
                format!(
                    " Change only these, or your work cannot be merged: {}.",
                    self.paths.join(", ")
                )
            };
            format!(
                "# Your worktree\nYou work in a git worktree of your own: {} (branch {}), a checkout of the last commit of {}. It is your current directory. Change files only there, never in the original, and use paths inside it even when the task names files of the original. Changes that were not committed in the original are not in it.{limit}",
                self.path.display(),
                self.branch,
                self.repo.display()
            )
        }

        /// Makes the worktree the current directory of this thread, and of
        /// the threads and programs it starts, but of no other thread.
        pub(crate) fn enter(&self) -> Result<(), String> {
            if !self.path.is_dir() {
                // Removed after a run that changed nothing.
                let _ = git(&self.repo, &["worktree", "prune"]);
                let path = self.path.display().to_string();
                git(
                    &self.repo,
                    &["worktree", "add", "-b", &self.branch, &path, &self.base],
                )?;
            }
            own_directory()?;
            std::env::set_current_dir(&self.path).map_err(|error| error.to_string())
        }

        /// Removes the worktree and its branch when nothing was changed in
        /// it; otherwise says where the changes are.
        pub(crate) fn release(&self) -> Option<String> {
            if !self.path.is_dir() {
                return None;
            }
            let status = git(&self.path, &["status", "--porcelain"]).unwrap_or_default();
            let head = git(&self.path, &["rev-parse", "HEAD"]).unwrap_or_default();
            if status.trim().is_empty() && head.trim() == self.base {
                let path = self.path.display().to_string();
                if git(&self.repo, &["worktree", "remove", &path]).is_ok() {
                    let _ = git(&self.repo, &["branch", "-D", &self.branch]);
                    return None;
                }
            }
            Some(format!(
                "[The changes are in the worktree {} on branch {}{}; they are not in the main checkout yet. MergeWorktree brings them in.]",
                self.path.display(),
                self.branch,
                if status.trim().is_empty() {
                    ", committed"
                } else {
                    ", not all committed"
                }
            ))
        }
    }

    /// Gives this thread a current directory apart from the process's.
    #[cfg(target_os = "linux")]
    fn own_directory() -> Result<(), String> {
        nix::sched::unshare(nix::sched::CloneFlags::CLONE_FS)
            .map_err(|error| format!("this system does not let a thread have its own directory (unshare: {error}), which an agent in a worktree needs"))
    }

    #[cfg(not(target_os = "linux"))]
    fn own_directory() -> Result<(), String> {
        Err("agents in a worktree of their own need Linux".to_string())
    }

    static ENTERED: Mutex<Option<Entered>> = Mutex::new(None);

    // Unknown fields are an error, not a default: this tool changes the
    // repository, so a misspelled field must not create or remove anything.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct EnterInput {
        name: Option<String>,
        path: Option<String>,
    }

    // Unknown fields are an error, not a default: this tool changes the
    // repository, so a misspelled field must not create or remove anything.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct ExitInput {
        action: Option<String>,
        #[serde(default)]
        discard_changes: bool,
    }

    fn top_level(dir: &Path) -> Result<PathBuf, String> {
        git(dir, &["rev-parse", "--show-toplevel"])
            .map(|out| PathBuf::from(out.trim()))
            .map_err(|_| format!("{} is not inside a git repository", dir.display()))
    }

    fn common_dir(dir: &Path) -> Option<PathBuf> {
        let out = git(
            dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .ok()?;
        PathBuf::from(out.trim()).canonicalize().ok()
    }

    pub(crate) fn enter(input: EnterInput) -> Result<String, String> {
        let mut entered = ENTERED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
        let original = entered
            .as_ref()
            .map_or_else(|| cwd.clone(), |e| e.original.clone());
        let repo = top_level(&original)?;
        let worktrees_dir = repo.join(".ene").join("worktrees");
        let (worktree, created) = if let Some(path) = input.path.filter(|p| !p.trim().is_empty()) {
            let path = runtime::expand_home(path.trim());
            let path = if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            };
            let path = path
                .canonicalize()
                .map_err(|_| format!("no such directory: {}", path.display()))?;
            if common_dir(&path).is_none() || common_dir(&path) != common_dir(&repo) {
                return Err(format!(
                    "{} is not a worktree of this repository (git worktree list shows them)",
                    path.display()
                ));
            }
            if entered.is_some() && !path.starts_with(&worktrees_dir) {
                return Err(
                    "from a worktree session only worktrees under .ene/worktrees/ can be entered"
                        .to_string(),
                );
            }
            (path, None)
        } else {
            if entered.is_some() {
                return Err("already in a worktree: ExitWorktree first, or pass a path".to_string());
            }
            let name = input
                .name
                .map(|name| {
                    name.chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                c
                            } else {
                                '-'
                            }
                        })
                        .collect::<String>()
                })
                .filter(|name| !name.trim_matches('-').is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "wt-{}",
                        super::super::iso8601_now().replace([':', '-', 'T', 'Z', '.'], "")
                    )
                });
            let path = worktrees_dir.join(&name);
            if path.exists() {
                return Err(format!(
                    "{} already exists; pass it as path to enter it",
                    path.display()
                ));
            }
            (path, Some(create(&repo, &name)?))
        };
        std::env::set_current_dir(&worktree).map_err(|error| error.to_string())?;
        let shown_branch = git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|b| b.trim().to_string())
            .unwrap_or_default();
        *entered = Some(Entered {
            original: original.clone(),
            worktree: worktree.clone(),
            created: created.or_else(|| entered.as_ref().and_then(|e| e.created.clone())),
        });
        to_pretty_json(json!({
            "worktree": worktree.display().to_string(),
            "branch": shown_branch,
            "original_directory": original.display().to_string(),
            "message": format!(
                "Working directory is now {} (branch {shown_branch}). File tools and shell commands work there; ExitWorktree goes back.",
                worktree.display()
            ),
        }))
    }

    /// When ene exits: removes the worktree this session created, and its
    /// branch, if it holds nothing (no changes, no commits since it was made),
    /// so sessions that never called ExitWorktree do not leave one behind
    /// each. One with work in it, or kept with ExitWorktree, stays. Returns a
    /// line for the user when a worktree with work in it is left behind.
    pub fn release_on_exit() -> Option<String> {
        let session = ENTERED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()?;
        let _ = std::env::set_current_dir(&session.original);
        let created = session.created?;
        if !created.path.is_dir() {
            return None;
        }
        let status = git(&created.path, &["status", "--porcelain"]).ok()?;
        let head = git(&created.path, &["rev-parse", "HEAD"]).ok()?;
        if !status.trim().is_empty() || created.base.is_empty() || head.trim() != created.base {
            return Some(format!(
                "Worktree {} (branch {}) has work in it and stays.",
                created.path.display(),
                created.branch
            ));
        }
        let repo = top_level(&session.original).ok()?;
        git(
            &repo,
            &["worktree", "remove", &created.path.display().to_string()],
        )
        .ok()?;
        let _ = git(&repo, &["branch", "-D", &created.branch]);
        None
    }

    pub(crate) fn exit(input: ExitInput) -> Result<String, String> {
        let mut entered = ENTERED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(session) = entered.as_ref() else {
            return Err("not in a worktree session (EnterWorktree starts one)".to_string());
        };
        let remove = input.action.as_deref() == Some("remove");
        if remove && !input.discard_changes {
            let status = git(&session.worktree, &["status", "--porcelain"]).unwrap_or_default();
            if !status.trim().is_empty() {
                return Err(format!(
                    "the worktree has uncommitted changes; commit them, or pass discard_changes: true to delete them:\n{}",
                    status.trim_end()
                ));
            }
        }
        std::env::set_current_dir(&session.original).map_err(|error| error.to_string())?;
        let mut message = format!("Back in {}.", session.original.display());
        if remove {
            let repo = top_level(&session.original)?;
            git(
                &repo,
                &[
                    "worktree",
                    "remove",
                    "--force",
                    &session.worktree.display().to_string(),
                ],
            )
            .map_err(|error| format!("git worktree remove failed: {error}"))?;
            // The branch goes only with the worktree it was made for.
            if let Some(created) = session
                .created
                .as_ref()
                .filter(|created| created.path == session.worktree)
            {
                let _ = git(&repo, &["branch", "-D", &created.branch]);
            }
            message.push_str(&format!(" Removed {}.", session.worktree.display()));
        } else {
            message.push_str(&format!(
                " The worktree stays at {}.",
                session.worktree.display()
            ));
        }
        let original = session.original.display().to_string();
        *entered = None;
        to_pretty_json(json!({ "directory": original, "removed": remove, "message": message }))
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = runtime::git_command(dir, args)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

// ───────────────────────────── ScheduleWakeup ─────────────────────────────

#[derive(Deserialize)]
struct WakeupInput {
    #[serde(rename = "delaySeconds")]
    delay_seconds: Option<f64>,
    prompt: Option<String>,
    reason: Option<String>,
    #[serde(default)]
    stop: bool,
}

fn schedule_wakeup(input: WakeupInput) -> Result<String, String> {
    let scheduler = runtime::scheduler::global_scheduler();
    if input.stop {
        let cancelled = scheduler.cancel_wakeup();
        return to_pretty_json(json!({
            "stopped": true,
            "message": if cancelled { "Loop ended; the pending wake-up was cancelled." } else { "Loop ended." },
        }));
    }
    let prompt = input
        .prompt
        .filter(|p| !p.trim().is_empty())
        .ok_or("prompt is required unless stop is true")?;
    let seconds = input
        .delay_seconds
        .ok_or("delaySeconds is required unless stop is true")?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seconds = seconds.clamp(60.0, 3600.0) as u64;
    scheduler.set_wakeup(
        Duration::from_secs(seconds),
        &prompt,
        input.reason.as_deref(),
    );
    to_pretty_json(json!({
        "delay_seconds": seconds,
        "message": format!("Next iteration in {seconds}s{}.", input.reason.map(|r| format!(" ({r})")).unwrap_or_default()),
    }))
}

// ───────────────────────────── agents ─────────────────────────────

/// Rows for background ene sessions, supplied by the CLI.
type SessionRows = fn() -> Vec<Value>;
static BACKGROUND_SESSIONS: Mutex<Option<SessionRows>> = Mutex::new(None);

/// Lets `ListAgents` show the CLI's background sessions.
pub fn set_background_sessions_provider(provider: SessionRows) {
    *BACKGROUND_SESSIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(provider);
}

fn list_agents() -> Result<String, String> {
    let sessions = BACKGROUND_SESSIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .map(|provider| provider())
        .unwrap_or_default();
    let shells: Vec<Value> = runtime::global_background_jobs()
        .list()
        .into_iter()
        .map(|job| json!({ "id": job.id, "command": job.command, "state": job.state.to_string() }))
        .collect();
    let agents = agents::rows();
    let running: Vec<Value> = runtime::live_sessions::others()
        .into_iter()
        .map(|session| json!({ "id": session.id, "name": session.name, "directory": session.cwd }))
        .collect();
    to_pretty_json(json!({
        "agents": agents,
        "ene_sessions": running,
        "background_sessions": sessions,
        "background_shells": shells,
        "note": "SendMessage reaches what is listed under `agents` and `ene_sessions` (by id or name).",
    }))
}

pub(crate) mod agents {
    use std::collections::BTreeMap;

    use runtime::Session;
    use serde::Deserialize;
    use serde_json::{json, Value};

    use super::super::{run_agent_conversation, to_pretty_json, truncate_for_notice, AgentJob};
    use super::Mutex;

    struct Record {
        job: AgentJob,
        session: Option<Session>,
        status: &'static str,
        /// Messages that arrived while it ran.
        inbox: Vec<String>,
        /// Stops the current run.
        stop: runtime::HookAbortSignal,
    }

    static AGENTS: Mutex<BTreeMap<String, Record>> = Mutex::new(BTreeMap::new());

    fn agents() -> std::sync::MutexGuard<'static, BTreeMap<String, Record>> {
        AGENTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A sub-agent started (or was resumed).
    pub(crate) fn started(job: &AgentJob) {
        let mut agents = agents();
        let record = agents
            .entry(job.manifest.agent_id.clone())
            .or_insert_with(|| Record {
                job: job.clone(),
                session: None,
                status: "running",
                inbox: Vec::new(),
                stop: runtime::HookAbortSignal::new(),
            });
        record.status = "running";
        // A new run gets a fresh signal; an old stop must not end it.
        record.stop = runtime::HookAbortSignal::new();
        runtime::execution::watch(&job.manifest.agent_id, record.stop.clone());
    }

    /// The signal that stops the agent's current run.
    pub(crate) fn stop_signal(id: &str) -> runtime::HookAbortSignal {
        agents()
            .get(id)
            .map(|record| record.stop.clone())
            .unwrap_or_default()
    }

    /// Stops agent `id` if it is running.
    pub(crate) fn stop(id: &str) -> Result<(), String> {
        let agents = agents();
        let record = agents
            .get(id)
            .ok_or_else(|| format!("no sub-agent `{id}`"))?;
        if record.status != "running" {
            return Err(format!(
                "sub-agent `{id}` is not running ({})",
                record.status
            ));
        }
        record.stop.abort();
        Ok(())
    }

    /// The worktree agent `id` (or the newest of that name) worked in.
    pub(crate) fn worktree_of(id: &str) -> Result<super::worktree::Created, String> {
        let agents = agents();
        let record = agents
            .iter()
            .rev()
            .find(|(key, record)| key.as_str() == id || record.job.manifest.name == id)
            .map(|(_, record)| record)
            .ok_or_else(|| {
                format!("no sub-agent `{id}` in this session; merge the branch of an earlier one (ene/<agent id>) with git")
            })?;
        if record.status == "running" {
            return Err(format!("sub-agent `{id}` is still running"));
        }
        record
            .job
            .worktree
            .clone()
            .ok_or_else(|| format!("sub-agent `{id}` had no worktree of its own"))
    }

    /// A run of a sub-agent ended: keeps its conversation for SendMessage
    /// and, when messages arrived meanwhile, resumes it with them.
    pub(crate) fn finished(
        job: &AgentJob,
        (result, session): (Result<String, String>, Session),
    ) -> Result<String, String> {
        let (inbox, stopped) = {
            let mut agents = agents();
            let record = agents
                .entry(job.manifest.agent_id.clone())
                .or_insert_with(|| Record {
                    job: job.clone(),
                    session: None,
                    status: "running",
                    inbox: Vec::new(),
                    stop: runtime::HookAbortSignal::new(),
                });
            record.session = Some(session);
            record.status = if result.is_ok() {
                "completed"
            } else {
                "failed"
            };
            (std::mem::take(&mut record.inbox), record.stop.is_aborted())
        };
        let id = &job.manifest.agent_id;
        runtime::execution::ended(id);
        if inbox.is_empty() {
            return result;
        }
        // Whoever stopped it did not want it to go on.
        let resumed = if stopped {
            Err("it was stopped".to_string())
        } else {
            resume(id, inbox.join("\n\n"))
        };
        match resumed {
            Ok(()) => result.map(|text| {
                format!(
                    "{text}\n\n[ene: written before your last message, which it is working on now]"
                )
            }),
            Err(reason) => {
                runtime::global_background_jobs().push_notice(format!(
                    "Your message to agent {id} did not reach it: {reason}"
                ));
                result
            }
        }
    }

    pub(crate) fn rows() -> Vec<Value> {
        agents()
            .iter()
            .map(|(id, record)| {
                json!({
                    "id": id,
                    "name": record.job.manifest.name,
                    "description": record.job.manifest.description,
                    "status": record.status,
                    "queued_messages": record.inbox.len(),
                })
            })
            .collect()
    }

    #[derive(Deserialize)]
    pub(crate) struct SendInput {
        to: String,
        message: String,
    }

    pub(crate) fn send(input: SendInput) -> Result<String, String> {
        if input.message.trim().is_empty() {
            return Err("message must not be empty".to_string());
        }
        let known_here = agents().iter().any(|(id, record)| {
            id == input.to.trim() || record.job.manifest.name == input.to.trim()
        });
        if !known_here {
            // Another ene session of the user's.
            match runtime::live_sessions::send(&input.to, &input.message) {
                Ok(session) => {
                    return to_pretty_json(json!({
                        "to": session.id,
                        "directory": session.cwd,
                        "status": "delivered",
                        "message": "Its agent sees the message at its next step, or now if it is idle. An answer, if it sends one, arrives as a notice; do not wait for it.",
                    }));
                }
                Err(error) if !runtime::live_sessions::others().is_empty() => return Err(error),
                Err(_) => {}
            }
        }
        let id = {
            let mut agents = agents();
            let to = input.to.trim();
            let id = agents
                .iter()
                .rev()
                .find(|(id, record)| id.as_str() == to || record.job.manifest.name == to)
                .map(|(id, _)| id.clone())
                .ok_or_else(|| {
                    let known: Vec<String> = agents
                        .iter()
                        .map(|(id, r)| format!("{id} ({})", r.job.manifest.name))
                        .collect();
                    if known.is_empty() {
                        format!("no agent `{to}`: no sub-agents have run in this session")
                    } else {
                        format!("no agent `{to}`; known: {}", known.join(", "))
                    }
                })?;
            if let Some(record) = agents.get_mut(&id) {
                if record.status == "running" {
                    record.inbox.push(input.message.clone());
                    return to_pretty_json(json!({
                        "to": id,
                        "status": "queued",
                        "message": "The agent is running; it gets the message when its current run ends, and its reply arrives as a notice.",
                    }));
                }
            }
            id
        };
        resume(&id, input.message)?;
        to_pretty_json(json!({
            "to": id,
            "status": "resumed",
            "message": "The agent was resumed with its earlier conversation; its reply arrives as a notice.",
        }))
    }

    fn resume(id: &str, message: String) -> Result<(), String> {
        let (job, session) = {
            let mut agents = agents();
            let record = agents
                .get_mut(id)
                .ok_or_else(|| format!("no agent `{id}`"))?;
            runtime::execution::resume(id)?;
            // A stop while it waits for its turn counts for this run.
            record.stop = runtime::HookAbortSignal::new();
            runtime::execution::watch(id, record.stop.clone());
            record.status = "running";
            (
                record.job.clone(),
                record.session.take().unwrap_or_default(),
            )
        };
        std::thread::Builder::new()
            .name(format!("ene-agent-{id}-resume"))
            .spawn(move || {
                // It takes one of the places like any other agent.
                let stop = stop_signal(&job.manifest.agent_id);
                let check = || stop.is_aborted();
                let limiter = runtime::agent_limiter::global_agent_limiter();
                let outcome = match limiter.acquire(Some(&check)) {
                    Ok(_permit) => run_agent_conversation(&job, session, message),
                    Err(runtime::agent_limiter::Cancelled) => {
                        (Err("stopped before it went on".to_string()), session)
                    }
                };
                let notice = match finished(&job, outcome) {
                    Ok(text) => format!(
                        "Agent {} ({}) replied:\n{}",
                        job.manifest.agent_id,
                        job.manifest.name,
                        truncate_for_notice(&text, 4000)
                    ),
                    Err(error) => format!(
                        "Agent {} ({}) failed on the message: {error}",
                        job.manifest.agent_id, job.manifest.name
                    ),
                };
                runtime::global_background_jobs().push_notice(notice);
            })
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

// ───────────────────────────── notifications, files, feedback ─────────────────────────────

#[derive(Deserialize)]
struct NotificationInput {
    message: String,
    title: Option<String>,
}

fn push_notification(input: NotificationInput) -> Result<String, String> {
    let title = input.title.unwrap_or_else(|| "ene".to_string());
    let mut delivered = Vec::new();
    let ran = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    if cfg!(target_os = "macos") {
        let script = format!(
            "display notification {} with title {}",
            applescript_string(&input.message),
            applescript_string(&title)
        );
        if ran("osascript", &["-e", &script]) {
            delivered.push("osascript");
        }
    } else if ran("notify-send", &["--app-name=ene", &title, &input.message]) {
        delivered.push("notify-send");
    }
    // Terminals that support it (kitty, WezTerm, iTerm2, foot) show OSC 9.
    if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
        use std::io::Write;
        let text: String = input.message.chars().filter(|c| !c.is_control()).collect();
        if write!(tty, "\x1b]9;{title}: {text}\x07\x07").is_ok() {
            delivered.push("terminal");
        }
    }
    if delivered.is_empty() {
        return Err(
            "no way to show a notification here (no notify-send/osascript, no terminal)"
                .to_string(),
        );
    }
    to_pretty_json(json!({ "delivered_via": delivered, "phone_push": false }))
}

fn applescript_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[derive(Deserialize)]
struct Finding {
    file: String,
    line: Option<i64>,
    summary: String,
    short_summary: Option<String>,
    failure_scenario: String,
    category: Option<String>,
    verdict: Option<String>,
    outcome: Option<String>,
}

#[derive(Deserialize)]
struct FindingsInput {
    findings: Vec<Finding>,
    level: Option<String>,
}

fn report_findings(input: FindingsInput) -> Result<String, String> {
    for (index, finding) in input.findings.iter().enumerate() {
        if finding.file.trim().is_empty() || finding.summary.trim().is_empty() {
            return Err(format!("finding {} needs a file and a summary", index + 1));
        }
    }
    let findings: Vec<Value> = input
        .findings
        .iter()
        .map(|f| {
            json!({
                "file": f.file,
                "line": f.line,
                "summary": f.summary,
                "short_summary": f.short_summary,
                "failure_scenario": f.failure_scenario,
                "category": f.category,
                "verdict": f.verdict,
                "outcome": f.outcome,
            })
        })
        .collect();
    to_pretty_json(json!({
        "count": findings.len(),
        "level": input.level,
        "findings": findings,
        "message": "Findings shown to the user; do not repeat them as text.",
    }))
}

#[derive(Deserialize)]
struct FeedbackInput {
    #[serde(rename = "type")]
    kind: String,
    title: String,
    details: String,
    area: Option<String>,
    failure_mode: Option<String>,
    task_category: Option<String>,
}

fn send_feedback(input: FeedbackInput) -> Result<String, String> {
    let dir = runtime::default_config_home()
        .join("feedback")
        .join("drafts");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let stamp = super::iso8601_now().replace(':', "-");
    let path = dir.join(format!("{stamp}.json"));
    let draft = json!({
        "type": input.kind,
        "title": input.title,
        "details": input.details,
        "area": input.area,
        "failure_mode": input.failure_mode,
        "task_category": input.task_category,
        "created_at": super::iso8601_now(),
        "sent": false,
    });
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&draft).unwrap_or_default(),
    )
    .map_err(|error| error.to_string())?;
    to_pretty_json(json!({
        "draft": path.display().to_string(),
        "message": "Saved as a local draft; nothing was sent.",
    }))
}

#[derive(Deserialize)]
struct UserFileInput {
    files: Vec<String>,
    caption: Option<String>,
    display: Option<String>,
}

fn send_user_file(input: UserFileInput) -> Result<String, String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut files = Vec::new();
    for file in &input.files {
        let path = runtime::expand_home(file);
        let path = if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        };
        let meta =
            std::fs::metadata(&path).map_err(|_| format!("no such file: {}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a file", path.display()));
        }
        let renderable = matches!(
            path.extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "pdf" | "html" | "htm")
        );
        let render = match input.display.as_deref() {
            Some("render") => true,
            Some("attach") => false,
            _ => renderable,
        };
        let opened = render && open_in_viewer(&path);
        files.push(json!({
            "path": path.display().to_string(),
            "bytes": meta.len(),
            "opened": opened,
        }));
    }
    to_pretty_json(json!({ "files": files, "caption": input.caption }))
}

fn open_in_viewer(path: &Path) -> bool {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(program)
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

// ───────────────────────────── EndConversation ─────────────────────────────

static END_REQUESTED: Mutex<Option<String>> = Mutex::new(None);

#[derive(Deserialize)]
struct EndInput {
    reason: Option<String>,
}

fn end_conversation(input: EndInput) -> Result<String, String> {
    let reason = input
        .reason
        .unwrap_or_else(|| "ended by the assistant".to_string());
    *END_REQUESTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason);
    to_pretty_json(json!({ "ended": true, "message": "The session ends after this reply." }))
}

/// Takes the reason `EndConversation` gave, if it was called; the REPL ends
/// the session after the turn.
/// For ene's exit: see [`worktree::release_on_exit`].
pub fn release_entered_worktree() -> Option<String> {
    worktree::release_on_exit()
}

pub fn take_end_conversation() -> Option<String> {
    END_REQUESTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

// ───────────────────────────── WaitForMcpServers ─────────────────────────────

/// Reports MCP servers' status, waiting up to the duration for the named
/// (or all) servers to finish connecting; supplied by the CLI.
type McpWaiter = fn(&[String], Duration) -> Value;
static MCP_WAITER: Mutex<Option<McpWaiter>> = Mutex::new(None);

/// Lets `WaitForMcpServers` see the CLI's MCP servers.
pub fn set_mcp_waiter(waiter: McpWaiter) {
    *MCP_WAITER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(waiter);
}

#[derive(Deserialize)]
struct WaitInput {
    #[serde(default)]
    servers: Vec<String>,
    timeout_ms: Option<u64>,
}

fn wait_for_mcp_servers(input: WaitInput) -> Result<String, String> {
    let waiter = *MCP_WAITER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(waiter) = waiter else {
        return to_pretty_json(
            json!({ "servers": [], "message": "No MCP servers are configured." }),
        );
    };
    let timeout = Duration::from_millis(input.timeout_ms.unwrap_or(30_000).min(120_000));
    to_pretty_json(waiter(&input.servers, timeout))
}

#[cfg(test)]
mod tests {
    use super::take_end_conversation;

    fn execute(name: &str, input: &serde_json::Value) -> Option<Result<String, String>> {
        super::execute(None, name, input)
    }

    #[test]
    fn agents_are_merged_one_by_one_and_only_where_nothing_else_changed() {
        let _guard = crate::test_env_guard();
        let previous = std::env::current_dir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let mut all = vec!["-c", "user.name=t", "-c", "user.email=t@t"];
            all.extend(args);
            super::git(&repo, &all).unwrap()
        };
        git(&["init", "-q"]);
        for file in ["a.txt", "b.txt", "mine.txt"] {
            std::fs::write(repo.join(file), "old\n").unwrap();
        }
        git(&["add", "-A"]);
        git(&["commit", "-qm", "start"]);
        std::env::set_current_dir(&repo).unwrap();
        let agent = |id: &str, paths: &[&str], files: &[&str]| {
            let paths = paths.iter().map(ToString::to_string).collect::<Vec<_>>();
            let made = super::worktree::for_agent(id, &paths).unwrap();
            for file in files {
                let path = repo.join(".ene/worktrees").join(id).join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, format!("{id}\n")).unwrap();
            }
            made
        };
        let read = |file: &str| std::fs::read_to_string(repo.join(file)).unwrap_or_default();
        let any = |_: &std::path::Path| Ok(());
        let one = agent("one", &["a.txt", "./new"], &["a.txt", "new/x.bin"]);
        let two = agent("two", &[], &["b.txt"]);
        let same = agent("same", &[], &["a.txt", "c.txt"]);
        let stray = agent("stray", &["new"], &["new.txt"]);
        let denied = agent("denied", &[], &["d.txt"]);
        // The user's own work, staged or not, is left as it is.
        std::fs::write(repo.join("mine.txt"), "my edit\n").unwrap();
        assert_eq!(one.merge(any).unwrap(), ["a.txt", "new/x.bin"]);
        assert_eq!(two.merge(any).unwrap(), ["b.txt"]);
        assert_eq!(
            (read("a.txt"), read("b.txt")),
            ("one\n".into(), "two\n".into())
        );
        assert_eq!(read("mine.txt"), "my edit\n");
        assert!(!repo.join(".ene/worktrees/one").exists());
        // Changed here meanwhile (by the first agent): nothing of it comes.
        let overlap = same.merge(any).unwrap_err();
        assert!(
            overlap.contains("changed here too") && overlap.contains("a.txt"),
            "{overlap}"
        );
        assert!(!repo.join("c.txt").exists() && repo.join(".ene/worktrees/same/c.txt").exists());
        // Also once the checkout has moved on to another commit.
        git(&["add", "-A", "--", "a.txt"]);
        git(&["commit", "-qm", "next"]);
        assert!(same.merge(any).unwrap_err().contains("a.txt"));
        let outside = stray.merge(any).unwrap_err();
        assert!(
            outside.contains("outside of its paths (new): new.txt"),
            "{outside}"
        );
        let refused = denied.merge(|_| Err("a rule".to_string())).unwrap_err();
        assert!(refused.contains("d.txt may not be edited") && !repo.join("d.txt").exists());
        assert!(super::worktree::for_agent("x", &["../y".to_string()]).is_err());
        std::env::set_current_dir(previous).unwrap();
    }
    use serde_json::json;

    #[test]
    fn exit_removes_an_unchanged_worktree_and_keeps_one_with_work() {
        let _guard = crate::test_env_guard();
        let previous = std::env::current_dir().unwrap();
        let root = std::env::temp_dir().join(format!(
            "ene-worktree-exit-{}-{}",
            std::process::id(),
            super::super::iso8601_now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let repo = root.canonicalize().unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(status.status.success(), "{args:?}");
            String::from_utf8_lossy(&status.stdout).into_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "start"]);
        std::env::set_current_dir(&repo).unwrap();

        execute("EnterWorktree", &json!({"name": "clean"}))
            .unwrap()
            .unwrap();
        assert!(super::release_entered_worktree().is_none());
        assert_eq!(std::env::current_dir().unwrap(), repo);
        assert!(!repo.join(".ene/worktrees/clean").exists());
        assert!(!git(&["branch"]).contains("ene/clean"));

        execute("EnterWorktree", &json!({"name": "busy"}))
            .unwrap()
            .unwrap();
        std::fs::write("notes.txt", "keep me").unwrap();
        let note = super::release_entered_worktree().expect("kept");
        assert!(note.contains("busy"), "{note}");
        assert!(repo.join(".ene/worktrees/busy/notes.txt").exists());
        assert!(super::release_entered_worktree().is_none());

        std::env::set_current_dir(previous).unwrap();
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn every_local_tool_has_a_spec_and_a_handler() {
        for spec in super::specs() {
            // Bad input must reach the handler (an error), not "unknown tool".
            assert!(
                execute(spec.name, &json!({"__bad": 1})).is_some(),
                "{}",
                spec.name
            );
        }
        assert!(execute("NoSuchTool", &json!({})).is_none());
        // These change the repository: bad input must not create a worktree
        // (it did, once per test run, in this repository).
        for name in ["EnterWorktree", "ExitWorktree", "MergeWorktree"] {
            assert!(
                execute(name, &json!({"__bad": 1})).unwrap().is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn findings_are_validated_and_end_conversation_is_taken_once() {
        let ok = execute(
            "ReportFindings",
            &json!({"findings": [{"file": "a.rs", "line": 3, "summary": "x", "failure_scenario": "y"}]}),
        )
        .unwrap()
        .unwrap();
        assert!(ok.contains("\"count\": 1"));
        assert!(execute(
            "ReportFindings",
            &json!({"findings": [{"file": "", "summary": "", "failure_scenario": ""}]})
        )
        .unwrap()
        .is_err());
        execute("EndConversation", &json!({"reason": "demo"}))
            .unwrap()
            .unwrap();
        assert_eq!(take_end_conversation().as_deref(), Some("demo"));
        assert_eq!(take_end_conversation(), None);
    }

    #[test]
    fn send_message_to_an_unknown_agent_says_so() {
        let error = execute("SendMessage", &json!({"to": "nobody", "message": "hi"}))
            .unwrap()
            .unwrap_err();
        assert!(error.contains("no agent `nobody`"));
    }

    #[test]
    fn schedule_wakeup_clamps_and_stops() {
        let out = execute(
            "ScheduleWakeup",
            &json!({"delaySeconds": 5, "prompt": "again"}),
        )
        .unwrap()
        .unwrap();
        assert!(out.contains("\"delay_seconds\": 60"));
        assert!(runtime::scheduler::global_scheduler().wakeup().is_some());
        execute("ScheduleWakeup", &json!({"stop": true}))
            .unwrap()
            .unwrap();
        assert!(runtime::scheduler::global_scheduler().wakeup().is_none());
    }
}
