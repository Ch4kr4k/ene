use super::{
    add_cache_markers, build_chat_completion_request, chat_completions_endpoint,
    images_after_tool_results, is_reasoning_model, model_requires_reasoning_content_in_history,
    normalize_finish_reason, normalize_response, openai_tool_choice, parse_tool_arguments,
    wants_cache_markers, OpenAiCompatClient, OpenAiCompatConfig, StreamState,
};
#[test]
fn local_models_get_the_running_turns_reasoning_back() {
    let thinking = |text: &str| InputContentBlock::Thinking {
        thinking: text.to_string(),
        signature: None,
    };
    let request = MessageRequest {
        model: "local/qwen36-35b-a3b".to_string(),
        max_tokens: 100,
        messages: vec![
            InputMessage::user_text("first task"),
            InputMessage {
                role: "assistant".to_string(),
                content: vec![
                    thinking("old plan"),
                    InputContentBlock::Text {
                        text: "done".into(),
                    },
                ],
            },
            InputMessage::user_text("second task"),
            InputMessage {
                role: "assistant".to_string(),
                content: vec![
                    thinking("plan: read config.cpp then edit"),
                    InputContentBlock::ToolUse {
                        id: "t1".into(),
                        name: "read_file".into(),
                        input: serde_json::json!({"path": "config.cpp"}),
                    },
                ],
            },
            InputMessage {
                role: "user".to_string(),
                content: vec![InputContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: vec![ToolResultContentBlock::Text {
                        text: "int x;".into(),
                    }],
                    is_error: false,
                }],
            },
        ],
        ..Default::default()
    };
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());
    let messages = payload["messages"].as_array().expect("messages");
    let assistants = messages
        .iter()
        .filter(|message| message["role"] == "assistant")
        .collect::<Vec<_>>();
    // The finished turn's reasoning stays out; the running turn's goes back.
    assert!(assistants[0].get("reasoning_content").is_none());
    assert_eq!(
        assistants[1]["reasoning_content"],
        "plan: read config.cpp then edit"
    );
}

#[test]
fn responses_reasoning_makes_the_round_trip() {
    let item = json!({"type": "reasoning", "id": "rs", "encrypted_content": "x"});
    let mut state = super::StreamState::new("opencode/gpt-6-luna".to_string());
    let chunk = |delta: serde_json::Value| {
        serde_json::from_value(json!({"choices": [{"delta": delta}]})).unwrap()
    };
    let mut events = state
        .ingest_chunk(chunk(json!({"responses_reasoning": item})))
        .unwrap();
    events.extend(state.ingest_chunk(chunk(json!({"content": "hi"}))).unwrap());
    let signature = events
        .iter()
        .find_map(|event| match event {
            StreamEvent::ContentBlockDelta(ContentBlockDeltaEvent {
                index: 0,
                delta: ContentBlockDelta::SignatureDelta { signature },
            }) => Some(signature.clone()),
            _ => None,
        })
        .expect("the block is signed before the text starts");
    let request = |signature: &str| MessageRequest {
        model: "opencode/gpt-6-luna".to_string(),
        max_tokens: 10,
        messages: vec![
            InputMessage::user_text("go"),
            InputMessage {
                role: "assistant".to_string(),
                content: vec![
                    InputContentBlock::Thinking {
                        thinking: String::new(),
                        signature: Some(signature.to_string()),
                    },
                    InputContentBlock::ToolUse {
                        id: "c".to_string(),
                        name: "read".to_string(),
                        input: json!({}),
                    },
                ],
            },
        ],
        ..Default::default()
    };
    let build = |items| {
        super::build_request_body(
            &request(&signature),
            OpenAiCompatConfig::openai(),
            "https://opencode.ai/v1",
            items,
        )
    };
    assert_eq!(
        build(true)["messages"][1]["responses_reasoning"],
        json!([item])
    );
    // Chat completions never see them.
    assert!(!build(false).to_string().contains("responses"));
}

#[test]
fn local_servers_are_asked_for_prompt_progress() {
    let chunk: super::ChatCompletionChunk = serde_json::from_str(
            r#"{"id":"x","choices":[],"prompt_progress":{"total":10250,"cache":0,"processed":4096,"time_ms":4000}}"#,
        )
        .expect("chunk");
    let progress = chunk.prompt_progress.expect("progress");
    assert_eq!((progress.processed, progress.total), (4096, 10250));
    let request = |model: &str| MessageRequest {
        model: model.to_string(),
        max_tokens: 10,
        messages: vec![InputMessage::user_text("hi")],
        stream: true,
        ..Default::default()
    };
    let local = build_chat_completion_request(&request("local/qwen"), OpenAiCompatConfig::openai());
    assert_eq!(local["return_progress"], json!(true));
    let hosted =
        build_chat_completion_request(&request("openrouter/a/b"), OpenAiCompatConfig::openai());
    assert!(hosted.get("return_progress").is_none());
}

#[test]
fn long_reasoning_goes_back_to_local_models_as_its_end() {
    let long = format!("{}conclusion: clear the FBO", "x".repeat(20_000));
    let replayed = super::replayed_reasoning("local/qwen", long.clone());
    assert!(replayed.chars().count() < 4_100);
    assert!(replayed.ends_with("conclusion: clear the FBO"));
    assert!(replayed.starts_with("[…earlier reasoning omitted…]"));
    assert_eq!(
        super::replayed_reasoning("openrouter/a/b", long.clone()),
        long
    );
    assert_eq!(
        super::replayed_reasoning("local/qwen", "short".into()),
        "short"
    );
}

