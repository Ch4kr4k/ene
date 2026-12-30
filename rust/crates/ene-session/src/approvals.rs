//! The approvals given in this session or for this project, and what each
//! one covers.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use runtime::{PermissionMode, PermissionRequest};
use serde_json::Value;

use crate::project_approvals;

/// Kept until ene exits; shared by the turn, its sub-agents and the apps.
static APPROVED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Tools that do one job in many small calls (click a link, type a line).
/// Asking for each call would ask dozens of times for one task, so the first
/// "yes" lasts for the session.
const STEP_TOOLS: &[&str] = &["Browser", "Pty", "TaskUpdate", "TaskStop"];

/// The shell command of a request, for tools that have one.
#[must_use]
pub fn command_of(request: &PermissionRequest) -> Option<String> {
    let input = serde_json::from_str::<Value>(&request.input).ok()?;
    Some(input.get("command")?.as_str()?.to_string())
}

/// Whether a plain "yes" to `request` covers the tool's later calls too.
/// Not when a rule or hook of the user asks, which it then does every time,
/// and not for a `Pty` call that starts a program or types a command that
/// needs approval of its own.
#[must_use]
pub fn yes_lasts(request: &PermissionRequest) -> bool {
    if !request.by_mode || !STEP_TOOLS.contains(&request.tool_name.as_str()) {
        return false;
    }
    if request.tool_name != "Pty" {
        return true;
    }
    let Ok(input) = serde_json::from_str::<Value>(&request.input) else {
        return false;
    };
    let text = |key: &str| input.get(key).and_then(Value::as_str);
    text("action") != Some("start")
        && text("input").is_none_or(|typed| runtime::bash_command_risk(typed).is_none())
}

/// For tools that run what they are given but whose commands are not split
/// into words as bash's are: what exactly this call runs or watches, and what
/// that is called. Its label and time limit do not matter.
fn exact_source(request: &PermissionRequest) -> Option<(Value, &'static str)> {
    let input = serde_json::from_str::<Value>(&request.input).unwrap_or_default();
    let given = |key: &str| input.get(key).is_some_and(|value| !value.is_null());
    match request.tool_name.as_str() {
        "PowerShell" => Some((
            serde_json::json!([input["command"]]),
            "this exact command in this folder",
        )),
        "Monitor" => Some((
            serde_json::json!([
                input["command"],
                input["task_id"],
                input["websocket_url"],
                input["websocket_send"]
            ]),
            if given("websocket_url") {
                "watching this exact address"
            } else if given("task_id") {
                "watching this background job"
            } else {
                "this exact command in this folder"
            },
        )),
        _ => None,
    }
}

/// For a tool that runs what it is given in many calls (a `Pty` session, an
/// `ExecuteCode` script), the part of the input an "always" is pinned to, and
/// how to say it — so the grant covers *that* program or script, not every
/// later call of the tool. `None` for a call that runs nothing of its own (a
/// `Pty` read/list/kill), which the session-step grant already covers.
fn step_exec_scope(request: &PermissionRequest) -> Option<(String, String)> {
    let input = serde_json::from_str::<Value>(&request.input).ok()?;
    let text = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    match request.tool_name.as_str() {
        // `command` is a start; `input` is text typed into a session.
        "Pty" => {
            let command = text("command").or_else(|| text("input"))?;
            let key = runtime::bash_approval_key(&command);
            Some((key.clone(), format!("the terminal command `{key}`")))
        }
        "ExecuteCode" => {
            let code = text("code")?;
            Some((format!("code:{code}"), "this exact script".to_string()))
        }
        _ => None,
    }
}

/// The project folder, when `request` only deletes files in it. An "always"
/// then covers every such deletion: the model seldom writes the same `rm`
/// twice, so approving the exact command would not spare a question.
fn deletes_in_project(request: &PermissionRequest) -> Option<std::path::PathBuf> {
    if request.tool_name != "bash"
        || runtime::is_host_execution_request(&request.tool_name, &request.input)
    {
        return None;
    }
    let root = std::env::current_dir().ok()?.canonicalize().ok()?;
    runtime::shell_targets::deletes_only_inside(&command_of(request)?, &root).then_some(root)
}

