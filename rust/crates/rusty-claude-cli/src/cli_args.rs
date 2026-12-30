//! Command-line parsing: the flags and subcommands of `ene` into a
//! [`CliAction`], which the `ene-tui` library carries out.

use std::env;
use std::io::{self, IsTerminal};
use std::path::PathBuf;

use commands::{
    classify_skills_slash_command, slash_command_specs, SkillSlashDispatch, SlashCommand,
};
use ene_session::limits::{self, PromptLimits};
use ene_session::{resolve_model_alias_with_config, AllowedToolSet};
use ene_tui::args::*;
use log::debug;
use runtime::PermissionMode;

const WEB_USAGE: &str = "Usage: ene --web [--port <port>] [--host <address>] [--no-open]";

pub(crate) fn parse_args(args: &[String]) -> Result<CliAction, String> {
    let mut limits = PromptLimits::default();
    let action = parse_action(args, &mut limits)?;
    match action {
        action if limits.is_empty() => Ok(action),
        CliAction::Prompt { .. } => Ok(CliAction::Limited {
            limits,
            action: Box::new(action),
        }),
        action @ (CliAction::Help { .. }
        | CliAction::HelpTopic { .. }
        | CliAction::Version { .. }) => Ok(action),
        _ => Err("invalid_flag_value: --max-turns, --max-budget-usd and --json-schema need a one-shot prompt.\nUsage: ene -p <text> --max-turns 20".to_string()),
    }
}

