//! Approvals, side tasks, which tools a request sends, reply budgets, fallbacks and API error wording.

use crate::config::shortened;
#[allow(clippy::wildcard_imports)]
use crate::*;

/// The model for side tasks (compaction summaries, `/btw`): setting
/// `auxiliaryModel`, aliases resolved, so they do not spend the main
/// model's quota and keep working while it is rate-limited (hermes calls it
/// the auxiliary client). `None` when unset: the main model does them.
pub fn auxiliary_model() -> Option<(String, ApiProviderClient)> {
    let model = runtime::read_user_setting("auxiliaryModel")
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())?;
    let model = resolve_model_alias_with_config(&model);
    runtime::model_server::ensure_for_model(&model);
    let client = ApiProviderClient::from_model_with_anthropic_auth(&model, None).ok()?;
    Some((model, client))
}

pub const SIDE_TASK_TIMEOUT: Duration = Duration::from_secs(180);
/// For a `local/` model: a llama-server with `--parallel 1` queues the side
/// request behind the turn's running step, which can take minutes.
pub const SIDE_TASK_TIMEOUT_LOCAL: Duration = Duration::from_secs(900);

/// The text of the answer to `request`, trimmed, within the side-task limit.
pub(crate) fn ask(
    runtime: &tokio::runtime::Runtime,
    request: &MessageRequest,
    client: &ApiProviderClient,
) -> Result<String, String> {
    // A local server with one slot answers it only after the running
    // step, so it waits longer there.
    let limit = if request.model.starts_with("local/") {
        SIDE_TASK_TIMEOUT_LOCAL
    } else {
        SIDE_TASK_TIMEOUT
    };
    runtime
        .block_on(async { tokio::time::timeout(limit, client.send_message(request)).await })
        .map_err(|_| "timed out".to_string())?
        .map_err(|error| error.to_string())
        .map(|response| {
            response
                .content
                .into_iter()
                .filter_map(|block| match block {
                    OutputContentBlock::Text { text } => Some(text),
                    _ => None,
                })
                .collect::<String>()
                .trim()
                .to_string()
        })
}

/// Sends a side-task `request` (no tools, not shown) to the auxiliary model
/// when one is set, else, or when that fails, to `fallback` with its model.
/// The reply's text, trimmed.
pub fn side_task_text(
    runtime: &tokio::runtime::Runtime,
    mut request: MessageRequest,
    fallback: Option<(&str, &ApiProviderClient)>,
) -> Result<String, String> {
    let budget = request.max_tokens;
    let mut last_error = "no model for the side task".to_string();
    if let Some((model, client)) = auxiliary_model() {
        request.model.clone_from(&model);
        request.max_tokens = budget.min(max_tokens_for_model(&model));
        match ask(runtime, &request, &client) {
            Ok(text) if !text.is_empty() => return Ok(text),
            Ok(_) => last_error = "the side-task model replied with nothing".to_string(),
            Err(error) => last_error = error,
        }
    }
    if let Some((model, client)) = fallback {
        request.model = model.to_string();
        request.max_tokens = budget.min(max_tokens_for_model(model));
        return ask(runtime, &request, client);
    }
    Err(last_error)
}

