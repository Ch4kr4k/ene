//! `ene security` (also `ene security audit`): a read-only pass over the
//! settings that decide what ene may do on this machine, in the same check
//! format as `ene doctor`. Nothing is changed; each warning says how to fix
//! it.

#[allow(clippy::wildcard_imports)]
use super::*;

/// Top-level keys of a project config file that decide what runs on this
/// machine, or how it is confined.
const RISKY_PROJECT_KEYS: &[&str] = &[
    "hooks",
    "mcpServers",
    "permissions",
    "permissionMode",
    "sandbox",
    "plugins",
    "enabledPlugins",
    "harnessDir",
    "modelServers",
    "env",
];

/// Tools whose bare name in an allow rule approves every call.
const BROAD_TOOLS: &[&str] = &["bash", "Bash", "PowerShell", "write_file", "edit_file", "*"];

pub(crate) struct SecurityReport {
    checks: Vec<DiagnosticCheck>,
}

impl SecurityReport {
    fn render(&self) -> String {
        let warnings = self
            .checks
            .iter()
            .filter(|check| check.level != DiagnosticLevel::Ok)
            .count();
        let mut lines = vec![format!(
            "Security audit\n  Checks           {}\n  Warnings         {warnings}",
            self.checks.len()
        )];
        for check in &self.checks {
            lines.push(String::new());
            lines.push(render_diagnostic_check(check));
            if let Some(hint) = &check.hint {
                lines.push(format!("  Fix              {hint}"));
            }
        }
        lines.join("\n")
    }

    fn json_value(&self) -> Value {
        json!({
            "kind": "security",
            "action": "audit",
            "warnings": self.checks.iter().filter(|c| c.level != DiagnosticLevel::Ok).count(),
            "checks": self.checks.iter().map(|check| json!({
                "name": check.name,
                "status": check.level.label(),
                "summary": check.summary,
                "details": check.details,
                "hint": check.hint,
            })).collect::<Vec<_>>(),
        })
    }
}

fn warn(name: &'static str, summary: impl Into<String>, hint: &str) -> DiagnosticCheck {
    let mut check = DiagnosticCheck::new(name, DiagnosticLevel::Warn, summary);
    check.hint = Some(hint.to_string());
    check
}

fn ok(name: &'static str, summary: impl Into<String>) -> DiagnosticCheck {
    DiagnosticCheck::new(name, DiagnosticLevel::Ok, summary)
}

pub(crate) fn run_security_audit(
    output_format: CliOutputFormat,
    permission_mode: PermissionModeProvenance,
) -> Result<(), Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let report = security_report(&cwd, &permission_mode);
    match output_format {
        CliOutputFormat::Text => println!("{}", report.render()),
        CliOutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&report.json_value())?)
        }
    }
    Ok(())
}

pub(crate) fn security_report(
    cwd: &Path,
    permission_mode: &PermissionModeProvenance,
) -> SecurityReport {
    let loader = ConfigLoader::default_for(cwd);
    let config = loader
        .load()
        .unwrap_or_else(|_| runtime::RuntimeConfig::empty());
    let mut checks = vec![
        check_sandbox(&config, cwd),
        check_permission_mode(permission_mode),
        check_allow_rules(&config),
        check_project_configs(&loader, &config),
        check_mcp_servers(&config),
        check_plugins(&loader, &config, cwd),
        check_credentials(loader.config_home()),
    ];
    if let Some(check) = check_quarantined_memories(cwd) {
        checks.push(check);
    }
    SecurityReport { checks }
}

