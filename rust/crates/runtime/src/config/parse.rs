#[allow(clippy::wildcard_imports)]
use super::*;

/// Parsed JSON object paired with its raw source text for validation.
pub(super) struct ParsedConfigFile {
    pub(super) object: BTreeMap<String, JsonValue>,
    pub(super) source: String,
}

pub(super) enum OptionalConfigFile {
    Loaded(ParsedConfigFile),
    NotFound,
    Skipped {
        reason: String,
        detail: Option<String>,
    },
}

pub(super) fn read_optional_json_object(path: &Path) -> Result<OptionalConfigFile, ConfigError> {
    let is_legacy_config = path.file_name().and_then(|name| name.to_str()) == Some(".ene.json");
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(OptionalConfigFile::NotFound);
        }
        Err(error) => return Err(ConfigError::Io(error)),
    };

    if contents.trim().is_empty() {
        return Ok(OptionalConfigFile::Loaded(ParsedConfigFile {
            object: BTreeMap::new(),
            source: contents,
        }));
    }

    let parsed = match JsonValue::parse(&contents) {
        Ok(parsed) => parsed,
        Err(error) if is_legacy_config => {
            return Ok(OptionalConfigFile::Skipped {
                reason: "legacy_invalid_json".to_string(),
                detail: Some(format!("{}: {error}", path.display())),
            });
        }
        Err(error) => return Err(ConfigError::Parse(format!("{}: {error}", path.display()))),
    };
    let Some(object) = parsed.as_object() else {
        if is_legacy_config {
            return Ok(OptionalConfigFile::Skipped {
                reason: "legacy_non_object".to_string(),
                detail: Some(format!(
                    "{}: top-level legacy settings value is not a JSON object",
                    path.display()
                )),
            });
        }
        return Err(ConfigError::Parse(format!(
            "{}: top-level settings value must be a JSON object",
            path.display()
        )));
    };
    Ok(OptionalConfigFile::Loaded(ParsedConfigFile {
        object: object.clone(),
        source: contents,
    }))
}

pub(super) fn merge_mcp_servers(
    target: &mut McpConfigCollection,
    source: ConfigSource,
    root: &BTreeMap<String, JsonValue>,
    path: &Path,
) -> Result<(), ConfigError> {
    let Some(mcp_servers) = root.get("mcpServers") else {
        return Ok(());
    };
    let servers = expect_object(mcp_servers, &format!("{}: mcpServers", path.display()))?;
    target.total_configured += servers.len();
    for (name, value) in servers {
        let context = format!("{}: mcpServers.{name}", path.display());
        let Ok(object) = expect_object(value, &context) else {
            let error = expect_object(value, &context).expect_err("object parse must fail");
            target.servers.remove(name);
            target
                .invalid_servers
                .push(mcp_invalid_server(name, source, path, &context, &error));
            continue;
        };
        let required = match optional_bool(object, "required", &context) {
            Ok(required) => required.unwrap_or(false),
            Err(error) => {
                target.servers.remove(name);
                target
                    .invalid_servers
                    .push(mcp_invalid_server(name, source, path, &context, &error));
                continue;
            }
        };
        if let Err(error) = validate_mcp_server_keys(name, object, &context) {
            target.servers.remove(name);
            target
                .invalid_servers
                .push(mcp_invalid_server(name, source, path, &context, &error));
            continue;
        }
        let parsed = match parse_mcp_server_config(name, value, &context) {
            Ok(parsed) => parsed,
            Err(error) => {
                target.servers.remove(name);
                target
                    .invalid_servers
                    .push(mcp_invalid_server(name, source, path, &context, &error));
                continue;
            }
        };
        target.servers.insert(
            name.clone(),
            ScopedMcpServerConfig {
                required,
                scope: source,
                config: parsed,
            },
        );
    }
    Ok(())
}

pub(super) fn mcp_invalid_server(
    name: &str,
    source: ConfigSource,
    path: &Path,
    context: &str,
    error: &ConfigError,
) -> McpInvalidServerConfig {
    let reason = config_error_detail(error);
    McpInvalidServerConfig {
        name: name.to_string(),
        scope: source,
        path: path.to_path_buf(),
        error_field: mcp_error_field(name, context, &reason),
        reason,
    }
}

pub(super) fn config_error_detail(error: &ConfigError) -> String {
    match error {
        ConfigError::Io(error) => error.to_string(),
        ConfigError::Parse(reason) => reason.clone(),
    }
}

pub(super) fn mcp_error_field(name: &str, context: &str, reason: &str) -> String {
    if let Some(field) = reason
        .split("missing string field ")
        .nth(1)
        .and_then(|tail| tail.split_whitespace().next())
    {
        return field
            .trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
            .to_string();
    }
    if let Some(field) = reason
        .split("field ")
        .nth(1)
        .and_then(|tail| tail.split_whitespace().next())
    {
        return field
            .trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
            .to_string();
    }
    reason
        .split_once(context)
        .and_then(|(_, tail)| tail.trim_start_matches('.').split(':').next())
        .filter(|field| !field.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("mcpServers.{name}"))
}

