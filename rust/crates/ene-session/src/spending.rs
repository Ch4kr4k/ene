//! Asks the user before an `OpenCode` model is paid from their balance.
//!
//! `api` refuses such requests until they are approved (see
//! `opencode_billing.rs` there). The question comes before the message is
//! sent to the model, so no answer of a model can lead to a yes. Runs nobody
//! watches are not asked: the request then fails and says how to allow it.

use api::opencode::{Approval, SpendRequest, BALANCE_SETTING};
use serde_json::{json, Value};

use crate::front;

const MESSAGE: &str = "Yes, for this message";
const SESSION: &str = "Yes, until ene exits";
const ALWAYS: &str = "Always for this model";
const NO: &str = "No";

/// A new message starts: approvals for the one before it are over. One that
/// ene sends itself so that the work `goes_on` belongs to the same task, so
/// its helpers keep their limits.
pub fn begin_message(goes_on: bool) {
    if !goes_on {
        runtime::execution::begin_task();
    }
    api::opencode::end_message();
}

/// Asks when `model` would be paid from the `OpenCode` balance and that is
/// not approved yet.
pub(crate) fn ask_if_needed(model: &str) {
    if !matches!(model.split_once('/'), Some(("opencode" | "opencode-go", _)))
        || runtime::is_autonomous()
        || !front().someone_is_here()
    {
        return;
    }
    if let Some(request) = needed(model) {
        ask(request);
    }
}

/// Whether `model` would be paid from the balance without an approval. A
/// fallback model is then passed over: nobody may be there to ask.
pub(crate) fn lacks_approval(model: &str) -> bool {
    matches!(model.split_once('/'), Some(("opencode" | "opencode-go", _)))
        && needed(model).is_some()
}

/// On a thread of its own, as the caller may be inside a runtime.
fn needed(model: &str) -> Option<SpendRequest> {
    let model = model.to_string();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?
            .block_on(api::opencode::needs_approval(&model))
    })
    .join()
    .ok()
    .flatten()
}

fn ask(request: SpendRequest) {
    let model = request.model().to_string();
    let price = api::model_price(&format!("opencode/{model}")).map_or_else(
        || "at a price ene does not know".to_string(),
        |price| {
            format!(
                "at ${}/${} per million tokens in/out",
                price.input_cost_per_million, price.output_cost_per_million
            )
        },
    );
    let question = format!(
        "opencode/{model} is not in your Go plan. Pay for it from the OpenCode balance of {}, {price}?",
        request.workspace()
    );
    let answer = front().ask_user(&json!({
        "header": "Balance",
        "question": question,
        "options": [
            {"label": MESSAGE, "description": "Includes the agents it starts on this model"},
            {"label": SESSION, "description": "In this workspace"},
            {"label": ALWAYS, "description": format!("Saved as {BALANCE_SETTING} in ~/.ene/settings.json")},
            {"label": NO, "description": "Nothing is sent"},
        ],
    }));
    match answer.as_deref().ok().and_then(chosen).as_deref() {
        Some(MESSAGE) => request.grant(Approval::Message),
        Some(SESSION) => request.grant(Approval::Session),
        Some(ALWAYS) => {
            if let Err(error) = allow_always(&model) {
                front().log(&format!(
                    "could not save the approval, it counts until ene exits: {error}"
                ));
            }
            request.grant(Approval::Session);
        }
        _ => {}
    }
}

/// The option picked. Anything else, typed text included, is a no.
fn chosen(answer: &str) -> Option<String> {
    let answer: Value = serde_json::from_str(answer).ok()?;
    (answer["status"] == "answered" && answer["custom"] != true)
        .then(|| answer["answer"].as_str().map(str::to_string))
        .flatten()
}

fn allow_always(model: &str) -> Result<(), runtime::ConfigError> {
    let policy = with_model(runtime::read_user_setting_value(BALANCE_SETTING), model);
    runtime::save_user_setting_value(BALANCE_SETTING, policy)
}

/// `policy` with `model` added, the rest of it kept.
fn with_model(policy: Option<Value>, model: &str) -> Value {
    let mut policy = policy.filter(Value::is_object).unwrap_or_else(|| json!({}));
    let mut models = policy["models"].as_array().cloned().unwrap_or_default();
    if !models.iter().any(|known| known == model) {
        models.push(json!(model));
    }
    policy["models"] = json!(models);
    policy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_picked_option_is_an_answer() {
        let answer = |text: Value| chosen(&text.to_string());
        let picked = json!({"status": "answered", "answer": MESSAGE});
        assert_eq!(answer(picked).as_deref(), Some(MESSAGE));
        let typed = json!({"status": "answered", "answer": MESSAGE, "custom": true});
        assert_eq!(answer(typed), None);
        assert_eq!(answer(json!({"status": "cancelled", "answer": null})), None);
        assert_eq!(answer(json!({"status": "unavailable"})), None);
        assert_eq!(chosen("yes"), None);
    }

    #[test]
    fn always_adds_the_model_and_keeps_the_rest() {
        assert_eq!(with_model(None, "a"), json!({"models": ["a"]}));
        let before = json!({"models": ["a"], "workspace": "Lab"});
        let after = with_model(Some(before.clone()), "b");
        assert_eq!(after, json!({"models": ["a", "b"], "workspace": "Lab"}));
        assert_eq!(with_model(Some(before.clone()), "a"), before);
    }
}
