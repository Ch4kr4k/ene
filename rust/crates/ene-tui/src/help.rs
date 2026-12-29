//! Help topics, the model list and ACP status.

#[allow(clippy::wildcard_imports)]
use super::*;

pub fn render_help_topic(topic: LocalHelpTopic) -> String {
    match topic {
        LocalHelpTopic::Status => "Status
  Usage            ene status [--output-format <format>]
  Purpose          show the local workspace snapshot without entering the REPL
  Output           model, permissions, git state, config files, and sandbox status
  Formats          text (default), json
  Related          /status · ene --resume latest /status"
            .to_string(),
        LocalHelpTopic::Sandbox => "Sandbox
  Usage            ene sandbox [--output-format <format>]
  Purpose          inspect the resolved sandbox and isolation state for the current directory
  Output           namespace, network, filesystem, and fallback details
  Formats          text (default), json
  Related          /sandbox · ene status"
            .to_string(),
        LocalHelpTopic::Doctor => "Doctor
  Usage            ene doctor [--output-format <format>]
  Purpose          diagnose local auth, config, workspace, sandbox, and build metadata
  Output           local-only health report; no provider request or session resume required
  Formats          text (default), json
  Related          /doctor · ene --resume latest /doctor"
            .to_string(),
        LocalHelpTopic::Acp => "ACP / Zed
  Usage            ene acp [--output-format <format>] · ene acp serve
  Aliases          ene --acp · ene -acp
  Purpose          `ene acp` shows how to connect an editor; `ene acp serve` runs ene as an Agent Client Protocol agent on stdin/stdout
  Zed              \"agent_servers\": {\"ene\": {\"command\": \"ene\", \"args\": [\"acp\", \"serve\"]}}
  Formats          text (default), json
  Related          MANUAL.md \"Editors (ACP)\" · ene --help"
            .to_string(),
        LocalHelpTopic::Init => "Init
  Usage            ene init [--output-format <format>]
  Purpose          create .ene/settings.json, .ene.json, .gitignore, and CLAUDE.md in the current project
  Output           per-artifact created/updated/partial/deferred/skipped status (idempotent: safe to re-run)
  Formats          text (default), json
  Related          ene status · ene doctor"
            .to_string(),
        LocalHelpTopic::State => "State
  Usage            ene state [--output-format <format>]
  Purpose          read .ene/worker-state.json written by the interactive REPL or a one-shot prompt
  Output           worker id, model, permissions, session reference (text or json)
  Formats          text (default), json
  Produces state   `ene` (interactive REPL) or `ene prompt <text>` (one non-interactive turn)
  Observes state   `ene state` reads; clawhip/CI may poll this file without HTTP
  Exit codes       0 if state file exists and parses; 1 with actionable hint otherwise
  Related          ene status · ROADMAP #139 (this worker-concept contract)"
            .to_string(),
        LocalHelpTopic::Resume => format!(
            "Resume\n  Usage            ene resume [session-path|session-id|{LATEST_SESSION_REFERENCE}] [/slash-command ...] [--output-format <format>]\n  Alias            ene --resume [session-path|session-id|{LATEST_SESSION_REFERENCE}]\n  One prompt       ene -p <text> --resume [session] · ene -p <text> --continue (the latest)\n  Purpose          restore or inspect a saved session without starting a new provider turn\n  Output           session restore or resume-safe command output; missing sessions return session_not_found\n  Formats          text (default), json\n  Related          /resume · /session list · ene --resume {LATEST_SESSION_REFERENCE} /status"
        ),
        LocalHelpTopic::Session => "Session
  Usage            ene session --help [--output-format <format>]
  Purpose          show /session command guidance without loading config, credentials, or a session
  Actions          list · exists <id> · switch <id> · fork <name> · delete <id>
  Direct use       run /session in the REPL or ene --resume SESSION.jsonl /session <action>
  Formats          text (default), json
  Related          ene resume · ene export · .ene/sessions/"
            .to_string(),
        LocalHelpTopic::Compact => "Compact
  Usage            ene compact --help [--output-format <format>]
  Purpose          show compaction guidance without loading config, credentials, or a session
  Direct use       run /compact in the REPL or ene --resume SESSION.jsonl /compact
  Output           compaction removes older tool-detail messages when the selected session is large enough
  Formats          text (default), json
  Related          ene resume · /compact · /status"
            .to_string(),
        LocalHelpTopic::Export => "Export
  Usage            ene export [--session <id|latest>] [--output <path>] [--output-format <format>]
  Purpose          serialize a managed session to JSON for review, transfer, or archival
  Defaults         --session latest (most recent managed session in .ene/sessions/)
  Formats          text (default), json
  Related          /session list · ene --resume latest"
            .to_string(),
        LocalHelpTopic::Version => "Version
  Usage            ene version [--output-format <format>]
  Aliases          ene --version · ene -V
  Purpose          print the ene CLI version and build metadata
  Formats          text (default), json
  Related          ene doctor (full build/auth/config diagnostic)"
            .to_string(),
        LocalHelpTopic::SystemPrompt => "System Prompt
  Usage            ene system-prompt [--cwd <path>] [--date YYYY-MM-DD] [--output-format <format>]
  Purpose          render the resolved system prompt that `ene` would send for the given cwd + date
  Options          --cwd overrides the workspace dir · --date injects a deterministic date stamp
  Formats          text (default), json
  Related          ene doctor · ene dump-manifests"
            .to_string(),
        LocalHelpTopic::DumpManifests => "Dump Manifests
  Usage            ene dump-manifests [--manifests-dir <path>] [--output-format <format>]
  Purpose          emit every skill/agent/tool manifest the resolver would load for the current cwd
  Options          --manifests-dir scopes discovery to a specific directory
  Formats          text (default), json
  Related          ene skills · ene agents · ene doctor"
            .to_string(),
        LocalHelpTopic::BootstrapPlan => "Bootstrap Plan
  Usage            ene bootstrap-plan [--output-format <format>]
  Purpose          list the ordered startup phases the CLI would execute before dispatch
  Output           phase names (text) or structured phase list (json) — primary output is the plan itself
  Formats          text (default), json
  Related          ene doctor · ene status"
            .to_string(),
        LocalHelpTopic::Agents => commands::handle_agents_slash_command(
            Some("--help"),
            &env::current_dir().unwrap_or_default(),
        )
        .unwrap_or_else(|_| "agents help unavailable".to_string()),
        LocalHelpTopic::Skills => commands::handle_skills_slash_command(
            Some("--help"),
            &env::current_dir().unwrap_or_default(),
        )
        .unwrap_or_else(|_| "skills help unavailable".to_string()),
        LocalHelpTopic::Plugins => "Plugins
  Usage            ene plugins [list|show <name>|install <path>|enable <name>|disable <name>|uninstall <name>]
  Purpose          manage lifecycle of plugins that extend tool and hook capabilities
  Formats          text (default), json
  Related          /plugins · ene plugins --help"
            .to_string(),
        LocalHelpTopic::Mcp => "MCP Servers
  Usage            ene mcp [list|show <server>] [--output-format <format>]
  Purpose          inspect configured MCP servers and their connection status
  Formats          text (default), json
  Related          /mcp · ene mcp list"
            .to_string(),
        LocalHelpTopic::Config => "Config
  Usage            ene config [section] [--output-format <format>]
  Purpose          show effective runtime configuration (model, hooks, plugins, env)
  Formats          text (default), json
  Related          /config · ene doctor"
            .to_string(),
        LocalHelpTopic::Model => "Models
  Usage            ene models [help] [--output-format <format>]
  Aliases          ene model
  Purpose          show bounded local model command guidance without entering the REPL
  Output           supported model-selection surfaces and current config model value
  Formats          text (default), json
  Related          /model · ene config model · ene status"
            .to_string(),
        LocalHelpTopic::Settings => "Settings
  Usage            ene settings [help] [--output-format <format>]
  Purpose          show effective settings/config using the local config envelope
  Output           same as ene config settings; no provider request or session resume required
  Formats          text (default), json
  Related          ene config · ene doctor"
            .to_string(),
        LocalHelpTopic::Diff => "Diff
  Usage            ene diff [--output-format <format>]
  Purpose          show the diff of changes relative to the expected base commit
  Formats          text (default), json
  Related          /diff · ROADMAP #148"
            .to_string(),
        LocalHelpTopic::Setup => "Setup
  Usage            ene setup
  Aliases          /setup (inside the REPL)
  Purpose          run the interactive provider setup wizard to configure API key, model, and base URL
  Output           writes provider settings to ~/.ene/settings.json (0600 permissions)
  Related          /model · /config · ene doctor"
            .to_string(),
    }
}