pub(super) fn validate_mcp_server_keys(
    server_name: &str,
    object: &BTreeMap<String, JsonValue>,
    context: &str,
) -> Result<(), ConfigError> {
    let server_type =
        optional_string(object, "type", context)?.unwrap_or_else(|| infer_mcp_server_type(object));
    let allowed = match server_type {
        "stdio" => &[
            "type",
            "command",
            "args",
            "env",
            "toolCallTimeoutMs",
            "required",
        ][..],
        "sse" | "http" => &[
            "type",
            "url",
            "headers",
            "headersHelper",
            "oauth",
            "required",
        ][..],
        "ws" => &["type", "url", "headers", "headersHelper", "required"][..],
        "sdk" => &["type", "name", "required"][..],
        "claudeai-proxy" => &["type", "url", "id", "required"][..],
        other => {
            return Err(ConfigError::Parse(format!(
                "{context}: unsupported MCP server type for {server_name}: {other}"
            )));
        }
    };
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(ConfigError::Parse(format!(
            "{context}: unknown MCP server field {key}"
        )));
    }
    Ok(())
}

pub(super) fn parse_optional_model(root: &JsonValue) -> Option<String> {
    root.as_object()
        .and_then(|object| object.get("model"))
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned)
}

pub(super) fn parse_optional_aliases(
    root: &JsonValue,
) -> Result<BTreeMap<String, String>, ConfigError> {
    let Some(object) = root.as_object() else {
        return Ok(BTreeMap::new());
    };
    Ok(optional_string_map(object, "aliases", "merged settings")?.unwrap_or_default())
}

pub(super) fn parse_optional_hooks_config(
    root: &JsonValue,
) -> Result<RuntimeHookConfig, ConfigError> {
    let Some(object) = root.as_object() else {
        return Ok(RuntimeHookConfig::default());
    };
    parse_optional_hooks_config_object(object, "merged settings.hooks")
}

pub(super) fn parse_optional_hooks_config_object(
    object: &BTreeMap<String, JsonValue>,
    context: &str,
) -> Result<RuntimeHookConfig, ConfigError> {
    let Some(hooks_value) = object.get("hooks") else {
        return Ok(RuntimeHookConfig::default());
    };
    let hooks = expect_object(hooks_value, context)?;
    Ok(parse_hooks_object_partial(hooks, context))
}

pub(super) fn parse_hooks_object_partial(
    hooks: &BTreeMap<String, JsonValue>,
    context: &str,
) -> RuntimeHookConfig {
    let mut config = RuntimeHookConfig::default();
    parse_hook_event_partial(
        &mut config,
        hooks,
        "PreToolUse",
        context,
        |config, command| {
            config.pre_tool_use.push(command);
        },
    );
    parse_hook_event_partial(
        &mut config,
        hooks,
        "PostToolUse",
        context,
        |config, command| {
            config.post_tool_use.push(command);
        },
    );
    parse_hook_event_partial(
        &mut config,
        hooks,
        "PostToolUseFailure",
        context,
        |config, command| {
            config.post_tool_use_failure.push(command);
        },
    );
    parse_hook_event_partial(
        &mut config,
        hooks,
        "UserPromptSubmit",
        context,
        |config, command| {
            config.user_prompt_submit.push(command);
        },
    );
    parse_hook_event_partial(
        &mut config,
        hooks,
        "Interrupt",
        context,
        |config, command| {
            config.interrupt.push(command);
        },
    );
    parse_hook_event_partial(
        &mut config,
        hooks,
        "PreSkillShellCommand",
        context,
        |config, command| {
            config.pre_skill_shell_command.push(command);
        },
    );
    for event in SESSION_HOOK_EVENTS {
        parse_hook_event_partial(&mut config, hooks, event, context, |config, command| {
            config.push_session_event(event, command);
        });
    }
    for event in hooks.keys().filter(|event| !is_supported_hook_event(event)) {
        config.push_invalid_hook(RuntimeInvalidHookConfig {
            event: event.clone(),
            index: None,
            hook_index: None,
            kind: "unknown_hook_event".to_string(),
            error_field: event.clone(),
            reason: format!("{context}: unknown hook event {event}"),
        });
    }
    config
}

pub(super) fn is_supported_hook_event(event: &str) -> bool {
    matches!(
        event,
        "PreToolUse"
            | "PostToolUse"
            | "PostToolUseFailure"
            | "UserPromptSubmit"
            | "Interrupt"
            | "PreSkillShellCommand"
    ) || SESSION_HOOK_EVENTS.contains(&event)
}

