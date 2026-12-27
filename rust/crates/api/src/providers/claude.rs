//! What each Claude model takes in a Messages API request: the thinking
//! setting, the effort levels, sampling parameters and how long a reply may
//! be. A model that is sent something it does not take answers 400.

use serde_json::{json, Value};

/// How a Claude model's requests differ from the oldest ones ene knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeTraits {
    /// Takes `thinking: {"type": "adaptive"}`.
    pub adaptive_thinking: bool,
    /// Refuses `temperature`, `top_p`, `top_k`.
    pub no_sampling: bool,
    /// Refuses `tool_choice` `any` and `tool`.
    pub no_forced_tools: bool,
    /// Takes `output_config.effort`; the highest level it knows.
    pub effort: Effort,
}

/// The reasoning efforts a user can pick, lowest first. A model that does
/// not know the higher ones gets the highest it does.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The effort levels a model knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    /// None: the field is refused.
    Unsupported,
    /// `low` to `high`, and `max` (but no `xhigh`).
    WithoutXhigh,
    /// `low` to `max`.
    All,
}

/// The rules for `model` (`claude-opus-5-6`, with or without a provider
/// prefix, also as OpenRouter writes it: `claude-opus-5.6`). `None` when it
/// is not a Claude model of a known form.
#[must_use]
pub fn traits(model: &str) -> Option<ClaudeTraits> {
    let (family, version) = family_and_version(model)?;
    let family = family.as_str();
    let modern = version >= (5, 0);
    let (adaptive_since, no_sampling_since, no_forced_tools_since) = match family {
        "opus" => ((4, 6), (4, 7), (5, 5)),
        "sonnet" => ((4, 6), (5, 0), (5, 5)),
        "haiku" => ((5, 0), (5, 0), (6, 0)),
        "fable" | "mythos" => ((5, 0), (5, 0), (5, 1)),
        _ => return None,
    };
    let effort = if modern || (family == "opus" && version >= (4, 7)) {
        Effort::All
    } else if version >= adaptive_since {
        Effort::WithoutXhigh
    } else {
        Effort::Unsupported
    };
    Some(ClaudeTraits {
        adaptive_thinking: version >= adaptive_since,
        no_sampling: version >= no_sampling_since,
        no_forced_tools: version >= no_forced_tools_since,
        effort,
    })
}

/// `("opus", (5, 6))` for `claude-opus-5-6`.
fn family_and_version(model: &str) -> Option<(String, (u32, u32))> {
    let id = model.rsplit('/').next()?.to_ascii_lowercase();
    let mut parts = id.strip_prefix("claude-")?.split(['-', '.']);
    let family = parts.next()?.to_string();
    let major: u32 = parts.next()?.parse().ok()?;
    // `claude-opus-4-20250514`: what follows the major version is a date.
    let minor: u32 = parts
        .next()
        .and_then(|part| part.parse().ok())
        .filter(|minor| *minor < 100)
        .unwrap_or(0);
    Some((family, (major, minor)))
}

/// Whether `model` takes tools with `defer_loading` and `tool_reference`
/// blocks: Claude 4.5 and later.
#[must_use]
pub fn loads_tools_by_reference(model: &str) -> bool {
    traits(model).is_some()
        && family_and_version(model).is_some_and(|(_, version)| version >= (4, 5))
}

/// What `model` is called, for the system prompt; `None` for models ene has
/// no name for.
#[must_use]
pub fn display_name(model: &str) -> Option<&'static str> {
    let id = model.rsplit('/').next()?.replace('.', "-");
    Some(match id.as_str() {
        "claude-opus-5-6" => "Claude Opus 5.6",
        "claude-opus-5-5" => "Claude Opus 5.5",
        "claude-opus-5" => "Claude Opus 5",
        "claude-opus-4-8" => "Claude Opus 4.8",
        "claude-opus-4-7" => "Claude Opus 4.7",
        "claude-opus-4-6" => "Claude Opus 4.6",
        "claude-sonnet-5-6" => "Claude Sonnet 5.6",
        "claude-sonnet-5-5" => "Claude Sonnet 5.5",
        "claude-sonnet-5" => "Claude Sonnet 5",
        "claude-sonnet-4-6" => "Claude Sonnet 4.6",
        "claude-haiku-5-5" => "Claude Haiku 5.5",
        "claude-haiku-4-5" | "claude-haiku-4-5-20251213" => "Claude Haiku 4.5",
        "claude-fable-5-2" => "Claude Fable 5.2",
        "claude-fable-5-1" => "Claude Fable 5.1",
        "claude-fable-5" => "Claude Fable 5",
        _ => return None,
    })
}

/// `effort` as `model` takes it, the nearest level below when it does not
/// know that one. `None` leaves the field out.
#[must_use]
pub fn effort_for(traits: ClaudeTraits, effort: &str) -> Option<&str> {
    match traits.effort {
        Effort::Unsupported => None,
        Effort::WithoutXhigh if effort == "xhigh" => Some("high"),
        Effort::WithoutXhigh | Effort::All => Some(effort),
    }
}