pub(crate) fn local_help_topic_command(topic: LocalHelpTopic) -> &'static str {
    match topic {
        LocalHelpTopic::Status => "status",
        LocalHelpTopic::Sandbox => "sandbox",
        LocalHelpTopic::Doctor => "doctor",
        LocalHelpTopic::Acp => "acp",
        LocalHelpTopic::Init => "init",
        LocalHelpTopic::State => "state",
        LocalHelpTopic::Resume => "resume",
        LocalHelpTopic::Session => "session",
        LocalHelpTopic::Compact => "compact",
        LocalHelpTopic::Export => "export",
        LocalHelpTopic::Version => "version",
        LocalHelpTopic::SystemPrompt => "system-prompt",
        LocalHelpTopic::DumpManifests => "dump-manifests",
        LocalHelpTopic::BootstrapPlan => "bootstrap-plan",
        LocalHelpTopic::Agents => "agents",
        LocalHelpTopic::Skills => "skills",
        LocalHelpTopic::Plugins => "plugins",
        LocalHelpTopic::Mcp => "mcp",
        LocalHelpTopic::Config => "config",
        LocalHelpTopic::Model => "models",
        LocalHelpTopic::Settings => "settings",
        LocalHelpTopic::Diff => "diff",
        LocalHelpTopic::Setup => "setup",
    }
}

