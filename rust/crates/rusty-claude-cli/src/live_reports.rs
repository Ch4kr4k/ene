//! Read-only reports the REPL prints: `/status`, `/history`, `/sandbox`,
//! `/cost`, `/config`, `/memory`, `/agents`, `/mcp`, `/skills`, `/plugins`,
//! `/diff` and `/version`.

#[allow(clippy::wildcard_imports)]
use crate::*;

impl LiveCli {
    pub(crate) fn print_status(&self) {
        let cumulative = self.runtime.usage().cumulative_usage();
        let latest = self.runtime.usage().current_turn_usage();
        println!(
            "{}",
            format_status_report(
                &self.model,
                StatusUsage {
                    message_count: self.runtime.session().messages.len(),
                    turns: self.runtime.usage().turns(),
                    latest,
                    cumulative,
                    estimated_tokens: self.runtime.estimated_tokens(),
                },
                self.permission_mode.as_str(),
                &status_context(Some(&self.session.path)).expect("status context should load"),
                None, // #148: REPL /status doesn't carry flag provenance
                None,
            )
        );
        if let Ok(cwd) = env::current_dir() {
            let broken = commands::broken_definition_files(&cwd);
            if !broken.is_empty() {
                println!("\nBroken definition files (not loaded)");
                for (path, reason) in broken {
                    println!("  {}  {reason}", path.display());
                }
            }
            let off = turned_off_features(&cwd);
            if !off.is_empty() {
                println!("\nTurned off");
                for (feature, by) in off {
                    println!("  {feature:<28} {by}");
                }
            }
        }
    }

    pub(crate) fn print_prompt_history(&self, count: Option<&str>) {
        let limit = match parse_history_count(count) {
            Ok(limit) => limit,
            Err(message) => {
                eprintln!("{message}");
                return;
            }
        };
        let session_entries = &self.runtime.session().prompt_history;
        let entries = if session_entries.is_empty() {
            if self.prompt_history.is_empty() {
                collect_session_prompt_history(self.runtime.session())
            } else {
                self.prompt_history
                    .iter()
                    .map(|entry| PromptHistoryEntry {
                        timestamp_ms: entry.timestamp_ms,
                        text: entry.text.clone(),
                    })
                    .collect()
            }
        } else {
            session_entries
                .iter()
                .map(|entry| PromptHistoryEntry {
                    timestamp_ms: entry.timestamp_ms,
                    text: entry.text.clone(),
                })
                .collect()
        };
        println!("{}", render_prompt_history_report(&entries, limit));
    }

    pub(crate) fn print_sandbox_status() {
        let cwd = env::current_dir().expect("current dir");
        let loader = ConfigLoader::default_for(&cwd);
        let runtime_config = loader
            .load()
            .unwrap_or_else(|_| runtime::RuntimeConfig::empty());
        println!(
            "{}",
            format_sandbox_report(&resolve_sandbox_status(runtime_config.sandbox(), &cwd))
        );
    }

    pub(crate) fn print_cost(&self) {
        let cumulative = self.runtime.usage().cumulative_usage();
        println!("{}", format_cost_report(Some(&self.model), cumulative));
    }

    pub(crate) fn print_config(section: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
        println!("{}", render_config_report(section)?);
        Ok(())
    }

    pub(crate) fn print_memory() -> Result<(), Box<dyn std::error::Error>> {
        println!("{}", render_memory_report()?);
        Ok(())
    }

