#[allow(clippy::wildcard_imports)]
use super::*;

/// Returns true for models known to reject tuning parameters like temperature,
/// `top_p`, `frequency_penalty`, and `presence_penalty`. These are typically
/// reasoning/chain-of-thought models with fixed sampling.
/// Returns true for models known to reject tuning parameters like temperature,
/// `top_p`, `frequency_penalty`, and `presence_penalty`. These are typically
/// reasoning/chain-of-thought models with fixed sampling.
/// Public for benchmarking and testing purposes.
#[must_use]
pub fn is_reasoning_model(model: &str) -> bool {
    let lowered = model.to_ascii_lowercase();
    // Strip any provider/ prefix for the check (e.g. qwen/qwen-qwq -> qwen-qwq)
    let canonical = lowered.rsplit('/').next().unwrap_or(lowered.as_str());
    // OpenAI reasoning models
    canonical.starts_with("o1")
        || canonical.starts_with("o3")
        || canonical.starts_with("o4")
        // xAI reasoning: grok-3-mini always uses reasoning mode
        || canonical == "grok-3-mini"
        // Alibaba DashScope reasoning variants (QwQ + Qwen3-Thinking family)
        || canonical.starts_with("qwen-qwq")
        || canonical.starts_with("qwq")
        || canonical.contains("thinking")
}

/// Returns true for OpenAI-compatible `DeepSeek` V4 models that require prior
/// assistant reasoning to be echoed back as `reasoning_content` in history.
#[must_use]
pub fn model_requires_reasoning_content_in_history(model: &str) -> bool {
    let lowered = model.to_ascii_lowercase();
    let canonical = lowered.rsplit('/').next().unwrap_or(lowered.as_str());
    canonical.starts_with("deepseek-v4")
}

/// How much of one step's reasoning goes back to a local model, from its
/// end (where the conclusion is): `ENE_REASONING_REPLAY_MAX_CHARS`, `0` for
/// all of it; 4,000 by default. Local windows are small: Qwen thought 36k
/// characters in one step, and replaying all of it took ~9k tokens of a 32k
/// window on every later step of the turn (the original ene replayed
/// none, and Qwen lost its plan between steps). Hosted models get it whole.
pub(super) fn replayed_reasoning(model: &str, thinking: String) -> String {
    const LOCAL_DEFAULT: usize = 4_000;
    if !model.starts_with("local/") {
        return thinking;
    }
    let max = std::env::var("ENE_REASONING_REPLAY_MAX_CHARS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(LOCAL_DEFAULT);
    let chars = thinking.chars().count();
    if max == 0 || chars <= max {
        return thinking;
    }
    let tail = thinking.chars().skip(chars - max).collect::<String>();
    format!("[…earlier reasoning omitted…] {tail}")
}

/// Strip routing prefix (e.g., "openai/gpt-4" → "gpt-4") for the wire.
/// The prefix is used only to select transport; the backend expects the
/// bare model id. Use `local/` to force OpenAI-compatible routing while
/// preserving any slashes that follow the prefix.
#[allow(dead_code)]
pub(super) fn strip_routing_prefix(model: &str) -> &str {
    if let Some(pos) = model.find('/') {
        let prefix = &model[..pos];
        // Only strip if the prefix before "/" is a known routing prefix,
        // not if "/" appears in the middle of the model name for other reasons.
        if matches!(
            prefix,
            "openai" | "xai" | "grok" | "dashscope" | "qwen" | "kimi" | "local"
        ) {
            &model[pos + 1..]
        } else {
            model
        }
    } else {
        model
    }
}

pub(super) fn normalize_base_url_for_model_routing(url: &str) -> &str {
    let trimmed = url.trim_end_matches('/');
    trimmed
        .strip_suffix("/chat/completions")
        .map(|value| value.trim_end_matches('/'))
        .unwrap_or(trimmed)
}

pub(super) fn url_host(url: &str) -> &str {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_port)| host_port);
    if host_port.starts_with('[') {
        return host_port
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[');
    }
    host_port.split(':').next().unwrap_or("")
}

pub(super) fn is_local_openai_compatible_base_url(url: &str) -> bool {
    let host = url_host(url.trim());
    if host.eq_ignore_ascii_case("localhost") || host == "::1" {
        return true;
    }
    let Ok(address) = host.parse::<Ipv4Addr>() else {
        return false;
    };
    let [first, second, ..] = address.octets();
    matches!(first, 10 | 127)
        || first == 192 && second == 168
        || first == 172 && (16..=31).contains(&second)
}

