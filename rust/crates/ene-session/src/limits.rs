//! What a one-shot prompt (`ene -p`) is held to: `--max-turns`,
//! `--max-budget-usd` and `--json-schema`.
//!
//! The first two are checked before each model request ([`turn_gate`],
//! [`budget_gate`]); a request already running is not cut off, so a run can
//! end a little over its budget. They hold for the whole process, through
//! compactions, `Stop` hook rounds and the turns background work starts.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use ene_engine::provider::RequestGate;
use runtime::{format_usd, TokenUsage};
use serde_json::Value;

use crate::cost::Price;

/// The limits as given on the command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptLimits {
    /// Model replies the conversation may take; sub-agents have their own.
    pub max_turns: Option<usize>,
    /// Millionths of a dollar all of ene's model calls may cost.
    pub max_budget_micros: Option<u64>,
    /// The answer must be JSON that matches this schema.
    pub json_schema: Option<Value>,
}

impl PromptLimits {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// `--max-turns`: a whole number from 1.
pub fn parse_max_turns(value: &str) -> Result<usize, String> {
    value
        .trim()
        .parse()
        .ok()
        .filter(|turns| *turns > 0)
        .ok_or_else(|| {
            format!(
                "invalid_flag_value: --max-turns expects a whole number from 1, got '{value}'.\nUsage: ene -p <text> --max-turns 20"
            )
        })
}

/// `--max-budget-usd`: dollars, as millionths.
pub fn parse_max_budget(value: &str) -> Result<u64, String> {
    value
        .trim()
        .trim_start_matches('$')
        .parse::<f64>()
        .ok()
        .map(|dollars| dollars * 1_000_000.0)
        .filter(|micros| (1.0..1e15).contains(micros))
        // In range, checked above.
        .map(|micros| micros.round() as u64)
        .ok_or_else(|| {
            format!(
                "invalid_flag_value: --max-budget-usd expects an amount above 0, got '{value}'.\nUsage: ene -p <text> --max-budget-usd 0.50"
            )
        })
}

/// `--json-schema`: a JSON Schema, written out or the path of a file.
pub fn parse_json_schema(value: &str) -> Result<Value, String> {
    const USAGE: &str =
        "Usage: ene -p <text> --json-schema '{\"type\":\"object\", ...}'  or  --json-schema schema.json";
    let text = if value.trim_start().starts_with('{') {
        value.to_string()
    } else {
        std::fs::read_to_string(value).map_err(|error| {
            format!("invalid_flag_value: --json-schema cannot read '{value}': {error}.\n{USAGE}")
        })?
    };
    let schema: Value = serde_json::from_str(&text).map_err(|error| {
        format!("invalid_flag_value: --json-schema is not JSON: {error}.\n{USAGE}")
    })?;
    jsonschema::validator_for(&schema).map_err(|error| {
        format!("invalid_flag_value: --json-schema is not a valid schema: {error}.\n{USAGE}")
    })?;
    Ok(schema)
}

/// Which limit ended the run.
#[derive(Debug, Clone, PartialEq)]
pub enum Reached {
    Turns(usize),
    Budget {
        max: f64,
        spent: f64,
    },
    /// A model without a known price was used, so the budget cannot be kept.
    NoPrice(String),
}

impl Reached {
    /// `subtype` of the result, as Claude Code names it.
    pub const fn subtype(&self) -> &'static str {
        match self {
            Self::Turns(_) => "error_max_turns",
            Self::Budget { .. } | Self::NoPrice(_) => "error_max_budget_usd",
        }
    }
}

impl std::fmt::Display for Reached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Turns(max) => write!(
                f,
                "max_turns_reached: stopped after {max} model replies (--max-turns) before the task was done"
            ),
            Self::Budget { max, spent } => write!(
                f,
                "max_budget_reached: stopped after spending {} of {} (--max-budget-usd) before the task was done",
                format_usd(*spent),
                format_usd(*max)
            ),
            Self::NoPrice(model) => write!(
                f,
                "max_budget_reached: stopped because no price is known for {model}, so --max-budget-usd cannot be kept"
            ),
        }
    }
}

struct Limits {
    max_turns: Option<usize>,
    turns: AtomicUsize,
    /// Dollars.
    max_budget: Option<f64>,
    spending: Mutex<Spending>,
    reached: OnceLock<Reached>,
}

#[derive(Default)]
struct Spending {
    dollars: f64,
    unpriced: Option<String>,
}