pub(super) fn parse_hook_event_partial(
    config: &mut RuntimeHookConfig,
    hooks: &BTreeMap<String, JsonValue>,
    event: &str,
    context: &str,
    mut push_command: impl FnMut(&mut RuntimeHookConfig, RuntimeHookCommand),
) {
    let Some(value) = hooks.get(event) else {
        return;
    };
    let Some(array) = value.as_array() else {
        config.push_invalid_hook(RuntimeInvalidHookConfig {
            event: event.to_string(),
            index: None,
            hook_index: None,
            kind: "invalid_hooks_config".to_string(),
            error_field: event.to_string(),
            reason: format!("{context}: field {event} must be an array"),
        });
        return;
    };

    for (index, item) in array.iter().enumerate() {
        if let Some(command) = item.as_str() {
            if command.trim().is_empty() {
                config.push_invalid_hook(RuntimeInvalidHookConfig {
                    event: event.to_string(),
                    index: Some(index),
                    hook_index: None,
                    kind: "invalid_hooks_config".to_string(),
                    error_field: "command".to_string(),
                    reason: format!("{context}: field {event}[{index}] must be a non-empty string"),
                });
            } else {
                push_command(config, RuntimeHookCommand::new(command.to_string()));
            }
            continue;
        }

        let Some(entry) = item.as_object() else {
            config.push_invalid_hook(RuntimeInvalidHookConfig {
                event: event.to_string(),
                index: Some(index),
                hook_index: None,
                kind: "invalid_hooks_config".to_string(),
                error_field: event.to_string(),
                reason: format!(
                    "{context}: field {event}[{index}] must be a string or hook object"
                ),
            });
            continue;
        };

        let matcher = match optional_hook_matcher(entry, context, event, index) {
            Ok(matcher) => matcher,
            Err(error) => {
                config.push_invalid_hook(runtime_invalid_hook(
                    event,
                    Some(index),
                    None,
                    "matcher",
                    error,
                ));
                continue;
            }
        };
        let Some(hook_array) = entry.get("hooks").and_then(JsonValue::as_array) else {
            config.push_invalid_hook(RuntimeInvalidHookConfig {
                event: event.to_string(),
                index: Some(index),
                hook_index: None,
                kind: "invalid_hooks_config".to_string(),
                error_field: "hooks".to_string(),
                reason: format!("{context}: field {event}[{index}].hooks must be an array"),
            });
            continue;
        };
        for (hook_index, hook) in hook_array.iter().enumerate() {
            let Some(hook_object) = hook.as_object() else {
                config.push_invalid_hook(RuntimeInvalidHookConfig {
                    event: event.to_string(),
                    index: Some(index),
                    hook_index: Some(hook_index),
                    kind: "invalid_hooks_config".to_string(),
                    error_field: "hooks".to_string(),
                    reason: format!(
                        "{context}: field {event}[{index}].hooks[{hook_index}] must be an object"
                    ),
                });
                continue;
            };
            let (command, kind, timeout) = match hook_action(hook_object) {
                Ok(action) => action,
                Err((field, problem)) => {
                    config.push_invalid_hook(RuntimeInvalidHookConfig {
                        event: event.to_string(),
                        index: Some(index),
                        hook_index: Some(hook_index),
                        kind: "invalid_hooks_config".to_string(),
                        error_field: field.to_string(),
                        reason: format!(
                            "{context}: field {event}[{index}].hooks[{hook_index}].{field} {problem}"
                        ),
                    });
                    continue;
                }
            };
            let on_failure = match hook_object.get("onFailure") {
                // A server or model that is down does not stop the work.
                None if matches!(kind, HookKind::Http(_) | HookKind::Prompt(_)) => {
                    HookOnFailure::Continue
                }
                None => HookOnFailure::Stop,
                Some(value) => match value.as_str() {
                    Some("stop") => HookOnFailure::Stop,
                    Some("continue") => HookOnFailure::Continue,
                    Some("block") => HookOnFailure::Block,
                    _ => {
                        config.push_invalid_hook(RuntimeInvalidHookConfig {
                            event: event.to_string(),
                            index: Some(index),
                            hook_index: Some(hook_index),
                            kind: "invalid_hooks_config".to_string(),
                            error_field: "onFailure".to_string(),
                            reason: format!(
                                "{context}: field {event}[{index}].hooks[{hook_index}].onFailure must be \"stop\", \"continue\" or \"block\""
                            ),
                        });
                        continue;
                    }
                },
            };
            push_command(
                config,
                RuntimeHookCommand::with_matcher(command, matcher.clone())
                    .with_kind(kind)
                    .with_timeout(timeout)
                    .with_on_failure(on_failure),
            );
        }
    }
}

/// What a hook object runs, of what kind, for how long; or the field that is
/// wrong and what is.
#[allow(clippy::type_complexity)]
fn hook_action(
    hook: &BTreeMap<String, JsonValue>,
) -> Result<(String, HookKind, Option<std::time::Duration>), (&'static str, &'static str)> {
    let text = |field: &'static str| {
        hook.get(field)
            .and_then(JsonValue::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
            .ok_or((field, "must be a non-empty string"))
    };
    let flag = |field: &'static str| match hook.get(field) {
        None => Ok(false),
        Some(value) => value.as_bool().ok_or((field, "must be true or false")),
    };
    let timeout = match hook.get("timeout").map(JsonValue::as_i64) {
        None => None,
        Some(Some(secs @ 1..)) => Some(std::time::Duration::from_secs(secs.unsigned_abs())),
        Some(_) => return Err(("timeout", "must be a number of seconds, at least 1")),
    };
    let kind = match hook.get("type").map(JsonValue::as_str) {
        None => "command",
        Some(Some(kind)) => kind,
        Some(None) => return Err(("type", "must be a string")),
    };
    let (action, kind) = match kind {
        "command" if flag("async")? => (text("command")?, HookKind::Background),
        "command" => (text("command")?, HookKind::Command),
        "http" => {
            let url = text("url")?;
            if !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with("${"))
            {
                return Err(("url", "must start with http:// or https://"));
            }
            let headers = optional_string_map(hook, "headers", "")
                .map_err(|_| ("headers", "must be an object of strings"))?
                .unwrap_or_default();
            (url, HookKind::Http(headers))
        }
        "prompt" => {
            let model = hook.get("model").map(|_| text("model")).transpose()?;
            (text("prompt")?, HookKind::Prompt(model))
        }
        _ => return Err(("type", "must be \"command\", \"http\" or \"prompt\"")),
    };
    Ok((action, kind, timeout))
}