pub(super) fn wire_model_for_base_url<'a>(
    model: &'a str,
    config: OpenAiCompatConfig,
    base_url: &str,
) -> Cow<'a, str> {
    let Some(pos) = model.find('/') else {
        return Cow::Borrowed(model);
    };
    let prefix = &model[..pos];
    let lowered_prefix = prefix.to_ascii_lowercase();

    if lowered_prefix == "openai" {
        let normalized_base_url = normalize_base_url_for_model_routing(base_url);
        let default_base_url = normalize_base_url_for_model_routing(config.default_base_url);
        if normalized_base_url.eq_ignore_ascii_case(default_base_url)
            || is_local_openai_compatible_base_url(base_url)
        {
            return Cow::Borrowed(&model[pos + 1..]);
        }
        return Cow::Borrowed(model);
    }

    if matches!(
        lowered_prefix.as_str(),
        "xai" | "grok" | "dashscope" | "qwen" | "kimi"
    ) {
        return Cow::Borrowed(&model[pos + 1..]);
    }
    if lowered_prefix == "local" {
        return Cow::Borrowed(&model[pos + 1..]);
    }
    if let Some(rest) = super::super::hosted::strip_hosted_prefix(model) {
        return Cow::Borrowed(rest);
    }

    Cow::Borrowed(model)
}

/// Estimate the serialized JSON size of a request payload in bytes.
/// This is a pre-flight check to avoid hitting provider-specific size limits.
#[must_use]
pub fn estimate_request_body_size(request: &MessageRequest, config: OpenAiCompatConfig) -> usize {
    estimate_request_body_size_for_base_url(request, config, &read_base_url(config))
}

pub(super) fn estimate_request_body_size_for_base_url(
    request: &MessageRequest,
    config: OpenAiCompatConfig,
    base_url: &str,
) -> usize {
    let payload = build_chat_completion_request_for_base_url(request, config, base_url);
    // serde_json::to_vec gives us the exact byte size of the serialized JSON
    serde_json::to_vec(&payload).map_or(0, |v| v.len())
}

/// Pre-flight check for request body size against provider limits.
/// Returns Ok(()) if the request is within limits, or an error with
/// a clear message about the size limit being exceeded.
pub fn check_request_body_size(
    request: &MessageRequest,
    config: OpenAiCompatConfig,
) -> Result<(), ApiError> {
    check_request_body_size_for_base_url(request, config, &read_base_url(config))
}

pub(super) fn check_request_body_size_for_base_url(
    request: &MessageRequest,
    config: OpenAiCompatConfig,
    base_url: &str,
) -> Result<(), ApiError> {
    let estimated_bytes = estimate_request_body_size_for_base_url(request, config, base_url);
    let max_bytes = config.max_request_body_bytes;

    if estimated_bytes > max_bytes {
        Err(ApiError::RequestBodySizeExceeded {
            estimated_bytes,
            max_bytes,
            provider: config.provider_name,
        })
    } else {
        Ok(())
    }
}

/// Builds a chat completion request payload from a `MessageRequest`.
/// Public for benchmarking purposes.
#[must_use]
pub fn build_chat_completion_request(
    request: &MessageRequest,
    config: OpenAiCompatConfig,
) -> Value {
    build_chat_completion_request_for_base_url(request, config, &read_base_url(config))
}

pub(super) fn build_chat_completion_request_for_base_url(
    request: &MessageRequest,
    config: OpenAiCompatConfig,
    base_url: &str,
) -> Value {
    build_request_body(request, config, base_url, false)
}

