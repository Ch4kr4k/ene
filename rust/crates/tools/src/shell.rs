//! Shell commands for PowerShell and the REPL tool, with test timeouts.

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "bash",
            description: "Execute a shell command in the current workspace. `~` and $HOME are the user's real home directory. Output comes back as plain text ending with [exit code N]. Commands run without a terminal (stdin is closed), so use non-interactive flags: no `emerge --ask`, add `-y`/`--noconfirm` where a tool would prompt; ene asks the user itself before risky commands. Set run_in_background to true for long-running commands (servers, builds, watchers): it returns a job id at once, you are notified when the job exits, and BashOutput reads its output.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Timeout in MILLISECONDS (120000 = 2 minutes). Omit it unless the command may hang."
                    },
                    "description": { "type": "string" },
                    "run_in_background": { "type": "boolean" },
                    "dangerouslyDisableSandbox": { "type": "boolean", "description": "Request explicit approval to execute this exact command on the host outside the sandbox. Use for necessary host administration: sudo, su, doas and pkexec cannot gain root inside the sandbox, and only the workspace is writable there, so set it for commands that need root (installing or updating packages, editing /etc, system services). Never set it for package searches. Ordinary Bash approval does not grant host access." },
                    "namespaceRestrictions": { "type": "boolean" },
                    "isolateNetwork": { "type": "boolean" },
                    "filesystemMode": { "type": "string", "enum": ["off", "workspace-only", "allow-list"] },
                    "allowedMounts": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "BashOutput",
            description: "Read new output from a background shell job started with bash(run_in_background=true), plus its status. With wait_seconds it waits that long at most for the job to exit, or to go quiet for 3 seconds after printing something new.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "bash_id": { "type": "string", "description": "Job id returned by bash, e.g. bg1" },
                    "wait_seconds": { "type": "integer", "minimum": 0, "maximum": 120 }
                },
                "required": ["bash_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "KillShell",
            description: "Stop a background shell job (and its child processes) started with bash(run_in_background=true).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "shell_id": { "type": "string", "description": "Job id returned by bash, e.g. bg1" }
                },
                "required": ["shell_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
    ]
}

pub(crate) fn powershell_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "PowerShell",
        description: "Execute a PowerShell command with optional timeout.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" },
                "timeout": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Timeout in MILLISECONDS (120000 = 2 minutes). Omit it unless the command may hang."
                },
                "description": { "type": "string" },
                "run_in_background": { "type": "boolean" }
            },
            "required": ["command"],
            "additionalProperties": false
        }),
        required_permission: PermissionMode::DangerFullAccess,
    }]
}

pub(crate) fn execute(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Option<Result<String, String>> {
    Some(match name {
        "bash" => call_bash(enforcer, name, input),
        "BashOutput" => from_value::<BashOutputInput>(input).and_then(run_bash_output),
        "KillShell" => from_value::<KillShellInput>(input).and_then(run_kill_shell),
        "PowerShell" => call_power_shell(enforcer, name, input),
        _ => return None,
    })
}

fn call_bash(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    // Parse input to get the command for permission classification
    let bash_input: BashCommandInput = from_value(input)?;
    let classified_mode = classify_bash_permission(&bash_input.command);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, classified_mode)?;
    run_bash(bash_input)
}

fn call_power_shell(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    // Parse input to get the command for permission classification
    let ps_input: PowerShellInput = from_value(input)?;
    let classified_mode = classify_powershell_permission(&ps_input.command);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, classified_mode)?;
    run_powershell(ps_input)
}