pub(crate) fn print_models(
    action: Option<&str>,
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let help_requested = action.is_some_and(|value| matches!(value, "help" | "--help" | "-h"));
    if help_requested {
        return print_help_topic(LocalHelpTopic::Model, output_format);
    }
    if let Some(action) = action {
        return Err(format!(
            "unsupported_models_action: unsupported models action: {action}.\nUsage: ene models [help] [--output-format json]"
        )
        .into());
    }

    let configured_model = config_model_for_current_dir();
    let resolved_config_model = configured_model
        .as_deref()
        .map(resolve_model_alias_with_config);

    match output_format {
        CliOutputFormat::Text => {
            println!("Models");
            println!("  Default          {DEFAULT_MODEL}");
            println!("  Built-in aliases opus, sonnet, haiku");
            if let Some(raw) = configured_model.as_deref() {
                println!(
                    "  Config model     {raw}{}",
                    resolved_config_model
                        .as_deref()
                        .filter(|resolved| *resolved != raw)
                        .map(|resolved| format!(" -> {resolved}"))
                        .unwrap_or_default()
                );
            } else {
                println!("  Config model     <unset>");
            }
            println!("  Usage            ene --model <provider/model> prompt <text>");
        }
        CliOutputFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "kind": "models",
                    "action": "list",
                    "status": "ok",
                    "default_model": DEFAULT_MODEL,
                    "aliases": [
                        {"name": "opus", "model": resolve_model_alias("opus")},
                        {"name": "sonnet", "model": resolve_model_alias("sonnet")},
                        {"name": "haiku", "model": resolve_model_alias("haiku")}
                    ],
                    "configured_model": configured_model,
                    "resolved_configured_model": resolved_config_model,
                    "local_only": true,
                    "requires_credentials": false,
                    "requires_provider_request": false,
                    "message": "Use --model <provider/model> or configure a model in ene settings."
                }))?
            );
        }
    }
    Ok(())
}