/// The chat-completions body; with `reasoning_items`, the running turn's
/// assistant messages also carry theirs for [`responses::request`].
pub(super) fn build_request_body(
    request: &MessageRequest,
    config: OpenAiCompatConfig,
    base_url: &str,
    reasoning_items: bool,
) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = request.system.as_ref().filter(|value| !value.is_empty()) {
        messages.push(json!({
            "role": "system",
            "content": system,
        }));
    }
    // Resolve the transport routing prefix into the wire model. Custom
    // OpenAI-compatible gateways may require slash-containing slugs intact.
    let wire_model = wire_model_for_base_url(&request.model, config, base_url);
    let wire_model = wire_model.as_ref();
    // The reasoning of the current turn's earlier steps (assistant messages
    // after the last user request) goes back to models that build on it:
    // local servers (Qwen's template keeps it for the running turn) and
    // models the catalog marks as interleaved. Without it they lose their
    // plan between tool calls and reason it all out again at every step.
    // OpenRouter takes it as `reasoning` for any model and passes it on in
    // the upstream provider's form (as opencode replays its reasoning there).
    let reasoning_field = if request.model.starts_with("local/")
        || super::super::hosted::hosted_replays_reasoning(&request.model)
    {
        Some("reasoning_content")
    } else if base_url.contains("openrouter.ai") {
        Some("reasoning")
    } else {
        None
    };
    let turn_start = request.messages.iter().rposition(|message| {
        message.role == "user"
            && message
                .content
                .iter()
                .any(|block| matches!(block, InputContentBlock::Text { .. }))
    });
    for (index, message) in request.messages.iter().enumerate() {
        let mut translated = translate_message(message, wire_model);
        if let Some(field) = reasoning_field.filter(|_| {
            message.role == "assistant" && turn_start.is_some_and(|start| index > start)
        }) {
            let thinking = message
                .content
                .iter()
                .filter_map(|block| match block {
                    InputContentBlock::Thinking { thinking, .. } => Some(thinking.as_str()),
                    _ => None,
                })
                .collect::<String>();
            let thinking = replayed_reasoning(&request.model, thinking);
            if let Some(first) = translated
                .first_mut()
                .filter(|_| !thinking.trim().is_empty())
            {
                if first.get(field).is_none() {
                    first[field] = json!(thinking);
                }
            }
        }
        if reasoning_items
            && message.role == "assistant"
            && turn_start.is_some_and(|start| index > start)
        {
            let items = message
                .content
                .iter()
                .filter_map(|block| match block {
                    InputContentBlock::Thinking { signature, .. } => signature.as_deref(),
                    _ => None,
                })
                .flat_map(|signature| responses::signed_items(signature, &request.model))
                .collect::<Vec<_>>();
            if let Some(first) = translated.first_mut().filter(|_| !items.is_empty()) {
                first[responses::REASONING_ITEMS] = Value::Array(items);
            }
        }
        messages.extend(translated);
    }
    messages = images_after_tool_results(messages);
    // Sanitize: drop any `role:"tool"` message that does not have a valid
    // paired `role:"assistant"` with a `tool_calls` entry carrying the same
    // `id` immediately before it (directly or as part of a run of tool
    // results). OpenAI-compatible backends return 400 for orphaned tool
    // messages regardless of how they were produced (compaction, session
    // editing, resume, etc.). We drop rather than error so the request can
    // still proceed with the remaining history intact.
    messages = sanitize_tool_message_pairing(messages);
    if wants_cache_markers(base_url, wire_model) {
        add_cache_markers(&mut messages);
    }

    // gpt-5* requires `max_completion_tokens`; older OpenAI models accept both.
    // We send the correct field based on the wire model name so gpt-5.x requests
    // don't fail with "unknown field max_tokens".
    let max_tokens_key = if wire_model.starts_with("gpt-5") {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };

    let mut payload = json!({
        "model": wire_model,
        max_tokens_key: request.max_tokens,
        "messages": messages,
        "stream": request.stream,
    });

    if request.stream && should_request_stream_usage(config) {
        payload["stream_options"] = json!({ "include_usage": true });
    }

    if let Some(tools) = &request.tools {
        payload["tools"] =
            Value::Array(tools.iter().map(openai_tool_definition).collect::<Vec<_>>());
    }
    if let Some(tool_choice) = &request.tool_choice {
        payload["tool_choice"] = openai_tool_choice(tool_choice);
    }

    // OpenAI-compatible tuning parameters — only included when explicitly set.
    // Reasoning models (o1/o3/o4/grok-3-mini) reject these params with 400;
    // silently strip them to avoid cryptic provider errors.
    if !is_reasoning_model(&request.model) {
        if let Some(temperature) = request.temperature {
            payload["temperature"] = json!(temperature);
        }
        if let Some(top_p) = request.top_p {
            payload["top_p"] = json!(top_p);
        }
        if let Some(frequency_penalty) = request.frequency_penalty {
            payload["frequency_penalty"] = json!(frequency_penalty);
        }
        if let Some(presence_penalty) = request.presence_penalty {
            payload["presence_penalty"] = json!(presence_penalty);
        }
    }
    // stop is generally safe for all providers
    if let Some(stop) = &request.stop {
        if !stop.is_empty() {
            payload["stop"] = json!(stop);
        }
    }
    // A local llama.cpp server reports how far it has read the prompt; other
    // servers ignore the field.
    if request.stream && request.model.starts_with("local/") {
        payload["return_progress"] = json!(true);
    }

    // reasoning_effort for OpenAI-compatible reasoning models (o4-mini, o3, etc.)
    if let Some(effort) = &request.reasoning_effort {
        payload["reasoning_effort"] = json!(effort_on_the_wire(&request.model, effort));
    }

    for (key, value) in &request.extra_body {
        if is_protected_extra_body_key(key) {
            continue;
        }
        payload[key] = value.clone();
    }

    // DeepSeek V4 Pro/Flash thinking mode requires this provider-specific opt-in
    // and also requires assistant reasoning history to be echoed as `reasoning_content`.
    // Apply it after extra_body so callers cannot accidentally override the required shape.
    if model_requires_reasoning_content_in_history(wire_model) {
        payload["thinking"] = json!({"type": "enabled"});
    }

    payload
}

