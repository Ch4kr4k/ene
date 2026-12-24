//! What the engine's provider asks the CLI when a request fails in a way a
//! changed request gets around (see `ene_engine::EneModelProvider`):
//!
//! - a 402 naming the reply size the account can afford: the request goes
//!   again with that budget, and later turns keep it;
//! - a model that takes no images (or refused one): each image becomes
//!   text, what the `visionModel` setting's model says it shows, or a note.

use std::sync::Arc;
use std::time::Duration;

use api::{ImageSource, InputContentBlock, InputMessage, MessageRequest, OutputContentBlock};

#[allow(clippy::wildcard_imports)]
use crate::*;

/// What `visionModel` said about each image (by a hash of its data), so an
/// image that stays in the conversation is described once, not per request.
static IMAGE_DESCRIPTIONS: Mutex<std::collections::BTreeMap<u64, String>> =
    Mutex::new(std::collections::BTreeMap::new());

/// The engine provider's hook for 402s; see [`note_affordable_reply_budget`].
pub fn affordable_budget() -> ene_engine::AffordableBudget {
    Arc::new(|model: &str, error: &str| {
        note_affordable_reply_budget(model, error).then(|| reply_budget(model))
    })
}

/// The engine provider's hooks for images; see the module docs.
pub fn image_text() -> ene_engine::ImageText {
    ene_engine::ImageText {
        accepts: Arc::new(sends_images),
        refused: Arc::new(|model: &str, error: &str| {
            // This hook only runs for image-bearing requests (the engine
            // guards it with has_images). A model that refuses the image
            // outright, or one that simply went silent on it twice in a row
            // (a text-only model with no clean "no image input" error — e.g. a
            // local GLM served behind an OpenAI-compatible endpoint that just
            // stalls), both mean "cannot see this image": mark it so later
            // turns send images as text, and let the caller retry now with the
            // image described/omitted instead of stalling again.
            let refused = is_image_refusal(error) || is_vision_stall(error);
            if refused {
                note_no_images(model);
            }
            // A bad image is left out, but the model may still get others.
            refused || is_bad_image(error)
        }),
        convert: Arc::new(images_as_text),
    }
}

/// Records the reply budget a 402 says the account can afford, so the
/// request can be sent again within it. A 64k budget on an OpenRouter key
/// with little credit failed outright, and the turn went to the fallback
/// model for ten minutes. `false` when `error` is not such a 402 or the
/// amount is too small to be worth a reply.
pub fn note_affordable_reply_budget(model: &str, error: &str) -> bool {
    const MIN_USEFUL: u32 = 2_048;
    let Some((_, rest)) = error.split_once("can only afford") else {
        return false;
    };
    let digits = rest
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    let Ok(affordable) = digits.parse::<u32>() else {
        return false;
    };
    // A little under, as the price of the prompt moves with every step.
    let affordable = affordable.saturating_mul(9) / 10;
    if affordable < MIN_USEFUL || affordable >= reply_budget(model) {
        return false;
    }
    AFFORDABLE_REPLY_BUDGETS
        .lock()
        .map(|mut budgets| {
            budgets.insert(model.to_string(), affordable);
        })
        .is_ok()
}

fn note_no_images(model: &str) {
    if let Ok(mut models) = NO_IMAGE_MODELS.lock() {
        models.insert(model.to_string());
    }
}