pub(super) fn runtime_invalid_hook(
    event: &str,
    index: Option<usize>,
    hook_index: Option<usize>,
    error_field: &str,
    error: ConfigError,
) -> RuntimeInvalidHookConfig {
    RuntimeInvalidHookConfig {
        event: event.to_string(),
        index,
        hook_index,
        kind: "invalid_hooks_config".to_string(),
        error_field: error_field.to_string(),
        reason: config_error_detail(&error),
    }
}

pub(super) fn validate_optional_hooks_config(
    root: &BTreeMap<String, JsonValue>,
    path: &Path,
) -> Result<(), ConfigError> {
    parse_optional_hooks_config_object(root, &format!("{}: hooks", path.display())).map(|_| ())
}

pub(super) fn parse_optional_permission_rules(
    root: &JsonValue,
) -> Result<RuntimePermissionRuleConfig, ConfigError> {
    let Some(object) = root.as_object() else {
        return Ok(RuntimePermissionRuleConfig::default());
    };
    let (soft_deny, hard_deny) = match object.get("autoMode").and_then(JsonValue::as_object) {
        Some(auto_mode) => (
            optional_string_array(auto_mode, "soft_deny", "merged settings.autoMode")?
                .unwrap_or_default(),
            optional_string_array(auto_mode, "hard_deny", "merged settings.autoMode")?
                .unwrap_or_default(),
        ),
        None => (Vec::new(), Vec::new()),
    };
    let Some(permissions) = object.get("permissions").and_then(JsonValue::as_object) else {
        return Ok(
            RuntimePermissionRuleConfig::default().with_auto_mode_rules(soft_deny, hard_deny)
        );
    };

    let bash_approval =
        optional_string(permissions, "bashApproval", "merged settings.permissions")?;
    // (risky only, risky asks in every mode, root is risky)
    let (risky_bash_only, risky_bash_asks_in_every_mode, root_bash_is_risky) =
        match bash_approval {
            None | Some("risky") => (true, false, true),
            Some("sudo-and-destructive") => (true, true, true),
            Some("destructive") => (true, true, false),
            Some("always") => (false, false, true),
            Some(other) => {
                return Err(ConfigError::Parse(format!(
                    "merged settings.permissions: bashApproval must be \"always\", \"risky\", \"sudo-and-destructive\" or \"destructive\", got \"{other}\""
                )))
            }
        };
    Ok(RuntimePermissionRuleConfig {
        allow: optional_string_array(permissions, "allow", "merged settings.permissions")?
            .unwrap_or_default(),
        deny: optional_string_array(permissions, "deny", "merged settings.permissions")?
            .unwrap_or_default(),
        ask: optional_string_array(permissions, "ask", "merged settings.permissions")?
            .unwrap_or_default(),
        denied_tools: optional_string_array(
            permissions,
            "deniedTools",
            "merged settings.permissions",
        )?
        .unwrap_or_default(),
        risky_bash_only,
        risky_bash_asks_in_every_mode,
        root_bash_is_risky,
        soft_deny,
        hard_deny,
        web_fetch_allow_skips_ask: permissions
            .get("webFetchAllowRulesSkipAsk")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
    })
}

pub(super) fn parse_optional_plugin_config(
    root: &JsonValue,
) -> Result<RuntimePluginConfig, ConfigError> {
    let Some(object) = root.as_object() else {
        return Ok(RuntimePluginConfig::default());
    };

    let mut config = RuntimePluginConfig::default();
    if let Some(enabled_plugins) = object.get("enabledPlugins") {
        config.enabled_plugins = parse_bool_map(enabled_plugins, "merged settings.enabledPlugins")?;
    }

    let Some(plugins_value) = object.get("plugins") else {
        return Ok(config);
    };
    let plugins = expect_object(plugins_value, "merged settings.plugins")?;

    if let Some(enabled_value) = plugins.get("enabled") {
        config.enabled_plugins = parse_bool_map(enabled_value, "merged settings.plugins.enabled")?;
    }
    config.external_directories =
        optional_string_array(plugins, "externalDirectories", "merged settings.plugins")?
            .unwrap_or_default();
    config.install_root =
        optional_string(plugins, "installRoot", "merged settings.plugins")?.map(str::to_string);
    config.registry_path =
        optional_string(plugins, "registryPath", "merged settings.plugins")?.map(str::to_string);
    config.bundled_root =
        optional_string(plugins, "bundledRoot", "merged settings.plugins")?.map(str::to_string);
    config.max_output_tokens = optional_u32(plugins, "maxOutputTokens", "merged settings.plugins")?;
    config.allow = optional_string_array(plugins, "allow", "merged settings.plugins")?;
    config.install_policy =
        optional_string(plugins, "installPolicy", "merged settings.plugins")?.map(str::to_string);
    Ok(config)
}

