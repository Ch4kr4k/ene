//! Tools a model can load in the middle of a conversation without changing
//! what it was sent before.
//!
//! ene names rarely used tools in `ToolSearch` until the model loads them.
//! Adding a loaded tool to `tools` changes the start of the request: the
//! prompt cache is written anew, and Claude's signed thinking no longer
//! matches the conversation and is dropped. Claude 4.5 and later take every
//! tool from the start with `defer_loading`, outside the context, and load
//! one where a `ToolSearch` result refers to it; what came before stays as
//! it was.
//!
//! Such a tool carries [`MARK`] in its schema up to the client that sends
//! it: [`render`] writes it Anthropic's way, [`without`] is for everything
//! else (a fallback model, a server that does not know the field).

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use serde_json::{json, Value};

use crate::types::{InputContentBlock, MessageRequest, ToolDefinition, ToolResultContentBlock};

const MARK: &str = "x-ene-defer-loading";
const SEARCH_TOOL: &str = "ToolSearch";

/// Servers (base URLs) that refused `defer_loading`, for the process.
static REFUSED_BY: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Whether requests to `model` may carry marked tools: a Claude model that
/// loads tools by reference, reached through Anthropic's API.
#[must_use]
pub fn takes_deferred_tools(model: &str) -> bool {
    let model = crate::resolve_model_alias(model);
    let id = match model.split_once('/') {
        None => model.as_str(),
        Some(("anthropic" | "opencode" | "opencode-go", id)) => id,
        Some(_) => return false,
    };
    crate::providers::claude::loads_tools_by_reference(id)
}

/// Marks `tool` as one to load on demand.
pub fn defer_tool(tool: &mut ToolDefinition) {
    if let Some(schema) = tool.input_schema.as_object_mut() {
        schema.insert(MARK.to_string(), json!(true));
    }
}

/// Whether `tool` is outside the context until the model loads it.
#[must_use]
pub fn is_deferred_tool(tool: &ToolDefinition) -> bool {
    tool.input_schema.get(MARK).is_some()
}

pub(crate) fn is_refused_by(base_url: &str) -> bool {
    REFUSED_BY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(base_url)
}

/// Remembers that `base_url` refused the field; true the first time.
pub(crate) fn note_refused(base_url: &str) -> bool {
    REFUSED_BY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(base_url.to_string())
}

/// Whether an error says the server does not take deferred tools.
pub(crate) fn is_refusal(message: &str) -> bool {
    message.contains("defer_loading")
        || message.contains("tool_reference")
        || message.contains("Tool reference")
}

/// The deferred tools a `ToolSearch` result loaded. Looked up by name in the
/// text: a long result is cut and is then no JSON any more.
fn loaded_by<'a>(result: &str, deferred: &'a [String]) -> Vec<&'a String> {
    deferred
        .iter()
        .filter(|name| result.contains(&format!("\"name\": \"{name}\"")))
        .collect()
}

/// `request` for a server without deferred tools: the ones the conversation
/// has loaded or used are sent in full, the others left out.
pub(crate) fn without(request: &MessageRequest) -> Cow<'_, MessageRequest> {
    let tools = request.tools.as_deref().unwrap_or_default();
    let deferred = tools
        .iter()
        .filter(|tool| is_deferred_tool(tool))
        .map(|tool| tool.name.clone())
        .collect::<Vec<_>>();
    if deferred.is_empty() {
        return Cow::Borrowed(request);
    }
    let mut searches = BTreeSet::new();
    let mut wanted = BTreeSet::new();
    for block in request.messages.iter().flat_map(|message| &message.content) {
        match block {
            InputContentBlock::ToolUse { id, name, .. } => {
                if name == SEARCH_TOOL {
                    searches.insert(id);
                }
                wanted.insert(name);
            }
            InputContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } if searches.contains(tool_use_id) => {
                for part in content {
                    if let ToolResultContentBlock::Text { text } = part {
                        wanted.extend(loaded_by(text, &deferred));
                    }
                }
            }
            _ => {}
        }
    }
    let kept = tools
        .iter()
        .filter(|tool| !is_deferred_tool(tool) || wanted.contains(&tool.name))
        .cloned()
        .map(|mut tool| {
            if let Some(schema) = tool.input_schema.as_object_mut() {
                schema.remove(MARK);
            }
            tool
        })
        .collect();
    Cow::Owned(MessageRequest {
        tools: Some(kept),
        ..request.clone()
    })
}