#[test]
fn openrouter_anthropic_requests_mark_the_cacheable_prefix() {
    assert!(wants_cache_markers(
        "https://openrouter.ai/api/v1",
        "anthropic/claude-sonnet-4"
    ));
    assert!(wants_cache_markers(
        "https://openrouter.ai/api/v1",
        "google/gemini-2.5-pro"
    ));
    assert!(!wants_cache_markers(
        "https://openrouter.ai/api/v1",
        "deepseek/deepseek-v4.1-flash"
    ));
    assert!(!wants_cache_markers(
        "https://api.anthropic.com",
        "anthropic/claude-sonnet-4"
    ));
    let mut messages = vec![
        serde_json::json!({"role": "system", "content": "rules"}),
        serde_json::json!({"role": "user", "content": "first"}),
        serde_json::json!({"role": "assistant", "content": "ok"}),
        serde_json::json!({"role": "user", "content": [{"type": "text", "text": "second"}]}),
        serde_json::json!({"role": "assistant", "content": null, "tool_calls": []}),
        serde_json::json!({"role": "tool", "tool_call_id": "1", "content": "result"}),
    ];
    add_cache_markers(&mut messages);
    let marked = |index: usize| {
        messages[index]["content"]
            .as_array()
            .is_some_and(|parts| parts.iter().any(|part| part.get("cache_control").is_some()))
    };
    // System prompt plus the two newest user/tool messages: 3 of the 4 allowed.
    assert!(marked(0));
    assert!(!marked(1));
    assert!(!marked(2));
    assert!(marked(3));
    assert!(marked(5));
    assert_eq!(messages[5]["content"][0]["text"], "result");
}

use crate::error::ApiError;
use crate::types::{
    ContentBlockDelta, ContentBlockDeltaEvent, ContentBlockStartEvent, ContentBlockStopEvent,
    InputContentBlock, InputMessage, MessageRequest, OutputContentBlock, StreamEvent, ToolChoice,
    ToolDefinition, ToolResultContentBlock,
};
use serde_json::json;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

#[test]
fn request_translation_uses_openai_compatible_shape() {
    let payload = build_chat_completion_request(
        &MessageRequest {
            model: "grok-3".to_string(),
            max_tokens: 64,
            messages: vec![InputMessage {
                role: "user".to_string(),
                content: vec![
                    InputContentBlock::Text {
                        text: "hello".to_string(),
                    },
                    InputContentBlock::ToolResult {
                        tool_use_id: "tool_1".to_string(),
                        content: vec![ToolResultContentBlock::Json {
                            value: json!({"ok": true}),
                        }],
                        is_error: false,
                    },
                ],
            }],
            system: Some("be helpful".to_string()),
            tools: Some(vec![ToolDefinition {
                name: "weather".to_string(),
                description: Some("Get weather".to_string()),
                input_schema: json!({"type": "object"}),
            }]),
            tool_choice: Some(ToolChoice::Auto),
            stream: false,
            ..Default::default()
        },
        OpenAiCompatConfig::xai(),
    );

    assert_eq!(payload["messages"][0]["role"], json!("system"));
    assert_eq!(payload["messages"][1]["role"], json!("user"));
    assert_eq!(payload["messages"][2]["role"], json!("tool"));
    assert_eq!(payload["tools"][0]["type"], json!("function"));
    assert_eq!(payload["tool_choice"], json!("auto"));
}

#[test]
fn model_requires_reasoning_content_in_history_detects_deepseek_v4_models() {
    // Given DeepSeek V4 and non-V4 model names.
    let positive = [
        "deepseek-v4-flash",
        "deepseek-v4-pro",
        "openai/deepseek-v4-pro",
        "deepseek/deepseek-v4-flash",
    ];
    let negative = [
        "deepseek-reasoner",
        "deepseek-chat",
        "gpt-4o",
        "claude-sonnet-4-6",
    ];

    // When checking whether history reasoning_content is required.
    // Then only DeepSeek V4 variants require it.
    for model in positive {
        assert!(model_requires_reasoning_content_in_history(model));
    }
    for model in negative {
        assert!(!model_requires_reasoning_content_in_history(model));
    }
}

#[test]
fn legacy_deepseek_reasoner_request_omits_reasoning_content_for_assistant_history() {
    // Given an assistant history turn containing thinking.
    let request = assistant_history_with_thinking_request("deepseek-reasoner");

    // When serializing for legacy deepseek-reasoner.
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());

    // Then reasoning_content is omitted.
    let assistant = &payload["messages"][0];
    assert_eq!(assistant["role"], json!("assistant"));
    assert!(assistant.get("reasoning_content").is_none());
}

#[test]
fn deepseek_v4_pro_request_includes_reasoning_content_for_assistant_history() {
    // Given an assistant history turn containing thinking.
    let request = assistant_history_with_thinking_request("openai/deepseek-v4-pro");

    // When serializing for DeepSeek V4 Pro.
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());

    // Then reasoning_content is included on the assistant message.
    let assistant = &payload["messages"][0];
    assert_eq!(assistant["reasoning_content"], json!("prior reasoning"));
    assert_eq!(assistant["content"], json!("answer"));
}

#[test]
fn deepseek_v4_assistant_with_only_tool_calls_omits_content_and_includes_reasoning() {
    let request = MessageRequest {
        model: "deepseek-v4-pro".to_string(),
        max_tokens: 100,
        messages: vec![InputMessage {
            role: "assistant".to_string(),
            content: vec![InputContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "get_weather".to_string(),
                input: json!({"city": "Paris"}),
            }],
        }],
        stream: false,
        ..Default::default()
    };

    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());
    let assistant = &payload["messages"][0];

    assert!(assistant.get("content").is_none());
    assert_eq!(assistant["reasoning_content"], json!(""));
    assert_eq!(assistant["tool_calls"].as_array().map(Vec::len), Some(1));
}

#[test]
fn deepseek_v4_flash_request_includes_reasoning_content_for_assistant_history() {
    // Given an assistant history turn containing thinking.
    let request = assistant_history_with_thinking_request("deepseek-v4-flash");

    // When serializing for DeepSeek V4 Flash.
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());

    // Then reasoning_content is included on the assistant message.
    let assistant = &payload["messages"][0];
    assert_eq!(assistant["reasoning_content"], json!("prior reasoning"));
}

