//! Questions MCP servers ask in the middle of a tool call (elicitation):
//! who asks and why, then one prompt per value, or a page to open.

use std::io::{self, IsTerminal};
use std::sync::{Mutex, PoisonError};

use runtime::mcp_elicitation::{Question, QuestionKind, Reply};
use serde_json::{json, Map, Value};

use crate::ask::{self, Pick};

/// Shows a server's question; one at a time.
pub(crate) fn answer(question: &Question) -> Reply {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    // Outside a turn the line editor has the keyboard.
    if runtime::is_autonomous()
        || !crate::turn_keys::watching()
        || !io::stdin().is_terminal()
        || !crate::turn_keys::stdout_is_terminal()
    {
        return Reply::Cancel;
    }
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    ask_question(question).unwrap_or(Reply::Cancel)
}

fn ask_question(question: &Question) -> io::Result<Reply> {
    let from = format!(
        "MCP server \"{}\" asks: {}",
        plain(&question.server),
        plain(&question.message)
    );
    match &question.kind {
        QuestionKind::Url(url) => {
            let title = format!("{from}\n{}", plain(url));
            Ok(match choose(&title, &["Open the page", "Decline"])? {
                Some(0) => match crate::open_target::open_in_browser(url) {
                    Ok(()) => Reply::Accept(json!({})),
                    Err(error) => {
                        eprintln!("error: {error}");
                        Reply::Cancel
                    }
                },
                Some(_) => Reply::Decline,
                None => Reply::Cancel,
            })
        }
        QuestionKind::Form(schema) => {
            let fields = fields(schema);
            let yes = if fields.is_empty() {
                "Accept"
            } else {
                "Answer"
            };
            match choose(&from, &[yes, "Decline"])? {
                Some(0) => {}
                Some(_) => return Ok(Reply::Decline),
                None => return Ok(Reply::Cancel),
            }
            let mut content = Map::new();
            for field in fields {
                match ask_field(&field)? {
                    Asked::Value(value) => {
                        content.insert(field.name, value);
                    }
                    Asked::Skipped => {}
                    Asked::Cancelled => return Ok(Reply::Cancel),
                }
            }
            Ok(Reply::Accept(Value::Object(content)))
        }
    }
}

/// Text from a server without what could move the cursor or restyle the
/// screen to pass for ene's own words.
fn plain(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

fn choose(title: &str, labels: &[&str]) -> io::Result<Option<usize>> {
    let options: Vec<_> = labels
        .iter()
        .map(|label| ((*label).to_string(), None))
        .collect();
    Ok(match ask::pick(title, &options, 0, false)? {
        Pick::Index(index) => Some(index),
        Pick::Typed(_) | Pick::Cancelled => None,
    })
}

#[derive(Debug, Clone, PartialEq)]
struct Field {
    name: String,
    title: String,
    description: Option<String>,
    required: bool,
    default: Option<Value>,
    kind: FieldKind,
}

#[derive(Debug, Clone, PartialEq)]
enum FieldKind {
    Text,
    Number {
        whole: bool,
    },
    YesNo,
    /// The values and what they are shown as.
    One(Vec<(String, String)>),
    Several(Vec<(String, String)>),
}

/// The schema's fields, the required ones first.
fn fields(schema: &Value) -> Vec<Field> {
    let required = |name: &str| {
        schema["required"]
            .as_array()
            .is_some_and(|names| names.iter().any(|known| known == name))
    };
    let mut fields: Vec<Field> = schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, field)| {
            let kind = match field["type"].as_str() {
                Some("boolean") => FieldKind::YesNo,
                Some("integer") => FieldKind::Number { whole: true },
                Some("number") => FieldKind::Number { whole: false },
                Some("array") => FieldKind::Several(choices(&field["items"])),
                _ => match choices(field) {
                    choices if choices.is_empty() => FieldKind::Text,
                    choices => FieldKind::One(choices),
                },
            };
            Field {
                name: name.clone(),
                title: plain(field["title"].as_str().unwrap_or(name)),
                description: field["description"].as_str().map(plain),
                required: required(name),
                default: field.get("default").cloned(),
                kind,
            }
        })
        .collect();
    fields.sort_by_key(|field| !field.required);
    fields
}

/// `enum` (with `enumNames`), or `oneOf`/`anyOf` with a title for each.
fn choices(field: &Value) -> Vec<(String, String)> {
    if let Some(values) = field["enum"].as_array() {
        return values
            .iter()
            .enumerate()
            .filter_map(|(index, value)| {
                let value = value.as_str()?;
                let name = field["enumNames"][index].as_str().unwrap_or(value);
                Some((value.to_string(), plain(name)))
            })
            .collect();
    }
    ["oneOf", "anyOf"]
        .iter()
        .find_map(|key| field[*key].as_array())
        .into_iter()
        .flatten()
        .filter_map(|choice| {
            let value = choice["const"].as_str()?;
            let name = choice["title"].as_str().unwrap_or(value);
            Some((value.to_string(), plain(name)))
        })
        .collect()
}

enum Asked {
    Value(Value),
    Skipped,
    Cancelled,
}

