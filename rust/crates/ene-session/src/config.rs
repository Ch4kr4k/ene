//! What a chat takes from settings and the environment: model aliases, token
//! budgets, denied tools, permissions.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// Error text for a reply stopped with Esc or Ctrl+C.
pub const INTERRUPTED_BY_USER: &str = "reply stopped by user";

pub type AllowedToolSet = BTreeSet<String>;

pub fn max_tokens_for_model(model: &str) -> u32 {
    api::max_tokens_for_model(model)
}

/// The auto-compaction threshold for a model whose window is known (a
/// local server's `-c`, a hosted model's catalog entry), unless the user set
/// one (`/autocompact`, the environment). The fixed default (100k) is far
/// past a local server's window, so sessions ran until the server refused a
/// request, and it compacted a 1M-token model at a tenth of its window.
pub fn window_auto_compaction_threshold(model: &str) -> Option<u32> {
    if runtime::configured_auto_compaction_threshold().is_some() {
        return None;
    }
    known_context_window(model)
        .map(|window| auto_compaction_threshold_for_window(window, max_tokens_for_model(model)))
}

/// What is left of the window once the reply budget (at most a quarter of
/// it) and a small margin are set aside. A flat 3/5 left a 32k window with
/// ~6k tokens of history after a ~13k system prompt, so it compacted nearly
/// every step.
pub fn auto_compaction_threshold_for_window(window: u32, reply_budget: u32) -> u32 {
    window
        .saturating_sub(reply_budget.min(api::local_max_output_tokens_for_window(window)))
        .saturating_sub(window / 16)
}

/// The threshold turns use from now on, as `/autocompact` reports it.
pub fn effective_auto_compaction_threshold(model: &str) -> u32 {
    window_auto_compaction_threshold(model)
        .unwrap_or_else(runtime::auto_compaction_threshold_from_env)
}

pub fn resolve_model_alias(model: &str) -> &str {
    match model {
        "opus" => "anthropic/claude-opus-5-6",
        "sonnet" => "anthropic/claude-sonnet-5-6",
        "haiku" => "anthropic/claude-haiku-5-5",
        _ => model,
    }
}

/// Resolve a model name through user-defined config aliases first, then fall
/// back to the built-in alias table. This is the entry point used wherever a
/// user-supplied model string is about to be dispatched to a provider.
pub fn resolve_model_alias_with_config(model: &str) -> String {
    let trimmed = model.trim();
    if let Some(resolved) = config_alias_for_current_dir(trimmed) {
        return resolve_model_alias(&resolved).to_string();
    }
    resolve_model_alias(trimmed).to_string()
}

pub fn config_alias_for_current_dir(alias: &str) -> Option<String> {
    if alias.is_empty() {
        return None;
    }
    let cwd = env::current_dir().ok()?;
    let loader = ConfigLoader::default_for(&cwd);
    let config = loader.load().ok()?;
    config.aliases().get(alias).cloned()
}

fn denials_for_current_dir() -> Option<PermissionPolicy> {
    let config = ConfigLoader::default_for(env::current_dir().ok()?)
        .load()
        .ok()?;
    Some(
        PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_permission_rules(config.permission_rules()),
    )
}

pub fn filter_tool_specs(
    tool_registry: &GlobalToolRegistry,
    allowed_tools: Option<&AllowedToolSet>,
) -> Vec<ToolDefinition> {
    let mut definitions = tool_registry.definitions(allowed_tools);
    // Tools turned off with `permissions.deniedTools` or a deny rule for
    // the whole tool are refused anyway; hiding them keeps the model from
    // trying. Those only the mode refuses stay: taking them out at each
    // change of the mode would cost the prompt cache.
    if let Some(policy) = denials_for_current_dir() {
        definitions.retain(|tool| !policy.always_denies(&tool.name));
    }
    offer_helpers(&mut definitions);
    definitions
}

/// Fits the tools to the execution mode: none that start helpers in direct
/// mode, and in the others the fields a shared plan needs.
fn offer_helpers(definitions: &mut Vec<ToolDefinition>) {
    use runtime::{execution::Mode, strategy::Strategy};
    match runtime::execution::mode() {
        None => {}
        Some(Mode::Fixed(Strategy::Direct)) => {
            definitions.retain(|tool| {
                !matches!(tool.name.as_str(), "Agent" | "Workflow" | "ExternalAgent")
            });
        }
        Some(_) => {
            for tool in definitions {
                let schema = &mut tool.input_schema;
                match tool.name.as_str() {
                    "TodoWrite" => {
                        let item = &mut schema["properties"]["todos"]["items"]["properties"];
                        item["id"] = json!({ "type": "string" });
                        item["after"] = json!({ "type": "array", "items": { "type": "string" }, "description": "ids that must be done first" });
                        item["paths"] = json!({ "type": "array", "items": { "type": "string" }, "description": "files and folders that are this part's alone" });
                    }
                    "Agent" => {
                        schema["properties"]["work_id"] = json!({ "type": "string", "description": "id of the TodoWrite part it does; each is given out once" });
                    }
                    _ => {}
                }
            }
        }
    }
}

