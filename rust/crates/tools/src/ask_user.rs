//! AskUserQuestion on the terminal.

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "AskUserQuestion",
        description: "Ask the user a question and wait for their answer. Use it when a decision is genuinely the user's (a choice between valid approaches, a preference, missing information) instead of guessing; don't use it for things you can find out yourself. Give 2-4 short options, put the one you recommend first and set `recommended: true` on it, and add a one-line `description` with the trade-off. The user can always type their own answer instead, so don't add an \"Other\" option. Set `multi_select: true` when several options can be chosen together (shown as checkboxes). Omit `options` to ask for free text.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "description": "The complete question, ending with a question mark."
                },
                "header": {
                    "type": "string",
                    "description": "Very short topic label shown before the question, e.g. \"Database\"."
                },
                "options": {
                    "type": "array",
                    "items": {
                        "anyOf": [
                            { "type": "string" },
                            {
                                "type": "object",
                                "properties": {
                                    "label": { "type": "string" },
                                    "description": { "type": "string" },
                                    "recommended": { "type": "boolean" }
                                },
                                "required": ["label"]
                            }
                        ]
                    }
                },
                "multi_select": {
                    "type": "boolean",
                    "description": "Let the user choose several options (checkboxes)."
                }
            },
            "required": ["question"],
            "additionalProperties": false
        }),
        required_permission: PermissionMode::ReadOnly,
    }]
}

pub(crate) fn execute(name: &str, input: &Value) -> Option<Result<String, String>> {
    Some(match name {
        "AskUserQuestion" => {
            from_value::<AskUserQuestionInput>(input).and_then(run_ask_user_question)
        }
        _ => return None,
    })
}

/// Hands the keyboard over until the returned guard is dropped.
pub type KeyboardPause = fn() -> Box<dyn std::any::Any>;

pub(crate) static KEYBOARD_PAUSE: std::sync::OnceLock<KeyboardPause> = std::sync::OnceLock::new();

#[derive(Debug, Deserialize)]
pub(crate) struct AskUserQuestionInput {
    pub(crate) question: String,
    /// Plain labels or `{label, description, recommended}` objects.
    #[serde(default)]
    pub(crate) options: Option<Vec<Value>>,
    #[serde(default, alias = "multiSelect")]
    #[allow(dead_code)]
    pub(crate) multi_select: bool,
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) header: Option<String>,
}

/// Installs what stops the program's own key watcher while a tool reads the
/// keyboard. The first call counts.
pub fn set_keyboard_pause(pause: KeyboardPause) {
    let _ = KEYBOARD_PAUSE.set(pause);
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_ask_user_question(input: AskUserQuestionInput) -> Result<String, String> {
    use std::io::{self, BufRead, Write};

    // Without a terminal nobody can answer; don't block on stdin.
    if !io::IsTerminal::is_terminal(&io::stdin()) {
        return to_pretty_json(json!({
            "question": input.question,
            "answer": null,
            "status": "unavailable",
            "note": "No interactive user is attached. Choose the option you would recommend, say so, and continue."
        }));
    }
    // The Esc watcher must not swallow the user's answer.
    let _keys_paused = KEYBOARD_PAUSE.get().map(|pause| pause());
    let options = input.options.as_ref().map(|options| {
        options
            .iter()
            .map(|option| match option {
                Value::String(label) => label.clone(),
                other => other
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
            .collect::<Vec<_>>()
    });

    // Display the question to the user via stdout
    let stdout = io::stdout();
    let stdin = io::stdin();
    let mut out = stdout.lock();

    writeln!(out, "\n[Question] {}", input.question).map_err(|e| e.to_string())?;

    if let Some(ref options) = options {
        for (i, option) in options.iter().enumerate() {
            writeln!(out, "  {}. {}", i + 1, option).map_err(|e| e.to_string())?;
        }
        write!(out, "Enter choice (1-{}): ", options.len()).map_err(|e| e.to_string())?;
    } else {
        write!(out, "Your answer: ").map_err(|e| e.to_string())?;
    }
    out.flush().map_err(|e| e.to_string())?;

    // Read user response from stdin
    let mut response = String::new();
    stdin
        .lock()
        .read_line(&mut response)
        .map_err(|e| e.to_string())?;
    let response = response.trim().to_string();

    // If options were provided, resolve the numeric choice
    let answer = if let Some(ref options) = options {
        if let Ok(idx) = response.parse::<usize>() {
            if idx >= 1 && idx <= options.len() {
                options[idx - 1].clone()
            } else {
                response.clone()
            }
        } else {
            response.clone()
        }
    } else {
        response.clone()
    };

    to_pretty_json(json!({
        "question": input.question,
        "answer": answer,
        "status": "answered"
    }))
}