/// The action `args` ask for; the limits of a one-shot prompt go to `limits`.
#[allow(clippy::too_many_lines)]
fn parse_action(args: &[String], limits: &mut PromptLimits) -> Result<CliAction, String> {
    let mut model = DEFAULT_MODEL.to_string();
    // #148: when user passes --model/--model=, capture the raw input so we
    // can attribute source: "flag" later. None means no flag was supplied.
    let mut model_flag_raw: Option<String> = None;
    let mut output_format_selection = if cli_has_output_format_flag(args) {
        OutputFormatSelection::default()
    } else {
        output_format_selection_from_env()?
    };
    set_current_output_format_selection(&output_format_selection);
    let mut output_format = output_format_selection.format;
    let mut permission_mode_override = None;
    let mut wants_help = false;
    let mut wants_version = false;
    let mut allowed_tool_values = Vec::new();
    let mut compact = false;
    let mut base_commit: Option<String> = None;
    let mut reasoning_effort: Option<String> = None;
    let mut allow_broad_cwd = false;

    // #755: -p prompt text captured as single token; remaining args continue
    // flag parsing. None until `-p <text>` is seen.
    let mut short_p_prompt: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut positional_after_separator = false;
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--help" | "-h" if rest.is_empty() => {
                wants_help = true;
                index += 1;
            }
            "--help" | "-h"
                if !rest.is_empty()
                    && matches!(rest[0].as_str(), "prompt" | "commit" | "pr" | "issue") =>
            {
                // `--help` following a subcommand that would otherwise forward
                // the arg to the API (e.g. `ene prompt --help`) should show
                // top-level help instead. Subcommands that consume their own
                // args (agents, mcp, plugins, skills) and local help-topic
                // subcommands (status, sandbox, doctor, init, state, export,
                // version, system-prompt, dump-manifests, bootstrap-plan) must
                // NOT be intercepted here — they handle --help in their own
                // dispatch paths via parse_local_help_action(). See #141.
                wants_help = true;
                index += 1;
            }
            "--version" | "-V" => {
                wants_version = true;
                index += 1;
            }
            "--model" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing_flag_value: missing value for --model.\nUsage: --model <provider/model>  e.g. --model anthropic/claude-opus-5-6".to_string())?;
                // #468: track duplicate --model flags
                if model_flag_raw.is_some() {
                    push_duplicate_flag(&format!(
                        "--model (previous: {}, new: {})",
                        model_flag_raw.as_deref().unwrap_or(""),
                        value
                    ));
                }
                let resolved = resolve_model_alias_with_config(value);
                debug!("Resolved --model '{}' -> '{}'", value, resolved);
                validate_model_syntax(&resolved)?;
                model = resolved;
                model_flag_raw = Some(value.clone()); // #148
                index += 2;
            }

            flag if flag.starts_with("--model=") => {
                let value = &flag[8..];
                let resolved = resolve_model_alias_with_config(value);
                debug!("Resolved --model='{}' -> '{}'", value, resolved);
                validate_model_syntax(&resolved)?;
                model = resolved;
                model_flag_raw = Some(value.to_string()); // #148
                index += 1;
            }
            "--output-format" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing_flag_value: missing value for --output-format.\nUsage: --output-format text  or  --output-format json".to_string())?;
                // #468: track duplicate --output-format flags
                if output_format != CliOutputFormat::Text
                    || output_format_selection.format != CliOutputFormat::Text
                {
                    push_duplicate_flag("--output-format (overwriting previous value)");
                }
                output_format = apply_output_format_flag(&mut output_format_selection, value)?;
                index += 2;
            }
            "--permission-mode" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing_flag_value: missing value for --permission-mode.\nUsage: --permission-mode read-only|workspace-write|danger-full-access".to_string())?;
                // #468: track duplicate --permission-mode flags
                if permission_mode_override.is_some() {
                    push_duplicate_flag("--permission-mode (overwriting previous value)");
                }
                permission_mode_override = Some(parse_permission_mode_arg(value)?);
                runtime::set_autonomous(false);
                index += 2;
            }

            flag if flag.starts_with("--output-format=") => {
                output_format =
                    apply_output_format_flag(&mut output_format_selection, &flag[16..])?;
                index += 1;
            }
            flag if flag.starts_with("--permission-mode=") => {
                permission_mode_override = Some(parse_permission_mode_arg(&flag[18..])?);
                runtime::set_autonomous(false);
                index += 1;
            }
            "--dangerously-skip-permissions" | "--skip-permissions" => {
                permission_mode_override = Some(PermissionMode::DangerFullAccess);
                runtime::set_autonomous(false);
                index += 1;
            }
            "--autonomous" => {
                permission_mode_override = Some(PermissionMode::DangerFullAccess);
                runtime::set_autonomous(true);
                index += 1;
            }
            // Plan / dry run: read-only tools, and the model is told to
            // reply with the exact commands and edits it would make.
            "--plan" | "--dry-run" => {
                if permission_mode_override.is_some() {
                    push_duplicate_flag("--plan (overwriting previous permission mode)");
                }
                permission_mode_override = Some(PermissionMode::ReadOnly);
                runtime::set_autonomous(false);
                index += 1;
            }
            "--compact" => {
                compact = true;
                index += 1;
            }
            "--base-commit" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing_flag_value: missing value for --base-commit.\nUsage: --base-commit <git-sha>".to_string())?;
                // #122: validate that base-commit looks like a git SHA (hex, 7-64 chars)
                if value.len() < 7
                    || value.len() > 64
                    || !value.chars().all(|c| c.is_ascii_hexdigit())
                {
                    return Err(format!(
                        "invalid_flag_value: --base-commit expects a hex SHA (7-64 chars), got '{}'.\nUsage: --base-commit <git-sha>",
                        value
                    ));
                }
                base_commit = Some(value.clone());
                index += 2;
            }
            flag if flag.starts_with("--base-commit=") => {
                base_commit = Some(flag[14..].to_string());
                index += 1;
            }
            "--reasoning-effort" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing_flag_value: missing value for --reasoning-effort.\nUsage: --reasoning-effort low|medium|high|xhigh|max".to_string())?;
                if !ene_tui::EFFORT_LEVELS.contains(&value.as_str()) {
                    return Err(format!(
                        "invalid_flag_value: invalid value for --reasoning-effort: '{value}'.\nUsage: --reasoning-effort low|medium|high|xhigh|max"
                    ));
                }
                reasoning_effort = Some(value.clone());
                index += 2;
            }
            flag if flag.starts_with("--reasoning-effort=") => {
                let value = &flag[19..];
                if !ene_tui::EFFORT_LEVELS.contains(&value) {
                    return Err(format!(
                        "invalid_flag_value: invalid value for --reasoning-effort: '{value}'.\nUsage: --reasoning-effort low|medium|high|xhigh|max"
                    ));
                }
                reasoning_effort = Some(value.to_string());
                index += 1;
            }
            "--max-turns" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    "missing_flag_value: missing value for --max-turns.\nUsage: ene -p <text> --max-turns 20".to_string()
                })?;
                limits.max_turns = Some(limits::parse_max_turns(value)?);
                index += 2;
            }
            flag if flag.starts_with("--max-turns=") => {
                limits.max_turns = Some(limits::parse_max_turns(&flag[12..])?);
                index += 1;
            }
            "--max-budget-usd" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    "missing_flag_value: missing value for --max-budget-usd.\nUsage: ene -p <text> --max-budget-usd 0.50".to_string()
                })?;
                limits.max_budget_micros = Some(limits::parse_max_budget(value)?);
                index += 2;
            }
            flag if flag.starts_with("--max-budget-usd=") => {
                limits.max_budget_micros = Some(limits::parse_max_budget(&flag[17..])?);
                index += 1;
            }
            "--json-schema" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    "missing_flag_value: missing value for --json-schema.\nUsage: ene -p <text> --json-schema <schema or file>".to_string()
                })?;
                limits.json_schema = Some(limits::parse_json_schema(value)?);
                index += 2;
            }
            flag if flag.starts_with("--json-schema=") => {
                limits.json_schema = Some(limits::parse_json_schema(&flag[14..])?);
                index += 1;
            }
            "--allow-broad-cwd" => {
                allow_broad_cwd = true;
                index += 1;
            }
            "--" => {
                if rest.is_empty() {
                    positional_after_separator = true;
                    rest.extend(args[index + 1..].iter().cloned());
                } else {
                    rest.push("--".to_string());
                    rest.extend(args[index + 1..].iter().cloned());
                }
                break;
            }
            "-p" => {
                // Ene compat: -p "prompt" = one-shot prompt.
                // #755: consume exactly one token so subsequent flags like
                // --model/--output-format are parsed normally instead of
                // being swallowed into the prompt string (#117).
                let next = args.get(index + 1).map(|s| s.as_str());
                match next {
                    None | Some("") => {
                        return Err("missing_prompt: -p requires a prompt string.\nUsage: ene -p <text>  or  ene prompt <text>".to_string());
                    }
                    Some(tok) if tok.starts_with('-') && tok != "--" => {
                        // Looks like a flag, not a prompt. Reject so the user
                        // knows to quote the literal text or use `--`.
                        return Err(format!(
                            "missing_prompt: -p requires a prompt string before flags; got `{tok}`.\nUsage: ene -p <text> --model sonnet  or  ene -p -- {tok} (literal)"
                        ));
                    }
                    Some(tok) => {
                        // `--` sentinel: skip it and take the token after as literal
                        let (prompt_text, skip) = if tok == "--" {
                            match args.get(index + 2) {
                                Some(t) => (t.as_str(), 3usize),
                                None => return Err("missing_prompt: -p -- requires a prompt string after `--`.\nUsage: ene -p -- <text>".to_string()),
                            }
                        } else {
                            (tok, 2usize)
                        };
                        if prompt_text.trim().is_empty() {
                            return Err("missing_prompt: -p requires a non-empty prompt string.\nUsage: ene -p <text>  or  ene prompt <text>".to_string());
                        }
                        short_p_prompt = Some(prompt_text.to_string());
                        index += skip;
                        continue;
                    }
                }
            }
            "--print" => {
                // Ene compat: --print makes output non-interactive
                output_format = CliOutputFormat::Text;
                index += 1;
            }
            "--resume" if rest.is_empty() => {
                rest.push("--resume".to_string());
                index += 1;
            }
            // #457: --help after --resume should show resume help, not be consumed as session-id
            "--help" | "-h" if rest.first().map(String::as_str) == Some("--resume") => {
                wants_help = true;
                index += 1;
            }
            "--continue" | "-c" if rest.is_empty() => {
                rest.push("--resume".to_string());
                rest.push(LATEST_SESSION_REFERENCE.to_string());
                index += 1;
            }
            flag if rest.is_empty() && flag.starts_with("--resume=") => {
                rest.push("--resume".to_string());
                rest.push(flag[9..].to_string());
                index += 1;
            }
            "--acp" | "-acp" => {
                rest.push("acp".to_string());
                index += 1;
            }
            "--web" if rest.is_empty() => {
                rest.push("web".to_string());
                index += 1;
            }
            flag if rest.is_empty() && flag == ene_web::RUN_DUE_FLAG => {
                rest.push(ene_web::RUN_DUE_FLAG.to_string());
                index += 1;
            }
            "--allowedTools" | "--allowed-tools" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(allowed_tools_missing_error)?;
                if value.starts_with('-') || is_known_top_level_subcommand(value) {
                    return Err(allowed_tools_missing_error());
                }
                allowed_tool_values.push(value.clone());
                index += 2;
            }
            flag if flag.starts_with("--allowedTools=") => {
                let value = flag[15..].to_string();
                if value.trim().is_empty() {
                    return Err(allowed_tools_missing_error());
                }
                allowed_tool_values.push(value);
                index += 1;
            }
            flag if flag.starts_with("--allowed-tools=") => {
                let value = flag[16..].to_string();
                if value.trim().is_empty() {
                    return Err(allowed_tools_missing_error());
                }
                allowed_tool_values.push(value);
                index += 1;
            }
            other if rest.is_empty() && other.starts_with('-') => {
                if should_reject_unknown_option_like(other) {
                    return Err(format_unknown_option(other));
                }
                rest.push(other.to_string());
                index += 1;
            }
            other => {
                rest.push(other.to_string());
                index += 1;
            }
        }
    }

    if wants_help {
        // #684: --help before subcommand should still route to subcommand-specific
        // help when the subcommand is one of the local-help-topic commands.
        if let Some(action) = parse_local_help_action(&rest, output_format) {
            return action;
        }
        // When --help was consumed before the subcommand, rest has no help flag.
        // If rest is a simple local-help subcommand with no extra args, route there.
        if !rest.is_empty() && rest[1..].iter().all(|a| is_help_flag(a)) {
            let topic = match rest[0].as_str() {
                "status" => Some(LocalHelpTopic::Status),
                "sandbox" => Some(LocalHelpTopic::Sandbox),
                "doctor" => Some(LocalHelpTopic::Doctor),
                "acp" => Some(LocalHelpTopic::Acp),
                "init" => Some(LocalHelpTopic::Init),
                "setup" => Some(LocalHelpTopic::Setup),
                "state" => Some(LocalHelpTopic::State),
                "resume" => Some(LocalHelpTopic::Resume),
                "session" => Some(LocalHelpTopic::Session),
                "compact" => Some(LocalHelpTopic::Compact),
                "--resume" => Some(LocalHelpTopic::Resume),
                "export" => Some(LocalHelpTopic::Export),
                "version" => Some(LocalHelpTopic::Version),
                "system-prompt" => Some(LocalHelpTopic::SystemPrompt),
                "dump-manifests" => Some(LocalHelpTopic::DumpManifests),
                "bootstrap-plan" => Some(LocalHelpTopic::BootstrapPlan),
                "agents" | "agent" => Some(LocalHelpTopic::Agents),
                "skills" | "skill" => Some(LocalHelpTopic::Skills),
                "plugins" | "plugin" | "marketplace" => Some(LocalHelpTopic::Plugins),
                "mcp" => Some(LocalHelpTopic::Mcp),
                "config" => Some(LocalHelpTopic::Config),
                "model" | "models" => Some(LocalHelpTopic::Model),
                "settings" => Some(LocalHelpTopic::Settings),
                "diff" => Some(LocalHelpTopic::Diff),
                _ => None,
            };
            if let Some(topic) = topic {
                return Ok(CliAction::HelpTopic {
                    topic,
                    output_format,
                });
            }
        }
        return Ok(CliAction::Help { output_format });
    }

    if wants_version {
        return Ok(CliAction::Version { output_format });
    }

    let allowed_tools = normalize_allowed_tools(&allowed_tool_values)?;

    // #755: -p consumed exactly one token; dispatch now that all flags are parsed
    if let Some(prompt) = short_p_prompt {
        let resume = prompt_resume_target(&rest)?;
        return Ok(CliAction::Prompt {
            prompt,
            model: resolve_model_alias_with_config(&model),
            output_format,
            allowed_tools,
            permission_mode: permission_mode_override.unwrap_or_else(default_permission_mode),
            compact,
            base_commit,
            reasoning_effort,
            allow_broad_cwd,
            resume,
        });
    }

    if positional_after_separator && !rest.is_empty() {
        let permission_mode = permission_mode_override.unwrap_or_else(default_permission_mode);
        return Ok(CliAction::Prompt {
            prompt: rest.join(" "),
            model,
            output_format,
            allowed_tools,
            permission_mode,
            compact,
            base_commit,
            reasoning_effort: reasoning_effort.clone(),
            allow_broad_cwd,
            resume: None,
        });
    }

    if rest.is_empty() {
        let permission_mode = permission_mode_override.unwrap_or_else(default_permission_mode);
        let stdin_is_terminal = std::io::stdin().is_terminal();
        if compact && stdin_is_terminal {
            return Err(compact_missing_argument_error());
        }
        // When stdin is not a terminal (pipe/redirect) and no prompt is given on the
        // command line, read stdin as the prompt and dispatch as a one-shot Prompt
        // rather than starting the interactive REPL (which would consume the pipe and
        // print the startup banner, then exit without sending anything to the API).
        // (Not in tests: see `read_piped_stdin`.)
        if !stdin_is_terminal && !cfg!(test) {
            let mut buf = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf);
            let piped = buf.trim().to_string();
            if !piped.is_empty() {
                return Ok(CliAction::Prompt {
                    model,
                    prompt: piped,
                    allowed_tools,
                    permission_mode,
                    output_format,
                    compact,
                    base_commit,
                    reasoning_effort,
                    allow_broad_cwd,
                    resume: None,
                });
            }
            if compact {
                return Err(compact_missing_argument_error());
            }
            // Non-TTY stdin with no piped content: refuse to start the interactive
            // REPL (it would block forever waiting for input that will never arrive).
            // (#696: emit a typed error instead of hanging indefinitely)
            // Skip this guard in test builds (parse_args tests run in non-TTY context).
            #[cfg(not(test))]
            // #746: newline before remediation so split_error_hint populates hint field
            return Err("interactive_only: ene requires an interactive terminal.\nStdin is not a TTY and no prompt was provided — pipe a prompt with `echo 'task' | ene` or run `ene` in an interactive terminal.".into());
        }
        return Ok(CliAction::Repl {
            model,
            allowed_tools,
            permission_mode,
            base_commit,
            reasoning_effort: reasoning_effort.clone(),
            allow_broad_cwd,
            resume: None,
        });
    }
    if let Some(action) = parse_local_help_action(&rest, output_format) {
        return action;
    }
    if matches!(
        rest.first().map(String::as_str),
        Some("--resume" | "resume")
    ) {
        let action = parse_resume_args(&rest[1..], output_format, allow_broad_cwd)?;
        // `ene --resume [session]` with nothing to run on it continues the
        // session in the REPL, like `claude --resume`.
        if let CliAction::ResumeSession {
            session_path,
            commands,
            output_format: CliOutputFormat::Text,
            allow_broad_cwd,
        } = &action
        {
            if commands.is_empty() && resume_opens_repl() {
                return Ok(CliAction::Repl {
                    model,
                    allowed_tools,
                    permission_mode: permission_mode_override
                        .unwrap_or_else(default_permission_mode),
                    base_commit,
                    reasoning_effort,
                    allow_broad_cwd: *allow_broad_cwd,
                    resume: Some(session_path.display().to_string()),
                });
            }
        }
        return Ok(action);
    }
    // #696: `ene compact` is the bare name of the interactive `/compact`
    // slash command, not a prompt. When extra args such as `--help` appear
    // after the word `compact`, the generic prompt fallback used to send
    // `compact --help` to provider startup and could hang under closed stdin /
    // JSON output. Fail closed before any provider, prompt, TUI, or spinner
    // startup. `ene --resume SESSION.jsonl /compact` remains the supported
    // non-interactive session compaction path.
    if rest.first().map(String::as_str) == Some("compact") {
        return Err(compact_interactive_only_error());
    }
    if let Some(action) = parse_single_word_command_alias(
        &rest,
        &model,
        model_flag_raw.as_deref(),
        permission_mode_override,
        output_format,
        allowed_tools.clone(),
    ) {
        return action;
    }

    // Keep config-backed defaults lazy so pure-local JSON surfaces (notably
    // `ene --output-format json config`) can report config warnings
    // structurally without an earlier default-resolution load writing prose
    // warnings to stderr.
    let permission_mode = || permission_mode_override.unwrap_or_else(default_permission_mode);
    let permission_mode_provenance = || {
        permission_mode_override
            .map(PermissionModeProvenance::from_flag)
            .unwrap_or_else(permission_mode_provenance_for_current_dir)
    };

    // #98: --compact is only meaningful for prompt mode. When a known non-prompt
    // subcommand is being dispatched, reject --compact so callers don't silently
    // lose the flag.
    if compact
        && rest
            .first()
            .map(|s| s.as_str())
            .is_some_and(|s| s != "prompt")
    {
        // Allow compact for the default prompt fallback (unknown tokens).
        // Only reject for known top-level subcommands that don't use compact.
        let first = rest[0].as_str();
        if is_known_top_level_subcommand(first) && first != "prompt" {
            return Err("invalid_flag_value: --compact is only supported with prompt mode.\nUsage: ene --compact \"<prompt>\" or echo \"<prompt>\" | ene --compact".to_string());
        }
    }

    match rest[0].as_str() {
        "dump-manifests" => parse_dump_manifests_args(&rest[1..], output_format),
        "bootstrap-plan" => Ok(CliAction::BootstrapPlan { output_format }),
        "agents" => Ok(CliAction::Agents {
            args: join_optional_args(&rest[1..]),
            output_format,
        }),
        "mcp" => Ok(CliAction::Mcp {
            args: join_optional_args(&rest[1..]),
            output_format,
        }),
        // #145: `plugins` was routed through the prompt fallback because no
        // top-level parser arm produced CliAction::Plugins. That made `ene
        // plugins` (and `ene plugins --help`, `ene plugins list`, ...)
        // attempt an Anthropic network call, surfacing the misleading error
        // `missing Anthropic credentials` even though the command is purely
        // local introspection. Mirror `agents`/`mcp`/`skills`: action is the
        // first positional arg, target is the second.
        // `plugin` (singular) and `marketplace` are aliases for `plugins`.
        // All three must route to the same local handler so that no form
        // falls through to the LLM/prompt path.
        "plugins" | "plugin" | "marketplace" => {
            // `install --yes <path>`: the flag rides along in the target,
            // where the install step looks for it.
            let yes = rest[1..].first().map(String::as_str) == Some("install")
                && rest[1..].iter().any(|arg| matches!(arg.as_str(), "--yes" | "-y"));
            let tail: Vec<String> = rest[1..]
                .iter()
                .filter(|arg| !(yes && matches!(arg.as_str(), "--yes" | "-y")))
                .cloned()
                .collect();
            let action = tail.first().cloned();
            let target = tail
                .get(1)
                .cloned()
                .map(|target| if yes { format!("{target} --yes") } else { target });
            if tail.len() > 2 {
                // #797: append \n usage hint so split_error_hint extracts it (parity with #791 config fix)
                return Err(format!(
                    "unexpected extra arguments after `ene {} {}`: {}\nUsage: ene plugins [list|show <id>|install [--yes] <path>|enable <id>|disable <id>|uninstall <id>|update <id>|help]",
                    rest[0],
                    tail[..2].join(" "),
                    tail[2..].join(" ")
                ));
            }
            Ok(CliAction::Plugins {
                action,
                target,
                output_format,
            })
        }
        // #146: `config` is pure-local read-only introspection (merges
        // `.ene.json` + `.ene/settings.json` from disk, no network, no
        // state mutation). Previously callers had to spin up a session with
        // `ene --resume SESSION.jsonl /config` to see their own config,
        // which is synthetic friction. Accepts an optional section name
        // (env|hooks|model|plugins) matching the slash command shape.
        "config" => {
            let tail = &rest[1..];
            let section = tail.first().cloned();
            if tail.len() > 1 {
                // #791: append \n hint so split_error_hint extracts it and hint is non-null
                return Err(format!(
                    "unexpected extra arguments after `ene config {}`: {}\nUsage: ene config [env|hooks|model|plugins|mcp|settings]",
                    tail[0],
                    tail[1..].join(" ")
                ));
            }
            Ok(CliAction::Config {
                section,
                output_format,
            })
        }
        // #146: `diff` is pure-local (shells out to `git diff --cached` +
        // `git diff`). No session needed to inspect the working tree.
        "diff" => {
            if rest.len() > 1 {
                // #3129: keep malformed `diff ... --output-format json` on the
                // parser/error path, not the prompt/TUI fallback. The newline
                // before Usage is part of the JSON hint contract.
                return Err(unexpected_diff_args_error(&rest[1..]));
            }
            Ok(CliAction::Diff { output_format })
        }
        // `ene permissions <mode>` falls through to the LLM when called
        // with a subcommand argument because parse_single_word_command_alias
        // only intercepts the bare single-word form. Catch all multi-word
        // forms here and return a structured guidance error so no network
        // call or session is created.
        "permissions" => Err(
            "`ene permissions` is a slash command. Start `ene` and run `/permissions` inside the REPL.\n  Usage  /permissions [read-only|workspace-write|danger-full-access]"
                .to_string(),
        ),
        // #767: `ene session bogus` bypassed parse_single_word_command_alias (rest.len()>1),
        // had no match arm, and fell to CliAction::Prompt — reaching the credential gate
        // instead of a structured error. Mirror the guard on `permissions`.
        "session" => {
            // #449: `ene session list` is a pure local filesystem read that
            // requires no API credentials. Route directly to SessionList instead
            // of falling through to the resume/auth path.
            if rest.get(1).map(|s| s.as_str()) == Some("list") {
                Ok(CliAction::SessionList { output_format })
            } else {
                let action_hint = rest.get(1).map_or(String::new(), |a| format!(" (got: `{a}`)" ));
                Err(format!(
                    "interactive_only: `ene session` is a slash command{action_hint}.\nUse `ene --resume SESSION.jsonl /session <action>` or start `ene` and run `/session [list|exists|switch|fork|delete]`."
                ))
            }
        }
        // #770: same fallthrough gap as #767 — these slash commands had no multi-arg match arm
        // and fell to CliAction::Prompt reaching the credential gate when called with args.
        "cost" => Err(
            "interactive_only: `ene cost` is a slash command.\nUse `ene --resume SESSION.jsonl /cost` or start `ene` and run `/cost`."
                .to_string(),
        ),
        "clear" => Err(
            "interactive_only: `ene clear` is a slash command.\nUse `ene --resume SESSION.jsonl /clear [--confirm]` or start `ene` and run `/clear`."
                .to_string(),
        ),
        "memory" => Err(
            "interactive_only: `ene memory` is a slash command.\nStart `ene` and run `/memory` inside the REPL."
                .to_string(),
        ),
        "ultraplan" => Err(
            "interactive_only: `ene ultraplan` is a slash command.\nStart `ene` and run `/ultraplan` inside the REPL."
                .to_string(),
        ),
        "model" | "models" => {
            let tail = &rest[1..];
            let action = tail.first().cloned();
            if tail.len() > 1 {
                return Err(format!(
                    "unexpected extra arguments after `ene {} {}`: {}\nUsage: ene {} [help] [--output-format json]",
                    rest[0],
                    tail[0],
                    tail[1..].join(" "),
                    rest[0]
                ));
            }
            Ok(CliAction::Models {
                action,
                output_format,
            })
        }
        // #771: usage/stats/fork are slash-only verbs with no multi-arg match arms
        "usage" => Err(
            "interactive_only: `ene usage` is a slash command.\nUse `ene --resume SESSION.jsonl /usage` or start `ene` and run `/usage`."
                .to_string(),
        ),
        "stats" => Err(
            "interactive_only: `ene stats` is a slash command.\nUse `ene --resume SESSION.jsonl /stats` or start `ene` and run `/stats`."
                .to_string(),
        ),
        "fork" => Err(
            "interactive_only: `ene fork` is a slash command.\nStart `ene` and run `/session fork [branch-name]` inside the REPL."
                .to_string(),
        ),
        "skills" => {
            let args = join_optional_args(&rest[1..]);
            if let Some(action) = args.as_deref() {
                let first_word = action.split_whitespace().next().unwrap_or(action);
                if matches!(first_word, "add") {
                    return Err(format!(
                        "unsupported skills action: {first_word}. Supported actions: list, show <name>, install <path>, uninstall <name>, help, or <skill> [args]"
                    ));
                }
            }
            match classify_skills_slash_command(args.as_deref()) {
                SkillSlashDispatch::Invoke(prompt) => Ok(CliAction::Prompt {
                    prompt,
                    model,
                    output_format,
                    allowed_tools,
                    permission_mode: permission_mode(),
                    compact,
                    base_commit,
                    reasoning_effort: reasoning_effort.clone(),
                    allow_broad_cwd,
                    resume: None,
                }),
                SkillSlashDispatch::Local => Ok(CliAction::Skills {
                    args,
                    output_format,
                }),
            }
        }
        "settings" => {
            let tail = &rest[1..];
            if tail.is_empty() {
                Ok(CliAction::Config {
                    section: Some("settings".to_string()),
                    output_format,
                })
            } else if tail.len() == 1 && matches!(tail[0].as_str(), "help" | "--help" | "-h") {
                Ok(CliAction::HelpTopic {
                    topic: LocalHelpTopic::Settings,
                    output_format,
                })
            } else {
                Err(format!(
                    "unexpected extra arguments after `ene settings`: {}\nUsage: ene settings [help] [--output-format json]",
                    tail.join(" ")
                ))
            }
        }
        "system-prompt" => parse_system_prompt_args(&rest[1..], model, output_format),
        "acp" if rest[1..] == ["serve".to_string()] => Ok(CliAction::AcpServe {
            model,
            allowed_tools,
            permission_mode: permission_mode(),
        }),
        "acp" => parse_acp_args(&rest[1..], output_format),
        "desktop" => Ok(CliAction::Desktop),
        "web" => parse_web_args(&rest[1..]).map(|options| CliAction::Web { options }),
        flag if flag == ene_web::RUN_DUE_FLAG && rest.len() == 1 => Ok(CliAction::RunDueTasks),
        "desktop-agent" => {
            let mut resume = None;
            let mut incognito = false;
            let mut args = rest[1..].iter();
            while let Some(arg) = args.next() {
                match (arg.as_str(), args.as_slice().first()) {
                    ("--resume", Some(path)) => {
                        resume = Some(path.clone());
                        args.next();
                    }
                    ("--incognito", _) => incognito = true,
                    _ => {
                        return Err(format!(
                            "unexpected arguments after `ene desktop-agent`: {}\nUsage: ene desktop-agent [--resume <session.jsonl>] [--incognito]",
                            rest[1..].join(" ")
                        ))
                    }
                }
            }
            Ok(CliAction::DesktopAgent {
                model,
                allowed_tools,
                permission_mode: permission_mode(),
                resume,
                incognito,
                allow_broad_cwd,
            })
        }
        "login" | "logout" => Err(removed_auth_surface_error(rest[0].as_str())),
        "trust" => {
            if rest.len() > 1 {
                return Err(format!(
                    "unexpected extra arguments after `ene trust`: {}\nUsage: ene trust (reviews the project config files in the current directory)",
                    rest[1..].join(" ")
                ));
            }
            Ok(CliAction::Trust)
        }
        "init" => {
            // #771: extra positional args to `init` were silently ignored — now rejected
            if rest.len() > 1 {
                let extra = rest[1..].join(" ");
                return Err(format!(
                    "unexpected extra arguments after `ene init`: {extra}\nUsage: ene init [--cwd <dir>] [--date <date>] [--session <session-id>]"
                ));
            }
            Ok(CliAction::Init { output_format })
        }
        "setup" => {
            if rest.len() > 1 {
                let extra = rest[1..].join(" ");
                return Err(format!(
                    "unexpected extra arguments after `ene setup`: {extra}\nUsage: ene setup"
                ));
            }
            Ok(CliAction::Setup { output_format })
        }
        "export" => parse_export_args(&rest[1..], output_format),
        "prompt" => {
            let mut read_stdin = false;
            let prompt_parts = rest[1..]
                .iter()
                .filter_map(|arg| {
                    if matches!(arg.as_str(), "--stdin" | "--prompt-stdin") {
                        read_stdin = true;
                        None
                    } else {
                        Some(arg.as_str())
                    }
                })
                .collect::<Vec<_>>();
            let positional_prompt = prompt_parts.join(" ");
            let stdin_prompt = if read_stdin || positional_prompt.trim().is_empty() {
                piped_stdin()
            } else {
                None
            };
            let prompt = if read_stdin {
                merge_prompt_with_stdin(&positional_prompt, stdin_prompt.as_deref())
            } else {
                stdin_prompt
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or(&positional_prompt)
                    .to_string()
            };
            if prompt.trim().is_empty() {
                // #750/#823/#423: provide error_kind-compatible prefix + \n for hint extraction.
                return Err("missing_prompt: prompt subcommand requires a prompt string.
Usage: ene prompt <text>  or  echo '<text>' | ene prompt".to_string());
            }
            Ok(CliAction::Prompt {
                prompt,
                model,
                output_format,
                allowed_tools,
                permission_mode: permission_mode(),
                compact,
                base_commit: base_commit.clone(),
                reasoning_effort: reasoning_effort.clone(),
                allow_broad_cwd,
                resume: None,
            })
        }
        other if other.starts_with('/') => parse_direct_slash_cli_action(
            &rest,
            model,
            output_format,
            allowed_tools,
            permission_mode_provenance(),
            compact,
            base_commit,
            reasoning_effort,
            allow_broad_cwd,
        ),
        other => {
            if !compact
                && !other.starts_with('-')
                && looks_like_subcommand_typo(other)
                && (rest.len() == 1
                    || (output_format == CliOutputFormat::Json && model_flag_raw.is_none()))
            {
                // #825/#826: emit command_not_found before provider startup for
                // command-shaped tokens that do not match known subcommands.
                // Text-mode multi-word prompt shorthand remains available, but
                // JSON-mode automation must not turn an unknown command into a
                // credential-gated prompt request.
                let mut message = format!("command_not_found: unknown subcommand: {other}.");
                if let Some(suggestions) = suggest_similar_subcommand(other) {
                    if let Some(line) = render_suggestion_line("Did you mean", &suggestions) {
                        message.push('\n');
                        message.push_str(&line);
                    }
                }
                message.push_str(
                    "\nRun `ene --help` for the full list. If you meant to send a prompt literally, use `ene prompt <text>`.",
                );
                return Err(message);
            }
            // #147: guard empty/whitespace-only prompts at the fallthrough
            // path the same way `"prompt"` arm above does. Without this,
            // `ene ""`, `ene "   "`, and `ene "" ""` silently route to
            // the Anthropic call and surface a misleading
            // `missing Anthropic credentials` error (or burn API tokens on
            // an empty prompt when credentials are present).
            let joined = rest.join(" ");
            if joined.trim().is_empty() {
                // #798: add \n hint so split_error_hint extracts it (was empty_prompt + null)
                return Err(
                    "empty prompt: provide a subcommand or a non-empty prompt string.\nUsage: ene <subcommand> or ene -p <prompt>. Run `ene --help` for the full list."
                        .to_string(),
                );
            }
            Ok(CliAction::Prompt {
                prompt: joined,
                model,
                output_format,
                allowed_tools,
                permission_mode: permission_mode(),
                compact,
                base_commit,
                reasoning_effort: reasoning_effort.clone(),
                allow_broad_cwd,
                resume: None,
            })
        }
    }
}