fn ask_field(field: &Field) -> io::Result<Asked> {
    let mut title = field.title.clone();
    if let Some(description) = &field.description {
        title.push_str(&format!(" ({description})"));
    }
    match &field.kind {
        FieldKind::YesNo => ask_one(
            field,
            &title,
            &[
                (json!(true), "Yes".to_string()),
                (json!(false), "No".to_string()),
            ],
        ),
        FieldKind::One(choices) => {
            let choices: Vec<_> = choices
                .iter()
                .map(|(value, name)| (json!(value), name.clone()))
                .collect();
            ask_one(field, &title, &choices)
        }
        FieldKind::Several(choices) => {
            let labels: Vec<_> = choices.iter().map(|(_, name)| name.clone()).collect();
            Ok(match ask::pick_several(&title, &labels)? {
                None => Asked::Cancelled,
                Some(picked) => Asked::Value(
                    picked
                        .into_iter()
                        .filter_map(|index| choices.get(index))
                        .map(|(value, _)| json!(value))
                        .collect(),
                ),
            })
        }
        FieldKind::Text | FieldKind::Number { .. } => loop {
            let hint = match (&field.default, field.required) {
                (Some(Value::String(default)), _) => format!(" [{}]", plain(default)),
                (Some(default), _) => format!(" [{default}]"),
                (None, false) => " [optional]".to_string(),
                (None, true) => String::new(),
            };
            let Some(text) = ask::ask_text(&format!("{title}{hint}:"), false)? else {
                return Ok(Asked::Cancelled);
            };
            match typed_value(field, text.trim()) {
                Ok(Some(value)) => return Ok(Asked::Value(value)),
                Ok(None) => return Ok(Asked::Skipped),
                Err(problem) => println!("  {problem}"),
            }
        },
    }
}

fn ask_one(field: &Field, title: &str, choices: &[(Value, String)]) -> io::Result<Asked> {
    let mut options: Vec<_> = choices
        .iter()
        .map(|(_, name)| (name.clone(), None))
        .collect();
    if !field.required {
        options.push(("Skip".to_string(), None));
    }
    let start = choices
        .iter()
        .position(|(value, _)| Some(value) == field.default.as_ref())
        .unwrap_or(0);
    Ok(match ask::pick(title, &options, start, false)? {
        Pick::Index(index) => choices
            .get(index)
            .map_or(Asked::Skipped, |(value, _)| Asked::Value(value.clone())),
        Pick::Typed(_) | Pick::Cancelled => Asked::Cancelled,
    })
}

/// What was typed for a text or number field: `None` when it was left
/// empty and need not be given.
fn typed_value(field: &Field, text: &str) -> Result<Option<Value>, String> {
    if text.is_empty() {
        return match &field.default {
            Some(default) => Ok(Some(default.clone())),
            None if field.required => Err(format!("{} is needed.", field.title)),
            None => Ok(None),
        };
    }
    match field.kind {
        FieldKind::Number { whole: true } => text
            .parse::<i64>()
            .map(|number| Some(json!(number)))
            .map_err(|_| "Type a whole number.".to_string()),
        FieldKind::Number { whole: false } => text
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
            .map(|number| Some(json!(number)))
            .ok_or_else(|| "Type a number.".to_string()),
        _ => Ok(Some(json!(text))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schema_becomes_fields_with_the_required_ones_first() {
        let fields = fields(&json!({
            "type": "object",
            "properties": {
                "age": {"type": "integer"},
                "color": {"type": "string", "enum": ["r", "g"], "enumNames": ["Red", "Green"]},
                "name": {"type": "string", "title": "Your \u{1b}[2Jname"},
                "tags": {"type": "array", "items": {"anyOf": [{"const": "a", "title": "A!"}]}},
                "sure": {"type": "boolean", "default": true}
            },
            "required": ["name"]
        }));
        assert_eq!(fields[0].name, "name");
        assert_eq!(fields[0].title, "Your  [2Jname", "no control characters");
        let kind = |name: &str| {
            let field = fields.iter().find(|field| field.name == name);
            field.expect("field").kind.clone()
        };
        let pair = |value: &str, name: &str| (value.to_string(), name.to_string());
        assert_eq!(kind("age"), FieldKind::Number { whole: true });
        assert_eq!(
            kind("color"),
            FieldKind::One(vec![pair("r", "Red"), pair("g", "Green")])
        );
        assert_eq!(kind("tags"), FieldKind::Several(vec![pair("a", "A!")]));
        assert_eq!(kind("sure"), FieldKind::YesNo);
    }

    #[test]
    fn typed_text_is_checked_against_the_field() {
        let field = |schema: Value| fields(&json!({"properties": {"x": schema}})).remove(0);
        let whole = field(json!({"type": "integer"}));
        assert_eq!(typed_value(&whole, "12"), Ok(Some(json!(12))));
        assert!(typed_value(&whole, "1.5").is_err());
        assert_eq!(typed_value(&whole, ""), Ok(None));
        let text = field(json!({"type": "string", "default": "me"}));
        assert_eq!(typed_value(&text, ""), Ok(Some(json!("me"))));
    }
}