pub(crate) fn render_export_help_json() -> serde_json::Value {
    json!({
        "kind": "help",
        "action": "help",
        "status": "ok",
        "topic": "export",
        "command": "export",
        "usage": "ene export [--session <id|latest>] [--output <path>] [--output-format <format>]",
        "purpose": "serialize a managed session to JSON for review, transfer, or archival",
        "defaults": {
            "session": LATEST_SESSION_REFERENCE,
            "session_source": ".ene/sessions/",
            "output": "derived from the selected session when omitted"
        },
        "formats": ["text", "json"],
        "options": [
            {
                "name": "--session",
                "value": "<id|latest>",
                "default": LATEST_SESSION_REFERENCE,
                "description": "managed session to export"
            },
            {
                "name": "--output",
                "aliases": ["-o"],
                "value": "<path>",
                "description": "write the exported transcript to this path"
            },
            {
                "name": "--output-format",
                "value": "<format>",
                "values": ["text", "json"],
                "default": "text",
                "description": "format for the command result envelope"
            },
            {
                "name": "--help",
                "aliases": ["-h"],
                "description": "show help for the export command"
            }
        ],
        "related": ["/session list", "ene --resume latest"]
    })
}

pub(crate) fn render_doctor_help_json() -> serde_json::Value {
    json!({
        "kind": "help",
        "action": "help",
        "status": "ok",
        "topic": "doctor",
        "command": "doctor",
        "schema_version": "1.0",
        "usage": "ene doctor [--output-format <format>]",
        "purpose": "diagnose local auth, config, workspace memory, permissions, sandbox, boot preflight, and build metadata",
        "formats": ["text", "json"],
        "local_only": true,
        "requires_credentials": false,
        "requires_provider_request": false,
        "requires_session_resume": false,
        "mutates_workspace": false,
        "output_fields": ["kind", "action", "status", "message", "report", "has_failures", "summary", "checks", "allowed_tools"],
        "check_names": ["auth", "config", "mcp validation", "hook validation", "install source", "workspace", "memory", "boot preflight", "sandbox", "permissions", "system"],
        "status_values": ["ok", "warn", "fail"],
        "options": [
            {
                "name": "--output-format",
                "value": "<format>",
                "values": ["text", "json"],
                "default": "text",
                "description": "format for the doctor report or help envelope"
            },
            {
                "name": "--help",
                "aliases": ["-h"],
                "description": "show help for the doctor command without running diagnostics"
            }
        ],
        "related": ["/doctor", "ene --resume latest /doctor"],
        "message": render_help_topic(LocalHelpTopic::Doctor),
    })
}

/// Help-topic metadata: usage, purpose, output description, formats,
/// related, aliases, local_only, requires_credentials.
pub(crate) type HelpMetadata = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Vec<String>>,
    Option<Vec<String>>,
    Option<Vec<String>>,
    bool,
    bool,
);