pub(super) fn parse_optional_permission_mode(
    root: &JsonValue,
) -> Result<Option<ResolvedPermissionMode>, ConfigError> {
    let Some(object) = root.as_object() else {
        return Ok(None);
    };
    if let Some(mode) = object.get("permissionMode").and_then(JsonValue::as_str) {
        return parse_permission_mode_label(mode, "merged settings.permissionMode").map(Some);
    }
    let Some(mode) = object
        .get("permissions")
        .and_then(JsonValue::as_object)
        .and_then(|permissions| permissions.get("defaultMode"))
        .and_then(JsonValue::as_str)
    else {
        return Ok(None);
    };
    parse_permission_mode_label(mode, "merged settings.permissions.defaultMode").map(Some)
}

pub(super) fn parse_permission_mode_label(
    mode: &str,
    context: &str,
) -> Result<ResolvedPermissionMode, ConfigError> {
    match mode {
        "default" | "plan" | "read-only" => Ok(ResolvedPermissionMode::ReadOnly),
        "acceptEdits" | "auto" | "workspace-write" => Ok(ResolvedPermissionMode::WorkspaceWrite),
        "dontAsk" | "bypass" | "bypassPermissions" | "danger-full-access" => {
            Ok(ResolvedPermissionMode::DangerFullAccess)
        }
        other => Err(ConfigError::Parse(format!(
            "{context}: unsupported permission mode {other}"
        ))),
    }
}

pub(super) fn parse_optional_sandbox_config(
    root: &JsonValue,
) -> Result<SandboxConfig, ConfigError> {
    let Some(object) = root.as_object() else {
        return Ok(SandboxConfig::default());
    };
    let Some(sandbox_value) = object.get("sandbox") else {
        return Ok(SandboxConfig::default());
    };
    let sandbox = expect_object(sandbox_value, "merged settings.sandbox")?;
    let filesystem_mode = optional_string(sandbox, "filesystemMode", "merged settings.sandbox")?
        .map(parse_filesystem_mode_label)
        .transpose()?;
    Ok(SandboxConfig {
        enabled: optional_bool(sandbox, "enabled", "merged settings.sandbox")?,
        namespace_restrictions: optional_bool(
            sandbox,
            "namespaceRestrictions",
            "merged settings.sandbox",
        )?,
        network_isolation: optional_bool(sandbox, "networkIsolation", "merged settings.sandbox")?,
        filesystem_mode,
        allowed_mounts: optional_string_array(sandbox, "allowedMounts", "merged settings.sandbox")?
            .unwrap_or_default(),
        excluded_commands: optional_string_array(
            sandbox,
            "excludedCommands",
            "merged settings.sandbox",
        )?
        .unwrap_or_default(),
        hide_secrets: optional_bool(sandbox, "hideSecrets", "merged settings.sandbox")?,
        allow_read: match sandbox.get("filesystem").and_then(JsonValue::as_object) {
            Some(filesystem) => optional_string_array(
                filesystem,
                "allowRead",
                "merged settings.sandbox.filesystem",
            )?
            .unwrap_or_default(),
            None => Vec::new(),
        },
        ask: match sandbox.get("filesystem").and_then(JsonValue::as_object) {
            Some(filesystem) => {
                optional_string_array(filesystem, "ask", "merged settings.sandbox.filesystem")?
                    .unwrap_or_default()
            }
            None => Vec::new(),
        },
    })
}

pub(super) fn parse_optional_provider_fallbacks(
    root: &JsonValue,
) -> Result<ProviderFallbackConfig, ConfigError> {
    let Some(object) = root.as_object() else {
        return Ok(ProviderFallbackConfig::default());
    };
    let Some(value) = object.get("providerFallbacks") else {
        return Ok(ProviderFallbackConfig::default());
    };
    let entry = expect_object(value, "merged settings.providerFallbacks")?;
    let primary =
        optional_string(entry, "primary", "merged settings.providerFallbacks")?.map(str::to_string);
    let fallbacks = optional_string_array(entry, "fallbacks", "merged settings.providerFallbacks")?
        .unwrap_or_default();
    let from_local =
        optional_bool(entry, "fromLocal", "merged settings.providerFallbacks")?.unwrap_or(false);
    Ok(ProviderFallbackConfig {
        primary,
        fallbacks,
        from_local,
    })
}