impl Limits {
    fn new(limits: &PromptLimits) -> Self {
        Self {
            max_turns: limits.max_turns,
            turns: AtomicUsize::new(0),
            max_budget: limits
                .max_budget_micros
                .map(|micros| micros as f64 / 1_000_000.0),
            spending: Mutex::default(),
            reached: OnceLock::new(),
        }
    }

    fn spending(&self) -> std::sync::MutexGuard<'_, Spending> {
        self.spending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spend(&self, model: &str, dollars: Option<f64>) {
        let mut spending = self.spending();
        match dollars {
            Some(dollars) => spending.dollars += dollars,
            None => spending.unpriced = Some(model.to_string()),
        }
    }

    /// Whether the budget lets another request go out.
    fn within_budget(&self) -> bool {
        let Some(max) = self.max_budget else {
            return true;
        };
        let spending = self.spending();
        let reached = if let Some(model) = &spending.unpriced {
            Reached::NoPrice(model.clone())
        } else if spending.dollars >= max {
            Reached::Budget {
                max,
                spent: spending.dollars,
            }
        } else {
            return true;
        };
        let _ = self.reached.set(reached);
        false
    }

    /// Whether the conversation may make another request, which is counted.
    fn next_turn(&self) -> bool {
        if self.reached.get().is_some() || !self.within_budget() {
            return false;
        }
        let Some(max) = self.max_turns else {
            return true;
        };
        if self.turns.fetch_add(1, Ordering::Relaxed) < max {
            return true;
        }
        let _ = self.reached.set(Reached::Turns(max));
        false
    }
}

static ACTIVE: OnceLock<Arc<Limits>> = OnceLock::new();

/// Holds this process to `limits`. An error when `model` has no known price
/// to keep a budget with.
pub fn start(limits: &PromptLimits, model: &str) -> Result<(), String> {
    if limits.max_budget_micros.is_some()
        && Price::of(model)
            .list_dollars(TokenUsage::default())
            .is_none()
    {
        return Err(format!(
            "budget_unavailable: no price is known for {model}, so --max-budget-usd cannot be kept.\nUse --max-turns instead, or another model."
        ));
    }
    if limits.max_turns.is_some() || limits.max_budget_micros.is_some() {
        let _ = ACTIVE.set(Arc::new(Limits::new(limits)));
    }
    Ok(())
}

/// Counts a finished model call against the budget.
pub(crate) fn note_usage(model: &str, usage: TokenUsage) {
    if let Some(limits) = ACTIVE.get().filter(|limits| limits.max_budget.is_some()) {
        limits.spend(model, Price::of(model).list_dollars(usage));
    }
}

/// The gate of the conversation's own turns.
pub fn turn_gate() -> Option<RequestGate> {
    let limits = Arc::clone(ACTIVE.get()?);
    Some(Arc::new(move || limits.next_turn()))
}

/// The gate of everything else that asks a model: sub-agents.
pub fn budget_gate() -> Option<RequestGate> {
    let limits = Arc::clone(ACTIVE.get()?);
    Some(Arc::new(move || limits.within_budget()))
}

/// The share of `--max-budget-usd` that is left; `None` without one.
pub(crate) fn budget_left() -> Option<f64> {
    let limits = ACTIVE.get()?;
    let max = limits.max_budget?;
    Some((1.0 - limits.spending().dollars / max).max(0.0))
}

/// The limit that ended the run, if one did.
pub fn reached() -> Option<Reached> {
    ACTIVE.get()?.reached.get().cloned()
}

/// Dollars spent so far, when there is a budget.
pub fn spent() -> Option<f64> {
    let limits = ACTIVE.get()?;
    limits.max_budget?;
    Some(limits.spending().dollars)
}

/// `prompt` with the request to answer in JSON that matches `schema`.
pub fn ask_for_json(prompt: &str, schema: &Value) -> String {
    format!(
        "{prompt}\n\nWhen you are done, your final message must be only one JSON value that matches this JSON schema: no other text, no code fence, and written as your message, not through a tool.\n{schema}"
    )
}

/// Sent after an answer that `problem` is wrong with.
pub fn ask_again(problem: &str) -> String {
    format!(
        "Your final message was not accepted: {problem}\nReply with only the corrected JSON value."
    )
}