#[test]
fn non_streaming_response_with_reasoning_content_emits_thinking_block_first() {
    // Given a non-streaming OpenAI-compatible response with reasoning_content.
    let response = super::ChatCompletionResponse {
        id: "chatcmpl_reasoning".to_string(),
        model: "deepseek-v4-pro".to_string(),
        choices: vec![super::ChatChoice {
            message: super::ChatMessage {
                responses_reasoning: Vec::new(),
                role: "assistant".to_string(),
                content: Some("final answer".to_string()),
                reasoning_content: Some("hidden thought".to_string()),
                reasoning: None,
                tool_calls: Vec::new(),
            },
            finish_reason: Some("stop".to_string()),
        }],
        usage: None,
    };

    // When normalizing the provider response.
    let normalized = normalize_response("deepseek-v4-pro", response).expect("normalized");

    // Then Thinking is the first content block, before text.
    assert_eq!(
        normalized.content,
        vec![
            OutputContentBlock::Thinking {
                thinking: "hidden thought".to_string(),
                signature: None,
            },
            OutputContentBlock::Text {
                text: "final answer".to_string(),
            },
        ]
    );
}

#[test]
fn streaming_chunks_with_reasoning_content_emit_thinking_block_events_before_text() {
    // Given streaming chunks with reasoning_content followed by text.
    let mut state = StreamState::new("deepseek-v4-pro".to_string());
    let mut events = state
        .ingest_chunk(super::ChatCompletionChunk {
            id: "chatcmpl_stream_reasoning".to_string(),
            model: Some("deepseek-v4-pro".to_string()),
            choices: vec![super::ChunkChoice {
                delta: super::ChunkDelta {
                    responses_reasoning: None,
                    content: None,
                    reasoning_content: Some("think".to_string()),
                    reasoning: None,
                    thinking: None,
                    tool_calls: Vec::new(),
                },
                finish_reason: None,
            }],
            usage: None,
            prompt_progress: None,
        })
        .expect("reasoning chunk");
    events.extend(
        state
            .ingest_chunk(super::ChatCompletionChunk {
                id: "chatcmpl_stream_reasoning".to_string(),
                model: None,
                choices: vec![super::ChunkChoice {
                    delta: super::ChunkDelta {
                        responses_reasoning: None,
                        content: Some(" answer".to_string()),
                        reasoning_content: None,
                        reasoning: None,
                        thinking: None,
                        tool_calls: Vec::new(),
                    },
                    finish_reason: Some("stop".to_string()),
                }],
                usage: None,
                prompt_progress: None,
            })
            .expect("text chunk"),
    );
    events.extend(state.finish().expect("finish"));

    // When reading normalized stream events.
    // Then Thinking starts at index 0, text is offset to index 1.
    assert!(matches!(events[0], StreamEvent::MessageStart(_)));
    assert!(matches!(
        events[1],
        StreamEvent::ContentBlockStart(ContentBlockStartEvent {
            index: 0,
            content_block: OutputContentBlock::Thinking { .. },
        })
    ));
    assert!(matches!(
        events[2],
        StreamEvent::ContentBlockDelta(ContentBlockDeltaEvent {
            index: 0,
            delta: ContentBlockDelta::ThinkingDelta { .. },
        })
    ));
    assert!(matches!(
        events[3],
        StreamEvent::ContentBlockStop(ContentBlockStopEvent { index: 0 })
    ));
    assert!(matches!(
        events[4],
        StreamEvent::ContentBlockStart(ContentBlockStartEvent {
            index: 1,
            content_block: OutputContentBlock::Text { .. },
        })
    ));
    assert!(matches!(
        events[5],
        StreamEvent::ContentBlockDelta(ContentBlockDeltaEvent {
            index: 1,
            delta: ContentBlockDelta::TextDelta { .. },
        })
    ));
    assert!(matches!(
        events[6],
        StreamEvent::ContentBlockStop(ContentBlockStopEvent { index: 1 })
    ));
}

#[test]
fn tool_schema_object_gets_strict_fields_for_responses_endpoint() {
    // OpenAI /responses endpoint rejects object schemas missing
    // "properties" and "additionalProperties". Verify normalize_object_schema
    // fills them in so the request shape is strict-validator-safe.
    use super::normalize_object_schema;

    // Bare object — no properties at all
    let mut schema = json!({"type": "object"});
    normalize_object_schema(&mut schema);
    assert_eq!(schema["properties"], json!({}));
    assert_eq!(schema["additionalProperties"], json!(false));

    // Nested object inside properties
    let mut schema2 = json!({
        "type": "object",
        "properties": {
            "location": {"type": "object", "properties": {"lat": {"type": "number"}}}
        }
    });
    normalize_object_schema(&mut schema2);
    assert_eq!(schema2["additionalProperties"], json!(false));
    assert_eq!(
        schema2["properties"]["location"]["additionalProperties"],
        json!(false)
    );

    // Existing properties/additionalProperties should not be overwritten
    let mut schema3 = json!({
        "type": "object",
        "properties": {"x": {"type": "string"}},
        "additionalProperties": true
    });
    normalize_object_schema(&mut schema3);
    assert_eq!(
        schema3["additionalProperties"],
        json!(true),
        "must not overwrite existing"
    );
}

#[test]
fn reasoning_effort_is_included_when_set() {
    let payload = build_chat_completion_request(
        &MessageRequest {
            model: "o4-mini".to_string(),
            max_tokens: 1024,
            messages: vec![InputMessage::user_text("think hard")],
            reasoning_effort: Some("high".to_string()),
            ..Default::default()
        },
        OpenAiCompatConfig::openai(),
    );
    assert_eq!(payload["reasoning_effort"], json!("high"));
}

#[test]
fn deepseek_v4_request_includes_thinking_parameter() {
    let payload = build_chat_completion_request(
        &MessageRequest {
            model: "deepseek-v4-pro".to_string(),
            max_tokens: 1024,
            messages: vec![InputMessage::user_text("hello")],
            ..Default::default()
        },
        OpenAiCompatConfig::openai(),
    );
    assert_eq!(payload["thinking"], json!({"type": "enabled"}));
    assert_eq!(payload["model"], json!("deepseek-v4-pro"));

    let mut extra_body = BTreeMap::new();
    extra_body.insert("thinking".to_string(), json!({"type": "disabled"}));
    let payload_with_override = build_chat_completion_request(
        &MessageRequest {
            model: "openai/deepseek-v4-flash".to_string(),
            max_tokens: 1024,
            messages: vec![InputMessage::user_text("hello")],
            extra_body,
            ..Default::default()
        },
        OpenAiCompatConfig::openai(),
    );
    assert_eq!(
        payload_with_override["thinking"],
        json!({"type": "enabled"})
    );

    let non_deepseek_payload = build_chat_completion_request(
        &MessageRequest {
            model: "gpt-4o".to_string(),
            max_tokens: 64,
            messages: vec![InputMessage::user_text("hello")],
            ..Default::default()
        },
        OpenAiCompatConfig::openai(),
    );
    assert!(non_deepseek_payload.get("thinking").is_none());
}