/// A side question (`/btw`, `/recap`) about `session`, answered by the
/// auxiliary model without tools. `None` when no auxiliary model is set or
/// it fails, so the caller asks the main model instead.
pub fn auxiliary_side_answer(
    session: &runtime::Session,
    system_prompt: &[String],
    prompt: &str,
) -> Option<String> {
    runtime::read_user_setting("auxiliaryModel")?;
    let mut messages = convert_messages(&session.messages);
    let question = InputContentBlock::Text {
        text: prompt.to_string(),
    };
    match messages.last_mut() {
        Some(last) if last.role == "user" => last.content.push(question),
        _ => messages.push(InputMessage {
            role: "user".to_string(),
            content: vec![question],
        }),
    }
    let request = MessageRequest {
        model: String::new(),
        max_tokens: 8_192,
        messages,
        system: (!system_prompt.is_empty()).then(|| system_prompt.join("\n\n")),
        stream: false,
        ..Default::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    side_task_text(&runtime, request, None)
        .ok()
        .filter(|text| !text.is_empty())
}

/// The launcher's short tool list for local models (`ENE_LOCAL_CORE_TOOLS`),
/// used when a session that started on a hosted model (with every tool)
/// falls back to a local one: a local model reads all ~60 tool descriptions
/// about five times slower. `None` for hosted models or without the list.
pub fn local_core_tools(model: &str, registry: &GlobalToolRegistry) -> Option<AllowedToolSet> {
    if !model.starts_with("local/") {
        return None;
    }
    let list = env::var("ENE_LOCAL_CORE_TOOLS").ok()?;
    let names = list
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    registry.normalize_allowed_tools(&names).ok().flatten()
}

/// Context windows up to this size get the specialised tools deferred: on
/// a 32k local window the full descriptions of every tool took ~7k tokens of
/// each request, leaving so little room that every file read forced a
/// compaction and the model read the file again.
pub const DEFER_TOOLS_WINDOW: u32 = 65_536;

/// Tools always sent with their full description; the rest of the enabled
/// tools are listed by name in `ToolSearch` until it loads them.
pub const ALWAYS_LOADED_TOOLS: &[&str] = &[
    "bash",
    "bash_output",
    "kill_shell",
    "read_file",
    "write_file",
    "edit_file",
    "glob_search",
    "grep_search",
    "todo_write",
    "ask_user_question",
    "skill",
    "agent",
    "web_search",
    "web_fetch",
    "tool_search",
    // Seeing and acting on the web: a model that saw these
    // only by name told the user it had no way to fetch images.
    "browser",
    "download",
    "vision_analyze",
    "monitor",
    "code_search",
    "notebook_edit",
];

/// Tools never sent to a model (they exist for ene's own tests).
pub const NEVER_SENT_TOOLS: &[&str] = &["TestingPermission"];

/// Models that refused an image in this process (the catalog did not say,
/// or was wrong); later requests send them images as text.
pub static NO_IMAGE_MODELS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Whether requests to `model` carry images: not when the catalog lists it
/// as text only, or it refused one before. A screenshot sent to Nemotron 3
/// Ultra (text only) got "404 No endpoints found that support image input",
/// and the turn stopped there.
pub fn sends_images(model: &str) -> bool {
    if NO_IMAGE_MODELS
        .lock()
        .is_ok_and(|models| models.contains(model))
    {
        return false;
    }
    api::hosted_accepts_images(model) != Some(false)
}

/// Reply budgets lowered to what the account can pay for (OpenRouter's 402
/// "can only afford N"), by model, for the rest of the process.
pub static AFFORDABLE_REPLY_BUDGETS: Mutex<std::collections::BTreeMap<String, u32>> =
    Mutex::new(std::collections::BTreeMap::new());

/// The `max_tokens` a request to `model` asks for: the model's budget, or
/// less when the account could not pay for that much.
pub fn reply_budget(model: &str) -> u32 {
    let budget = max_tokens_for_model(model);
    AFFORDABLE_REPLY_BUDGETS
        .lock()
        .ok()
        .and_then(|budgets| budgets.get(model).copied())
        .map_or(budget, |affordable| budget.min(affordable))
}

/// A local server's thinking controls: a thinking budget (half the reply
/// budget, `ENE_THINKING_BUDGET` to change), and thinking off for a request
/// that follows a reply cut off mid-thought. Thinking off sets both template
/// switches: Qwen4's template raises "Conflicting thinking settings" when
/// `enable_thinking` is false but the server's default `reasoning_effort`
/// (llama-gpu sets "high") is not "off"; templates without the key ignore it.
pub fn local_thinking_extra_body(
    model: &str,
    follows_thinking_cut_off: bool,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    let mut extra_body = std::collections::BTreeMap::new();
    if !model.starts_with("local/") {
        return extra_body;
    }
    if follows_thinking_cut_off {
        extra_body.insert(
            "chat_template_kwargs".to_string(),
            serde_json::json!({ "enable_thinking": false, "reasoning_effort": "off" }),
        );
        return extra_body;
    }
    let reply = i64::from(reply_budget(model));
    let budget = env::var("ENE_THINKING_BUDGET")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(reply / 2);
    if budget >= 0 {
        // Leave at least 1k tokens of the reply for the answer itself.
        let budget = budget.min((reply - 1_024).max(0));
        extra_body.insert(
            "thinking_budget_tokens".to_string(),
            serde_json::json!(budget),
        );
    }
    extra_body
}

/// Deferred tools `ToolSearch` has loaded in this process (canonical names).
pub static LOADED_TOOLS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Whether the specialised tools go by name only (in `ToolSearch`) for
/// every model, as Claude Code does, unless `ENE_DEFER_TOOLS=0`. Hosted
/// models used to get all 87 in full (~15k tokens a request): Nemotron
/// picked from them poorly and told the user it had no tool for the web.
pub fn defers_tools(_model: &str) -> bool {
    env::var("ENE_DEFER_TOOLS").map_or(true, |value| {
        !matches!(value.trim(), "0" | "false" | "off" | "no")
    })
}

/// The tool definitions a request to `model` carries: the allowed tools
/// (the launcher's short list for a local fallback model), without the
/// test-only ones, deferred into `ToolSearch` unless that is turned off.
/// Shared by the request and `/context`, so the report matches what is sent.
pub fn sent_tool_definitions(
    registry: &GlobalToolRegistry,
    model: &str,
    allowed_tools: Option<&AllowedToolSet>,
) -> Vec<ToolDefinition> {
    let local = local_core_tools(model, registry);
    let definitions = filter_tool_specs(registry, local.as_ref().or(allowed_tools))
        .into_iter()
        .filter(|tool| !NEVER_SENT_TOOLS.contains(&tool.name.as_str()))
        .collect();
    if !defers_tools(model) {
        definitions
    } else if api::takes_deferred_tools(model) {
        mark_deferred_tools(definitions)
    } else {
        defer_tool_definitions(definitions)
    }
}

/// For Claude: every tool, in the same order for the whole session, those
/// outside [`ALWAYS_LOADED_TOOLS`] marked to load where a `ToolSearch` result
/// refers to them. `tools` never changes, so neither the prompt cache nor
/// signed thinking is lost when one loads.
pub fn mark_deferred_tools(definitions: Vec<ToolDefinition>) -> Vec<ToolDefinition> {
    let (mut sent, mut deferred) = split_deferred(definitions, &BTreeSet::new());
    offer_search(&mut sent, &deferred);
    deferred.iter_mut().for_each(api::defer_tool);
    sent.extend(deferred);
    sent
}

/// For a small window: the always-loaded and already loaded tools in full,
/// plus `ToolSearch` naming the others. Unchanged when nothing is deferred.
pub fn defer_tool_definitions(definitions: Vec<ToolDefinition>) -> Vec<ToolDefinition> {
    let loaded = LOADED_TOOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let (mut sent, deferred) = split_deferred(definitions, &loaded);
    offer_search(&mut sent, &deferred);
    sent
}

/// The always-loaded and `loaded` tools, and the others.
fn split_deferred(
    definitions: Vec<ToolDefinition>,
    loaded: &BTreeSet<String>,
) -> (Vec<ToolDefinition>, Vec<ToolDefinition>) {
    definitions.into_iter().partition(|tool| {
        let name = canonical_allowed_tool_name(&tool.name);
        ALWAYS_LOADED_TOOLS.contains(&name.as_str()) || loaded.contains(&name)
    })
}

/// Adds `ToolSearch` naming the `deferred` tools, if there are any.
fn offer_search(sent: &mut Vec<ToolDefinition>, deferred: &[ToolDefinition]) {
    if deferred.is_empty() {
        return;
    }
    let listed = deferred_listing(deferred);
    sent.retain(|tool| tool.name != "ToolSearch");
    sent.push(ToolDefinition {
        name: "ToolSearch".to_string(),
        description: Some(format!(
            "Load more tools. These are available but not yet loaded:\n{listed}\n\
             Call ToolSearch with query \"select:<name>[,<name>]\" (or keywords) to load \
             them; their full description comes back and they can be called from then on."
        )),
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "max_results": { "type": "integer", "minimum": 1 }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    });
}

/// An MCP server with more tools than this is listed by their names alone.
const MCP_TOOLS_DESCRIBED: usize = 10;

/// The unloaded tools, one a line with what each does. A large MCP server
/// gets one line with its tools' names: a few servers have hundreds, whose
/// summaries were a third of the prompt, sent with every request.
/// `ToolSearch` finds them by their full descriptions all the same.
fn deferred_listing(deferred: &[ToolDefinition]) -> String {
    let server = |name: &str| {
        let (server, _) = name.strip_prefix("mcp__")?.split_once("__")?;
        Some(format!("mcp__{server}__"))
    };
    let mut servers = std::collections::BTreeMap::<String, Vec<&str>>::new();
    for tool in deferred {
        if let Some(prefix) = server(&tool.name) {
            let name = &tool.name[prefix.len()..];
            servers.entry(prefix).or_default().push(name);
        }
    }
    servers.retain(|_, names| names.len() > MCP_TOOLS_DESCRIBED);
    let mut lines = Vec::new();
    for tool in deferred {
        if server(&tool.name).is_some_and(|prefix| servers.contains_key(&prefix)) {
            continue;
        }
        let summary = tool
            .description
            .as_deref()
            .unwrap_or("")
            .split(['.', ':', '('])
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(70)
            .collect::<String>();
        lines.push(format!("- {}: {summary}", tool.name));
    }
    for (prefix, names) in servers {
        lines.push(format!(
            "- {} tools whose names start with {prefix}: {}",
            names.len(),
            names.join(", ")
        ));
    }
    lines.join("\n")
}

/// How long the main session stays on its fallback model before trying the
/// configured one again.
pub const FALLBACK_COOLDOWN: Duration = Duration::from_secs(10 * 60);

/// The main session's switch to a fallback model: from which model, to which,
/// until when, and the client for it. Global so it outlives the runtime,
/// which is rebuilt for every turn and model change.
pub struct FallbackSwitch {
    pub primary: String,
    pub fallback: String,
    pub until: Instant,
    pub client: ApiProviderClient,
}

pub static FALLBACK: Mutex<Option<FallbackSwitch>> = Mutex::new(None);

pub fn format_user_visible_api_error(session_id: &str, error: &api::ApiError) -> String {
    if error.is_context_window_failure() {
        format_context_window_blocked_error(session_id, error)
    } else if error.is_generic_fatal_wrapper() {
        let mut qualifiers = vec![format!("session {session_id}")];
        if let Some(request_id) = error.request_id() {
            qualifiers.push(format!("trace {request_id}"));
        }
        format!(
            "{} ({}): {}",
            error.safe_failure_class(),
            qualifiers.join(", "),
            error
        )
    } else {
        error.to_string()
    }
}

pub fn format_context_window_blocked_error(session_id: &str, error: &api::ApiError) -> String {
    let mut lines = vec![
        "Context window blocked".to_string(),
        "  Failure class    context_window_blocked".to_string(),
        format!("  Session          {session_id}"),
    ];

    if let Some(request_id) = error.request_id() {
        lines.push(format!("  Trace            {request_id}"));
    }

    match error {
        api::ApiError::ContextWindowExceeded {
            model,
            estimated_input_tokens,
            requested_output_tokens,
            estimated_total_tokens,
            context_window_tokens,
        } => {
            lines.push(format!("  Model            {model}"));
            lines.push(format!(
                "  Input estimate   ~{estimated_input_tokens} tokens (heuristic)"
            ));
            lines.push(format!(
                "  Requested output {requested_output_tokens} tokens"
            ));
            lines.push(format!(
                "  Total estimate   ~{estimated_total_tokens} tokens (heuristic)"
            ));
            lines.push(format!("  Context window   {context_window_tokens} tokens"));
        }
        api::ApiError::Api { message, body, .. } => {
            let detail = message.as_deref().unwrap_or(body).trim();
            if !detail.is_empty() {
                lines.push(format!("  Detail           {}", shortened(detail, 120)));
            }
        }
        api::ApiError::RetriesExhausted { last_error, .. } => {
            let detail = match last_error.as_ref() {
                api::ApiError::Api { message, body, .. } => message.as_deref().unwrap_or(body),
                other => return format_context_window_blocked_error(session_id, other),
            }
            .trim();
            if !detail.is_empty() {
                lines.push(format!("  Detail           {}", shortened(detail, 120)));
            }
        }
        _ => {}
    }

    lines.push(String::new());
    lines.push("Recovery".to_string());
    lines.push("  Compact          /compact".to_string());
    lines.push(format!(
        "  Resume compact   ene --resume {session_id} /compact"
    ));
    lines.push("  Fresh session    /clear --confirm".to_string());
    lines.push(
        "  Reduce scope     remove large pasted context/files or ask for a smaller slice"
            .to_string(),
    );
    lines.push("  Retry            rerun after compacting or reducing the request".to_string());

    lines.join("\n")
}

/// Extract the server-reported context window size from an error message.
/// Returns `None` if no window size can be parsed.  The server must
/// mention something like "context size (81920 tokens)" or "available
/// context size (81920 tokens)" — the number inside parens after the
/// parenthesised phrase is taken as the window.
///
/// Known formats:
///   - "exceeds the available context size (81920 tokens)"
///   - "context size (128000 tokens)"
///   - "maximum context length is 200000 tokens"
pub fn extract_context_window_tokens_from_error(error_str: &str) -> Option<u32> {
    // Pattern: "(NNNNNN tokens)" appearing after context-size markers
    for line in error_str.lines() {
        let lowered = line.to_ascii_lowercase();
        let marker = ["context size", "context length", "context window"]
            .iter()
            .filter_map(|marker| lowered.find(marker))
            .min();
        if let Some(marker) = marker {
            // Try parenthesised form: (81920 tokens). Only after the marker:
            // llama.cpp puts the request's size first, "request (40010
            // tokens) exceeds the available context size (16384 tokens)".
            if let Some(start) = lowered[marker..].find('(').map(|i| marker + i) {
                if let Some(end) = lowered[start..].find(')').map(|i| start + i) {
                    if start < end {
                        let inner = &line[start + 1..end];
                        let digits: String =
                            inner.chars().take_while(|c| c.is_ascii_digit()).collect();
                        if let Ok(n) = digits.parse::<u32>() {
                            if n > 1000 {
                                return Some(n);
                            }
                        }
                    }
                }
            }
            // Try "maximum context length is NNNNNN tokens"
            if let Some(pos) = lowered[marker..].find("is ").map(|i| marker + i) {
                let rest = &line[pos + 3..];
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<u32>() {
                    if n > 1000 {
                        return Some(n);
                    }
                }
            }
            // Try "configured limit of NNNNNN tokens"
            if let Some(pos) = lowered[marker..].find("of ").map(|i| marker + i) {
                let rest = &line[pos + 3..];
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<u32>() {
                    if n > 1000 {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

/// The fallback models for `model`: `providerFallbacks.fallbacks` in
/// settings, aliases resolved, without `model` itself. A model that runs on
/// the user's machine only falls back to another one there, unless
/// `providerFallbacks.fromLocal` is true: whoever picked it may not want the
/// conversation to leave.
pub fn fallback_models_for(model: &str) -> Vec<String> {
    // For measurements, where another model's answer would be a wrong one.
    if env::var("ENE_PROVIDER_FALLBACKS").is_ok_and(|value| value.trim() == "0") {
        return Vec::new();
    }
    let Some(config) = env::current_dir()
        .ok()
        .and_then(|cwd| ConfigLoader::default_for(&cwd).load().ok())
    else {
        return Vec::new();
    };
    let settings = config.provider_fallbacks();
    let stays_local = runs_locally(model) && !settings.from_local();
    settings
        .fallbacks()
        .iter()
        .map(|fallback| resolve_model_alias_with_config(fallback))
        .filter(|fallback| fallback != model && (!stays_local || runs_locally(fallback)))
        .collect()
}

fn runs_locally(model: &str) -> bool {
    model.starts_with("local/") || model.starts_with("ollama/")
}

/// The model that answers for `configured` right now: its fallback while a
/// switch is active, else itself. Tool results are sized for this one: a
/// 1M-token model's 100k-character reads overflow its 32k local fallback.
pub fn answering_model(configured: Option<&str>) -> Option<String> {
    let configured = configured?;
    let state = FALLBACK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Some(
        state
            .as_ref()
            .filter(|switch| switch.primary == configured && Instant::now() < switch.until)
            .map_or_else(|| configured.to_string(), |switch| switch.fallback.clone()),
    )
}

/// The fallback in use for `primary`, if its cooldown is still running.
/// Once it ends, says so and returns `None` so the configured model is
/// tried again, but not `mid_turn`: a turn the fallback took part in is
/// finished by it.
pub fn active_fallback(
    primary: &str,
    announce: bool,
    mid_turn: bool,
) -> Option<(String, ApiProviderClient)> {
    let mut state = FALLBACK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let switch = state.as_ref().filter(|switch| switch.primary == primary)?;
    if mid_turn || Instant::now() < switch.until {
        return Some((switch.fallback.clone(), switch.client.clone()));
    }
    if announce {
        front().model_switched(
            &format!("Trying {primary} again (the fallback cooldown ended)."),
            true,
        );
    }
    *state = None;
    None
}

/// Two quick tries instead of minutes of them, for a model with another one
/// behind it.
pub(crate) fn with_quick_retries(client: ApiProviderClient) -> ApiProviderClient {
    client.with_retry_policy(2, Duration::from_secs(1), Duration::from_secs(4))
}

/// Switches the main session from `primary` to its first fallback model
/// that can be reached, starting its model server (llama-gpu for `local/`
/// models) when needed. `None` when no fallback is configured or none works.
pub fn switch_to_fallback(
    primary: &str,
    reason: &str,
    skip: &[String],
    announce: bool,
) -> Option<(String, ApiProviderClient)> {
    let fallbacks = fallback_models_for(primary);
    let last = fallbacks.last().cloned();
    for fallback in fallbacks
        .into_iter()
        .filter(|fallback| !skip.contains(fallback))
    {
        if crate::spending::lacks_approval(&fallback) {
            front().log(&format!(
                "fallback model {fallback} skipped: it would be paid from the OpenCode balance, which was not approved"
            ));
            continue;
        }
        runtime::model_server::ensure_for_model(&fallback);
        let client = match ApiProviderClient::from_model_with_anthropic_auth(&fallback, None) {
            Ok(client) => client,
            Err(error) => {
                front().log(&format!("fallback model {fallback} skipped: {error}"));
                continue;
            }
        };
        // While there is another one to try, this one gets two quick tries too.
        let client = if last.as_ref() == Some(&fallback) {
            client
        } else {
            with_quick_retries(client)
        };
        if announce {
            let reason: String = reason
                .lines()
                .next()
                .unwrap_or(reason)
                .chars()
                .take(160)
                .collect();
            front().model_switched(
                &format!(
                    "{primary} failed ({reason}); using {fallback} for the next {} minutes{}.",
                    FALLBACK_COOLDOWN.as_secs() / 60,
                    if runs_locally(&fallback) {
                        ""
                    } else {
                        " (it is sent this conversation)"
                    }
                ),
                false,
            );
        }
        runtime::event_log::record(
            "switch",
            json!({ "from": primary, "to": fallback, "reason": reason.lines().next() }),
        );
        *FALLBACK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(FallbackSwitch {
            primary: primary.to_string(),
            fallback: fallback.clone(),
            until: Instant::now() + FALLBACK_COOLDOWN,
            client: client.clone(),
        });
        return Some((fallback, client));
    }
    None
}

/// Failures another model can get past: limits, no credit, server errors,
/// dropped and silent connections. Judged by what the error is, never by words
/// the server wrote: a refused request that mentions a "connection" field is
/// still a refused request, and sending the conversation to another provider
/// would not fix it. Not a full context window either (compaction handles it).
pub fn is_fallback_worthy(error: &api::ApiError) -> bool {
    use api::opencode::{BlockReason, DiscoveryFailure};
    use api::ApiError;
    if error.is_context_window_failure() {
        return false;
    }
    match error {
        ApiError::RetriesExhausted { last_error, .. } => is_fallback_worthy(last_error),
        ApiError::Http(_)
        | ApiError::InvalidSseFrame(_)
        | ApiError::Json { .. }
        | ApiError::BackoffOverflow { .. } => true,
        ApiError::Api {
            status,
            error_type,
            message,
            ..
        } => match status.as_u16() {
            402 | 408 | 429 | 500..=599 => true,
            // Some providers say that a limit is reached with a 400 or 403.
            400 | 403 => {
                let said = format!(
                    "{} {}",
                    error_type.as_deref().unwrap_or_default(),
                    message.as_deref().unwrap_or_default()
                )
                .to_ascii_lowercase();
                [
                    "insufficient_quota",
                    "usage limit",
                    "usage_limit",
                    "rate limit",
                    "rate_limit",
                    "quota exceeded",
                    "credit balance",
                    "more credits",
                ]
                .iter()
                .any(|marker| said.contains(marker))
            }
            _ => false,
        },
        // OpenCode could not be reached. Anything else there is for the user
        // to decide.
        ApiError::OpenCodeBlocked(blocked) => matches!(
            blocked.reason,
            BlockReason::Unknown(DiscoveryFailure::Unreachable(_))
        ),
        _ => false,
    }
}

pub fn resolve_cli_auth_source() -> Result<AuthSource, Box<dyn std::error::Error>> {
    Ok(resolve_cli_auth_source_for_cwd()?)
}

#[allow(clippy::result_large_err)]
pub fn resolve_cli_auth_source_for_cwd() -> Result<AuthSource, api::ApiError> {
    resolve_startup_auth_source(|| Ok(None))
}

/// The model's context window in tokens: for a `local/` model, what the
/// server reports at `/props` (llama.cpp's `-c`), else `ENE_CONTEXT_WINDOW`;
/// otherwise the model's known limit, else what its hosted provider's
/// `/models` list says (e.g. OpenRouter's `context_length`).
pub fn known_context_window(model: &str) -> Option<u32> {
    if model.starts_with("local/") {
        api::local_context_window(model)
    } else {
        api::model_token_limit(model)
            .map(|limit| limit.context_window_tokens)
            .or_else(|| api::hosted_context_window(model))
    }
}

pub fn final_assistant_text(summary: &runtime::TurnSummary) -> String {
    summary
        .assistant_messages
        .last()
        .map(|message| {
            message
                .blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

pub fn collect_tool_uses(summary: &runtime::TurnSummary) -> Vec<serde_json::Value> {
    summary
        .assistant_messages
        .iter()
        .flat_map(|message| message.blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, name, input } => Some(json!({
                "id": id,
                "name": name,
                "input": input,
            })),
            _ => None,
        })
        .collect()
}

pub fn collect_tool_results(summary: &runtime::TurnSummary) -> Vec<serde_json::Value> {
    summary
        .tool_results
        .iter()
        .flat_map(|message| message.blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                tool_name,
                output,
                is_error,
            } => Some(json!({
                "tool_use_id": tool_use_id,
                "tool_name": tool_name,
                "output": output,
                "is_error": is_error,
            })),
            _ => None,
        })
        .collect()
}

pub fn collect_prompt_cache_events(summary: &runtime::TurnSummary) -> Vec<serde_json::Value> {
    summary
        .prompt_cache_events
        .iter()
        .map(|event| {
            json!({
                "unexpected": event.unexpected,
                "reason": event.reason,
                "previous_cache_read_input_tokens": event.previous_cache_read_input_tokens,
                "current_cache_read_input_tokens": event.current_cache_read_input_tokens,
                "token_drop": event.token_drop,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_mcp_server_is_listed_by_names() {
        let tool = |name: String| ToolDefinition {
            name,
            description: Some("Reads one thing. More about it".to_string()),
            input_schema: json!({}),
        };
        let mut tools = vec![tool("mcp__wiki__search".to_string())];
        tools.extend((0..11).map(|n| tool(format!("mcp__big_one__get_{n}"))));
        let listing = deferred_listing(&tools);
        assert_eq!(listing.lines().count(), 2, "{listing}");
        assert!(listing.starts_with("- mcp__wiki__search: Reads one thing\n"));
        assert!(listing.contains("11 tools whose names start with mcp__big_one__: get_0, get_1,"));
    }
}

#[cfg(test)]
mod spending_tests {
    use super::is_fallback_worthy;
    use api::opencode::{BlockReason, Blocked, DiscoveryFailure};

    #[test]
    fn only_an_outage_of_the_lookup_is_worth_a_fallback() {
        let worthy = |reason| {
            let blocked = Blocked {
                model: "opus".to_string(),
                workspace: "the workspace Lab".to_string(),
                reason,
            };
            is_fallback_worthy(&api::ApiError::OpenCodeBlocked(Box::new(blocked)))
        };
        let unknown = |why| worthy(BlockReason::Unknown(why));
        assert!(unknown(DiscoveryFailure::Unreachable(
            "it timed out".into()
        )));
        assert!(!unknown(DiscoveryFailure::Refused("HTTP 401".into())));
        assert!(!unknown(DiscoveryFailure::Malformed("an empty model list")));
        assert!(!unknown(DiscoveryFailure::AccountChanged));
        assert!(!worthy(BlockReason::ApprovalRequired));
        assert!(!worthy(BlockReason::Unavailable));
    }
    #[test]
    fn errors_are_judged_by_kind_not_by_words() {
        let api = |status: u16, kind: &str, message: &str| api::ApiError::Api {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            error_type: Some(kind.to_string()),
            message: Some(message.to_string()),
            request_id: None,
            body: String::new(),
            retryable: false,
            suggested_action: None,
            retry_after: None,
        };
        for error in [
            api(429, "x", "slow down"),
            api(402, "x", "requires more credits"),
            api(503, "x", ""),
            api(400, "insufficient_quota", ""),
            api(403, "x", "You reached your usage limit"),
            api::ApiError::InvalidSseFrame("cut short"),
        ] {
            assert!(is_fallback_worthy(&error), "{error}");
        }
        for error in [
            api(400, "x", "bad connection field, timeout field"),
            api(401, "x", "rate limit page needs a key"),
            api(404, "x", "no such model"),
            api(400, "x", "maximum context length is 1000 tokens"),
            api::ApiError::Auth("connection refused by policy".into()),
        ] {
            assert!(!is_fallback_worthy(&error), "{error}");
            let exhausted = api::ApiError::RetriesExhausted {
                attempts: 3,
                last_error: Box::new(error),
            };
            assert!(!is_fallback_worthy(&exhausted), "{exhausted}");
        }
    }
}