/// `ene --web [--port N] [--host ADDR] [--no-open]`.
fn parse_web_args(args: &[String]) -> Result<ene_web::WebOptions, String> {
    let mut options = ene_web::WebOptions::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| args.next().cloned())
                .ok_or_else(|| {
                    format!("missing_flag_value: missing value for {name}.\n{WEB_USAGE}")
                })
        };
        match flag {
            "--port" => {
                let port = value("--port")?;
                options.port = Some(port.parse::<u16>().map_err(|_| {
                    format!("invalid_flag_value: --port expects a port number, got `{port}`.\n{WEB_USAGE}")
                })?);
            }
            "--host" | "--bind" => {
                let host = value("--host")?;
                options.host = match host.as_str() {
                    "localhost" => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    other => other.parse().map_err(|_| {
                        format!("invalid_flag_value: --host expects an IP address such as 127.0.0.1 or 0.0.0.0, got `{other}`.\n{WEB_USAGE}")
                    })?,
                };
            }
            "--no-open" => options.open = false,
            "--open" => options.open = true,
            _ => {
                return Err(format!(
                    "unexpected arguments after `ene --web`: {arg}\n{WEB_USAGE}"
                ))
            }
        }
    }
    Ok(options)
}

const CLI_OPTION_SUGGESTIONS: &[&str] = &[
    "--help",
    "-h",
    "--version",
    "-V",
    "--model",
    "--output-format",
    "--permission-mode",
    "--cwd",
    "--directory",
    "-C",
    "--skip-permissions",
    "--autonomous",
    "--dangerously-skip-permissions",
    "--plan",
    "--dry-run",
    "--allowedTools",
    "--allowed-tools",
    "--resume",
    "--continue",
    "--acp",
    "-acp",
    "--web",
    "--print",
    "--compact",
    "--base-commit",
    "-p",
];