#[test]
fn reasoning_effort_omitted_when_not_set() {
    let payload = build_chat_completion_request(
        &MessageRequest {
            model: "gpt-4o".to_string(),
            max_tokens: 64,
            messages: vec![InputMessage::user_text("hello")],
            ..Default::default()
        },
        OpenAiCompatConfig::openai(),
    );
    assert!(payload.get("reasoning_effort").is_none());
}

#[test]
fn openai_streaming_requests_include_usage_opt_in() {
    let payload = build_chat_completion_request(
        &MessageRequest {
            model: "gpt-5".to_string(),
            max_tokens: 64,
            messages: vec![InputMessage::user_text("hello")],
            system: None,
            tools: None,
            tool_choice: None,
            stream: true,
            ..Default::default()
        },
        OpenAiCompatConfig::openai(),
    );

    assert_eq!(payload["stream_options"], json!({"include_usage": true}));
}

#[test]
fn xai_streaming_requests_skip_openai_specific_usage_opt_in() {
    let payload = build_chat_completion_request(
        &MessageRequest {
            model: "grok-3".to_string(),
            max_tokens: 64,
            messages: vec![InputMessage::user_text("hello")],
            system: None,
            tools: None,
            tool_choice: None,
            stream: true,
            ..Default::default()
        },
        OpenAiCompatConfig::xai(),
    );

    assert!(payload.get("stream_options").is_none());
}

#[test]
fn ollama_streaming_requests_include_usage() {
    let payload = build_chat_completion_request(
        &MessageRequest {
            model: "qwen3.5:4b".to_string(),
            max_tokens: 64,
            messages: vec![InputMessage::user_text("hello")],
            stream: true,
            ..Default::default()
        },
        super::OLLAMA_CONFIG,
    );

    assert_eq!(payload["stream_options"], json!({"include_usage": true}));
}

#[test]
fn tool_choice_translation_supports_required_function() {
    assert_eq!(openai_tool_choice(&ToolChoice::Any), json!("required"));
    assert_eq!(
        openai_tool_choice(&ToolChoice::Tool {
            name: "weather".to_string(),
        }),
        json!({"type": "function", "function": {"name": "weather"}})
    );
}

#[test]
fn parses_tool_arguments_fallback() {
    assert_eq!(
        parse_tool_arguments("{\"city\":\"Paris\"}"),
        json!({"city": "Paris"})
    );
    assert_eq!(parse_tool_arguments("not-json"), json!({"raw": "not-json"}));
}

#[test]
fn missing_xai_api_key_is_provider_specific() {
    let _lock = env_lock();
    std::env::remove_var("XAI_API_KEY");
    let error = OpenAiCompatClient::from_env(OpenAiCompatConfig::xai())
        .expect_err("missing key should error");
    assert!(matches!(
        error,
        ApiError::MissingCredentials {
            provider: "xAI",
            ..
        }
    ));
}

#[test]
fn local_openai_base_url_does_not_require_api_key() {
    let _lock = env_lock();
    let original_base_url = std::env::var_os("OPENAI_BASE_URL");
    let original_api_key = std::env::var_os("OPENAI_API_KEY");
    std::env::set_var("OPENAI_BASE_URL", "http://127.0.0.1:11434/v1");
    std::env::remove_var("OPENAI_API_KEY");

    let client = OpenAiCompatClient::from_env(OpenAiCompatConfig::openai())
        .expect("local OpenAI-compatible endpoint should not require an API key");
    assert_eq!(client.base_url(), "http://127.0.0.1:11434/v1");

    match original_base_url {
        Some(value) => std::env::set_var("OPENAI_BASE_URL", value),
        None => std::env::remove_var("OPENAI_BASE_URL"),
    }
    match original_api_key {
        Some(value) => std::env::set_var("OPENAI_API_KEY", value),
        None => std::env::remove_var("OPENAI_API_KEY"),
    }
}

#[test]
fn endpoint_builder_accepts_base_urls_and_full_endpoints() {
    assert_eq!(
        chat_completions_endpoint("https://api.x.ai/v1"),
        "https://api.x.ai/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_endpoint("https://api.x.ai/v1/"),
        "https://api.x.ai/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_endpoint("https://api.x.ai/v1/chat/completions"),
        "https://api.x.ai/v1/chat/completions"
    );
}

fn assistant_history_with_thinking_request(model: &str) -> MessageRequest {
    MessageRequest {
        model: model.to_string(),
        max_tokens: 100,
        messages: vec![InputMessage {
            role: "assistant".to_string(),
            content: vec![
                InputContentBlock::Thinking {
                    thinking: "prior reasoning".to_string(),
                    signature: None,
                },
                InputContentBlock::Text {
                    text: "answer".to_string(),
                },
            ],
        }],
        stream: false,
        ..Default::default()
    }
}

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .expect("env lock")
}

#[test]
fn normalizes_stop_reasons() {
    assert_eq!(normalize_finish_reason("stop"), "end_turn");
    assert_eq!(normalize_finish_reason("tool_calls"), "tool_use");
}

#[test]
fn tuning_params_included_in_payload_when_set() {
    let request = MessageRequest {
        model: "gpt-4o".to_string(),
        max_tokens: 1024,
        messages: vec![],
        system: None,
        tools: None,
        tool_choice: None,
        stream: false,
        temperature: Some(0.7),
        top_p: Some(0.9),
        frequency_penalty: Some(0.5),
        presence_penalty: Some(0.3),
        stop: Some(vec!["\n".to_string()]),
        reasoning_effort: None,
        extra_body: BTreeMap::new(),
    };
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());
    assert_eq!(payload["temperature"], 0.7);
    assert_eq!(payload["top_p"], 0.9);
    assert_eq!(payload["frequency_penalty"], 0.5);
    assert_eq!(payload["presence_penalty"], 0.3);
    assert_eq!(payload["stop"], json!(["\n"]));
}