fn check_sandbox(config: &runtime::RuntimeConfig, cwd: &Path) -> DiagnosticCheck {
    let status = runtime::resolve_sandbox_status(config.sandbox(), cwd);
    if !status.enabled {
        return warn(
            "sandbox",
            "off: shell commands run with your full user rights",
            "set \"sandbox\": {\"enabled\": true} (needs Bubblewrap)",
        );
    }
    if !status.active {
        return warn(
            "sandbox",
            format!(
                "on but not working, so shell commands are refused: {}",
                status
                    .fallback_reason
                    .as_deref()
                    .unwrap_or("unknown reason")
            ),
            "install Bubblewrap (bwrap) and allow unprivileged user namespaces",
        );
    }
    if status.requested.hide_secrets {
        ok("sandbox", "on, with secrets hidden (sandbox.hideSecrets)")
    } else {
        let mut check = ok(
            "sandbox",
            "on; commands can read your files and environment (API keys, ~/.ssh)",
        );
        check.details = vec![
            "for untrusted repositories, set \"sandbox\": {\"hideSecrets\": true}".to_string(),
        ];
        check
    }
}

fn check_permission_mode(permission_mode: &PermissionModeProvenance) -> DiagnosticCheck {
    if permission_mode.mode == PermissionMode::DangerFullAccess {
        warn(
            "permission mode",
            format!(
                "danger-full-access (from {}): nothing asks before writes or commands",
                permission_mode.source.as_str()
            ),
            "use workspace-write by default; pass --permission-mode danger-full-access only when needed",
        )
    } else {
        ok(
            "permission mode",
            format!(
                "{} (from {})",
                permission_mode.mode.as_str(),
                permission_mode.source.as_str()
            ),
        )
    }
}

fn check_allow_rules(config: &runtime::RuntimeConfig) -> DiagnosticCheck {
    let broad: Vec<String> = config
        .permission_rules()
        .allow()
        .iter()
        .filter(|rule| {
            let rule = rule.trim();
            BROAD_TOOLS.contains(&rule) || rule.ends_with("(*)") || rule.ends_with("(**)")
        })
        .cloned()
        .collect();
    if broad.is_empty() {
        ok(
            "allow rules",
            format!(
                "{} rule(s), none approves a whole tool",
                config.permission_rules().allow().len()
            ),
        )
    } else {
        let mut check = warn(
            "allow rules",
            format!("{} rule(s) approve every call of a tool", broad.len()),
            "narrow them to commands or paths, e.g. Bash(cargo test:*)",
        );
        check.details = broad;
        check
    }
}

fn check_project_configs(
    loader: &ConfigLoader,
    config: &runtime::RuntimeConfig,
) -> DiagnosticCheck {
    let untrusted = loader.untrusted_files().len();
    let mut risky = Vec::new();
    for entry in config.loaded_entries() {
        if entry.source == ConfigSource::User {
            continue;
        }
        let Ok(text) = fs::read_to_string(&entry.path) else {
            continue;
        };
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let keys: Vec<&str> = RISKY_PROJECT_KEYS
            .iter()
            .copied()
            .filter(|key| object.get(*key).is_some_and(|value| !value.is_null()))
            .collect();
        let gated = loader
            .untrusted_files()
            .iter()
            .any(|file| file.path == entry.path);
        if !keys.is_empty() && !gated {
            risky.push(format!("{}: {}", entry.path.display(), keys.join(", ")));
        }
    }
    let ignored = if untrusted > 0 {
        format!("; {untrusted} untrusted file(s) ignored until `ene trust`")
    } else {
        String::new()
    };
    if risky.is_empty() {
        ok(
            "project config",
            format!("no trusted project file sets hooks, MCP servers or permissions{ignored}"),
        )
    } else {
        let mut check = warn(
            "project config",
            format!(
                "{} trusted project file(s) change what runs here{ignored}",
                risky.len()
            ),
            "check these settings are yours; `ene trust` re-asks once a file changes",
        );
        check.details = risky;
        check
    }
}