/// `effort` as `model`'s provider takes it: most know nothing above `high`.
fn effort_on_the_wire(model: &str, effort: &str) -> String {
    if !matches!(effort, "xhigh" | "max") {
        return effort.to_string();
    }
    let (provider, id) = model.split_once('/').unwrap_or(("openai", model));
    super::super::catalog::effort_for(provider, id, effort)
}

/// Whether requests need explicit prompt-cache markers: Anthropic and
/// Gemini models through OpenRouter cache only what is marked (OpenAI,
/// DeepSeek, Grok and others cache on their own). Without them every step
/// of a paid session pays full price for the whole conversation again.
pub(super) fn wants_cache_markers(base_url: &str, wire_model: &str) -> bool {
    base_url.contains("openrouter.ai")
        && (wire_model.starts_with("anthropic/") || wire_model.starts_with("google/gemini"))
}

/// Marks the system prompt and the two newest user or tool messages with
/// `cache_control` (Anthropic allows four markers): the prefix up to the
/// previous message is then read from the cache, and the newest one is
/// written for the next step. As in opencode.
pub(super) fn add_cache_markers(messages: &mut [Value]) {
    let marker = json!({"type": "ephemeral"});
    let mark = |message: &mut Value| match message.get_mut("content") {
        Some(Value::String(text)) => {
            let text = std::mem::take(text);
            message["content"] =
                json!([{"type": "text", "text": text, "cache_control": marker.clone()}]);
        }
        Some(Value::Array(parts)) => {
            if let Some(part) = parts
                .iter_mut()
                .rev()
                .find(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            {
                part["cache_control"] = marker.clone();
            }
        }
        _ => {}
    };
    if let Some(system) = messages
        .first_mut()
        .filter(|message| message["role"] == "system")
    {
        mark(system);
    }
    let mut marked = 0;
    for message in messages.iter_mut().rev() {
        if marked == 2 {
            break;
        }
        if matches!(message["role"].as_str(), Some("user" | "tool")) {
            mark(message);
            marked += 1;
        }
    }
}

pub(super) fn is_protected_extra_body_key(key: &str) -> bool {
    matches!(
        key,
        "model"
            | "messages"
            | "stream"
            | "tools"
            | "tool_choice"
            | "max_tokens"
            | "max_completion_tokens"
    )
}

/// Returns true for models that do NOT support the `is_error` field in tool results.
/// kimi models (via Moonshot AI/Dashscope) reject this field with 400 Bad Request.
/// Returns true for models that do NOT support the `is_error` field in tool results.
/// kimi models (via Moonshot AI/Dashscope) reject this field with 400 Bad Request.
/// Public for benchmarking and testing purposes.
#[must_use]
pub fn model_rejects_is_error_field(model: &str) -> bool {
    let lowered = model.to_ascii_lowercase();
    // Strip any provider/ prefix for the check
    let canonical = lowered.rsplit('/').next().unwrap_or(lowered.as_str());
    // kimi models (kimi-k2.5, kimi-k1.5, kimi-moonshot, etc.)
    canonical.starts_with("kimi")
}

/// Translates an `InputMessage` into OpenAI-compatible message format.
/// Public for benchmarking purposes.
#[must_use]
pub fn translate_message(message: &InputMessage, model: &str) -> Vec<Value> {
    let supports_is_error = !model_rejects_is_error_field(model);
    match message.role.as_str() {
        "assistant" => {
            let mut text = String::new();
            let mut reasoning = String::new();
            let mut tool_calls = Vec::new();
            for block in &message.content {
                match block {
                    InputContentBlock::Text { text: value } => text.push_str(value),
                    InputContentBlock::Thinking {
                        thinking: value, ..
                    } => reasoning.push_str(value),
                    InputContentBlock::ToolUse { id, name, input } => tool_calls.push(json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": input.to_string(),
                        }
                    })),
                    InputContentBlock::ToolResult { .. } | InputContentBlock::Image { .. } => {}
                }
            }
            let needs_reasoning = model_requires_reasoning_content_in_history(model);
            if text.is_empty() && tool_calls.is_empty() && reasoning.is_empty() {
                Vec::new()
            } else {
                let mut msg = serde_json::json!({
                    "role": "assistant",
                });
                if !text.is_empty() {
                    msg["content"] = json!(text);
                } else if !needs_reasoning {
                    // An empty string rather than `null`: Ollama rejects null
                    // content ("invalid message content type: <nil>"), which
                    // thinking models trigger when they call a tool without
                    // writing any text first.
                    msg["content"] = json!("");
                }
                if needs_reasoning {
                    msg["reasoning_content"] = json!(reasoning);
                }
                // Only include tool_calls when non-empty: some providers reject
                // assistant messages with an explicit empty tool_calls array.
                if !tool_calls.is_empty() {
                    msg["tool_calls"] = json!(tool_calls);
                }
                vec![msg]
            }
        }
        _ => message
            .content
            .iter()
            .filter_map(|block| match block {
                InputContentBlock::Text { text } => Some(json!({
                    "role": "user",
                    "content": text,
                })),
                InputContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    let mut msg = json!({
                        "role": "tool",
                        "tool_call_id": tool_use_id,
                        "content": flatten_tool_result_content(content),
                    });
                    // Only include is_error for models that support it.
                    // kimi models reject this field with 400 Bad Request.
                    if supports_is_error {
                        msg["is_error"] = json!(is_error);
                    }
                    Some(msg)
                }
                InputContentBlock::Image { source } => Some(json!({
                    "role": "user",
                    "content": [{
                        "type": "image_url",
                        "image_url": { "url": source.data_url() },
                    }],
                })),
                InputContentBlock::Thinking { .. } | InputContentBlock::ToolUse { .. } => None,
            })
            .collect(),
    }
}