/// An error saying the model or server takes no images (OpenRouter's 404,
/// llama-server without a vision projector, OpenAI-style 400s).
pub fn is_image_refusal(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "support image input",
        "image input is not supported",
        "does not support image",
        "images are not supported",
        "image_url is not supported",
        "mmproj",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// An error saying one of the request's images cannot be used. It stays in
/// the conversation, so without this every later message would fail too.
pub fn is_bad_image(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "could not process image",
        "unable to process input image",
        "image or video data is invalid",
        "invalid image",
        "invalid_image",
        "failed to load image",
        "unsupported image",
        "image exceeds",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// A stall that ene gave up on — the model sent nothing for the whole
/// stall window twice in a row (see [`crate::watch`]). On an image request
/// that is the best signal we get that a model which advertises no "no image
/// input" error simply cannot read the image (a text-only local model behind
/// an OpenAI-compatible endpoint): treat it like a refusal so the image is
/// sent as text instead of stalling the turn again and again. Only the *fatal*
/// (second) stall counts, so a genuinely slow vision model still gets its
/// transient retry first.
pub fn is_vision_stall(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("sent nothing for") && lower.contains("twice in a row")
}

/// Replaces the images in `messages` with text for `model`, which takes
/// none: what `visionModel` says each shows, or a note that it was left
/// out. Blocking (it may ask the vision model).
pub fn images_as_text(model: &str, messages: &mut [InputMessage]) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok();
    for message in messages.iter_mut() {
        for block in &mut message.content {
            let InputContentBlock::Image { source } = block else {
                continue;
            };
            let description = runtime
                .as_ref()
                .and_then(|runtime| describe_image(runtime, source));
            *block = InputContentBlock::Text {
                text: image_note(model, description.as_deref()),
            };
        }
    }
}

fn image_note(model: &str, description: Option<&str>) -> String {
    match description {
        Some(description) => format!(
            "[An image was attached here; {model} could not take it, so this is a description \
             of it by another model:]\n{description}"
        ),
        None => format!(
            "[An image was attached here, but {model} could not take it, so it was left out. \
             Work from the text of the tool result; ene can describe images when \
             `visionModel` is set in settings to a model that reads them.]"
        ),
    }
}

/// What the `visionModel` setting's model says the image shows; `None`
/// when no vision model is set or it fails.
fn describe_image(runtime: &tokio::runtime::Runtime, source: &ImageSource) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.data.hash(&mut hasher);
    let key = hasher.finish();
    if let Some(known) = IMAGE_DESCRIPTIONS
        .lock()
        .ok()
        .and_then(|known| known.get(&key).cloned())
    {
        return Some(known);
    }
    let vision_model = runtime::read_user_setting("visionModel")
        .map(|model| resolve_model_alias_with_config(model.trim()))
        .filter(|model| !model.is_empty())?;
    runtime::model_server::ensure_for_model(&vision_model);
    let client = ApiProviderClient::from_model_with_anthropic_auth(&vision_model, None).ok()?;
    let request = MessageRequest {
        model: vision_model.clone(),
        max_tokens: max_tokens_for_model(&vision_model).min(2_000),
        messages: vec![InputMessage {
            role: "user".to_string(),
            content: vec![
                InputContentBlock::Text {
                    text: "Describe this image for an assistant that cannot see it: what it \
                           shows, any text in it word for word, and the layout (what is where). \
                           Be concrete and complete; no preamble."
                        .to_string(),
                },
                InputContentBlock::Image {
                    source: source.clone(),
                },
            ],
        }],
        stream: false,
        ..Default::default()
    };
    let response = runtime
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(120), client.send_message(&request)).await
        })
        .ok()?
        .ok()?;
    let text = response
        .content
        .into_iter()
        .filter_map(|block| match block {
            OutputContentBlock::Text { text } => Some(text),
            _ => None,
        })
        .collect::<String>()
        .trim()
        .to_string();
    if text.is_empty() {
        return None;
    }
    if let Ok(mut known) = IMAGE_DESCRIPTIONS.lock() {
        known.insert(key, text.clone());
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_bad_image_does_not_end_images_for_the_model() {
        let model = "openrouter/test-bad-image-model";
        let refused = image_text().refused;
        let error = "api returned 400 Bad Request: Upstream request failed: [400101] The image \
                     or video data is invalid. Please check the file, URL, or base64 encoding.";
        assert!(refused(model, error));
        assert!(sends_images(model));
        assert!(!refused(model, "400 Bad Request: invalid tool schema"));
    }

    #[test]
    fn a_402_naming_an_affordable_budget_lowers_it() {
        let model = "openrouter/test-affordable-model";
        let full = reply_budget(model);
        assert!(!note_affordable_reply_budget(model, "500 internal error"));
        let error = format!(
            "402: requires more credits, or fewer max_tokens. You requested up to {full} tokens, but can only afford {}",
            full / 2
        );
        assert!(note_affordable_reply_budget(model, &error));
        assert_eq!(reply_budget(model), (full / 2) * 9 / 10);
    }

    #[test]
    fn a_402_with_too_little_credit_is_not_retried() {
        assert!(!note_affordable_reply_budget(
            "openrouter/test-poor-model",
            "can only afford 100"
        ));
    }

    #[test]
    fn image_refusals_are_recognized() {
        assert!(is_image_refusal(
            "404 No endpoints found that support image input"
        ));
        assert!(is_image_refusal(
            "image input is not supported - hint: you may need to provide the mmproj"
        ));
        assert!(!is_image_refusal("429 rate limited"));
    }

    #[test]
    fn a_repeated_vision_stall_counts_as_a_refusal() {
        // A text-only model that just goes silent on an image (no clean "no
        // image input" error) must still be learned as no-image on the fatal
        // second stall, so later turns send images as text instead of hanging.
        assert!(is_vision_stall(
            "ProviderError: the model sent nothing for 60s, twice in a row (set ENE_STALL_TIMEOUT_SECS to wait longer)"
        ));
        // The first, transient stall is not yet a refusal: a slow vision model
        // deserves its automatic retry before we give up on the image.
        assert!(!is_vision_stall(
            "the model sent nothing for 60s; asking again"
        ));
        // An unrelated repeated failure is not a vision stall.
        assert!(!is_vision_stall("429 rate limited twice in a row"));
    }

    #[test]
    fn images_become_a_note_without_a_vision_model() {
        assert!(image_note("local/x", None).contains("visionModel"));
        assert!(image_note("local/x", Some("a cat")).ends_with("a cat"));
    }
}