fn check_mcp_servers(config: &runtime::RuntimeConfig) -> DiagnosticCheck {
    let servers = config.mcp().servers();
    let from_projects: Vec<String> = servers
        .iter()
        .filter(|(_, server)| server.scope != ConfigSource::User)
        .filter(|(_, server)| matches!(server.config, runtime::McpServerConfig::Stdio(_)))
        .map(|(name, server)| match &server.config {
            runtime::McpServerConfig::Stdio(stdio) => format!("{name}: {}", stdio.command),
            _ => name.clone(),
        })
        .collect();
    if from_projects.is_empty() {
        ok(
            "MCP servers",
            format!(
                "{} configured, none started from a project's config",
                servers.len()
            ),
        )
    } else {
        let mut check = warn(
            "MCP servers",
            format!(
                "{} server(s) from project config start programs on this machine",
                from_projects.len()
            ),
            "keep MCP servers you did not write in your own settings, or remove them",
        );
        check.details = from_projects;
        check
    }
}

fn check_plugins(
    loader: &ConfigLoader,
    config: &runtime::RuntimeConfig,
    cwd: &Path,
) -> DiagnosticCheck {
    let manager = build_plugin_manager(cwd, loader, config);
    let external: Vec<String> = manager
        .list_plugins()
        .unwrap_or_default()
        .into_iter()
        .filter(|plugin| plugin.enabled && plugin.metadata.kind == plugins::PluginKind::External)
        .map(|plugin| plugin.metadata.id)
        .collect();
    let policy = config.plugins().install_policy().is_some();
    if external.is_empty() {
        ok("plugins", "no installed plugin from outside ene is enabled")
    } else if config.plugins().allow().is_none() {
        let mut check = warn(
            "plugins",
            format!(
                "{} external plugin(s) enabled, without plugins.allow",
                external.len()
            ),
            "list the plugins you mean to run in \"plugins\": {\"allow\": [...]}",
        );
        check.details = external;
        check
    } else {
        let mut check = ok(
            "plugins",
            format!(
                "{} external plugin(s), limited by plugins.allow{}",
                external.len(),
                if policy { ", installPolicy set" } else { "" }
            ),
        );
        check.details = external;
        check
    }
}

fn check_credentials(config_home: &Path) -> DiagnosticCheck {
    let settings = config_home.join("settings.json");
    let has_key = fs::read_to_string(&settings).is_ok_and(|text| text.contains("\"apiKey\""));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let open = fs::metadata(&settings)
            .map(|meta| meta.permissions().mode() & 0o077 != 0)
            .unwrap_or(false);
        if has_key && open {
            return warn(
                "credentials",
                format!(
                    "{} holds an API key and other users can read it",
                    settings.display()
                ),
                &format!("chmod 600 {}", settings.display()),
            );
        }
    }
    ok(
        "credentials",
        if has_key {
            "the saved API key is readable by you only"
        } else {
            "no API key saved in ene's settings"
        },
    )
}

/// Saved memories held back for review (see `runtime::memory_provenance`);
/// `None` when there are none.
fn check_quarantined_memories(cwd: &Path) -> Option<DiagnosticCheck> {
    let mut pending = runtime::quarantined_memories(&runtime::memory_dir(cwd));
    pending.extend(runtime::quarantined_memories(&runtime::shared_memory_dir()));
    if pending.is_empty() {
        return None;
    }
    let mut check = warn(
        "memory",
        format!(
            "{} memory note(s) from untrusted content held back for review",
            pending.len()
        ),
        "review them with /memory review, then approve or delete each",
    );
    check.details = pending
        .iter()
        .map(|entry| format!("{} (from {})", entry.title, entry.source))
        .collect();
    Some(check)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broad_allow_rules_are_named() {
        let rules = ["Bash(cargo test:*)", "bash", "WebFetch(*)", "read_file"];
        let broad: Vec<&&str> = rules
            .iter()
            .filter(|rule| {
                BROAD_TOOLS.contains(rule) || rule.ends_with("(*)") || rule.ends_with("(**)")
            })
            .collect();
        assert_eq!(broad, [&"bash", &"WebFetch(*)"]);
    }
}