pub fn permission_policy(
    mode: PermissionMode,
    feature_config: &runtime::RuntimeFeatureConfig,
    tool_registry: &GlobalToolRegistry,
) -> Result<PermissionPolicy, String> {
    Ok(tool_registry.permission_specs(None)?.into_iter().fold(
        PermissionPolicy::new(mode)
            .with_permission_rules(feature_config.permission_rules())
            .with_sandbox_enabled(
                feature_config
                    .sandbox()
                    .resolve_request(None, None, None, None, None)
                    .enabled,
            ),
        |policy, (name, required_permission)| {
            policy.with_tool_requirement(name, required_permission)
        },
    ))
}

pub fn convert_messages(messages: &[ConversationMessage]) -> Vec<InputMessage> {
    messages
        .iter()
        .filter_map(|message| {
            let role = match message.role {
                MessageRole::System | MessageRole::User | MessageRole::Tool => "user",
                MessageRole::Assistant => "assistant",
            };
            let content = message
                .blocks
                .iter()
                .map(|block| match block {
                    ContentBlock::Text { text } => InputContentBlock::Text { text: text.clone() },
                    ContentBlock::Thinking {
                        thinking,
                        signature,
                    } => {
                        // 保留 Thinking 块：OpenAI 兼容协议会把它转成 reasoning_content 字段
                        // 回传给 DeepSeek V4（避免 400 "reasoning_content must be passed back" 错误）
                        InputContentBlock::Thinking {
                            thinking: thinking.clone(),
                            signature: signature.clone(),
                        }
                    }
                    ContentBlock::ToolUse { id, name, input } => InputContentBlock::ToolUse {
                        id: id.clone(),
                        name: name.clone(),
                        input: serde_json::from_str(input)
                            .unwrap_or_else(|_| serde_json::json!({ "raw": input })),
                    },
                    ContentBlock::ToolResult {
                        tool_use_id,
                        output,
                        is_error,
                        ..
                    } => InputContentBlock::ToolResult {
                        tool_use_id: tool_use_id.clone(),
                        content: vec![ToolResultContentBlock::Text {
                            text: output.clone(),
                        }],
                        is_error: *is_error,
                    },
                    ContentBlock::Image {
                        media_type, data, ..
                    } => InputContentBlock::Image {
                        source: ImageSource::base64(media_type.clone(), data.clone()),
                    },
                })
                .collect::<Vec<_>>();
            (!content.is_empty()).then(|| InputMessage {
                role: role.to_string(),
                content,
            })
        })
        .collect()
}

/// `lockedEffortLevel` (`low`, `medium`, `high`, `xhigh` or `max`): every request uses it
/// and `/effort` cannot change it. Meant for a managed or user settings file.
pub fn locked_effort_level() -> Option<String> {
    let cwd = env::current_dir().ok()?;
    let config = ConfigLoader::default_for(&cwd).load().ok()?;
    let level = config
        .get("lockedEffortLevel")?
        .as_str()?
        .trim()
        .to_ascii_lowercase();
    api::EFFORT_LEVELS
        .contains(&level.as_str())
        .then_some(level)
}

pub fn disabled_servers(config: &runtime::RuntimeConfig) -> std::collections::BTreeSet<String> {
    config
        .get("mcpServerStates")
        .and_then(|v| v.as_object())
        .map(|states| {
            states
                .iter()
                .filter(|(_, state)| state.as_bool() == Some(false))
                .map(|(name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// The notice for an automatic compaction: messages summarized away, or
/// only old tool output cleared.
pub fn auto_compaction_notice(event: &runtime::AutoCompactionEvent) -> String {
    if event.removed_message_count == 0 {
        format!(
            "[auto-compacted: cleared {} old tool results, no messages removed]",
            event.pruned_tool_results
        )
    } else {
        format_auto_compaction_notice(event.removed_message_count)
    }
}

pub fn format_auto_compaction_notice(removed: usize) -> String {
    format!("[auto-compacted: removed {removed} messages]")
}

pub fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = env::var_os("HOME") {
            return Path::new(&home).join(rest);
        }
    }
    PathBuf::from(path)
}

/// The first `limit` characters of `text`, marked when that cut it.
pub(crate) fn shortened(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let cut: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{cut}...")
    } else {
        cut
    }
}