#[derive(Debug, Deserialize)]
pub(crate) struct BashOutputInput {
    pub(crate) bash_id: String,
    pub(crate) wait_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct KillShellInput {
    pub(crate) shell_id: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PowerShellInput {
    pub(crate) command: String,
    pub(crate) timeout: Option<u64>,
    pub(crate) description: Option<String>,
    pub(crate) run_in_background: Option<bool>,
}

pub(crate) const MAX_BASH_OUTPUT_CHARS: usize = 30_000;

/// Classify bash command permission based on command type and path.
/// ROADMAP #50: Read-only commands targeting CWD paths get `WorkspaceWrite`,
/// all others remain `DangerFullAccess`.
pub(crate) fn classify_bash_permission(command: &str) -> PermissionMode {
    // Read-only commands that are safe when targeting workspace paths
    const READ_ONLY_COMMANDS: &[&str] = &[
        "cat", "head", "tail", "less", "more", "ls", "ll", "dir", "find", "test", "[", "[[",
        "grep", "rg", "awk", "sed", "file", "stat", "readlink", "wc", "sort", "uniq", "cut", "tr",
        "pwd", "echo", "printf",
    ];

    // Get the base command (first word before any args or pipes)
    let base_cmd = command.split_whitespace().next().unwrap_or("");
    let base_cmd = base_cmd.split('|').next().unwrap_or("").trim();
    let base_cmd = base_cmd.split(';').next().unwrap_or("").trim();
    let base_cmd = base_cmd.split('>').next().unwrap_or("").trim();
    let base_cmd = base_cmd.split('<').next().unwrap_or("").trim();

    // Check if it's a read-only command
    let cmd_name = base_cmd.split('/').next_back().unwrap_or(base_cmd);
    let is_read_only = READ_ONLY_COMMANDS.contains(&cmd_name);

    if !is_read_only {
        return PermissionMode::DangerFullAccess;
    }

    // Check if any path argument is outside workspace
    // Simple heuristic: check for absolute paths not starting with CWD
    if has_dangerous_paths(command) {
        return PermissionMode::DangerFullAccess;
    }

    PermissionMode::WorkspaceWrite
}

pub(crate) fn run_bash(input: BashCommandInput) -> Result<String, String> {
    if let Some(output) = workspace_test_branch_preflight(&input.command) {
        return serde_json::to_string_pretty(&output).map_err(|error| error.to_string());
    }
    serde_json::to_string_pretty(&execute_bash(input).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}

pub(crate) fn workspace_test_branch_preflight(command: &str) -> Option<BashCommandOutput> {
    if !is_workspace_test_command(command) {
        return None;
    }

    let branch = git_stdout(&["branch", "--show-current"])?;
    let main_ref = resolve_main_ref(&branch)?;
    let freshness = check_freshness(&branch, &main_ref);
    match freshness {
        BranchFreshness::Fresh => None,
        BranchFreshness::Stale {
            commits_behind,
            missing_fixes,
        } => Some(branch_divergence_output(
            command,
            &branch,
            &main_ref,
            commits_behind,
            None,
            &missing_fixes,
        )),
        BranchFreshness::Diverged {
            ahead,
            behind,
            missing_fixes,
        } => Some(branch_divergence_output(
            command,
            &branch,
            &main_ref,
            behind,
            Some(ahead),
            &missing_fixes,
        )),
    }
}

pub(crate) fn is_workspace_test_command(command: &str) -> bool {
    let normalized = normalize_shell_command(command);
    [
        "cargo test --workspace",
        "cargo test --all",
        "cargo nextest run --workspace",
        "cargo nextest run --all",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
}

pub(crate) fn normalize_shell_command(command: &str) -> String {
    command
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

pub(crate) fn resolve_main_ref(branch: &str) -> Option<String> {
    let has_local_main = git_ref_exists("main");
    let has_remote_main = git_ref_exists("origin/main");

    if branch == "main" && has_remote_main {
        Some("origin/main".to_string())
    } else if has_local_main {
        Some("main".to_string())
    } else if has_remote_main {
        Some("origin/main".to_string())
    } else {
        None
    }
}

pub(crate) fn git_ref_exists(reference: &str) -> bool {
    let args = ["rev-parse", "--verify", "--quiet", reference];
    runtime::git_command(Path::new("."), &args)
        .output()
        .is_ok_and(|output| output.status.success())
}

pub(crate) fn git_stdout(args: &[&str]) -> Option<String> {
    let output = runtime::git_command(Path::new("."), args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!stdout.is_empty()).then_some(stdout)
}

pub(crate) fn branch_divergence_output(
    command: &str,
    branch: &str,
    main_ref: &str,
    commits_behind: usize,
    commits_ahead: Option<usize>,
    missing_fixes: &[String],
) -> BashCommandOutput {
    let relation = commits_ahead.map_or_else(
        || format!("is {commits_behind} commit(s) behind"),
        |ahead| format!("has diverged ({ahead} ahead, {commits_behind} behind)"),
    );
    let missing_summary = if missing_fixes.is_empty() {
        "(none surfaced)".to_string()
    } else {
        missing_fixes.join("; ")
    };
    let stderr = format!(
        "branch divergence detected before workspace tests: `{branch}` {relation} `{main_ref}`. Missing commits: {missing_summary}. Merge or rebase `{main_ref}` before re-running `{command}`."
    );

    BashCommandOutput {
        stdout: String::new(),
        stderr: stderr.clone(),
        raw_output_path: None,
        interrupted: false,
        is_image: None,
        background_task_id: None,
        backgrounded_by_user: None,
        assistant_auto_backgrounded: None,
        dangerously_disable_sandbox: None,
        return_code_interpretation: Some("preflight_blocked:branch_divergence".to_string()),
        no_output_expected: Some(false),
        structured_content: Some(vec![serde_json::to_value(
            LaneEvent::new(
                LaneEventName::BranchStaleAgainstMain,
                LaneEventStatus::Blocked,
                iso8601_now(),
            )
            .with_failure_class(LaneFailureClass::BranchDivergence)
            .with_detail(stderr.clone())
            .with_data(json!({
                "branch": branch,
                "mainRef": main_ref,
                "commitsBehind": commits_behind,
                "commitsAhead": commits_ahead,
                "missingCommits": missing_fixes,
                "blockedCommand": command,
                "recommendedAction": format!("merge or rebase {main_ref} before workspace tests")
            })),
        )
        .expect("lane event should serialize")]),
        persisted_output_path: None,
        persisted_output_size: None,
        sandbox_status: None,
    }
}

pub(crate) fn render_job_read(read: &runtime::JobRead, max_chars: usize) -> String {
    let output = read.output.trim_end();
    let output = if output.chars().count() > max_chars {
        let head: String = output.chars().take(max_chars / 2).collect();
        let tail: String = {
            let chars: Vec<char> = output.chars().collect();
            chars[chars.len() - max_chars / 2..].iter().collect()
        };
        format!("{head}\n... [output truncated] ...\n{tail}")
    } else if output.is_empty() {
        "(no new output)".to_string()
    } else {
        output.to_string()
    };
    let dropped = if read.dropped_bytes > 0 {
        format!(" ({} earlier bytes discarded)", read.dropped_bytes)
    } else {
        String::new()
    };
    format!("[{}: {}{dropped}]\n{output}", read.id, read.state)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_bash_output(input: BashOutputInput) -> Result<String, String> {
    let wait = std::time::Duration::from_secs(input.wait_seconds.unwrap_or(0).min(120));
    let read = runtime::global_background_jobs().read_new(&input.bash_id, wait)?;
    Ok(render_job_read(&read, MAX_BASH_OUTPUT_CHARS))
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_kill_shell(input: KillShellInput) -> Result<String, String> {
    let read = runtime::global_background_jobs().kill(&input.shell_id)?;
    Ok(render_job_read(&read, 4_000))
}

/// Classify `PowerShell` command permission based on command type and path.
/// ROADMAP #50: Read-only commands targeting CWD paths get `WorkspaceWrite`,
/// all others remain `DangerFullAccess`.
pub(crate) fn classify_powershell_permission(command: &str) -> PermissionMode {
    // Read-only commands that are safe when targeting workspace paths
    const READ_ONLY_COMMANDS: &[&str] = &[
        "Get-Content",
        "Get-ChildItem",
        "Test-Path",
        "Get-Item",
        "Get-ItemProperty",
        "Get-FileHash",
        "Select-String",
    ];

    // Check if command starts with a read-only cmdlet
    let cmd_lower = command.trim().to_lowercase();
    let is_read_only_cmd = READ_ONLY_COMMANDS
        .iter()
        .any(|cmd| cmd_lower.starts_with(&cmd.to_lowercase()));

    if !is_read_only_cmd {
        return PermissionMode::DangerFullAccess;
    }

    // Check if the path is within workspace (CWD or subdirectory)
    // Extract path from command - look for -Path or positional parameter
    let path = extract_powershell_path(command);
    match path {
        Some(p) if is_within_workspace(&p) => PermissionMode::WorkspaceWrite,
        _ => PermissionMode::DangerFullAccess,
    }
}

/// Extract the path argument from a `PowerShell` command.
pub(crate) fn extract_powershell_path(command: &str) -> Option<String> {
    // Look for -Path parameter
    if let Some(idx) = command.to_lowercase().find("-path") {
        let after_path = &command[idx + 5..];
        let path = after_path.split_whitespace().next()?;
        return Some(path.trim_matches('"').trim_matches('\'').to_string());
    }

    // Look for positional path parameter (after command name)
    let parts: Vec<&str> = command.split_whitespace().collect();
    if parts.len() >= 2 {
        // Skip the cmdlet name and take the first argument
        let first_arg = parts[1];
        // Check if it looks like a path (contains \, /, or .)
        if first_arg.contains(['\\', '/', '.']) {
            return Some(first_arg.trim_matches('"').trim_matches('\'').to_string());
        }
    }

    None
}

pub(crate) fn run_powershell(input: PowerShellInput) -> Result<String, String> {
    to_pretty_json(execute_powershell(input).map_err(|error| error.to_string())?)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn execute_powershell(
    input: PowerShellInput,
) -> std::io::Result<runtime::BashCommandOutput> {
    let _ = &input.description;
    if let Some(output) = workspace_test_branch_preflight(&input.command) {
        return Ok(output);
    }
    let shell = detect_powershell_shell()?;
    execute_shell_command(
        shell,
        &input.command,
        input.timeout,
        input.run_in_background,
    )
}

pub(crate) fn detect_powershell_shell() -> std::io::Result<&'static str> {
    if command_exists("pwsh") {
        Ok("pwsh")
    } else if command_exists("powershell") {
        Ok("powershell")
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "PowerShell executable not found (expected `pwsh` or `powershell` in PATH)",
        ))
    }
}

/// Whether `command` is an executable on this process's `PATH`. Searched
/// here, not with `sh -lc 'command -v'`: a login shell reads /etc/profile,
/// which on Debian and Ubuntu replaces PATH, so programs in other folders
/// were never found.
pub(crate) fn command_exists(command: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let names: Vec<String> = if cfg!(windows) {
        ["", ".exe", ".cmd", ".bat"]
            .iter()
            .map(|ext| format!("{command}{ext}"))
            .collect()
    } else {
        vec![command.to_string()]
    };
    std::env::split_paths(&path).any(|dir| names.iter().any(|name| is_executable(&dir.join(name))))
}

fn is_executable(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn execute_shell_command(
    shell: &str,
    command: &str,
    timeout: Option<u64>,
    run_in_background: Option<bool>,
) -> std::io::Result<runtime::BashCommandOutput> {
    if run_in_background.unwrap_or(false) {
        let child = std::process::Command::new(shell)
            .arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-Command")
            .arg(command)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        return Ok(runtime::BashCommandOutput {
            stdout: String::new(),
            stderr: String::new(),
            raw_output_path: None,
            interrupted: false,
            is_image: None,
            background_task_id: Some(child.id().to_string()),
            backgrounded_by_user: Some(true),
            assistant_auto_backgrounded: Some(false),
            dangerously_disable_sandbox: None,
            return_code_interpretation: None,
            no_output_expected: Some(true),
            structured_content: None,
            persisted_output_path: None,
            persisted_output_size: None,
            sandbox_status: None,
        });
    }

    let mut process = std::process::Command::new(shell);
    process
        .arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-Command")
        .arg(command);
    process
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    // Reads the output while waiting: a command that prints more than a pipe
    // holds would otherwise never end. Esc stops it too.
    let run = runtime::run_child(
        runtime::own_process_group(&mut process).spawn()?,
        timeout.map(Duration::from_millis),
    )?;
    let mut result = runtime::BashCommandOutput {
        stdout: String::from_utf8_lossy(&run.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
        raw_output_path: None,
        interrupted: false,
        is_image: None,
        background_task_id: None,
        backgrounded_by_user: None,
        assistant_auto_backgrounded: None,
        dangerously_disable_sandbox: None,
        return_code_interpretation: None,
        no_output_expected: Some(run.stdout.is_empty() && run.stderr.is_empty()),
        structured_content: None,
        persisted_output_path: None,
        persisted_output_size: None,
        sandbox_status: None,
    };
    let note = match run.end {
        runtime::ChildEnd::Exited(status) => {
            result.return_code_interpretation = status
                .code()
                .filter(|code| *code != 0)
                .map(|code| format!("exit_code:{code}"));
            return Ok(result);
        }
        runtime::ChildEnd::Stopped => "Stopped by the user".to_string(),
        runtime::ChildEnd::TimedOut => {
            let timeout_ms = timeout.unwrap_or_default();
            let is_test = is_test_command(command);
            result.return_code_interpretation =
                Some(if is_test { "test.hung" } else { "timeout" }.to_string());
            result.structured_content =
                Some(vec![test_timeout_provenance(command, timeout_ms, is_test)]);
            format!("Command exceeded timeout of {timeout_ms} ms")
        }
    };
    result.interrupted = true;
    result.no_output_expected = Some(false);
    result.stderr = if result.stderr.trim().is_empty() {
        note
    } else {
        format!("{}\n{note}", result.stderr.trim_end())
    };
    Ok(result)
}

pub(crate) fn is_test_command(command: &str) -> bool {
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

pub(crate) fn test_timeout_provenance(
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
            "provenance": "shell.timeout",
            "classification": if classified_as_test_hang { "test.hung" } else { "timeout" }
        }
    })
}