fn allowed_tools_missing_error() -> String {
    "missing_argument: --allowedTools requires a tool list before subcommands or flags.\nUsage: --allowedTools <tool-name>[,<tool-name>...]  e.g. --allowedTools read,glob".to_string()
}

fn apply_output_format_flag(
    selection: &mut OutputFormatSelection,
    value: &str,
) -> Result<CliOutputFormat, String> {
    let parsed = CliOutputFormat::parse(value)?;
    if selection.source == OutputFormatSource::Flag {
        let previous = selection
            .raw
            .clone()
            .unwrap_or_else(|| selection.format.as_str().to_string());
        eprintln!("warning: --output-format specified multiple times; using last value '{value}'");
        selection.overridden.push(previous);
    }
    selection.format = parsed;
    selection.source = OutputFormatSource::Flag;
    selection.raw = Some(value.to_string());
    set_current_output_format_selection(selection);
    Ok(parsed)
}

fn bare_slash_command_guidance(command_name: &str) -> Option<String> {
    if matches!(
        command_name,
        "dump-manifests"
            | "bootstrap-plan"
            | "agents"
            | "mcp"
            | "plugin"
            | "plugins"
            | "marketplace"
            | "skills"
            | "system-prompt"
            | "init"
            | "prompt"
            | "export"
    ) {
        return None;
    }
    let slash_command = slash_command_specs()
        .iter()
        // #772: check both spec.name and spec.aliases for command-line invocations
        .find(|spec| spec.name == command_name || spec.aliases.contains(&command_name))?;
    let canonical_name = slash_command.name;
    // #745: newline before remediation text so split_error_hint populates hint field
    let guidance = if slash_command.resume_supported {
        format!(
            "`ene {command_name}` is a slash command.\nUse `ene --resume SESSION.jsonl /{canonical_name}` or start `ene` and run `/{canonical_name}`."
        )
    } else {
        format!(
            "`ene {command_name}` is a slash command.\nStart `ene` and run `/{canonical_name}` inside the REPL."
        )
    };
    // #772: help text still mentions the alias, but the remediation shows canonical form
    Some(guidance)
}