pub(super) fn parse_optional_api_timeout_config(
    root: &JsonValue,
) -> Result<ApiTimeoutConfig, ConfigError> {
    let Some(timeout_value) = root.as_object().and_then(|obj| obj.get("apiTimeout")) else {
        return Ok(ApiTimeoutConfig::default());
    };
    let Some(obj) = timeout_value.as_object() else {
        return Ok(ApiTimeoutConfig::default());
    };
    let context = "merged settings.apiTimeout";
    let connect_timeout_secs = optional_u64(obj, "connectTimeout", context)?.unwrap_or(30);
    let request_timeout_secs = optional_u64(obj, "requestTimeout", context)?.unwrap_or(300);
    let max_retries = optional_u64(obj, "maxRetries", context)?
        .map(|v| v as u32)
        .unwrap_or(8);
    Ok(ApiTimeoutConfig {
        connect_timeout_secs,
        request_timeout_secs,
        max_retries,
    })
}

pub(super) fn parse_optional_trusted_roots(root: &JsonValue) -> Result<Vec<String>, ConfigError> {
    let Some(object) = root.as_object() else {
        return Ok(Vec::new());
    };
    Ok(
        optional_string_array(object, "trustedRoots", "merged settings.trustedRoots")?
            .unwrap_or_default(),
    )
}

pub(super) fn parse_optional_rules_import(
    root: &JsonValue,
) -> Result<RulesImportConfig, ConfigError> {
    let Some(object) = root.as_object() else {
        return Ok(RulesImportConfig::default());
    };
    let Some(value) = object.get("rulesImport") else {
        return Ok(RulesImportConfig::default());
    };

    match value {
        JsonValue::String(value) if value.eq_ignore_ascii_case("auto") => Ok(RulesImportConfig::Auto),
        JsonValue::String(value) if value.eq_ignore_ascii_case("none") => Ok(RulesImportConfig::None),
        JsonValue::String(value) => Err(ConfigError::Parse(format!(
            "merged settings.rulesImport: expected \"auto\", \"none\", or an array of framework names, got \"{value}\""
        ))),
        JsonValue::Array(values) => values
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    ConfigError::Parse(
                        "merged settings.rulesImport: array entries must be strings".to_string(),
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map(RulesImportConfig::List),
        _ => Err(ConfigError::Parse(
            "merged settings.rulesImport: expected \"auto\", \"none\", or an array of framework names".to_string(),
        )),
    }
}

pub(super) fn parse_optional_provider_config(
    root: &JsonValue,
) -> Result<RuntimeProviderConfig, ConfigError> {
    let Some(provider_value) = root.as_object().and_then(|object| object.get("provider")) else {
        return Ok(RuntimeProviderConfig::default());
    };
    let Some(object) = provider_value.as_object() else {
        return Ok(RuntimeProviderConfig::default());
    };
    let kind = optional_string(object, "kind", "provider")?.map(str::to_string);
    let api_key = optional_string(object, "apiKey", "provider")?.map(str::to_string);
    let base_url = optional_string(object, "baseUrl", "provider")?.map(str::to_string);
    let model = optional_string(object, "model", "provider")?.map(str::to_string);
    Ok(RuntimeProviderConfig {
        kind,
        api_key,
        base_url,
        model,
    })
}

pub(super) fn parse_filesystem_mode_label(
    value: &str,
) -> Result<FilesystemIsolationMode, ConfigError> {
    match value {
        "off" => Ok(FilesystemIsolationMode::Off),
        "workspace-only" => Ok(FilesystemIsolationMode::WorkspaceOnly),
        "allow-list" => Ok(FilesystemIsolationMode::AllowList),
        other => Err(ConfigError::Parse(format!(
            "merged settings.sandbox.filesystemMode: unsupported filesystem mode {other}"
        ))),
    }
}

pub(super) fn parse_optional_oauth_config(
    root: &JsonValue,
    context: &str,
) -> Result<Option<OAuthConfig>, ConfigError> {
    let Some(oauth_value) = root.as_object().and_then(|object| object.get("oauth")) else {
        return Ok(None);
    };
    let object = expect_object(oauth_value, context)?;
    let client_id = expect_string(object, "clientId", context)?.to_string();
    let authorize_url = expect_string(object, "authorizeUrl", context)?.to_string();
    let token_url = expect_string(object, "tokenUrl", context)?.to_string();
    let callback_port = optional_u16(object, "callbackPort", context)?;
    let manual_redirect_url =
        optional_string(object, "manualRedirectUrl", context)?.map(str::to_string);
    let scopes = optional_string_array(object, "scopes", context)?.unwrap_or_default();
    Ok(Some(OAuthConfig {
        client_id,
        authorize_url,
        token_url,
        callback_port,
        manual_redirect_url,
        scopes,
    }))
}

/// #92: expand `${VAR}` environment variable references and `~/` home directory
/// prefix in a config string value. Returns the expanded string.
pub(crate) fn expand_config_value(value: &str) -> String {
    // Expand ${VAR} and $VAR references from the environment
    let mut result = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '$' {
            if chars.peek() == Some(&'{') {
                // ${VAR} form
                chars.next(); // consume '{'
                let mut var_name = String::new();
                for ch in chars.by_ref() {
                    if ch == '}' {
                        break;
                    }
                    var_name.push(ch);
                }
                if let Ok(val) = std::env::var(&var_name) {
                    result.push_str(&val);
                }
            } else {
                // Bare $ — pass through
                result.push(c);
            }
        } else if c == '~' && result.is_empty() {
            // ~/... home directory expansion
            if let Ok(home) = std::env::var("HOME") {
                result.push_str(&home);
            } else {
                result.push(c);
            }
        } else {
            result.push(c);
        }
    }
    result
}