/// Moves user messages that sit inside a run of `role:"tool"` messages (the
/// images a tool returned, e.g. a screenshot) to just after the run: tool
/// results must follow their assistant message without a break, or the
/// later ones count as orphaned.
pub(super) fn images_after_tool_results(messages: Vec<Value>) -> Vec<Value> {
    let is_tool = |message: &Value| message.get("role").and_then(Value::as_str) == Some("tool");
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    let mut held = Vec::new();
    for message in messages {
        if is_tool(&message) {
            out.push(message);
        } else if out.last().is_some_and(is_tool)
            && message.get("role").and_then(Value::as_str) == Some("user")
            && message.get("content").is_some_and(Value::is_array)
        {
            held.push(message);
        } else {
            out.append(&mut held);
            out.push(message);
        }
    }
    out.append(&mut held);
    out
}

/// Remove `role:"tool"` messages from `messages` that have no valid paired
/// `role:"assistant"` message with a matching `tool_calls[].id` immediately
/// preceding them. This is a last-resort safety net at the request-building
/// layer — the compaction boundary fix (6e301c8) prevents the most common
/// producer path, but resume, session editing, or future compaction variants
/// could still create orphaned tool messages.
///
/// Algorithm: scan left-to-right. For each `role:"tool"` message, check the
/// immediately preceding non-tool message. If it's `role:"assistant"` with a
/// `tool_calls` array containing an entry whose `id` matches the tool
/// message's `tool_call_id`, the pair is valid and both are kept. Otherwise
/// the tool message is dropped.
/// Remove `role:"tool"` messages from `messages` that have no valid paired
/// `role:"assistant"` message with a matching `tool_calls[].id` immediately
/// preceding them. Public for benchmarking purposes.
pub fn sanitize_tool_message_pairing(messages: Vec<Value>) -> Vec<Value> {
    // Collect indices of tool messages that are orphaned.
    let mut drop_indices = std::collections::HashSet::new();
    for (i, msg) in messages.iter().enumerate() {
        if msg.get("role").and_then(|v| v.as_str()) != Some("tool") {
            continue;
        }
        let tool_call_id = msg
            .get("tool_call_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        // Find the nearest preceding non-tool message.
        let preceding = messages[..i]
            .iter()
            .rev()
            .find(|m| m.get("role").and_then(|v| v.as_str()) != Some("tool"));
        // A tool message is considered paired when:
        // (a) the nearest preceding non-tool message is an assistant message
        //     whose `tool_calls` array contains an entry with the matching id, OR
        // (b) there's no clear preceding context (e.g. the message comes right
        //     after a user turn — this can happen with translated mixed-content
        //     user messages). In case (b) we allow the message through rather
        //     than silently dropping potentially valid history.
        let preceding_role = preceding
            .and_then(|m| m.get("role"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        // Only apply sanitization when the preceding message is an assistant
        // turn (the invariant is: assistant-with-tool_calls must precede tool).
        // If the preceding is something else (user, system) don't drop — it
        // may be a valid translation artifact or a path we don't understand.
        if preceding_role != "assistant" {
            continue;
        }
        let paired = preceding
            .and_then(|m| m.get("tool_calls").and_then(|tc| tc.as_array()))
            .is_some_and(|tool_calls| {
                tool_calls
                    .iter()
                    .any(|tc| tc.get("id").and_then(|v| v.as_str()) == Some(tool_call_id))
            });
        if !paired {
            drop_indices.insert(i);
        }
    }
    if drop_indices.is_empty() {
        return messages;
    }
    messages
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !drop_indices.contains(i))
        .map(|(_, m)| m)
        .collect()
}

/// Flattens tool result content blocks into a single string.
/// Optimized to pre-allocate capacity and avoid intermediate `Vec` construction.
#[must_use]
pub fn flatten_tool_result_content(content: &[ToolResultContentBlock]) -> String {
    // Pre-calculate total capacity needed to avoid reallocations
    let total_len: usize = content
        .iter()
        .map(|block| match block {
            ToolResultContentBlock::Text { text } => text.len(),
            ToolResultContentBlock::Json { value } => value.to_string().len(),
        })
        .sum();

    // Add capacity for newlines between blocks
    let capacity = total_len + content.len().saturating_sub(1);

    let mut result = String::with_capacity(capacity);
    for (i, block) in content.iter().enumerate() {
        if i > 0 {
            result.push('\n');
        }
        match block {
            ToolResultContentBlock::Text { text } => result.push_str(text),
            ToolResultContentBlock::Json { value } => {
                // Use write! to append without creating intermediate String
                result.push_str(&value.to_string());
            }
        }
    }
    result
}

/// Recursively ensure every object-type node in a JSON Schema has
/// `"properties"` (at least `{}`) and `"additionalProperties": false`.
/// The `OpenAI` `/responses` endpoint validates schemas strictly and rejects
/// objects that omit these fields; `/chat/completions` is lenient but also
/// accepts them, so we normalise unconditionally.
pub(super) fn normalize_object_schema(schema: &mut Value) {
    if let Some(obj) = schema.as_object_mut() {
        if obj.get("type").and_then(Value::as_str) == Some("object") {
            obj.entry("properties").or_insert_with(|| json!({}));
            obj.entry("additionalProperties")
                .or_insert(Value::Bool(false));
        }
        // Recurse into properties values
        if let Some(props) = obj.get_mut("properties") {
            if let Some(props_obj) = props.as_object_mut() {
                let keys: Vec<String> = props_obj.keys().cloned().collect();
                for k in keys {
                    if let Some(v) = props_obj.get_mut(&k) {
                        normalize_object_schema(v);
                    }
                }
            }
        }
        // Recurse into items (arrays)
        if let Some(items) = obj.get_mut("items") {
            normalize_object_schema(items);
        }
    }
}

pub(super) fn openai_tool_definition(tool: &ToolDefinition) -> Value {
    let mut parameters = tool.input_schema.clone();
    normalize_object_schema(&mut parameters);
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": parameters,
        }
    })
}

pub(super) fn openai_tool_choice(tool_choice: &ToolChoice) -> Value {
    match tool_choice {
        ToolChoice::Auto => Value::String("auto".to_string()),
        ToolChoice::Any => Value::String("required".to_string()),
        ToolChoice::Tool { name } => json!({
            "type": "function",
            "function": { "name": name },
        }),
    }
}

pub(super) fn should_request_stream_usage(config: OpenAiCompatConfig) -> bool {
    // Ollama supports `include_usage` too; without it `/usage` and the
    // auto-compaction threshold see zero tokens for local models.
    matches!(config.provider_name, "OpenAI" | "Ollama")
}
