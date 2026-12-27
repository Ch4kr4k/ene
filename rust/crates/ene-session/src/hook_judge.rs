//! Asks a model for `"type": "prompt"` hooks (`runtime` runs the hooks but
//! has no model client).

use api::{InputContentBlock, InputMessage, MessageRequest};
use runtime::HookQuestion;

use crate::model_routing::side_task_text;
use crate::provider_client::turn_client;

/// Enough for a sentence, also after some thinking.
const ANSWER_TOKENS: u32 = 4_096;

/// Lets prompt hooks ask a model: the one the hook names, else the
/// `auxiliaryModel`, else the session's.
pub(crate) fn enable() {
    runtime::set_hook_asker(answer);
}

fn answer(question: &HookQuestion) -> Result<String, String> {
    let request = MessageRequest {
        max_tokens: ANSWER_TOKENS,
        messages: vec![InputMessage {
            role: "user".to_string(),
            content: vec![InputContentBlock::Text {
                text: question.text.clone(),
            }],
        }],
        stream: false,
        ..Default::default()
    };
    let named = question.model.as_deref();
    let model = named
        .or(question.session_model.as_deref())
        .ok_or("no model to ask")?;
    let model = api::resolve_model_alias(model);
    // Not the session's id: its prompt cache is the turns' own.
    let client = turn_client(&model, "hooks").map_err(|error| error.to_string())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    if named.is_some() {
        return crate::model_routing::ask(&runtime, &with_model(request, &model), &client);
    }
    side_task_text(&runtime, request, Some((&model, &client)))
}

fn with_model(mut request: MessageRequest, model: &str) -> MessageRequest {
    request.model = model.to_string();
    request.max_tokens = request.max_tokens.min(crate::max_tokens_for_model(model));
    request
}