/// What an "always" answer to `request` covers, as remembered.
fn always_key(request: &PermissionRequest) -> String {
    let tool = &request.tool_name;
    let cwd = || std::env::current_dir().ok();
    if runtime::is_host_execution_request(tool, &request.input) {
        // Host grants cover the complete input and folder: an ordinary
        // `sudo emerge` approval cannot authorize host access.
        return format!("host:{}", serde_json::json!([cwd(), request.input]));
    }
    if let Some((source, _)) = exact_source(request) {
        return format!("exact-{tool}:{}", serde_json::json!([cwd(), source]));
    }
    if let Some((fragment, _)) = step_exec_scope(request) {
        // A pty/exec grant pins to the program or script, not the whole tool.
        return format!("{tool}:{fragment}");
    }
    if let Some(root) = deletes_in_project(request) {
        return format!("deletes-in:{}", serde_json::json!(root));
    }
    match command_of(request).filter(|_| tool == "bash") {
        // The same words name another target in another folder.
        Some(command) if runtime::bash_approval_is_exact(&command) => {
            format!("exact:{}", serde_json::json!([cwd(), command.trim()]))
        }
        Some(command) => format!("bash:{}", runtime::bash_approval_key(&command)),
        None => format!("{tool}:"),
    }
}

fn step_key(request: &PermissionRequest) -> String {
    format!("steps:{}", request.tool_name)
}

/// Whether an earlier answer, in this session or for this project, already
/// covers `request`, or nothing is asked at all (an autonomous run, which
/// may have been chosen in the middle of a turn of a narrower mode).
#[must_use]
pub fn is_approved(request: &PermissionRequest) -> bool {
    if runtime::is_autonomous() && request.current_mode != PermissionMode::ReadOnly {
        return true;
    }
    let key = always_key(request);
    {
        let approved = APPROVED.lock().unwrap_or_else(PoisonError::into_inner);
        if approved.contains(&key) || (yes_lasts(request) && approved.contains(&step_key(request)))
        {
            return true;
        }
    }
    std::env::current_dir().is_ok_and(|project| {
        project_approvals::contains(&runtime::default_config_home(), &project, &key)
    })
}

/// Whether an approval can be kept for the project ene runs in.
#[must_use]
pub fn can_approve_for_project() -> bool {
    std::env::current_dir().is_ok_and(|project| {
        project_approvals::available(&runtime::default_config_home(), &project)
    })
}

/// [`approve`] with `always`, also in later sessions in this folder. When
/// that cannot be saved, the approval still holds for this session.
pub fn approve_for_project(request: &PermissionRequest) -> std::io::Result<()> {
    approve(request, true);
    project_approvals::add(
        &runtime::default_config_home(),
        &std::env::current_dir()?,
        always_key(request),
    )
}

/// Remembers a "yes" to `request`: `always` for everything
/// [`approval_scope`] names, otherwise only what [`yes_lasts`] says.
pub fn approve(request: &PermissionRequest, always: bool) {
    let mut approved = APPROVED.lock().unwrap_or_else(PoisonError::into_inner);
    if always {
        approved.insert(always_key(request));
        // "Always" on a pty/exec start is pinned to that program; also grant
        // the session step so the session's own read/list/non-risky input do
        // not prompt again. New programs and risky input still ask.
        if STEP_TOOLS.contains(&request.tool_name.as_str()) {
            approved.insert(step_key(request));
        }
    } else if yes_lasts(request) {
        approved.insert(step_key(request));
    }
}

/// What "don't ask again" covers for `request`, in words.
#[must_use]
pub fn approval_scope(request: &PermissionRequest) -> String {
    let tool = &request.tool_name;
    if runtime::is_host_execution_request(tool, &request.input) {
        return "this exact host command and working directory".to_string();
    }
    if let Some((_, scope)) = exact_source(request) {
        return scope.to_string();
    }
    if let Some((_, scope)) = step_exec_scope(request) {
        return scope;
    }
    if deletes_in_project(request).is_some() {
        return "deletes inside this project folder".to_string();
    }
    match command_of(request).filter(|_| tool == "bash") {
        Some(command) if runtime::bash_approval_is_exact(&command) => {
            "this exact command in this folder".to_string()
        }
        Some(command) => runtime::bash_approval_key(&command),
        None => tool.clone(),
    }
}