fn cli_has_output_format_flag(args: &[String]) -> bool {
    args.iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == "--output-format" || arg.starts_with("--output-format="))
}

fn common_prefix_len(left: &str, right: &str) -> usize {
    left.chars()
        .zip(right.chars())
        .take_while(|(l, r)| l == r)
        .count()
}

fn compact_interactive_only_error() -> String {
    // #749: newline before remediation so split_error_hint populates hint field
    "interactive_only: `ene compact` is an interactive/session command.\nStart `ene` and run `/compact`, or use `ene --resume SESSION.jsonl /compact` to compact an existing session."
        .to_string()
}

fn compact_missing_argument_error() -> String {
    "missing_argument: --compact requires prompt text, piped stdin, or a subcommand. argument: prompt or subcommand\nUsage: ene --compact <prompt>  or  echo '<prompt>' | ene --compact"
        .to_string()
}

fn format_unknown_direct_slash_command(name: &str) -> String {
    // #827: prefix with classifier-friendly token so classify_error_kind
    // returns "unknown_slash_command" instead of the opaque fallback.
    let mut message =
        format!("unknown_slash_command: unknown slash command outside the REPL: /{name}");
    if let Some(suggestions) = render_suggestion_line("Did you mean", &suggest_slash_commands(name))
    {
        message.push('\n');
        message.push_str(&suggestions);
    }
    if let Some(note) = omc_compatibility_note_for_unknown_slash_command(name) {
        message.push('\n');
        message.push_str(note);
    }
    message.push_str("\nRun `ene --help` for CLI usage, or start `ene` and use /help.");
    message
}

fn format_unknown_option(option: &str) -> String {
    if option == "--" {
        return "end_of_flags: `--` terminates flag parsing. Pass literal prompt text after it, for example `ene -- \"-literal prompt\"`.\nRun `ene --help` for usage.".to_string();
    }
    let mut message = format!("unknown option: {option}");
    if let Some(suggestion) = suggest_closest_term(option, CLI_OPTION_SUGGESTIONS) {
        message.push_str("\nDid you mean ");
        message.push_str(suggestion);
        message.push('?');
    }
    message.push_str("\nRun `ene --help` for usage.");
    message
}

fn is_help_flag(value: &str) -> bool {
    matches!(value, "--help" | "-h")
}

fn is_known_top_level_subcommand(value: &str) -> bool {
    matches!(
        value,
        "help"
            | "version"
            | "status"
            | "sandbox"
            | "doctor"
            | "state"
            | "dump-manifests"
            | "bootstrap-plan"
            | "agents"
            | "agent"
            | "mcp"
            | "skills"
            | "skill"
            | "plugins"
            | "plugin"
            | "marketplace"
            | "system-prompt"
            | "acp"
            | "init"
            | "export"
            | "prompt"
            | "resume"
            | "session"
            | "compact"
            | "config"
            | "model"
            | "models"
            | "settings"
            | "diff"
            | "web"
            | "desktop"
    )
}

fn is_registered_cli_flag_token(value: &str) -> bool {
    let flag = value.split_once('=').map_or(value, |(flag, _)| flag);
    CLI_OPTION_SUGGESTIONS.contains(&flag)
}