#[test]
fn extra_body_params_are_passed_through_without_overriding_core_fields() {
    let mut extra_body = BTreeMap::new();
    extra_body.insert(
        "web_search_options".to_string(),
        json!({"search_context_size": "medium"}),
    );
    extra_body.insert("parallel_tool_calls".to_string(), json!(false));
    extra_body.insert("model".to_string(), json!("bad-override"));
    extra_body.insert("messages".to_string(), json!([]));
    extra_body.insert("max_tokens".to_string(), json!(1));

    let payload = build_chat_completion_request(
        &MessageRequest {
            model: "gpt-4o".to_string(),
            max_tokens: 1024,
            messages: vec![InputMessage::user_text("hello")],
            extra_body,
            ..Default::default()
        },
        OpenAiCompatConfig::openai(),
    );

    assert_eq!(payload["model"], json!("gpt-4o"));
    assert_eq!(payload["max_tokens"], json!(1024));
    assert_eq!(payload["messages"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        payload["web_search_options"],
        json!({"search_context_size": "medium"})
    );
    assert_eq!(payload["parallel_tool_calls"], json!(false));
}

#[test]
fn reasoning_model_strips_tuning_params() {
    let request = MessageRequest {
        model: "o1-mini".to_string(),
        max_tokens: 1024,
        messages: vec![],
        stream: false,
        temperature: Some(0.7),
        top_p: Some(0.9),
        frequency_penalty: Some(0.5),
        presence_penalty: Some(0.3),
        stop: Some(vec!["\n".to_string()]),
        ..Default::default()
    };
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());
    assert!(
        payload.get("temperature").is_none(),
        "reasoning model should strip temperature"
    );
    assert!(
        payload.get("top_p").is_none(),
        "reasoning model should strip top_p"
    );
    assert!(payload.get("frequency_penalty").is_none());
    assert!(payload.get("presence_penalty").is_none());
    // stop is safe for all providers
    assert_eq!(payload["stop"], json!(["\n"]));
}

#[test]
fn grok_3_mini_is_reasoning_model() {
    assert!(is_reasoning_model("grok-3-mini"));
    assert!(is_reasoning_model("o1"));
    assert!(is_reasoning_model("o1-mini"));
    assert!(is_reasoning_model("o3-mini"));
    assert!(!is_reasoning_model("gpt-4o"));
    assert!(!is_reasoning_model("grok-3"));
    assert!(!is_reasoning_model("claude-sonnet-4-6"));
}

#[test]
fn qwen_reasoning_variants_are_detected() {
    // QwQ reasoning model
    assert!(is_reasoning_model("qwen-qwq-32b"));
    assert!(is_reasoning_model("qwen/qwen-qwq-32b"));
    // Qwen3 thinking family
    assert!(is_reasoning_model("qwen3-30b-a3b-thinking"));
    assert!(is_reasoning_model("qwen/qwen3-30b-a3b-thinking"));
    // Bare qwq
    assert!(is_reasoning_model("qwq-plus"));
    // Regular Qwen models must NOT be classified as reasoning
    assert!(!is_reasoning_model("qwen-max"));
    assert!(!is_reasoning_model("qwen/qwen-plus"));
    assert!(!is_reasoning_model("qwen-turbo"));
}

#[test]
fn tuning_params_omitted_from_payload_when_none() {
    let request = MessageRequest {
        model: "gpt-4o".to_string(),
        max_tokens: 1024,
        messages: vec![],
        stream: false,
        ..Default::default()
    };
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());
    assert!(
        payload.get("temperature").is_none(),
        "temperature should be absent"
    );
    assert!(payload.get("top_p").is_none(), "top_p should be absent");
    assert!(payload.get("frequency_penalty").is_none());
    assert!(payload.get("presence_penalty").is_none());
    assert!(payload.get("stop").is_none());
}

#[test]
fn gpt5_uses_max_completion_tokens_not_max_tokens() {
    // gpt-5* models require `max_completion_tokens`; legacy `max_tokens` causes
    // a request-validation failure. Verify the correct key is emitted.
    let request = MessageRequest {
        model: "gpt-5.2".to_string(),
        max_tokens: 512,
        messages: vec![],
        stream: false,
        ..Default::default()
    };
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());
    assert_eq!(
        payload["max_completion_tokens"],
        json!(512),
        "gpt-5.2 should emit max_completion_tokens"
    );
    assert!(
        payload.get("max_tokens").is_none(),
        "gpt-5.2 must not emit max_tokens"
    );
}

/// Regression test: some OpenAI-compatible providers emit `"tool_calls": null`
/// in stream delta chunks instead of omitting the field or using `[]`.
/// Before the fix this produced: `invalid type: null, expected a sequence`.
#[test]
fn delta_with_null_tool_calls_deserializes_as_empty_vec() {
    use super::deserialize_null_as_empty_vec;

    #[allow(dead_code)]
    #[derive(serde::Deserialize, Debug)]
    struct Delta {
        content: Option<String>,
        #[serde(default, deserialize_with = "deserialize_null_as_empty_vec")]
        tool_calls: Vec<super::DeltaToolCall>,
    }

    // Simulate the exact shape observed in the wild (gaebal-gajae repro 2026-04-09)
    let json = r#"{
            "content": "",
            "function_call": null,
            "refusal": null,
            "role": "assistant",
            "tool_calls": null
        }"#;
    let delta: Delta = serde_json::from_str(json)
        .expect("delta with tool_calls:null must deserialize without error");
    assert!(
        delta.tool_calls.is_empty(),
        "tool_calls:null must produce an empty vec, not an error"
    );
}

/// Regression: when building a multi-turn request where a prior assistant
/// turn has no tool calls, the serialized assistant message must NOT include
/// `tool_calls: []`. Some providers reject requests that carry an empty
/// `tool_calls` array on assistant turns (gaebal-gajae repro 2026-04-09).
#[test]
fn assistant_message_without_tool_calls_omits_tool_calls_field() {
    use crate::types::{InputContentBlock, InputMessage};

    let request = MessageRequest {
        model: "gpt-4o".to_string(),
        max_tokens: 100,
        messages: vec![InputMessage {
            role: "assistant".to_string(),
            content: vec![InputContentBlock::Text {
                text: "Hello".to_string(),
            }],
        }],
        stream: false,
        ..Default::default()
    };
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());
    let messages = payload["messages"].as_array().unwrap();
    let assistant_msg = messages
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("assistant message must be present");
    assert!(
        assistant_msg.get("tool_calls").is_none(),
        "assistant message without tool calls must omit tool_calls field: {assistant_msg:?}"
    );
}