/// Fits a rendered Messages API `body` to its model. `drop_edited_thinking`
/// has the API leave out thinking that no longer matches the conversation
/// before it, instead of refusing the request (needs
/// [`THINKING_BINDING_BETA`]).
pub(crate) fn fit_body(body: &mut Value, model: &str, drop_edited_thinking: bool) {
    let Some(traits) = traits(model) else {
        return;
    };
    let Some(object) = body.as_object_mut() else {
        return;
    };
    if traits.adaptive_thinking {
        // Without a display setting the newer models send thinking blocks
        // with no text, and with them the notes they write between tool
        // calls: a long turn looked frozen.
        let thinking = object
            .entry("thinking")
            .or_insert_with(|| json!({"type": "adaptive", "display": "summarized"}));
        if drop_edited_thinking && thinking["type"] == "adaptive" {
            thinking["block_binding"] = json!({"prefix_mismatch_behavior": "drop_block"});
        }
    }
    if traits.no_sampling {
        for field in ["temperature", "top_p", "top_k"] {
            object.remove(field);
        }
    }
    if traits.no_forced_tools
        && object
            .get("tool_choice")
            .is_some_and(|choice| choice["type"] == "any" || choice["type"] == "tool")
    {
        object.insert("tool_choice".to_string(), json!({"type": "auto"}));
    }
    let effort = object
        .get("output_config")
        .and_then(|config| config["effort"].as_str())
        .map(str::to_owned);
    if let Some(effort) = effort {
        match effort_for(traits, &effort) {
            Some(fitting) => object["output_config"]["effort"] = json!(fitting),
            None => {
                if let Some(config) = object["output_config"].as_object_mut() {
                    config.remove("effort");
                }
                if object["output_config"] == json!({}) {
                    object.remove("output_config");
                }
            }
        }
    }
}

/// Lets a request say what happens to thinking that no longer matches.
pub(crate) const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// Whether an error says that something before a thinking block changed since
/// the model wrote it. The API documents this part of the text as the one to
/// match on; the error has no code of its own.
#[must_use]
pub(crate) fn is_edited_history_error(message: &str) -> bool {
    message.contains("The block is bound to a different conversation")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_are_told_apart_by_family_and_version() {
        let opus = traits("claude-opus-5-6").expect("known");
        assert!(opus.adaptive_thinking && opus.no_sampling && opus.no_forced_tools);
        assert_eq!(opus.effort, Effort::All);
        assert_eq!(traits("opencode/claude-opus-5-6"), Some(opus));
        assert_eq!(traits("openrouter/anthropic/claude-opus-5.6"), Some(opus));
        assert!(!traits("claude-opus-5").expect("known").no_forced_tools);
        let older = traits("claude-sonnet-4-6").expect("known");
        assert!(older.adaptive_thinking && !older.no_sampling);
        assert_eq!(older.effort, Effort::WithoutXhigh);
        let haiku = traits("claude-haiku-4-5-20251213").expect("known");
        assert!(!haiku.adaptive_thinking);
        assert_eq!(haiku.effort, Effort::Unsupported);
        assert_eq!(
            traits("claude-opus-4-20250514").map(|traits| traits.adaptive_thinking),
            Some(false)
        );
        assert_eq!(traits("glm-5.3"), None);
        assert_eq!(traits("claude-next"), None);
    }

    #[test]
    fn a_body_only_keeps_what_the_model_takes() {
        let body = json!({
            "temperature": 0.2, "top_p": 0.9,
            "tool_choice": {"type": "any"},
            "output_config": {"effort": "xhigh"},
        });
        let mut opus = body.clone();
        fit_body(&mut opus, "claude-opus-5-6", false);
        assert_eq!(
            opus,
            json!({
                "thinking": {"type": "adaptive", "display": "summarized"},
                "tool_choice": {"type": "auto"},
                "output_config": {"effort": "xhigh"},
            })
        );
        let mut sonnet = body.clone();
        fit_body(&mut sonnet, "claude-sonnet-4-6", false);
        assert_eq!(sonnet["temperature"], 0.2);
        assert_eq!(sonnet["tool_choice"]["type"], "any");
        assert_eq!(sonnet["output_config"]["effort"], "high");
        let mut haiku = body;
        fit_body(&mut haiku, "claude-haiku-4-5", false);
        assert!(haiku.get("thinking").is_none());
        assert!(haiku.get("output_config").is_none());
    }

    #[test]
    fn edited_thinking_is_dropped_only_when_asked() {
        let mut body = json!({});
        fit_body(&mut body, "claude-opus-5-6", true);
        assert_eq!(
            body["thinking"]["block_binding"]["prefix_mismatch_behavior"],
            "drop_block"
        );
        let mut old = json!({});
        fit_body(&mut old, "claude-haiku-4-5", true);
        assert_eq!(old, json!({}));
    }
}