/// #683-#692: extract structured metadata from help prose
pub(crate) fn extract_help_metadata(topic: LocalHelpTopic) -> HelpMetadata {
    let text = render_help_topic(topic);
    let mut usage = None;
    let mut purpose = None;
    let mut output_desc = None;
    let formats = Some(vec!["text".to_string(), "json".to_string()]);
    let mut related = None;
    let mut aliases = None;
    let local_only = matches!(
        topic,
        LocalHelpTopic::Status
            | LocalHelpTopic::Sandbox
            | LocalHelpTopic::Doctor
            | LocalHelpTopic::Version
            | LocalHelpTopic::State
            | LocalHelpTopic::Init
            | LocalHelpTopic::Export
            | LocalHelpTopic::SystemPrompt
            | LocalHelpTopic::DumpManifests
            | LocalHelpTopic::BootstrapPlan
    );
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Usage") {
            let value = rest.trim();
            if !value.is_empty() {
                usage = Some(value.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("Purpose") {
            purpose = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("Output") {
            output_desc = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("Aliases") {
            let parts: Vec<String> = rest
                .split('·')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !parts.is_empty() {
                aliases = Some(parts);
            }
        } else if let Some(rest) = trimmed.strip_prefix("Related") {
            let parts: Vec<String> = rest
                .split('·')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !parts.is_empty() {
                related = Some(parts);
            }
        }
    }
    (
        usage,
        purpose,
        output_desc,
        formats,
        related,
        aliases,
        local_only,
        !local_only,
    )
}

pub(crate) fn render_help_topic_json(topic: LocalHelpTopic) -> serde_json::Value {
    if topic == LocalHelpTopic::Export {
        return render_export_help_json();
    }
    if topic == LocalHelpTopic::Doctor {
        return render_doctor_help_json();
    }

    // #683-#692: extract structured metadata from help prose for machine consumption
    let (usage, purpose, output_desc, formats, related, aliases, local_only, requires_credentials) =
        extract_help_metadata(topic);
    let mut obj = serde_json::json!({
        "kind": "help",
        "action": "help",
        "status": "ok",
        "topic": local_help_topic_command(topic),
        "command": local_help_topic_command(topic),
        "message": render_help_topic(topic),
        "usage": usage,
        "purpose": purpose,
        "formats": formats,
        "related": related,
        "local_only": local_only,
        "requires_credentials": requires_credentials,
    });
    if let Some(desc) = output_desc {
        obj["output_fields"] = serde_json::Value::String(desc);
    }
    if let Some(a) = aliases {
        obj["aliases"] = serde_json::json!(a);
    }
    obj
}

pub(crate) fn print_help_topic(
    topic: LocalHelpTopic,
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let cwd = env::current_dir().unwrap_or_default();
    // For subsystem topics in JSON mode, delegate to the subsystem's usage JSON.
    if output_format == CliOutputFormat::Json {
        match topic {
            LocalHelpTopic::Agents => {
                let json = commands::handle_agents_slash_command_json(Some("--help"), &cwd)
                    .unwrap_or_else(
                        |_| serde_json::json!({"kind":"agents","action":"help","status":"error"}),
                    );
                println!("{}", serde_json::to_string_pretty(&json)?);
                return Ok(());
            }
            LocalHelpTopic::Skills => {
                let json = commands::handle_skills_slash_command_json(Some("--help"), &cwd)
                    .unwrap_or_else(
                        |_| serde_json::json!({"kind":"skills","action":"help","status":"error"}),
                    );
                println!("{}", serde_json::to_string_pretty(&json)?);
                return Ok(());
            }
            _ => {}
        }
    }
    match output_format {
        CliOutputFormat::Text => println!("{}", render_help_topic(topic)),
        CliOutputFormat::Json => println!(
            "{}",
            serde_json::to_string_pretty(&render_help_topic_json(topic))?
        ),
    }
    Ok(())
}

pub(crate) fn acp_status_message() -> &'static str {
    "`ene acp serve` runs ene as an Agent Client Protocol agent (version 1) on stdin/stdout, one session per process: point an editor such as Zed at it. Supported: prompts with text, files and images, streamed replies and thinking, tool calls, permission requests, cancel, reopening a session, the editor's MCP servers. Not yet: modes, the editor's file system and terminals."
}

pub(crate) fn acp_status_json() -> serde_json::Value {
    json!({
        "schema_version": "1.0",
        "kind": "acp",
        "action": "status",
        "status": "available",
        "supported": true,
        "message": acp_status_message(),
        "launch_command": "ene acp serve",
        "protocol": {
            "name": "ACP/Zed",
            "version": 1,
            "json_rpc": true,
            "transport": "stdio",
            "daemon": false,
            "endpoint": serde_json::Value::Null,
            "serve_starts_daemon": false
        },
        "contracts": {
            "blocking_gates": [
                "task_packet_schema",
                "session_control_schema",
                "event_report_schema"
            ],
            "stable_status_surface": "ene acp --output-format json",
            "unsupported_invocation_kind": "unsupported_acp_invocation"
        },
        "aliases": ["acp", "--acp", "-acp"],
    })
}

pub(crate) fn print_acp_status(
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    match output_format {
        CliOutputFormat::Text => {
            println!(
                "ACP / Zed\n  Status           not implemented\n  Launch           `ene acp serve` reports status only; no editor daemon or JSON-RPC endpoint is available yet\n  Today            use `ene prompt`, the REPL, or `ene doctor` for local verification\n  Message          {}",
                acp_status_message()
            );
        }
        CliOutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&acp_status_json())?);
        }
    }
    Ok(())
}

/// Slash commands that are registered in the spec list but not yet implemented
/// in this build. Used to filter both REPL completions and help output so the
/// discovery surface only shows commands that actually work (ROADMAP #39).
pub(crate) const STUB_COMMANDS: &[&str] = &[];