/// Turns the marks in a Messages API `body` into `defer_loading`, and the
/// `ToolSearch` results that loaded tools into references to them.
pub(crate) fn render(body: &mut Value) {
    let mut deferred = Vec::new();
    for tool in body["tools"].as_array_mut().into_iter().flatten() {
        let marked = tool["input_schema"]
            .as_object_mut()
            .is_some_and(|schema| schema.remove(MARK).is_some());
        if marked {
            tool["defer_loading"] = json!(true);
            deferred.extend(tool["name"].as_str().map(str::to_string));
        }
    }
    if deferred.is_empty() {
        return;
    }
    let mut searches = BTreeSet::new();
    for message in body["messages"].as_array_mut().into_iter().flatten() {
        let Some(blocks) = message["content"].as_array_mut() else {
            continue;
        };
        let mut notes = Vec::new();
        for block in blocks.iter_mut() {
            if block["type"] == "tool_use" && block["name"] == SEARCH_TOOL {
                searches.insert(block["id"].to_string());
            }
            if block["type"] != "tool_result"
                || block["is_error"] == true
                || !searches.contains(&block["tool_use_id"].to_string())
            {
                continue;
            }
            let text = block["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let loaded = loaded_by(&text, &deferred);
            if loaded.is_empty() {
                continue;
            }
            // What ene or a hook added below the result is kept, as text of
            // its own: a result holds either references or text.
            let mut values = serde_json::Deserializer::from_str(&text).into_iter::<Value>();
            if matches!(values.next(), Some(Ok(_))) {
                let note = text[values.byte_offset()..].trim();
                if !note.is_empty() {
                    notes.push(json!({"type": "text", "text": note}));
                }
            }
            block["content"] = loaded
                .iter()
                .map(|name| json!({"type": "tool_reference", "tool_name": name}))
                .collect();
        }
        blocks.extend(notes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::InputMessage;

    fn tool(name: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            description: None,
            input_schema: json!({"type": "object"}),
        }
    }

    fn request(result: &str) -> MessageRequest {
        let mut later = [tool("GitBlame"), tool("Pty")];
        later.iter_mut().for_each(defer_tool);
        let message = |role: &str, block: Value| InputMessage {
            role: role.to_string(),
            content: vec![serde_json::from_value(block).unwrap()],
        };
        MessageRequest {
            tools: Some([vec![tool("ToolSearch")], later.to_vec()].concat()),
            messages: vec![
                message(
                    "assistant",
                    json!({"type": "tool_use", "id": "t1", "name": "ToolSearch", "input": {}}),
                ),
                message(
                    "user",
                    json!({"type": "tool_result", "tool_use_id": "t1",
                        "content": [{"type": "text", "text": result}]}),
                ),
            ],
            ..MessageRequest::default()
        }
    }

    fn rendered(result: &str) -> Value {
        let mut body = serde_json::to_value(request(result)).unwrap();
        render(&mut body);
        body
    }

    #[test]
    fn a_search_result_refers_to_the_tools_it_loaded() {
        let result = serde_json::to_string_pretty(&json!({"loaded": [{"name": "Pty"}]})).unwrap();
        let body = rendered(&format!("{result}\n\nHook feedback:\nfine"));
        assert!(body["tools"][0].get("defer_loading").is_none());
        assert_eq!(body["tools"][2]["defer_loading"], true);
        assert_eq!(body["tools"][2]["input_schema"], json!({"type": "object"}));
        let content = &body["messages"][1]["content"];
        assert_eq!(
            content[0]["content"],
            json!([{"type": "tool_reference", "tool_name": "Pty"}])
        );
        assert_eq!(content[1]["text"], "Hook feedback:\nfine");
        // Cut short, it still loads what it names.
        let body = rendered(&result[..result.len() - 6]);
        assert_eq!(
            body["messages"][1]["content"][0]["content"][0]["tool_name"],
            "Pty"
        );
        // Nothing found: the text stays.
        let body = rendered("{\"matches\": []}");
        assert_eq!(
            body["messages"][1]["content"][0]["content"][0]["type"],
            "text"
        );
    }

    #[test]
    fn other_servers_get_the_loaded_tools_in_full() {
        let request = request("{\"loaded\": [{\"name\": \"Pty\"}]}");
        let plain = without(&request);
        let tools = plain.tools.as_ref().unwrap();
        let names = tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["ToolSearch", "Pty"]);
        assert!(!tools.iter().any(is_deferred_tool));
        let plain = MessageRequest {
            tools: Some(vec![tool("bash")]),
            ..MessageRequest::default()
        };
        assert!(matches!(without(&plain), Cow::Borrowed(_)));
    }

    #[test]
    fn only_claude_on_anthropics_api_takes_them() {
        for model in ["claude-opus-5-6", "opencode/claude-haiku-4-5", "opus"] {
            assert!(takes_deferred_tools(model), "{model}");
        }
        for model in [
            "claude-opus-4-1",
            "openrouter/anthropic/claude-opus-5.6",
            "opencode/glm-5.3",
            "local/qwen",
        ] {
            assert!(!takes_deferred_tools(model), "{model}");
        }
    }
}