/// The full paths a shell command would delete, to show with the question.
#[must_use]
pub fn deleted_paths(request: &PermissionRequest) -> Vec<String> {
    let Ok(cwd) = std::env::current_dir() else {
        return Vec::new();
    };
    command_of(request)
        .map(|command| runtime::shell_targets::deleted_paths(&command, &cwd))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The tests share one global `AUTONOMOUS` flag and `APPROVED` set, so
    /// they run one at a time rather than leaking state into each other.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn request(tool: &str, input: &Value, by_mode: bool) -> PermissionRequest {
        PermissionRequest {
            tool_name: tool.to_string(),
            input: input.to_string(),
            current_mode: PermissionMode::WorkspaceWrite,
            required_mode: PermissionMode::DangerFullAccess,
            reason: None,
            by_mode,
        }
    }

    #[test]
    fn one_yes_to_the_browser_covers_its_later_steps() {
        let _serial = serial();
        let step = |action: &str| request("Browser", &json!({ "action": action }), true);
        assert!(!is_approved(&step("open")));
        approve(&step("open"), false);
        assert!(is_approved(&step("click")));
        assert!(is_approved(&step("type")));
        // The user's own `ask` rule still asks each time.
        assert!(!is_approved(&request(
            "Browser",
            &json!({ "action": "click" }),
            false
        )));
        assert!(!is_approved(&request("TaskStop", &json!({}), true)));
    }

    #[test]
    fn a_yes_to_a_terminal_does_not_cover_new_programs_or_risky_input() {
        let _serial = serial();
        let send = |text: &str| request("Pty", &json!({"action": "send", "input": text}), true);
        approve(&send("print(1)"), false);
        assert!(is_approved(&send("print(2)")));
        assert!(!is_approved(&send("rm -rf ~")));
        let start = request("Pty", &json!({"action": "start", "command": "bash"}), true);
        assert!(!is_approved(&start));
        approve(&start, false);
        assert!(!is_approved(&start));
    }

    #[test]
    fn a_yes_to_other_tools_is_for_one_call() {
        let _serial = serial();
        let post = request("Download", &json!({ "url": "https://a.example/x" }), true);
        approve(&post, false);
        assert!(!is_approved(&post));
        approve(&post, true);
        assert!(is_approved(&post));
    }

    #[test]
    fn always_for_a_deletion_covers_that_target_only() {
        let _serial = serial();
        let bash = |command: &str| request("bash", &json!({ "command": command }), false);
        approve(&bash("rm -rf /approvals-test-build"), true);
        assert!(is_approved(&bash("rm -rf /approvals-test-build")));
        assert!(!is_approved(&bash("rm -rf /")));
        assert!(!is_approved(&bash("rm -rf /approvals-test-build ~")));
        assert_eq!(
            approval_scope(&bash("rm -rf /x")),
            "this exact command in this folder"
        );
        approve(&bash("sudo approvals-tool --sync"), true);
        assert!(is_approved(&bash("sudo approvals-tool -av vim")));
        assert!(!is_approved(&bash("sudo approvals-tool a; rm -rf x")));
    }

    #[test]
    fn always_for_a_deletion_in_the_project_covers_the_others_there() {
        let _serial = serial();
        let bash = |command: &str| request("bash", &json!({ "command": command }), false);
        let first = bash("rm -r src/approvals-a");
        assert_eq!(approval_scope(&first), "deletes inside this project folder");
        approve(&first, false);
        assert!(!is_approved(&first));
        approve(&first, true);
        assert!(is_approved(&bash("rm -rf approvals-b")));
        for command in ["rm -rf .", "rm -rf ../x", "git clean -fdx", "rm -rf a; id"] {
            assert!(!is_approved(&bash(command)), "{command}");
        }
        let host = request(
            "bash",
            &json!({ "command": "rm -rf approvals-b", "dangerouslyDisableSandbox": true }),
            false,
        );
        assert!(!is_approved(&host));
    }

    #[test]
    fn an_autonomous_run_asks_nothing_unless_read_only() {
        let _serial = serial();
        let mut call = request("bash", &json!({ "command": "dd of=/dev/approvals" }), false);
        runtime::set_autonomous(true);
        // Chosen in the approval box, in the middle of a turn.
        let limited = is_approved(&call);
        call.current_mode = PermissionMode::DangerFullAccess;
        let full = is_approved(&call);
        call.current_mode = PermissionMode::ReadOnly;
        let read_only = is_approved(&call);
        runtime::set_autonomous(false);
        assert!(limited && full && !read_only);
        assert!(!is_approved(&call));
    }

    #[test]
    fn always_for_powershell_and_monitor_covers_that_source_only() {
        let _serial = serial();
        let ps = |command: &str, timeout: u64| {
            request(
                "PowerShell",
                &json!({"command": command, "timeout": timeout}),
                true,
            )
        };
        approve(&ps("Get-Date", 1), true);
        assert!(is_approved(&ps("Get-Date", 2)));
        assert!(!is_approved(&ps("Get-Date; Remove-Item x", 1)));
        assert_eq!(
            approval_scope(&ps("Get-Date", 1)),
            "this exact command in this folder"
        );
        let watch = |input: Value| request("Monitor", &input, true);
        approve(
            &watch(json!({"command": "tail -f a.log", "description": "a"})),
            true,
        );
        assert!(is_approved(&watch(
            json!({"command": "tail -f a.log", "description": "b", "timeout_ms": 5000})
        )));
        for other in [
            json!({"command": "tail -f b.log", "description": "a"}),
            json!({"task_id": "bg1", "description": "a"}),
            json!({"websocket_url": "ws://localhost:1/", "description": "a"}),
        ] {
            assert!(!is_approved(&watch(other)));
        }
    }

    #[test]
    fn always_for_a_terminal_covers_that_program_not_the_whole_tool() {
        let _serial = serial();
        let start = |cmd: &str| request("Pty", &json!({"action": "start", "command": cmd}), true);
        approve(&start("gdb ./approvals-crackme"), true);
        // The same program is covered; a different one still asks.
        assert!(is_approved(&start("gdb ./approvals-crackme")));
        assert!(!is_approved(&start("ssh root@198.51.100.9")));
        // Reading and non-risky input in the session do not prompt again...
        assert!(is_approved(&request(
            "Pty",
            &json!({"action": "read", "id": 1}),
            true
        )));
        assert!(is_approved(&request(
            "Pty",
            &json!({"action": "send", "input": "info registers"}),
            true
        )));
        // ...but typing a risky command still asks.
        assert!(!is_approved(&request(
            "Pty",
            &json!({"action": "send", "input": "rm -rf /tmp/approvals-x"}),
            true
        )));
        assert!(approval_scope(&start("gdb ./approvals-crackme")).contains("gdb"));
    }

    #[test]
    fn always_for_execute_code_covers_that_script_only() {
        let _serial = serial();
        let code = |source: &str| request("ExecuteCode", &json!({"code": source}), true);
        approve(&code("print('approvals-aaa')"), true);
        assert!(is_approved(&code("print('approvals-aaa')")));
        assert!(!is_approved(&code("print('approvals-bbb')")));
        assert_eq!(approval_scope(&code("print('x')")), "this exact script");
    }

    #[test]
    fn host_approval_is_separate_and_covers_the_complete_command() {
        let _serial = serial();
        let bash = |command: &str, host: bool| {
            request(
                "bash",
                &json!({"command": command, "dangerouslyDisableSandbox": host}),
                false,
            )
        };
        approve(&bash("sudo approvals-host --sync", false), true);
        assert!(!is_approved(&bash("sudo approvals-host --sync", true)));
        approve(&bash("sudo approvals-host --sync", true), true);
        assert!(is_approved(&bash("sudo approvals-host --sync", true)));
        assert!(!is_approved(&bash("sudo approvals-host --sync; id", true)));
    }
}