    pub(crate) fn print_agents(
        args: Option<&str>,
        output_format: CliOutputFormat,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let cwd = env::current_dir()?;
        match output_format {
            CliOutputFormat::Text => println!("{}", handle_agents_slash_command(args, &cwd)?),
            CliOutputFormat::Json => {
                let value = handle_agents_slash_command_json(args, &cwd)?;
                // #789: parity with print_mcp/#788 print_skills — exit 1 when envelope
                // reports an error so automation can rely on exit code instead of
                // parsing the JSON status field.
                let is_error = value.get("status").and_then(|v| v.as_str()) == Some("error");
                println!("{}", serde_json::to_string_pretty(&value)?);
                if is_error {
                    std::process::exit(1);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn print_mcp(
        args: Option<&str>,
        output_format: CliOutputFormat,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // `claw mcp serve` starts a stdio MCP server exposing claw's built-in
        // tools. All other `mcp` subcommands fall through to the existing
        // configured-server reporter (`list`, `status`, ...).
        if matches!(args.map(str::trim), Some("serve")) {
            return run_mcp_serve();
        }
        if let Some(rest) = args.and_then(|args| args.trim().strip_prefix("add-json")) {
            let message = mcp_add_json(rest, &env::current_dir()?, || {
                let mut text = String::new();
                io::stdin().read_to_string(&mut text)?;
                Ok(text)
            })?;
            println!("{message}");
            return Ok(());
        }
        let cwd = env::current_dir()?;
        match output_format {
            CliOutputFormat::Text => println!("{}", handle_mcp_slash_command(args, &cwd)?),
            CliOutputFormat::Json => {
                let value = handle_mcp_slash_command_json(args, &cwd)?;
                // Propagate ok:false → non-zero exit so automation callers
                // can rely on exit code instead of inspecting the envelope.
                // (#68: mcp error envelopes previously always exited 0.)
                let is_error = value.get("ok").and_then(serde_json::Value::as_bool) == Some(false)
                    || value.get("status").and_then(serde_json::Value::as_str) == Some("error");
                println!("{}", serde_json::to_string_pretty(&value)?);
                if is_error {
                    std::process::exit(1);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn print_skills(
        args: Option<&str>,
        output_format: CliOutputFormat,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let cwd = env::current_dir()?;
        match output_format {
            CliOutputFormat::Text => println!("{}", handle_skills_slash_command(args, &cwd)?),
            CliOutputFormat::Json => {
                let result = handle_skills_slash_command_json(args, &cwd)?;
                let is_error = result.get("status").and_then(|v| v.as_str()) == Some("error");
                // #739: action:"help" with unexpected set is a usage response, not a fatal error;
                // don't return Err which would emit a second error envelope from the generic path.
                let is_help_action = result.get("action").and_then(|v| v.as_str()) == Some("help");
                println!("{}", serde_json::to_string_pretty(&result)?);
                if is_error && !is_help_action {
                    // #788: the error JSON is already emitted above; returning Err here
                    // would cause the top-level handler to emit a second error envelope.
                    // Exit directly to signal failure without a duplicate envelope.
                    std::process::exit(1);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn print_plugins(
        action: Option<&str>,
        target: Option<&str>,
        output_format: CliOutputFormat,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let cwd = env::current_dir()?;
        // #803: reject flag-shaped tokens in list filter for BOTH text and JSON modes.
        // Previously the guard was JSON-only (#793); text mode silently returned empty success.
        if action == Some("list") {
            if let Some(filter) = target {
                if filter.starts_with('-') {
                    if matches!(output_format, CliOutputFormat::Json) {
                        // ROADMAP #817: this is a handled local inventory parse error.
                        // Keep it on stdout in JSON mode so `plugins list --` matches the
                        // sibling JSON inventory/local surfaces instead of falling through
                        // to the top-level stderr error path.
                        let obj = json!({
                            "type": "error",
                            "kind": "plugin",
                            "action": "list",
                            "status": "error",
                            "error_kind": "cli_parse",
                            "error": format!("unknown option for `claw plugins list`: {filter}"),
                            "message": format!("unknown option for `claw plugins list`: {filter}"),
                            "unexpected": filter,
                            "hint": "Usage: claw plugins list [<filter>]\nFilters are id substrings, not flags.",
                            "exit_code": 1,
                        });
                        println!("{}", serde_json::to_string_pretty(&obj)?);
                        std::process::exit(1);
                    }
                    return Err(format!(
                        "unknown option for `claw plugins list`: {filter}\nUsage: claw plugins list [<filter>]\nFilters are id substrings, not flags."
                    ).into());
                }
            }
        }
        let payload = plugins_command_payload_for(
            &cwd,
            action,
            target,
            match output_format {
                CliOutputFormat::Json => ConfigWarningMode::SuppressStderr,
                CliOutputFormat::Text => ConfigWarningMode::EmitStderr,
            },
        )?;
        match output_format {
            CliOutputFormat::Text => {
                // #806: text-mode show must return error when plugin not found (parity with JSON)
                let action_str = action.unwrap_or("list");
                if matches!(action_str, "show" | "info" | "describe") {
                    if let Some(name) = target {
                        let needle = name.to_lowercase();
                        let found = payload.plugins.iter().any(|p| {
                            p.get("id")
                                .and_then(|v| v.as_str())
                                .map(|id| id.to_lowercase() == needle)
                                .unwrap_or(false)
                        });
                        if !found {
                            return Err(format!(
                                "plugin_not_found: plugin '{}' not found\nRun `claw plugins list` to see available plugins.",
                                name
                            ).into());
                        }
                    }
                }
                println!("{}", payload.message);
            }
            CliOutputFormat::Json => {
                let action_str = action.unwrap_or("list");
                // #743/#420: plugins help must return a usage envelope matching agents/mcp/skills help shape.
                if matches!(action_str, "help" | "-h" | "--help") {
                    let cwd_str = cwd.display().to_string();
                    let obj = json!({
                        "kind": "plugin",
                        "action": "help",
                        "status": "ok",
                        "unexpected": null,
                        "usage": {
                            "direct_cli": "claw plugins [list|show <id>|install <id>|enable <id>|disable <id>|uninstall <id>|update <id>|help]",
                            "slash_command": "/plugins [list|show <id>|install <id>|enable <id>|disable <id>|uninstall <id>|update <id>|help]",
                        },
                        "cwd": cwd_str,
                    });
                    println!("{}", serde_json::to_string_pretty(&obj)?);
                    return Ok(());
                }
                // For show/info/describe, filter to the named plugin (exact match).
                // For list with a target, treat target as a substring filter.
                let is_show_action = matches!(action_str, "show" | "info" | "describe");
                let is_list_action = action_str == "list";
                let filtered_plugins: Vec<_> = if is_show_action {
                    if let Some(name) = target {
                        let needle = name.to_lowercase();
                        payload
                            .plugins
                            .iter()
                            .filter(|p| {
                                p.get("id")
                                    .and_then(|v| v.as_str())
                                    .map(|id| id.to_lowercase() == needle)
                                    .unwrap_or(false)
                            })
                            .cloned()
                            .collect()
                    } else {
                        payload.plugins.clone()
                    }
                } else if is_list_action {
                    if let Some(filter) = target {
                        let needle = filter.to_lowercase();
                        payload
                            .plugins
                            .iter()
                            .filter(|p| {
                                p.get("id")
                                    .and_then(|v| v.as_str())
                                    .map(|id| id.to_lowercase().contains(&needle))
                                    .unwrap_or(false)
                            })
                            .cloned()
                            .collect()
                    } else {
                        payload.plugins.clone()
                    }
                } else {
                    payload.plugins.clone()
                };
                // Return not-found error for show with missing target.
                if is_show_action {
                    if let Some(name) = target {
                        if filtered_plugins.is_empty() {
                            let obj = json!({
                                "kind": "plugin",
                                "action": action_str,
                                "status": "error",
                                "error_kind": "plugin_not_found",
                                "requested": name,
                                // #734: parity with skills show which always emits a message field
                                "message": format!("plugin '{}' not found", name),
                                // #760: hint so callers know how to enumerate available plugins
                                "hint": "Run `claw plugins list` to see available plugins.",
                            });
                            println!("{}", serde_json::to_string_pretty(&obj)?);
                            // #789: exit 1 on not-found so automation can rely on exit code
                            std::process::exit(1);
                        }
                    }
                }
                let enabled_count = filtered_plugins
                    .iter()
                    .filter(|p| p.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false))
                    .count();
                let disabled_count = filtered_plugins.len().saturating_sub(enabled_count);
                let mut obj = json!({
                    "kind": "plugin",
                    "action": action_str,
                    "status": payload.status,
                    "summary": {
                        "total": filtered_plugins.len(),
                        "enabled": enabled_count,
                        "disabled": disabled_count,
                        "load_failures": payload.load_failures.len(),
                    },
                    "config_load_error": payload.config_load_error,
                    "mcp_validation": payload.mcp_validation.json_value(),
                    "plugins": filtered_plugins,
                    "load_failures": payload.load_failures,
                });
                // Only include operation-result fields for mutating actions (not list/show)
                if action_str != "list" && !is_show_action {
                    obj["target"] = json!(target);
                    obj["reload_runtime"] = json!(payload.reload_runtime);
                    obj["message"] = json!(payload.message);
                }
                println!("{}", serde_json::to_string_pretty(&obj)?);
            }
        }
        Ok(())
    }

    /// `/diff`: on a terminal, the colored per-file view the diff panel uses
    /// (totals, one row per file, then highlighted hunks; new files
    /// included); piped, or with `NO_COLOR`, the plain `git diff` report.
    pub(crate) fn print_diff(mode: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
        let cwd = env::current_dir()?;
        let roots = diff_roots(&cwd, &tools::additional_workspace_roots());
        // `/diff <name>`: one repository's tab, by its label.
        let (roots, mode) = match mode.map(str::trim) {
            Some(name) if roots.len() > 1 && roots.iter().any(|(label, _)| label == name) => (
                roots
                    .into_iter()
                    .filter(|(label, _)| label == name)
                    .collect::<Vec<_>>(),
                None,
            ),
            _ => (roots, mode),
        };
        if roots.len() <= 1 {
            let root = roots.first().map_or(cwd, |(_, path)| path.clone());
            return Self::print_diff_in(&root, mode);
        }
        let labels = roots
            .iter()
            .map(|(label, _)| label.as_str())
            .collect::<Vec<_>>();
        println!(
            "{} repositories: {}  (/diff <name> shows one)",
            roots.len(),
            labels.join(" | ")
        );
        for (label, root) in &roots {
            println!("\n── {label} ({}) ──", root.display());
            Self::print_diff_in(root, mode)?;
        }
        Ok(())
    }

    fn print_diff_in(root: &Path, mode: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(mode) = mode {
            println!("{}", render_diff_summary_for(root, mode)?);
            return Ok(());
        }
        if io::stdout().is_terminal() && env::var_os("NO_COLOR").is_none() {
            let files = diff_panel::collect(root).unwrap_or_default();
            if !files.is_empty() {
                let width = crossterm::terminal::size()
                    .map_or(100, |(cols, _)| usize::from(cols))
                    .max(40);
                let mut out = io::stdout().lock();
                for row in diff_panel::render(&files, width) {
                    writeln!(out, "{}", row.trim_end())?;
                }
                return Ok(());
            }
        }
        println!("{}", render_diff_report_for(root)?);
        Ok(())
    }

    pub(crate) fn print_version(output_format: CliOutputFormat) {
        let _ = crate::print_version(output_format);
    }
}

/// The git repositories `/diff` shows, each with a short label: the one the
/// working directory is in (or, in a folder of repositories, each repository
/// directly inside it), then those of directories added with `/add-dir`.
/// Repositories are listed once, by their top-level directory.
pub(crate) fn diff_roots(cwd: &Path, added: &[PathBuf]) -> Vec<(String, PathBuf)> {
    fn toplevel(dir: &Path) -> Option<PathBuf> {
        let output = std::process::Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(dir)
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        Some(PathBuf::from(
            String::from_utf8_lossy(&output.stdout).trim(),
        ))
    }
    let mut candidates = Vec::new();
    if let Some(top) = toplevel(cwd) {
        candidates.push(top);
    } else if let Ok(entries) = std::fs::read_dir(cwd) {
        let mut repos = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.join(".git").exists())
            .collect::<Vec<_>>();
        repos.sort();
        candidates.extend(repos);
    }
    candidates.extend(added.iter().filter_map(|dir| toplevel(dir)));
    let mut roots: Vec<(String, PathBuf)> = Vec::new();
    for path in candidates {
        let path = path.canonicalize().unwrap_or(path);
        if roots.iter().any(|(_, seen)| *seen == path) {
            continue;
        }
        let base = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().to_string(),
        );
        let mut label = base.clone();
        let mut n = 2;
        while roots.iter().any(|(seen, _)| *seen == label) {
            label = format!("{base}-{n}");
            n += 1;
        }
        roots.push((label, path));
    }
    roots
}

/// Features a setting or environment variable has switched off, with what
/// did it: `/status` shows them, so a missing feature is not a mystery.
pub(crate) fn turned_off_features(cwd: &Path) -> Vec<(&'static str, String)> {
    let mut off = Vec::new();
    for (var, feature) in [
        ("CLAW_INLINE_IMAGES", "inline images"),
        ("CLAW_MERMAID", "mermaid diagrams"),
        ("CLAW_DEFER_TOOLS", "deferred tool descriptions"),
    ] {
        if env::var(var).is_ok_and(|value| value.trim() == "0") {
            off.push((feature, format!("{var}=0")));
        }
    }
    if env::var_os("NO_COLOR").is_some() {
        off.push(("colors", "NO_COLOR".to_string()));
    }
    if let Ok(config) = ConfigLoader::default_for(cwd).load() {
        if config.all_hooks_disabled() {
            off.push(("hooks", "disableAllHooks".to_string()));
        }
        if config.feature_config().skill_shell_disabled() {
            off.push((
                "skill shell commands",
                "disableSkillShellExecution".to_string(),
            ));
        }
        if config
            .get("autoMemoryEnabled")
            .and_then(|value| value.as_bool())
            == Some(false)
        {
            off.push(("auto memory", "autoMemoryEnabled: false".to_string()));
        }
        if !config.sandbox().enabled.unwrap_or(true) {
            off.push(("shell sandbox", "sandbox.enabled: false".to_string()));
        }
    }
    off
}

/// `claw mcp add-json [--scope local|project|user] <name> <json|->`: adds an
/// MCP server from its JSON config (`-` reads it from stdin) to the scope's
/// settings file (default: `.claw/settings.local.json`).
pub(crate) fn mcp_add_json(
    args: &str,
    cwd: &Path,
    read_stdin: impl FnOnce() -> io::Result<String>,
) -> Result<String, Box<dyn std::error::Error>> {
    const USAGE: &str = "usage: claw mcp add-json [--scope local|project|user] <name> <json|->";
    let mut scope = "local";
    let mut words = Vec::new();
    let mut parts = args.split_whitespace().peekable();
    while let Some(word) = parts.next() {
        match word {
            "--scope" | "-s" => scope = parts.next().ok_or(USAGE)?,
            _ if words.is_empty() => words.push(word.to_string()),
            _ => {
                // The JSON is the rest of the line, spaces included.
                let mut json = word.to_string();
                for rest in parts.by_ref() {
                    json.push(' ');
                    json.push_str(rest);
                }
                words.push(json);
            }
        }
    }
    let [name, json] = words.as_slice() else {
        return Err(USAGE.into());
    };
    let json = if json == "-" {
        read_stdin()?
    } else {
        json.clone()
    };
    let server: serde_json::Value = serde_json::from_str(json.trim())
        .map_err(|error| format!("the server config is not valid JSON: {error}"))?;
    let object = server
        .as_object()
        .ok_or("the server config must be a JSON object")?;
    if !object.contains_key("command") && !object.contains_key("url") {
        return Err("the server config needs a \"command\" (stdio) or a \"url\" (http/sse)".into());
    }
    let path = match scope {
        "local" => cwd.join(".claw").join("settings.local.json"),
        "project" => cwd.join(".claw").join("settings.json"),
        "user" => runtime::default_config_home().join("settings.json"),
        other => return Err(format!("unknown scope `{other}`; {USAGE}").into()),
    };
    let mut root: serde_json::Value = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    let servers = root
        .as_object_mut()
        .ok_or("settings must be a JSON object")?
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or("mcpServers must be a JSON object")?;
    let replaced = servers.insert(name.clone(), server).is_some();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(&path, format!("{}\n", serde_json::to_string_pretty(&root)?))?;
    Ok(format!(
        "{} MCP server `{name}` in {}.",
        if replaced { "Replaced" } else { "Added" },
        path.display()
    ))
}