fn join_optional_args(args: &[String]) -> Option<String> {
    let joined = args.join(" ");
    let trimmed = joined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn looks_like_subcommand_typo(input: &str) -> bool {
    !input.is_empty()
        && input
            .chars()
            .all(|ch| ch.is_ascii_alphabetic() || ch == '-')
}

fn normalize_allowed_tools(values: &[String]) -> Result<Option<AllowedToolSet>, String> {
    if values.is_empty() {
        return Ok(None);
    }
    current_tool_registry()?.normalize_allowed_tools(values)
}

fn output_format_selection_from_env() -> Result<OutputFormatSelection, String> {
    match env::var("ENE_OUTPUT_FORMAT") {
        Ok(raw) if !raw.trim().is_empty() => Ok(OutputFormatSelection {
            format: CliOutputFormat::parse(&raw)?,
            source: OutputFormatSource::Env,
            raw: Some(raw),
            overridden: Vec::new(),
        }),
        _ => Ok(OutputFormatSelection::default()),
    }
}

fn parse_acp_args(args: &[String], output_format: CliOutputFormat) -> Result<CliAction, String> {
    match args {
        [] => Ok(CliAction::Acp { output_format }),
        _ => Err(String::from(
            "unsupported_acp_invocation: unsupported ACP invocation.\nUse `ene acp` for its status or `ene acp serve` to run the agent for an editor; other ACP subcommands are unsupported.",
        )),
    }
}

#[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
fn parse_direct_slash_cli_action(
    rest: &[String],
    model: String,
    output_format: CliOutputFormat,
    allowed_tools: Option<AllowedToolSet>,
    permission_mode: PermissionModeProvenance,
    compact: bool,
    base_commit: Option<String>,
    reasoning_effort: Option<String>,
    allow_broad_cwd: bool,
) -> Result<CliAction, String> {
    let raw = rest.join(" ");
    match SlashCommand::parse(&raw) {
        Ok(Some(SlashCommand::Help)) => Ok(CliAction::Help { output_format }),
        Ok(Some(SlashCommand::Status)) => Ok(CliAction::Status {
            model,
            model_flag_raw: None,
            permission_mode,
            output_format,
            allowed_tools,
        }),
        Ok(Some(SlashCommand::Sandbox)) => Ok(CliAction::Sandbox { output_format }),
        Ok(Some(SlashCommand::Diff { .. })) => Ok(CliAction::Diff { output_format }),
        Ok(Some(SlashCommand::Version)) => Ok(CliAction::Version { output_format }),
        Ok(Some(SlashCommand::Doctor)) => Ok(CliAction::Doctor {
            output_format,
            permission_mode,
        }),
        Ok(Some(SlashCommand::Agents { args })) => Ok(CliAction::Agents {
            args,
            output_format,
        }),
        Ok(Some(SlashCommand::Mcp { action, target })) => Ok(CliAction::Mcp {
            args: match (action, target) {
                (None, None) => None,
                (Some(action), None) => Some(action),
                (Some(action), Some(target)) => Some(format!("{action} {target}")),
                (None, Some(target)) => Some(target),
            },
            output_format,
        }),
        Ok(Some(SlashCommand::Skills { args })) => {
            match classify_skills_slash_command(args.as_deref()) {
                SkillSlashDispatch::Invoke(prompt) => Ok(CliAction::Prompt {
                    prompt,
                    model,
                    output_format,
                    allowed_tools,
                    permission_mode: permission_mode.mode,
                    compact,
                    base_commit,
                    reasoning_effort: reasoning_effort.clone(),
                    allow_broad_cwd,
                    resume: None,
                }),
                SkillSlashDispatch::Local => Ok(CliAction::Skills {
                    args,
                    output_format,
                }),
            }
        }
        Ok(Some(SlashCommand::Unknown(name))) => {
            // #828: /approve and /deny are valid REPL-only slash commands that
            // are not SlashCommand enum variants (they require an active tool
            // call in the REPL to be meaningful). Emit interactive_only so
            // machine consumers see the correct error_kind instead of
            // unknown_slash_command.
            if matches!(name.as_str(), "approve" | "yes" | "y" | "deny" | "no" | "n") {
                Err(format!(
                    "interactive_only: /{name} requires an active tool call in the REPL.\nStart `ene` and use /{name} to approve or deny a pending tool execution."
                ))
            } else {
                Err(format_unknown_direct_slash_command(&name))
            }
        }
        Ok(Some(command)) => Err({
            let _ = command;
            let command_name = &rest[0];
            // #829: only suggest --resume when the command is actually
            // resume-safe. Non-resume-safe commands (e.g. /commit, /pr)
            // previously suggested --resume, which just re-triggered
            // interactive_only on a second invocation.
            let bare_name = command_name.trim_start_matches('/');
            let is_resume_safe = commands::resume_supported_slash_commands()
                .iter()
                .any(|spec| spec.name == bare_name);
            if is_resume_safe {
                format!(
                    // #738: newline before remediation so split_error_hint populates hint field
                    "interactive_only: slash command {command_name} requires a live session.\nStart `ene` and run it there, or use `ene --resume SESSION.jsonl {command_name}` / `ene --resume {latest} {command_name}`.",
                    latest = LATEST_SESSION_REFERENCE,
                )
            } else {
                format!(
                    "interactive_only: slash command {command_name} requires a live REPL session.\nStart `ene` and run it there."
                )
            }
        }),
        Ok(None) => Err(format!("unknown subcommand: {}", rest[0])),
        Err(error) => Err(error.to_string()),
    }
}

fn parse_dump_manifests_args(
    args: &[String],
    output_format: CliOutputFormat,
) -> Result<CliAction, String> {
    let mut manifests_dir: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--manifests-dir" {
            let value = args
                .get(index + 1)
                .ok_or_else(|| String::from("missing_flag_value: --manifests-dir requires a path.\nUsage: ene dump-manifests --manifests-dir <path> [--output-format json]"))?;
            manifests_dir = Some(PathBuf::from(value));
            index += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--manifests-dir=") {
            if value.is_empty() {
                // #786: empty --manifests-dir= is also a missing value
                return Err(String::from("missing_flag_value: --manifests-dir requires a path.\nUsage: ene dump-manifests --manifests-dir <path> [--output-format json]"));
            }
            manifests_dir = Some(PathBuf::from(value));
            index += 1;
            continue;
        }
        return Err(format!("unknown_option: unknown dump-manifests option: {arg}.\nRun `ene dump-manifests --help` for usage."));
    }

    Ok(CliAction::DumpManifests {
        output_format,
        manifests_dir,
    })
}

pub(crate) fn parse_export_args(
    args: &[String],
    output_format: CliOutputFormat,
) -> Result<CliAction, String> {
    let mut session_reference = LATEST_SESSION_REFERENCE.to_string();
    let mut output_path: Option<PathBuf> = None;
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--session" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing_flag_value: missing value for --session.\nUsage: --session <session-id>".to_string())?;
                session_reference.clone_from(value);
                index += 2;
            }
            flag if flag.starts_with("--session=") => {
                session_reference = flag[10..].to_string();
                index += 1;
            }
            "--output" | "-o" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing_flag_value: missing value for {}.\nUsage: ene export [PATH] [--session SESSION] [--output PATH]", args[index]))?;
                output_path = Some(PathBuf::from(value));
                index += 2;
            }
            flag if flag.starts_with("--output=") => {
                output_path = Some(PathBuf::from(&flag[9..]));
                index += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown_option: unknown export option: {other}.\nRun `ene export --help` for usage."));
            }
            other if output_path.is_none() => {
                output_path = Some(PathBuf::from(other));
                index += 1;
            }
            other => {
                // #784: use typed prefix so classify_error_kind returns unexpected_extra_args
                return Err(format!("unexpected_extra_args: unexpected export argument: {other}.\nUsage: ene export [PATH] [--session SESSION] [--output PATH]"));
            }
        }
    }

    Ok(CliAction::Export {
        session_reference,
        output_path,
        output_format,
    })
}