/// Regression: assistant messages WITH tool calls must still include
/// the `tool_calls` array (normal multi-turn tool-use flow).
#[test]
fn assistant_message_with_tool_calls_includes_tool_calls_field() {
    use crate::types::{InputContentBlock, InputMessage};

    let request = MessageRequest {
        model: "gpt-4o".to_string(),
        max_tokens: 100,
        messages: vec![InputMessage {
            role: "assistant".to_string(),
            content: vec![InputContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({"path": "/tmp/test"}),
            }],
        }],
        stream: false,
        ..Default::default()
    };
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());
    let messages = payload["messages"].as_array().unwrap();
    let assistant_msg = messages
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("assistant message must be present");
    let tool_calls = assistant_msg
        .get("tool_calls")
        .expect("assistant message with tool calls must include tool_calls field");
    assert!(tool_calls.is_array());
    assert_eq!(tool_calls.as_array().unwrap().len(), 1);
}

/// Orphaned tool messages (no preceding assistant `tool_calls`) must be
/// dropped by the request-builder sanitizer. Regression for the second
/// layer of the tool-pairing invariant fix (gaebal-gajae 2026-04-10).
#[test]
fn sanitize_drops_orphaned_tool_messages() {
    use super::sanitize_tool_message_pairing;

    // Valid pair: assistant with tool_calls → tool result
    let valid = vec![
        json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "search", "arguments": "{}"}}]}),
        json!({"role": "tool", "tool_call_id": "call_1", "content": "result"}),
    ];
    let out = sanitize_tool_message_pairing(valid);
    assert_eq!(out.len(), 2, "valid pair must be preserved");

    // Orphaned tool message: no preceding assistant tool_calls
    let orphaned = vec![
        json!({"role": "assistant", "content": "hi"}),
        json!({"role": "tool", "tool_call_id": "call_2", "content": "orphaned"}),
    ];
    let out = sanitize_tool_message_pairing(orphaned);
    assert_eq!(out.len(), 1, "orphaned tool message must be dropped");
    assert_eq!(out[0]["role"], json!("assistant"));

    // Mismatched tool_call_id
    let mismatched = vec![
        json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_3", "type": "function", "function": {"name": "f", "arguments": "{}"}}]}),
        json!({"role": "tool", "tool_call_id": "call_WRONG", "content": "bad"}),
    ];
    let out = sanitize_tool_message_pairing(mismatched);
    assert_eq!(out.len(), 1, "tool message with wrong id must be dropped");

    // Two tool results both valid (same preceding assistant)
    let two_results = vec![
        json!({"role": "assistant", "content": null, "tool_calls": [
            {"id": "call_a", "type": "function", "function": {"name": "fa", "arguments": "{}"}},
            {"id": "call_b", "type": "function", "function": {"name": "fb", "arguments": "{}"}}
        ]}),
        json!({"role": "tool", "tool_call_id": "call_a", "content": "ra"}),
        json!({"role": "tool", "tool_call_id": "call_b", "content": "rb"}),
    ];
    let out = sanitize_tool_message_pairing(two_results);
    assert_eq!(out.len(), 3, "both valid tool results must be preserved");
}

#[test]
fn non_gpt5_uses_max_tokens() {
    // Older OpenAI models expect `max_tokens`; verify gpt-4o is unaffected.
    let request = MessageRequest {
        model: "gpt-4o".to_string(),
        max_tokens: 512,
        messages: vec![],
        stream: false,
        ..Default::default()
    };
    let payload = build_chat_completion_request(&request, OpenAiCompatConfig::openai());
    assert_eq!(payload["max_tokens"], json!(512));
    assert!(
        payload.get("max_completion_tokens").is_none(),
        "gpt-4o must not emit max_completion_tokens"
    );
}

// ============================================================================
// US-009: kimi model compatibility tests
// ============================================================================

#[test]
fn model_rejects_is_error_field_detects_kimi_models() {
    // kimi models (various formats) should be detected
    assert!(super::model_rejects_is_error_field("kimi-k2.5"));
    assert!(super::model_rejects_is_error_field("kimi-k1.5"));
    assert!(super::model_rejects_is_error_field("kimi-moonshot"));
    assert!(super::model_rejects_is_error_field("KIMI-K2.5")); // case insensitive
    assert!(super::model_rejects_is_error_field("dashscope/kimi-k2.5")); // with prefix
    assert!(super::model_rejects_is_error_field("moonshot/kimi-k2.5")); // different prefix

    // Non-kimi models should NOT be detected
    assert!(!super::model_rejects_is_error_field("gpt-4o"));
    assert!(!super::model_rejects_is_error_field("gpt-4"));
    assert!(!super::model_rejects_is_error_field("claude-sonnet-4-6"));
    assert!(!super::model_rejects_is_error_field("grok-3"));
    assert!(!super::model_rejects_is_error_field("grok-3-mini"));
    assert!(!super::model_rejects_is_error_field("xai/grok-3"));
    assert!(!super::model_rejects_is_error_field("qwen/qwen-plus"));
    assert!(!super::model_rejects_is_error_field("o1-mini"));
}

#[test]
fn assistant_tool_calls_without_text_use_empty_string_content() {
    let message = InputMessage {
        role: "assistant".to_string(),
        content: vec![
            InputContentBlock::Thinking {
                thinking: "plan".to_string(),
                signature: None,
            },
            InputContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                input: json!({ "path": "a.txt" }),
            },
        ],
    };

    let translated = super::translate_message(&message, "opus-4b");

    assert_eq!(translated[0]["content"], json!(""));
    assert_eq!(
        translated[0]["tool_calls"][0]["function"]["name"],
        "read_file"
    );
}