/// The JSON value in `answer` if it matches `schema`, else what is wrong. A
/// code fence or a sentence around the value is let through.
pub fn check_json(answer: &str, schema: &Value) -> Result<Value, String> {
    let validator = jsonschema::validator_for(schema).map_err(|error| error.to_string())?;
    let mut problem = None;
    for value in json_values(answer) {
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .take(5)
            .map(|error| {
                let at = error.instance_path().to_string();
                let at = if at.is_empty() { "the value" } else { &at };
                format!("{at}: {error}")
            })
            .collect();
        if errors.is_empty() {
            return Ok(value);
        }
        problem.get_or_insert(errors.join("; "));
    }
    Err(problem.unwrap_or_else(|| "it is not JSON.".to_string()))
}

/// The whole of `answer` as JSON, or else the objects and arrays in it.
fn json_values(answer: &str) -> Vec<Value> {
    if let Ok(value) = serde_json::from_str(answer.trim()) {
        return vec![value];
    }
    let mut values = Vec::new();
    let mut rest = answer;
    while let Some(start) = rest.find(['{', '[']) {
        rest = &rest[start..];
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        let read = match stream.next() {
            Some(Ok(value)) => {
                values.push(value);
                stream.byte_offset()
            }
            _ => 1,
        };
        rest = &rest[read..];
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn limits(max_turns: Option<usize>, micros: Option<u64>) -> Limits {
        Limits::new(&PromptLimits {
            max_turns,
            max_budget_micros: micros,
            json_schema: None,
        })
    }

    #[test]
    fn turns_are_counted_and_then_refused() {
        let limits = limits(Some(2), None);
        assert!(limits.next_turn() && limits.next_turn());
        // Done in exactly the allowed replies is not over the limit.
        assert_eq!(limits.reached.get(), None);
        assert!(!limits.next_turn());
        assert_eq!(limits.reached.get(), Some(&Reached::Turns(2)));
    }

    #[test]
    fn a_spent_budget_stops_the_conversation_and_its_agents() {
        let limits = limits(None, Some(500_000));
        limits.spend("m", Some(0.3));
        assert!(limits.next_turn() && limits.within_budget());
        limits.spend("m", Some(0.3));
        assert!(!limits.within_budget() && !limits.next_turn());
        assert_eq!(
            limits.reached.get().map(Reached::subtype),
            Some("error_max_budget_usd")
        );
    }

    #[test]
    fn a_model_without_a_price_cannot_spend_unseen() {
        let limits = limits(None, Some(500_000));
        limits.spend("nobody/m", None);
        assert!(!limits.next_turn());
        assert_eq!(
            limits.reached.get(),
            Some(&Reached::NoPrice("nobody/m".to_string()))
        );
        let budget = PromptLimits {
            max_budget_micros: Some(1),
            ..PromptLimits::default()
        };
        let error = start(&budget, "nobody/has-this-model").unwrap_err();
        assert!(error.starts_with("budget_unavailable:"), "{error}");
    }

    #[test]
    fn flag_values_are_checked() {
        assert_eq!(parse_max_turns("3"), Ok(3));
        assert_eq!(parse_max_budget("0.5"), Ok(500_000));
        assert_eq!(parse_max_budget("$2"), Ok(2_000_000));
        for bad in ["0", "-1", "x", ""] {
            assert!(parse_max_turns(bad).is_err(), "{bad}");
            assert!(parse_max_budget(bad).is_err(), "{bad}");
        }
        for bad in ["NaN", "inf"] {
            assert!(parse_max_budget(bad).is_err(), "{bad}");
        }
        assert!(parse_json_schema(r#"{"type":"object"}"#).is_ok());
        for bad in ["{", r#"{"type":"nonsense"}"#, "/no/such/file.json"] {
            let error = parse_json_schema(bad).unwrap_err();
            assert!(error.starts_with("invalid_flag_value:"), "{error}");
        }
    }

    #[test]
    fn an_answer_is_found_and_checked() {
        let schema = json!({
            "type": "object",
            "required": ["n"],
            "properties": {"n": {"type": "integer"}},
        });
        for answer in [
            r#"{"n": 1}"#,
            "```json\n{\"n\": 1}\n```",
            "Fixed [two] {files}: {\"n\": 1}",
        ] {
            assert_eq!(check_json(answer, &schema), Ok(json!({"n": 1})), "{answer}");
        }
        assert_eq!(
            check_json("done", &schema),
            Err("it is not JSON.".to_string())
        );
        let problem = check_json(r#"{"n": "one"}"#, &schema).unwrap_err();
        assert!(problem.starts_with("/n: "), "{problem}");
        assert!(check_json("[]", &schema).is_err());
    }
}