fn parse_local_help_action(
    rest: &[String],
    output_format: CliOutputFormat,
) -> Option<Result<CliAction, String>> {
    if rest.is_empty() {
        return None;
    }
    if !rest.iter().any(|a| is_help_flag(a)) {
        return None;
    }

    let topic = match rest[0].as_str() {
        "status" => LocalHelpTopic::Status,
        "sandbox" => LocalHelpTopic::Sandbox,
        "doctor" => LocalHelpTopic::Doctor,
        "acp" => LocalHelpTopic::Acp,
        "init" => LocalHelpTopic::Init,
        "setup" => LocalHelpTopic::Setup,
        "state" => LocalHelpTopic::State,
        "export" => LocalHelpTopic::Export,
        "version" => LocalHelpTopic::Version,
        "system-prompt" => LocalHelpTopic::SystemPrompt,
        "dump-manifests" => LocalHelpTopic::DumpManifests,
        "bootstrap-plan" => LocalHelpTopic::BootstrapPlan,
        "resume" | "--resume" => LocalHelpTopic::Resume,
        "session" => LocalHelpTopic::Session,
        "compact" => LocalHelpTopic::Compact,
        "model" | "models" => LocalHelpTopic::Model,
        "settings" => LocalHelpTopic::Settings,
        _ => return None,
    };
    let has_non_help = rest[1..].iter().any(|a| !is_help_flag(a));
    if has_non_help {
        return None;
    }
    Some(Ok(CliAction::HelpTopic {
        topic,
        output_format,
    }))
}

fn parse_permission_mode_arg(value: &str) -> Result<PermissionMode, String> {
    normalize_permission_mode(value)
        .ok_or_else(|| {
            format!(
                "invalid_permission_mode: unsupported permission mode '{value}'.\nUsage: --permission-mode read-only|workspace-write|danger-full-access"
            )
        })
        .map(permission_mode_from_label)
}

/// The session `-p` continues: `rest` is what its other arguments left
/// (`--resume [session]`, or `--continue` turned into that).
fn prompt_resume_target(rest: &[String]) -> Result<Option<String>, String> {
    match rest {
        [flag] if flag == "--resume" => Ok(Some(LATEST_SESSION_REFERENCE.to_string())),
        [flag, session] if flag == "--resume" && !looks_like_slash_command_token(session) => {
            Ok(Some(session.clone()))
        }
        [flag, extra @ ..] if flag == "--resume" => Err(format!(
            "invalid_resume_argument: `{}` cannot be combined with -p.\nUsage: ene -p <text> --resume <session-id|latest>",
            extra.last().map_or("", String::as_str)
        )),
        _ => Ok(None),
    }
}

fn parse_resume_args(
    args: &[String],
    output_format: CliOutputFormat,
    allow_broad_cwd: bool,
) -> Result<CliAction, String> {
    let (session_path, command_tokens): (PathBuf, &[String]) = match args.first() {
        None => (PathBuf::from(LATEST_SESSION_REFERENCE), &[]),
        Some(first) if looks_like_slash_command_token(first) => {
            (PathBuf::from(LATEST_SESSION_REFERENCE), args)
        }
        Some(first) => (PathBuf::from(first), &args[1..]),
    };
    let mut commands = Vec::new();
    let mut current_command = String::new();

    for token in command_tokens {
        if token.trim_start().starts_with('/') {
            if resume_command_can_absorb_token(&current_command, token) {
                current_command.push(' ');
                current_command.push_str(token);
                continue;
            }
            if !current_command.is_empty() {
                commands.push(current_command);
            }
            current_command = String::from(token.as_str());
            continue;
        }

        if current_command.is_empty() {
            // #768: typed prefix + \n hint so split_error_hint() extracts hint into JSON envelope
            return Err(format!(
                "invalid_resume_argument: `{token}` is not a slash command.\nUsage: ene --resume <session-id|latest> /<slash-command>  (e.g. /compact, /status)"
            ));
        }

        current_command.push(' ');
        current_command.push_str(token);
    }

    if !current_command.is_empty() {
        commands.push(current_command);
    }

    Ok(CliAction::ResumeSession {
        session_path,
        commands,
        output_format,
        allow_broad_cwd,
    })
}

fn parse_single_word_command_alias(
    rest: &[String],
    model: &str,
    // #148: raw --model flag input for status provenance. None = no flag.
    model_flag_raw: Option<&str>,
    permission_mode_override: Option<PermissionMode>,
    output_format: CliOutputFormat,
    allowed_tools: Option<AllowedToolSet>,
) -> Option<Result<CliAction, String>> {
    if rest.is_empty() {
        return None;
    }

    // Diagnostic verbs (help, version, status, sandbox, doctor, state) accept only the verb itself
    // or --help / -h as a suffix. Any other suffix args are unrecognized.
    let verb = &rest[0];
    // `ene security` and `ene security audit`: the same read-only audit.
    if verb == "security" && (rest.len() == 1 || (rest.len() == 2 && rest[1] == "audit")) {
        return Some(Ok(CliAction::Security {
            output_format,
            permission_mode: permission_mode_override
                .map(PermissionModeProvenance::from_flag)
                .unwrap_or_else(permission_mode_provenance_for_current_dir),
        }));
    }
    let is_diagnostic = matches!(
        verb.as_str(),
        "help" | "version" | "status" | "sandbox" | "doctor" | "setup" | "state"
    );

    if is_diagnostic && rest.len() > 1 {
        // Diagnostic verb with trailing args: reject unrecognized suffix
        let all_extra_are_help = rest[1..].iter().all(|a| is_help_flag(a));
        if all_extra_are_help {
            // "doctor --help -h" is valid, routed to parse_local_help_action() instead
            return None;
        }
        // #720: `ene help <topic>` — when the verb is "help" and exactly one
        // non-flag argument follows, try to route to the topic's handler.
        if verb == "help" && rest.len() == 2 {
            let topic_name = rest[1].as_str();
            let topic = match topic_name {
                "status" => Some(LocalHelpTopic::Status),
                "sandbox" => Some(LocalHelpTopic::Sandbox),
                "doctor" => Some(LocalHelpTopic::Doctor),
                "acp" => Some(LocalHelpTopic::Acp),
                "init" => Some(LocalHelpTopic::Init),
                "setup" => Some(LocalHelpTopic::Setup),
                "state" => Some(LocalHelpTopic::State),
                "export" => Some(LocalHelpTopic::Export),
                "version" => Some(LocalHelpTopic::Version),
                "system-prompt" => Some(LocalHelpTopic::SystemPrompt),
                "dump-manifests" => Some(LocalHelpTopic::DumpManifests),
                "bootstrap-plan" => Some(LocalHelpTopic::BootstrapPlan),
                "resume" => Some(LocalHelpTopic::Resume),
                "session" => Some(LocalHelpTopic::Session),
                "compact" => Some(LocalHelpTopic::Compact),
                "agents" | "agent" => Some(LocalHelpTopic::Agents),
                "skills" | "skill" => Some(LocalHelpTopic::Skills),
                "plugins" | "plugin" | "marketplace" => Some(LocalHelpTopic::Plugins),
                "mcp" => Some(LocalHelpTopic::Mcp),
                "config" => Some(LocalHelpTopic::Config),
                "model" | "models" => Some(LocalHelpTopic::Model),
                "settings" => Some(LocalHelpTopic::Settings),
                "diff" => Some(LocalHelpTopic::Diff),
                _ => None,
            };
            if let Some(t) = topic {
                return Some(Ok(CliAction::HelpTopic {
                    topic: t,
                    output_format,
                }));
            }
            // Unknown topic: fall through to generic help.
            return Some(Ok(CliAction::Help { output_format }));
        }
        // Unrecognized suffix like "--json"
        let mut msg = format!(
            "unrecognized argument `{}` for subcommand `{}`",
            rest[1], verb
        );
        // #152: common mistake — users type `--json` expecting JSON output.
        // Hint at the correct flag so they don't have to re-read --help.
        if rest[1] == "--json" {
            msg.push_str("\nDid you mean `--output-format json`?");
        } else {
            // #752: generic fallback hint so cli_parse errors always have non-null hint
            msg.push_str(&format!("\nRun `ene {} --help` for usage.", verb));
        }
        return Some(Err(msg));
    }

    // #720: `ene help <topic>` — when `help` is the verb and a topic follows,
    // try to route to the topic's help handler instead of erroring.
    if rest.len() == 2 && rest[0] == "help" {
        let topic_name = rest[1].as_str();
        let topic = match topic_name {
            "status" => Some(LocalHelpTopic::Status),
            "sandbox" => Some(LocalHelpTopic::Sandbox),
            "doctor" => Some(LocalHelpTopic::Doctor),
            "acp" => Some(LocalHelpTopic::Acp),
            "init" => Some(LocalHelpTopic::Init),
            "setup" => Some(LocalHelpTopic::Setup),
            "state" => Some(LocalHelpTopic::State),
            "export" => Some(LocalHelpTopic::Export),
            "version" => Some(LocalHelpTopic::Version),
            "system-prompt" => Some(LocalHelpTopic::SystemPrompt),
            "dump-manifests" => Some(LocalHelpTopic::DumpManifests),
            "bootstrap-plan" => Some(LocalHelpTopic::BootstrapPlan),
            "resume" => Some(LocalHelpTopic::Resume),
            "session" => Some(LocalHelpTopic::Session),
            "compact" => Some(LocalHelpTopic::Compact),
            "agents" | "agent" => Some(LocalHelpTopic::Agents),
            "skills" | "skill" => Some(LocalHelpTopic::Skills),
            "plugins" | "plugin" | "marketplace" => Some(LocalHelpTopic::Plugins),
            "mcp" => Some(LocalHelpTopic::Mcp),
            "config" => Some(LocalHelpTopic::Config),
            "model" | "models" => Some(LocalHelpTopic::Model),
            "settings" => Some(LocalHelpTopic::Settings),
            "diff" => Some(LocalHelpTopic::Diff),
            _ => None,
        };
        if let Some(t) = topic {
            return Some(Ok(CliAction::HelpTopic {
                topic: t,
                output_format,
            }));
        }
        // Unknown topic falls through to the generic help action.
        return Some(Ok(CliAction::Help { output_format }));
    }

    // #453: fire guard for multi-word CLI subcommands too (ene cost list, ene model list, etc.)
    // For slash commands that are commonly used as prompts (explain, cost, tokens, etc.),
    // only fire the guard when there's exactly one token.
    if rest.is_empty() {
        return None;
    }
    // Known CLI subcommands that don't accept additional arguments
    const CLI_SUBCOMMANDS: &[&str] = &[
        "help", "version", "status", "sandbox", "doctor", "state", "config", "diff",
    ];
    if rest.len() > 1 && !CLI_SUBCOMMANDS.contains(&rest[0].as_str()) {
        return None;
    }

    match rest[0].as_str() {
        "help" => Some(Ok(CliAction::Help { output_format })),
        "version" => Some(Ok(CliAction::Version { output_format })),
        "status" => Some(Ok(CliAction::Status {
            model: model.to_string(),
            model_flag_raw: model_flag_raw.map(str::to_string), // #148
            permission_mode: permission_mode_override
                .map(PermissionModeProvenance::from_flag)
                .unwrap_or_else(permission_mode_provenance_for_current_dir),
            output_format,
            allowed_tools,
        })),
        "sandbox" => Some(Ok(CliAction::Sandbox { output_format })),
        "doctor" => Some(Ok(CliAction::Doctor {
            output_format,
            permission_mode: permission_mode_override
                .map(PermissionModeProvenance::from_flag)
                .unwrap_or_else(permission_mode_provenance_for_current_dir),
        })),
        "setup" => Some(Ok(CliAction::Setup { output_format })),
        "state" => Some(Ok(CliAction::State { output_format })),
        // #146/#808: let `config`, `settings` and `diff` fall through to
        // parse_subcommand where they are wired as pure-local introspection,
        // instead of producing the "is a slash command" guidance (`/settings`
        // is also a REPL alias of `/config`). Zero-arg cases reach
        // parse_subcommand too via this None.
        "config" | "settings" | "diff" => None,
        other => bare_slash_command_guidance(other).map(Err),
    }
}