pub(super) fn parse_mcp_server_config(
    server_name: &str,
    value: &JsonValue,
    context: &str,
) -> Result<McpServerConfig, ConfigError> {
    let object = expect_object(value, context)?;
    let server_type =
        optional_string(object, "type", context)?.unwrap_or_else(|| infer_mcp_server_type(object));
    match server_type {
        // #92: expand ${VAR} and ~/ in command, args, and url fields
        "stdio" => Ok(McpServerConfig::Stdio(McpStdioServerConfig {
            command: expand_config_value(expect_non_empty_string(object, "command", context)?),
            args: optional_string_array(object, "args", context)?
                .unwrap_or_default()
                .iter()
                .map(|a| expand_config_value(a))
                .collect(),
            env: optional_string_map(object, "env", context)?.unwrap_or_default(),
            tool_call_timeout_ms: optional_u64(object, "toolCallTimeoutMs", context)?,
        })),
        "sse" => Ok(McpServerConfig::Sse(parse_mcp_remote_server_config(
            object, context,
        )?)),
        "http" => Ok(McpServerConfig::Http(parse_mcp_remote_server_config(
            object, context,
        )?)),
        "ws" => Ok(McpServerConfig::Ws(McpWebSocketServerConfig {
            // #92: expand ${VAR} and ~/ in URL
            url: expand_config_value(expect_string(object, "url", context)?),
            headers: optional_string_map(object, "headers", context)?.unwrap_or_default(),
            headers_helper: optional_string(object, "headersHelper", context)?.map(str::to_string),
        })),
        "sdk" => Ok(McpServerConfig::Sdk(McpSdkServerConfig {
            name: expect_string(object, "name", context)?.to_string(),
        })),
        "claudeai-proxy" => Ok(McpServerConfig::ManagedProxy(McpManagedProxyServerConfig {
            // #92: expand ${VAR} and ~/ in URL
            url: expand_config_value(expect_string(object, "url", context)?),
            id: expect_string(object, "id", context)?.to_string(),
        })),
        other => Err(ConfigError::Parse(format!(
            "{context}: unsupported MCP server type for {server_name}: {other}"
        ))),
    }
}

pub(super) fn infer_mcp_server_type(object: &BTreeMap<String, JsonValue>) -> &'static str {
    if object.contains_key("url") {
        "http"
    } else {
        "stdio"
    }
}

pub(super) fn parse_mcp_remote_server_config(
    object: &BTreeMap<String, JsonValue>,
    context: &str,
) -> Result<McpRemoteServerConfig, ConfigError> {
    Ok(McpRemoteServerConfig {
        // #92: expand ${VAR} and ~/ in URL
        url: expand_config_value(expect_string(object, "url", context)?),
        headers: optional_string_map(object, "headers", context)?.unwrap_or_default(),
        headers_helper: optional_string(object, "headersHelper", context)?.map(str::to_string),
        oauth: parse_optional_mcp_oauth_config(object, context)?,
    })
}

pub(super) fn parse_optional_mcp_oauth_config(
    object: &BTreeMap<String, JsonValue>,
    context: &str,
) -> Result<Option<McpOAuthConfig>, ConfigError> {
    let Some(value) = object.get("oauth") else {
        return Ok(None);
    };
    let oauth = expect_object(value, &format!("{context}.oauth"))?;
    Ok(Some(McpOAuthConfig {
        client_id: optional_string(oauth, "clientId", context)?.map(str::to_string),
        callback_port: optional_u16(oauth, "callbackPort", context)?,
        auth_server_metadata_url: optional_string(oauth, "authServerMetadataUrl", context)?
            .map(str::to_string),
        xaa: optional_bool(oauth, "xaa", context)?,
    }))
}

pub(super) fn expect_object<'a>(
    value: &'a JsonValue,
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, ConfigError> {
    value
        .as_object()
        .ok_or_else(|| ConfigError::Parse(format!("{context}: expected JSON object")))
}

pub(super) fn expect_non_empty_string<'a>(
    object: &'a BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<&'a str, ConfigError> {
    let value = expect_string(object, key, context)?;
    if value.trim().is_empty() {
        return Err(ConfigError::Parse(format!(
            "{context}: field {key} must be a non-empty string"
        )));
    }
    Ok(value)
}

pub(super) fn expect_string<'a>(
    object: &'a BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<&'a str, ConfigError> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| ConfigError::Parse(format!("{context}: missing string field {key}")))
}

pub(super) fn optional_string<'a>(
    object: &'a BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<&'a str>, ConfigError> {
    match object.get(key) {
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| ConfigError::Parse(format!("{context}: field {key} must be a string"))),
        None => Ok(None),
    }
}

pub(super) fn optional_bool(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<bool>, ConfigError> {
    match object.get(key) {
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| ConfigError::Parse(format!("{context}: field {key} must be a boolean"))),
        None => Ok(None),
    }
}