#[test]
fn tool_images_follow_the_whole_run_of_tool_results() {
    let image = json!({"role": "user", "content": [{"type": "image_url"}]});
    let messages = vec![
        json!({"role": "assistant", "tool_calls": [{"id": "a"}, {"id": "b"}]}),
        json!({"role": "tool", "tool_call_id": "a", "content": "shot"}),
        image.clone(),
        json!({"role": "tool", "tool_call_id": "b", "content": "ok"}),
        json!({"role": "user", "content": "next"}),
    ];
    let roles: Vec<_> = images_after_tool_results(messages)
        .iter()
        .map(|m| m["role"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(roles, ["assistant", "tool", "tool", "user", "user"]);
}

#[test]
fn translate_message_includes_is_error_for_non_kimi_models() {
    use crate::types::{InputContentBlock, InputMessage, ToolResultContentBlock};

    // Test with gpt-4o (should include is_error)
    let message = InputMessage {
        role: "user".to_string(),
        content: vec![InputContentBlock::ToolResult {
            tool_use_id: "call_1".to_string(),
            content: vec![ToolResultContentBlock::Text {
                text: "Error occurred".to_string(),
            }],
            is_error: true,
        }],
    };

    let translated = super::translate_message(&message, "gpt-4o");
    assert_eq!(translated.len(), 1);
    let tool_msg = &translated[0];
    assert_eq!(tool_msg["role"], json!("tool"));
    assert_eq!(tool_msg["tool_call_id"], json!("call_1"));
    assert_eq!(tool_msg["content"], json!("Error occurred"));
    assert!(
        tool_msg.get("is_error").is_some(),
        "gpt-4o should include is_error field"
    );
    assert_eq!(tool_msg["is_error"], json!(true));

    // Test with grok-3 (should include is_error)
    let message2 = InputMessage {
        role: "user".to_string(),
        content: vec![InputContentBlock::ToolResult {
            tool_use_id: "call_2".to_string(),
            content: vec![ToolResultContentBlock::Text {
                text: "Success".to_string(),
            }],
            is_error: false,
        }],
    };

    let translated2 = super::translate_message(&message2, "grok-3");
    assert!(
        translated2[0].get("is_error").is_some(),
        "grok-3 should include is_error field"
    );
    assert_eq!(translated2[0]["is_error"], json!(false));

    // Test with claude model (should include is_error)
    let translated3 = super::translate_message(&message, "claude-sonnet-4-6");
    assert!(
        translated3[0].get("is_error").is_some(),
        "claude should include is_error field"
    );
}

#[test]
fn translate_message_excludes_is_error_for_kimi_models() {
    use crate::types::{InputContentBlock, InputMessage, ToolResultContentBlock};

    // Test with kimi-k2.5 (should EXCLUDE is_error)
    let message = InputMessage {
        role: "user".to_string(),
        content: vec![InputContentBlock::ToolResult {
            tool_use_id: "call_1".to_string(),
            content: vec![ToolResultContentBlock::Text {
                text: "Error occurred".to_string(),
            }],
            is_error: true,
        }],
    };

    let translated = super::translate_message(&message, "kimi-k2.5");
    assert_eq!(translated.len(), 1);
    let tool_msg = &translated[0];
    assert_eq!(tool_msg["role"], json!("tool"));
    assert_eq!(tool_msg["tool_call_id"], json!("call_1"));
    assert_eq!(tool_msg["content"], json!("Error occurred"));
    assert!(
        tool_msg.get("is_error").is_none(),
        "kimi-k2.5 must NOT include is_error field (would cause 400 Bad Request)"
    );

    // Test with kimi-k1.5
    let translated2 = super::translate_message(&message, "kimi-k1.5");
    assert!(
        translated2[0].get("is_error").is_none(),
        "kimi-k1.5 must NOT include is_error field"
    );

    // Test with dashscope/kimi-k2.5 (with provider prefix)
    let translated3 = super::translate_message(&message, "dashscope/kimi-k2.5");
    assert!(
        translated3[0].get("is_error").is_none(),
        "dashscope/kimi-k2.5 must NOT include is_error field"
    );
}

#[test]
fn build_chat_completion_request_kimi_vs_non_kimi_tool_results() {
    use crate::types::{InputContentBlock, InputMessage, ToolResultContentBlock};

    // Helper to create a request with a tool result
    let make_request = |model: &str| MessageRequest {
        model: model.to_string(),
        max_tokens: 100,
        messages: vec![
            InputMessage {
                role: "assistant".to_string(),
                content: vec![InputContentBlock::ToolUse {
                    id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({"path": "/tmp/test"}),
                }],
            },
            InputMessage {
                role: "user".to_string(),
                content: vec![InputContentBlock::ToolResult {
                    tool_use_id: "call_1".to_string(),
                    content: vec![ToolResultContentBlock::Text {
                        text: "file contents".to_string(),
                    }],
                    is_error: false,
                }],
            },
        ],
        stream: false,
        ..Default::default()
    };

    // Non-kimi model: should have is_error field
    let request_gpt = make_request("gpt-4o");
    let payload_gpt = build_chat_completion_request(&request_gpt, OpenAiCompatConfig::openai());
    let messages_gpt = payload_gpt["messages"].as_array().unwrap();
    let tool_msg_gpt = messages_gpt.iter().find(|m| m["role"] == "tool").unwrap();
    assert!(
        tool_msg_gpt.get("is_error").is_some(),
        "gpt-4o request should include is_error in tool result"
    );

    // kimi model: should NOT have is_error field
    let request_kimi = make_request("kimi-k2.5");
    let payload_kimi =
        build_chat_completion_request(&request_kimi, OpenAiCompatConfig::dashscope());
    let messages_kimi = payload_kimi["messages"].as_array().unwrap();
    let tool_msg_kimi = messages_kimi.iter().find(|m| m["role"] == "tool").unwrap();
    assert!(
        tool_msg_kimi.get("is_error").is_none(),
        "kimi-k2.5 request must NOT include is_error in tool result (would cause 400)"
    );

    // Verify both have the essential fields
    assert_eq!(tool_msg_gpt["tool_call_id"], json!("call_1"));
    assert_eq!(tool_msg_kimi["tool_call_id"], json!("call_1"));
    assert_eq!(tool_msg_gpt["content"], json!("file contents"));
    assert_eq!(tool_msg_kimi["content"], json!("file contents"));
}

// ============================================================================
// US-021: Request body size pre-flight check tests
// ============================================================================

#[test]
fn estimate_request_body_size_returns_reasonable_estimate() {
    let request = MessageRequest {
        model: "gpt-4o".to_string(),
        max_tokens: 100,
        messages: vec![InputMessage::user_text("Hello world".to_string())],
        stream: false,
        ..Default::default()
    };

    let size = super::estimate_request_body_size(&request, OpenAiCompatConfig::openai());
    // Should be non-zero and reasonable for a small request
    assert!(size > 0, "estimated size should be positive");
    assert!(size < 10_000, "small request should be under 10KB");
}

#[test]
fn check_request_body_size_passes_for_small_requests() {
    let request = MessageRequest {
        model: "gpt-4o".to_string(),
        max_tokens: 100,
        messages: vec![InputMessage::user_text("Hello".to_string())],
        stream: false,
        ..Default::default()
    };

    // Should pass for all providers with a small request
    assert!(super::check_request_body_size(&request, OpenAiCompatConfig::openai()).is_ok());
    assert!(super::check_request_body_size(&request, OpenAiCompatConfig::xai()).is_ok());
    assert!(super::check_request_body_size(&request, OpenAiCompatConfig::dashscope()).is_ok());
}

#[test]
fn check_request_body_size_fails_for_dashscope_when_exceeds_6mb() {
    // Create a request that exceeds DashScope's 6MB limit
    let large_content = "x".repeat(7_000_000); // 7MB of content
    let request = MessageRequest {
        model: "qwen-plus".to_string(),
        max_tokens: 100,
        messages: vec![InputMessage::user_text(large_content)],
        stream: false,
        ..Default::default()
    };

    let result = super::check_request_body_size(&request, OpenAiCompatConfig::dashscope());
    assert!(result.is_err(), "should fail for 7MB request to DashScope");

    let err = result.unwrap_err();
    match err {
        crate::error::ApiError::RequestBodySizeExceeded {
            estimated_bytes,
            max_bytes,
            provider,
        } => {
            assert_eq!(provider, "DashScope");
            assert_eq!(max_bytes, 6_291_456); // 6MB limit
            assert!(estimated_bytes > max_bytes);
        }
        _ => panic!("expected RequestBodySizeExceeded error, got {err:?}"),
    }
}

#[test]
fn wire_model_strips_openai_prefix_for_default_and_local_preserves_custom_gateways() {
    assert_eq!(
        super::wire_model_for_base_url(
            "openai/gpt-4o",
            OpenAiCompatConfig::openai(),
            super::DEFAULT_OPENAI_BASE_URL,
        ),
        Cow::Borrowed("gpt-4o")
    );
    assert_eq!(
        super::wire_model_for_base_url(
            "openai/qwen2.5-coder:7b",
            OpenAiCompatConfig::openai(),
            "http://127.0.0.1:11434/v1",
        ),
        Cow::Borrowed("qwen2.5-coder:7b")
    );
    assert_eq!(
        super::wire_model_for_base_url(
            "openai/llama3.2",
            OpenAiCompatConfig::openai(),
            "http://localhost:11434/v1/chat/completions",
        ),
        Cow::Borrowed("llama3.2")
    );
    assert_eq!(
        super::wire_model_for_base_url(
            "openai/gpt-4.1-mini",
            OpenAiCompatConfig::openai(),
            "https://openrouter.ai/api/v1",
        ),
        Cow::Borrowed("openai/gpt-4.1-mini")
    );
    assert_eq!(
        super::wire_model_for_base_url(
            "openai/gpt-4.1-mini",
            OpenAiCompatConfig::openai(),
            "https://not-localhost.example.com/v1",
        ),
        Cow::Borrowed("openai/gpt-4.1-mini")
    );
}

#[test]
fn local_routing_prefix_strips_only_escape_hatch() {
    assert_eq!(
        super::strip_routing_prefix("local/Qwen/Qwen3.6-27B-FP8"),
        "Qwen/Qwen3.6-27B-FP8"
    );
    assert_eq!(
        super::wire_model_for_base_url(
            "local/Qwen/Qwen3.6-27B-FP8",
            OpenAiCompatConfig::openai(),
            "http://127.0.0.1:8000/v1",
        ),
        Cow::Borrowed("Qwen/Qwen3.6-27B-FP8")
    );
}

#[test]
fn check_request_body_size_allows_large_requests_for_openai() {
    // Create a request that exceeds DashScope's limit but is under OpenAI's 100MB limit
    let large_content = "x".repeat(10_000_000); // 10MB of content
    let request = MessageRequest {
        model: "gpt-4o".to_string(),
        max_tokens: 100,
        messages: vec![InputMessage::user_text(large_content)],
        stream: false,
        ..Default::default()
    };

    // Should pass for OpenAI (100MB limit)
    assert!(
        super::check_request_body_size(&request, OpenAiCompatConfig::openai()).is_ok(),
        "10MB request should pass for OpenAI's 100MB limit"
    );

    // Should fail for DashScope (6MB limit)
    assert!(
        super::check_request_body_size(&request, OpenAiCompatConfig::dashscope()).is_err(),
        "10MB request should fail for DashScope's 6MB limit"
    );
}

#[test]
fn provider_specific_size_limits_are_correct() {
    assert_eq!(
        OpenAiCompatConfig::dashscope().max_request_body_bytes,
        6_291_456
    ); // 6MB
    assert_eq!(
        OpenAiCompatConfig::openai().max_request_body_bytes,
        104_857_600
    ); // 100MB
    assert_eq!(OpenAiCompatConfig::xai().max_request_body_bytes, 52_428_800);
    // 50MB
}

#[test]
fn strip_routing_prefix_strips_kimi_provider_prefix() {
    // US-023: kimi prefix should be stripped for wire format
    assert_eq!(super::strip_routing_prefix("kimi/kimi-k2.5"), "kimi-k2.5");
    assert_eq!(super::strip_routing_prefix("kimi-k2.5"), "kimi-k2.5"); // no prefix, unchanged
    assert_eq!(super::strip_routing_prefix("kimi/kimi-k1.5"), "kimi-k1.5");
}