fn parse_system_prompt_args(
    args: &[String],
    model: String,
    output_format: CliOutputFormat,
) -> Result<CliAction, String> {
    let mut cwd = env::current_dir().map_err(|error| error.to_string())?;
    let mut date = DEFAULT_DATE.to_string();
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--cwd" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    "missing_flag_value: missing value for --cwd.\nUsage: --cwd <path>".to_string()
                })?;
                cwd = PathBuf::from(value);
                // #99: validate --cwd path exists and is a directory
                if !cwd.exists() {
                    return Err(format!(
                        "invalid_cwd: path '{value}' does not exist.\nUsage: ene system-prompt --cwd <existing-directory>"
                    ));
                }
                if !cwd.is_dir() {
                    return Err(format!(
                        "invalid_cwd: path '{value}' is not a directory.\nUsage: ene system-prompt --cwd <existing-directory>"
                    ));
                }
                index += 2;
            }
            "--date" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    "missing_flag_value: missing value for --date.\nUsage: --date <YYYY-MM-DD>"
                        .to_string()
                })?;
                // #99: validate --date is a plausible date string (no newlines, reasonable length)
                if value.contains('\n') || value.contains('\r') {
                    return Err("invalid_flag_value: --date value contains invalid characters.\nUsage: --date <YYYY-MM-DD>".to_string());
                }
                if value.len() > 20 {
                    return Err(format!(
                        "invalid_flag_value: --date value is too long ({len} chars, expected YYYY-MM-DD).\nUsage: --date <YYYY-MM-DD>",
                        len = value.len()
                    ));
                }
                date.clone_from(value);
                index += 2;
            }

            other => {
                // #152: hint `--output-format json` when user types `--json`.
                // #790: use unknown_option: prefix + \n hint so classify_error_kind returns
                // unknown_option and split_error_hint extracts the remediation text.
                let hint = if other == "--json" {
                    "Did you mean `--output-format json`? Usage: ene system-prompt [--cwd <dir>] [--date <YYYY-MM-DD>] [--output-format text|json]".to_string()
                } else {
                    "Usage: ene system-prompt [--cwd <dir>] [--date <YYYY-MM-DD>] [--output-format text|json]".to_string()
                };
                return Err(format!(
                    "unknown_option: unknown system-prompt option: {other}.\n{hint}"
                ));
            }
        }
    }

    Ok(CliAction::PrintSystemPrompt {
        cwd,
        date,
        model,
        output_format,
    })
}

fn removed_auth_surface_error(command_name: &str) -> String {
    // #765: two-line format so split_error_hint() extracts hint into JSON envelope
    format!(
        "`ene {command_name}` has been removed.\nSet ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN instead."
    )
}

/// Whether a bare `ene --resume` opens the REPL: only with a terminal to
/// type in. Parse tests (often run from a terminal) keep the one-shot form.
fn resume_opens_repl() -> bool {
    !cfg!(test) && io::stdin().is_terminal() && io::stdout().is_terminal()
}

fn should_reject_unknown_option_like(value: &str) -> bool {
    is_registered_cli_flag_token(value)
        || (value.starts_with("--")
            && suggest_closest_term(value, CLI_OPTION_SUGGESTIONS).is_some())
}

fn suggest_closest_term<'a>(input: &str, candidates: &'a [&'a str]) -> Option<&'a str> {
    ranked_suggestions(input, candidates).into_iter().next()
}

fn suggest_similar_subcommand(input: &str) -> Option<Vec<String>> {
    const KNOWN_SUBCOMMANDS: &[&str] = &[
        "help",
        "version",
        "status",
        "sandbox",
        "doctor",
        "setup",
        "state",
        "dump-manifests",
        "bootstrap-plan",
        "agents",
        "mcp",
        "skills",
        "system-prompt",
        "acp",
        "init",
        "export",
        "prompt",
        "list",
    ];

    let normalized_input = input.to_ascii_lowercase();
    let mut ranked = KNOWN_SUBCOMMANDS
        .iter()
        .filter_map(|candidate| {
            let normalized_candidate = candidate.to_ascii_lowercase();
            let distance = levenshtein_distance(&normalized_input, &normalized_candidate);
            let prefix_match = common_prefix_len(&normalized_input, &normalized_candidate) >= 4;
            let substring_match = normalized_candidate.contains(&normalized_input)
                || normalized_input.contains(&normalized_candidate);
            ((distance <= 2) || prefix_match || substring_match).then_some((distance, *candidate))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| left.cmp(right).then_with(|| left.1.cmp(right.1)));
    ranked.dedup_by(|left, right| left.1 == right.1);
    let suggestions = ranked
        .into_iter()
        .map(|(_, candidate)| candidate.to_string())
        .take(3)
        .collect::<Vec<_>>();
    (!suggestions.is_empty()).then_some(suggestions)
}

fn unexpected_diff_args_error(extra: &[String]) -> String {
    format!(
        "unexpected extra arguments after `ene diff`: {}\nUsage: ene diff",
        extra.join(" ")
    )
}

fn looks_like_slash_command_token(token: &str) -> bool {
    let trimmed = token.trim_start();
    let Some(name) = trimmed.strip_prefix('/').and_then(|value| {
        value
            .split_whitespace()
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }) else {
        return false;
    };

    slash_command_specs()
        .iter()
        .any(|spec| spec.name == name || spec.aliases.contains(&name))
}

fn resume_command_can_absorb_token(current_command: &str, token: &str) -> bool {
    matches!(
        SlashCommand::parse(current_command),
        Ok(Some(SlashCommand::Export { path: None }))
    ) && !looks_like_slash_command_token(token)
}

/// The piped stdin, except in tests: under a runner that leaves stdin open
/// (a CI job, an agent's background shell) the read never ends.
fn piped_stdin() -> Option<String> {
    if cfg!(test) {
        return None;
    }
    read_piped_stdin()
}