pub(super) fn optional_u16(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<u16>, ConfigError> {
    match object.get(key) {
        Some(value) => {
            let Some(number) = value.as_i64() else {
                return Err(ConfigError::Parse(format!(
                    "{context}: field {key} must be an integer"
                )));
            };
            let number = u16::try_from(number).map_err(|_| {
                ConfigError::Parse(format!("{context}: field {key} is out of range"))
            })?;
            Ok(Some(number))
        }
        None => Ok(None),
    }
}

pub(super) fn optional_u32(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<u32>, ConfigError> {
    match object.get(key) {
        Some(value) => {
            let Some(number) = value.as_i64() else {
                return Err(ConfigError::Parse(format!(
                    "{context}: field {key} must be a non-negative integer"
                )));
            };
            let number = u32::try_from(number).map_err(|_| {
                ConfigError::Parse(format!("{context}: field {key} is out of range"))
            })?;
            Ok(Some(number))
        }
        None => Ok(None),
    }
}

pub(super) fn optional_u64(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<u64>, ConfigError> {
    match object.get(key) {
        Some(value) => {
            let Some(number) = value.as_i64() else {
                return Err(ConfigError::Parse(format!(
                    "{context}: field {key} must be a non-negative integer"
                )));
            };
            let number = u64::try_from(number).map_err(|_| {
                ConfigError::Parse(format!("{context}: field {key} is out of range"))
            })?;
            Ok(Some(number))
        }
        None => Ok(None),
    }
}

pub(super) fn parse_bool_map(
    value: &JsonValue,
    context: &str,
) -> Result<BTreeMap<String, bool>, ConfigError> {
    let Some(map) = value.as_object() else {
        return Err(ConfigError::Parse(format!(
            "{context}: expected JSON object"
        )));
    };
    map.iter()
        .map(|(key, value)| {
            value
                .as_bool()
                .map(|enabled| (key.clone(), enabled))
                .ok_or_else(|| {
                    ConfigError::Parse(format!("{context}: field {key} must be a boolean"))
                })
        })
        .collect()
}

pub(super) fn optional_string_array(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<Vec<String>>, ConfigError> {
    match object.get(key) {
        Some(value) => {
            let Some(array) = value.as_array() else {
                return Err(ConfigError::Parse(format!(
                    "{context}: field {key} must be an array"
                )));
            };
            array
                .iter()
                .map(|item| {
                    item.as_str().map(ToOwned::to_owned).ok_or_else(|| {
                        ConfigError::Parse(format!(
                            "{context}: field {key} must contain only strings"
                        ))
                    })
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some)
        }
        None => Ok(None),
    }
}

pub(super) fn optional_hook_matcher(
    entry: &BTreeMap<String, JsonValue>,
    context: &str,
    key: &str,
    index: usize,
) -> Result<Option<String>, ConfigError> {
    entry
        .get("matcher")
        .map(|value| {
            value.as_str().map(str::to_string).ok_or_else(|| {
                ConfigError::Parse(format!(
                    "{context}: field {key}[{index}].matcher must be a string"
                ))
            })
        })
        .transpose()
}

pub(super) fn extend_unique_hook_commands(
    target: &mut Vec<RuntimeHookCommand>,
    values: &[RuntimeHookCommand],
) {
    for value in values {
        if !target.iter().any(|existing| existing == value) {
            target.push(value.clone());
        }
    }
}

pub(super) fn optional_string_map(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<BTreeMap<String, String>>, ConfigError> {
    match object.get(key) {
        Some(value) => {
            let Some(map) = value.as_object() else {
                return Err(ConfigError::Parse(format!(
                    "{context}: field {key} must be an object"
                )));
            };
            map.iter()
                .map(|(entry_key, entry_value)| {
                    entry_value
                        .as_str()
                        .map(|text| (entry_key.clone(), text.to_string()))
                        .ok_or_else(|| {
                            ConfigError::Parse(format!(
                                "{context}: field {key} must contain only string values"
                            ))
                        })
                })
                .collect::<Result<BTreeMap<_, _>, _>>()
                .map(Some)
        }
        None => Ok(None),
    }
}

pub(super) fn deep_merge_objects(
    target: &mut BTreeMap<String, JsonValue>,
    source: &BTreeMap<String, JsonValue>,
) {
    for (key, value) in source {
        match (target.get_mut(key), value) {
            // `null` means "not set": a placeholder that keeps the default
            // (and does not override a lower-precedence file).
            (_, JsonValue::Null) => {}
            (Some(JsonValue::Object(existing)), JsonValue::Object(incoming)) => {
                deep_merge_objects(existing, incoming);
            }
            // #106: concatenate arrays instead of replacing
            (Some(JsonValue::Array(existing)), JsonValue::Array(incoming)) => {
                existing.extend(incoming.iter().cloned());
            }
            _ => {
                target.insert(key.clone(), without_nulls(value));
            }
        }
    }
}

/// `value` with every `null` object member removed, at any depth.
pub(super) fn without_nulls(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(object) => JsonValue::Object(
            object
                .iter()
                .filter(|(_, value)| !matches!(value, JsonValue::Null))
                .map(|(key, value)| (key.clone(), without_nulls(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}
