//! `--output-format stream-json`: a prompt's events as they happen, one JSON
//! object per line, in Claude Code's shapes: `system` (init), `assistant`
//! and `user` (tool results) messages, and a last `result` line, which also
//! has the fields of `--output-format json`.

use std::io::Write as _;

use runtime::{ContentBlock, ConversationMessage, MessageRole};
use serde_json::{json, Value};

pub(crate) const FORMAT: &str = "stream-json";

/// Whether the caller asked for `stream-json`.
pub(crate) fn requested() -> bool {
    crate::current_output_format_selection()
        .raw
        .is_some_and(|raw| raw.trim().eq_ignore_ascii_case(FORMAT))
}

pub(crate) fn emit(event: &Value) {
    let mut stdout = std::io::stdout().lock();
    // A reader that went away does not end the turn.
    let _ = writeln!(stdout, "{event}").and_then(|()| stdout.flush());
}

/// One message as an event; `None` for what has nothing to show.
fn message_event(message: &ConversationMessage, session: &str) -> Option<Value> {
    let content: Vec<Value> = message
        .blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } if message.role == MessageRole::Assistant => {
                Some(json!({ "type": "text", "text": text }))
            }
            ContentBlock::ToolUse { id, name, input } => Some(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": serde_json::from_str(input).unwrap_or_else(|_| json!(input)),
            })),
            ContentBlock::ToolResult {
                tool_use_id,
                output,
                is_error,
                ..
            } => Some(json!({
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "content": output,
                "is_error": is_error,
            })),
            _ => None,
        })
        .collect();
    if content.is_empty() {
        return None;
    }
    let role = if message.role == MessageRole::Assistant {
        "assistant"
    } else {
        "user"
    };
    Some(json!({
        "type": role,
        "message": { "role": role, "content": content },
        "session_id": session,
    }))
}

/// Emits the messages of a run that were not emitted yet.
pub(crate) struct Messages {
    session: String,
    emitted: usize,
}

impl Messages {
    pub(crate) fn new(session: &str) -> Self {
        Self {
            session: session.to_string(),
            emitted: 0,
        }
    }

    /// `messages` is everything the run added so far.
    pub(crate) fn update(&mut self, messages: &[ConversationMessage]) {
        for message in messages.iter().skip(self.emitted) {
            if let Some(event) = message_event(message, &self.session) {
                emit(&event);
            }
        }
        self.emitted = self.emitted.max(messages.len());
    }
}

#[cfg(test)]
mod tests {
    use super::message_event;
    use runtime::{ContentBlock, ConversationMessage};

    #[test]
    fn messages_have_claude_codes_shapes() {
        let assistant = ConversationMessage::assistant(vec![
            ContentBlock::Text {
                text: "Looking.".to_string(),
            },
            ContentBlock::ToolUse {
                id: "c1".to_string(),
                name: "read_file".to_string(),
                input: r#"{"path":"a"}"#.to_string(),
            },
        ]);
        let event = message_event(&assistant, "s1").expect("event");
        assert_eq!(event["type"], "assistant");
        assert_eq!(event["session_id"], "s1");
        assert_eq!(event["message"]["content"][0]["text"], "Looking.");
        assert_eq!(event["message"]["content"][1]["input"]["path"], "a");

        let result = ConversationMessage::tool_result("c1", "read_file", "text", false);
        let event = message_event(&result, "s1").expect("event");
        assert_eq!(event["type"], "user");
        assert_eq!(event["message"]["content"][0]["tool_use_id"], "c1");
        // The prompt itself is not repeated.
        assert!(message_event(&ConversationMessage::user_text("hi"), "s1").is_none());
    }
}
