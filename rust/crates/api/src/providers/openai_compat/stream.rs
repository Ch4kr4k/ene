#[allow(clippy::wildcard_imports)]
use super::*;

#[derive(Debug)]
pub struct MessageStream {
    pub(super) request_id: Option<String>,
    pub(super) response: reqwest::Response,
    /// The reply comes from the user's `ChatGPT` plan.
    pub(super) chatgpt_plan: bool,
    pub(super) parser: OpenAiSseParser,
    pub(super) pending: VecDeque<StreamEvent>,
    pub(super) done: bool,
    pub(super) state: StreamState,
}

impl MessageStream {
    #[must_use]
    pub fn request_id(&self) -> Option<&str> {
        self.request_id.as_deref()
    }

    pub async fn next_event(&mut self) -> Result<Option<StreamEvent>, ApiError> {
        self.read_event().await.map_err(|error| {
            if self.chatgpt_plan {
                super::super::chatgpt::explain(error)
            } else {
                error
            }
        })
    }

    async fn read_event(&mut self) -> Result<Option<StreamEvent>, ApiError> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(Some(event));
            }

            if self.done {
                self.pending.extend(self.state.finish()?);
                if let Some(event) = self.pending.pop_front() {
                    return Ok(Some(event));
                }
                return Ok(None);
            }

            match self.response.chunk().await? {
                Some(chunk) => {
                    for parsed in self.parser.push(&chunk)? {
                        self.pending.extend(self.state.ingest_chunk(parsed)?);
                    }
                }
                None => {
                    let complete = |reader: &responses::Reader| reader.complete;
                    if self.chatgpt_plan && !self.parser.responses.as_ref().is_some_and(complete) {
                        return Err(ApiError::InvalidSseFrame(responses::CUT_SHORT));
                    }
                    self.done = true;
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct OpenAiSseParser {
    pub(super) buffer: Vec<u8>,
    pub(super) provider: String,
    pub(super) model: String,
    /// Set when the stream comes from the Responses API.
    pub(super) responses: Option<responses::Reader>,
}

impl OpenAiSseParser {
    pub(super) fn with_context(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            buffer: Vec::new(),
            provider: provider.into(),
            model: model.into(),
            responses: None,
        }
    }

    pub(super) fn reading_responses(mut self, on: bool) -> Self {
        self.responses = on.then(responses::Reader::default);
        self
    }

    pub(super) fn push(&mut self, chunk: &[u8]) -> Result<Vec<ChatCompletionChunk>, ApiError> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();

        while let Some(frame) = next_sse_frame(&mut self.buffer) {
            let frame = match &mut self.responses {
                Some(reader) => reader.frame(frame),
                None => frame,
            };
            if let Some(event) = parse_sse_frame(&frame, &self.provider, &self.model)? {
                events.push(event);
            }
        }

        Ok(events)
    }
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug)]
pub(super) struct StreamState {
    pub(super) model: String,
    pub(super) message_started: bool,
    pub(super) text_started: bool,
    pub(super) text_finished: bool,
    pub(super) finished: bool,
    pub(super) stop_reason: Option<String>,
    pub(super) usage: Option<Usage>,
    pub(super) tool_calls: BTreeMap<u32, ToolCallState>,
    pub(super) thinking_started: bool,
    pub(super) thinking_finished: bool,
    /// The Responses API's reasoning items, kept as the thinking block's
    /// signature.
    pub(super) reasoning_items: Vec<Value>,
    /// Moves `<think>` blocks in the reply text to the thinking block.
    pub(super) scrubber: super::super::think_scrubber::ThinkScrubber,
}

impl StreamState {
    pub(super) fn new(model: String) -> Self {
        Self {
            model,
            message_started: false,
            text_started: false,
            text_finished: false,
            finished: false,
            stop_reason: None,
            usage: None,
            tool_calls: BTreeMap::new(),
            thinking_started: false,
            thinking_finished: false,
            reasoning_items: Vec::new(),
            scrubber: super::super::think_scrubber::ThinkScrubber::new(),
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn ingest_chunk(
        &mut self,
        chunk: ChatCompletionChunk,
    ) -> Result<Vec<StreamEvent>, ApiError> {
        let mut events = Vec::new();
        if !self.message_started {
            self.message_started = true;
            events.push(StreamEvent::MessageStart(MessageStartEvent {
                message: MessageResponse {
                    id: chunk.id.clone(),
                    kind: "message".to_string(),
                    role: "assistant".to_string(),
                    content: Vec::new(),
                    model: chunk.model.clone().unwrap_or_else(|| self.model.clone()),
                    stop_reason: None,
                    stop_sequence: None,
                    stop_details: None,
                    usage: Usage {
                        input_tokens: 0,
                        cache_creation_input_tokens: 0,
                        cache_read_input_tokens: 0,
                        output_tokens: 0,
                    },
                    request_id: None,
                },
            }));
        }

        if let Some(usage) = chunk.usage {
            self.usage = Some(usage.normalized());
        }
        if let Some(progress) = chunk.prompt_progress {
            crate::report_prompt_progress(progress.processed, progress.total);
        }

        for choice in chunk.choices {
            // Handle reasoning/thinking from various provider fields
            if let Some(reasoning) = choice
                .delta
                .reasoning_content
                .filter(|value| !value.is_empty())
                .or(choice.delta.reasoning.filter(|value| !value.is_empty()))
                .or(choice
                    .delta
                    .thinking
                    .and_then(|t| t.content)
                    .filter(|value| !value.is_empty()))
            {
                self.push_thinking(&mut events, reasoning);
            }
            // Items after the first text or call have no place in the block.
            if let Some(item) = choice
                .delta
                .responses_reasoning
                .filter(|_| !self.text_started && !self.thinking_finished)
            {
                self.start_thinking(&mut events);
                self.reasoning_items.push(item);
            }

            if let Some(content) = choice.delta.content.filter(|value| !value.is_empty()) {
                for piece in self.scrubber.feed(&content) {
                    self.push_piece(&mut events, piece);
                }
            }

            if !choice.delta.tool_calls.is_empty() {
                // Text held back as a possible tag start goes out before
                // the tool calls' blocks open.
                for piece in self.scrubber.flush() {
                    self.push_piece(&mut events, piece);
                }
            }
            for tool_call in choice.delta.tool_calls {
                self.close_thinking(&mut events);
                let tool_index_offset = self.tool_index_offset();
                let state = self.tool_calls.entry(tool_call.index).or_default();
                state.apply(tool_call);
                let block_index = state.block_index(tool_index_offset);
                if !state.started {
                    if let Some(start_event) = state.start_event(tool_index_offset)? {
                        state.started = true;
                        events.push(StreamEvent::ContentBlockStart(start_event));
                    } else {
                        continue;
                    }
                }
                if let Some(delta_event) = state.delta_event(tool_index_offset) {
                    events.push(StreamEvent::ContentBlockDelta(delta_event));
                }
                if choice.finish_reason.as_deref() == Some("tool_calls") && !state.stopped {
                    state.stopped = true;
                    events.push(StreamEvent::ContentBlockStop(ContentBlockStopEvent {
                        index: block_index,
                    }));
                }
            }

            if let Some(finish_reason) = choice.finish_reason {
                self.stop_reason = Some(normalize_finish_reason(&finish_reason));
                if finish_reason == "tool_calls" {
                    let tool_index_offset = self.tool_index_offset();
                    for state in self.tool_calls.values_mut() {
                        if state.started && !state.stopped {
                            state.stopped = true;
                            events.push(StreamEvent::ContentBlockStop(ContentBlockStopEvent {
                                index: state.block_index(tool_index_offset),
                            }));
                        }
                    }
                }
            }
        }

        Ok(events)
    }

    pub(super) fn finish(&mut self) -> Result<Vec<StreamEvent>, ApiError> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;

        let mut events = Vec::new();
        for piece in self.scrubber.flush() {
            self.push_piece(&mut events, piece);
        }
        self.close_thinking(&mut events);
        if self.text_started && !self.text_finished {
            self.text_finished = true;
            events.push(StreamEvent::ContentBlockStop(ContentBlockStopEvent {
                index: self.text_block_index(),
            }));
        }

        let tool_index_offset = self.tool_index_offset();
        for state in self.tool_calls.values_mut() {
            if !state.started {
                if let Some(start_event) = state.start_event(tool_index_offset)? {
                    state.started = true;
                    events.push(StreamEvent::ContentBlockStart(start_event));
                    if let Some(delta_event) = state.delta_event(tool_index_offset) {
                        events.push(StreamEvent::ContentBlockDelta(delta_event));
                    }
                }
            }
            if state.started && !state.stopped {
                state.stopped = true;
                events.push(StreamEvent::ContentBlockStop(ContentBlockStopEvent {
                    index: state.block_index(tool_index_offset),
                }));
            }
        }

        if self.message_started {
            events.push(StreamEvent::MessageDelta(MessageDeltaEvent {
                delta: MessageDelta {
                    stop_reason: Some(
                        self.stop_reason
                            .clone()
                            .unwrap_or_else(|| "end_turn".to_string()),
                    ),
                    stop_sequence: None,
                    stop_details: None,
                },
                usage: self.usage.clone().unwrap_or(Usage {
                    input_tokens: 0,
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 0,
                    output_tokens: 0,
                }),
            }));
            events.push(StreamEvent::MessageStop(MessageStopEvent {}));
        }
        Ok(events)
    }

    pub(super) fn start_thinking(&mut self, events: &mut Vec<StreamEvent>) {
        if !self.thinking_started {
            self.thinking_started = true;
            events.push(StreamEvent::ContentBlockStart(ContentBlockStartEvent {
                index: 0,
                content_block: OutputContentBlock::Thinking {
                    thinking: String::new(),
                    signature: None,
                },
            }));
        }
    }

    pub(super) fn push_thinking(&mut self, events: &mut Vec<StreamEvent>, thinking: String) {
        self.start_thinking(events);
        events.push(StreamEvent::ContentBlockDelta(ContentBlockDeltaEvent {
            index: 0,
            delta: ContentBlockDelta::ThinkingDelta { thinking },
        }));
    }

    pub(super) fn push_piece(
        &mut self,
        events: &mut Vec<StreamEvent>,
        piece: super::super::think_scrubber::Piece,
    ) {
        match piece {
            // Thinking goes first, in block 0; a `<think>` block after the
            // text has started (or after the reasoning block was closed)
            // is dropped rather than shown.
            super::super::think_scrubber::Piece::Thinking(thinking) => {
                if !self.text_started && !self.thinking_finished {
                    self.push_thinking(events, thinking);
                }
            }
            super::super::think_scrubber::Piece::Text(content) => {
                self.close_thinking(events);
                if !self.text_started {
                    self.text_started = true;
                    events.push(StreamEvent::ContentBlockStart(ContentBlockStartEvent {
                        index: self.text_block_index(),
                        content_block: OutputContentBlock::Text {
                            text: String::new(),
                        },
                    }));
                }
                events.push(StreamEvent::ContentBlockDelta(ContentBlockDeltaEvent {
                    index: self.text_block_index(),
                    delta: ContentBlockDelta::TextDelta { text: content },
                }));
            }
        }
    }

    pub(super) fn close_thinking(&mut self, events: &mut Vec<StreamEvent>) {
        if self.thinking_started && !self.thinking_finished {
            self.thinking_finished = true;
            if let Some(signature) = responses::signature(&self.model, &self.reasoning_items) {
                events.push(StreamEvent::ContentBlockDelta(ContentBlockDeltaEvent {
                    index: 0,
                    delta: ContentBlockDelta::SignatureDelta { signature },
                }));
            }
            events.push(StreamEvent::ContentBlockStop(ContentBlockStopEvent {
                index: 0,
            }));
        }
    }

    const fn text_block_index(&self) -> u32 {
        if self.thinking_started {
            1
        } else {
            0
        }
    }

    const fn tool_index_offset(&self) -> u32 {
        if self.thinking_started {
            2
        } else {
            1
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct ToolCallState {
    pub(super) openai_index: u32,
    pub(super) id: Option<String>,
    pub(super) name: Option<String>,
    pub(super) arguments: String,
    pub(super) emitted_len: usize,
    pub(super) started: bool,
    pub(super) stopped: bool,
}

impl ToolCallState {
    pub(super) fn apply(&mut self, tool_call: DeltaToolCall) {
        self.openai_index = tool_call.index;
        if let Some(id) = tool_call.id {
            self.id = Some(id);
        }
        if let Some(name) = tool_call.function.name {
            self.name = Some(name);
        }
        if let Some(arguments) = tool_call.function.arguments {
            self.arguments.push_str(&arguments);
        }
    }

    const fn block_index(&self, offset: u32) -> u32 {
        self.openai_index + offset
    }

    #[allow(clippy::unnecessary_wraps)]
    pub(super) fn start_event(
        &self,
        offset: u32,
    ) -> Result<Option<ContentBlockStartEvent>, ApiError> {
        let Some(name) = self.name.clone() else {
            return Ok(None);
        };
        let id = self
            .id
            .clone()
            .unwrap_or_else(|| format!("tool_call_{}", self.openai_index));
        Ok(Some(ContentBlockStartEvent {
            index: self.block_index(offset),
            content_block: OutputContentBlock::ToolUse {
                id,
                name,
                input: json!({}),
            },
        }))
    }

    pub(super) fn delta_event(&mut self, offset: u32) -> Option<ContentBlockDeltaEvent> {
        if self.emitted_len >= self.arguments.len() {
            return None;
        }
        let delta = self.arguments[self.emitted_len..].to_string();
        self.emitted_len = self.arguments.len();
        Some(ContentBlockDeltaEvent {
            index: self.block_index(offset),
            delta: ContentBlockDelta::InputJsonDelta {
                partial_json: delta,
            },
        })
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ChatCompletionResponse {
    #[serde(default)]
    pub(super) id: String,
    pub(super) model: String,
    pub(super) choices: Vec<ChatChoice>,
    #[serde(default)]
    pub(super) usage: Option<OpenAiUsage>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ChatChoice {
    pub(super) message: ChatMessage,
    #[serde(default)]
    pub(super) finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ChatMessage {
    pub(super) role: String,
    #[serde(default)]
    pub(super) content: Option<String>,
    #[serde(default)]
    pub(super) reasoning_content: Option<String>,
    #[serde(default)]
    pub(super) reasoning: Option<String>,
    #[serde(default)]
    pub(super) tool_calls: Vec<ResponseToolCall>,
    /// From [`responses::completion`].
    #[serde(default)]
    pub(super) responses_reasoning: Vec<Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ResponseToolCall {
    pub(super) id: String,
    pub(super) function: ResponseToolFunction,
}

#[derive(Debug, Deserialize)]
pub(super) struct ResponseToolFunction {
    pub(super) name: String,
    pub(super) arguments: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct OpenAiUsage {
    #[serde(default)]
    pub(super) prompt_tokens: u32,
    #[serde(default)]
    pub(super) completion_tokens: u32,
    #[serde(default)]
    pub(super) prompt_tokens_details: Option<OpenAiPromptTokensDetails>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OpenAiPromptTokensDetails {
    #[serde(default)]
    pub(super) cached_tokens: u32,
}

impl OpenAiUsage {
    pub(super) fn normalized(&self) -> Usage {
        let cached_tokens = self
            .prompt_tokens_details
            .as_ref()
            .map_or(0, |details| details.cached_tokens);
        Usage {
            input_tokens: self.prompt_tokens.saturating_sub(cached_tokens),
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: cached_tokens,
            output_tokens: self.completion_tokens,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ChatCompletionChunk {
    #[serde(default)]
    pub(super) id: String,
    #[serde(default)]
    pub(super) model: Option<String>,
    #[serde(default)]
    pub(super) choices: Vec<ChunkChoice>,
    #[serde(default)]
    pub(super) usage: Option<OpenAiUsage>,
    /// llama.cpp's prompt-reading progress (`return_progress`).
    #[serde(default)]
    pub(super) prompt_progress: Option<PromptProgress>,
}

#[derive(Debug, Deserialize)]
pub(super) struct PromptProgress {
    #[serde(default)]
    pub(super) total: u64,
    #[serde(default)]
    pub(super) processed: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct ChunkChoice {
    #[serde(default)]
    pub(super) delta: ChunkDelta,
    #[serde(default)]
    pub(super) finish_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ChunkDelta {
    #[serde(default)]
    pub(super) content: Option<String>,
    /// Some providers (GLM, DeepSeek) emit reasoning in `reasoning_content`
    #[serde(default)]
    pub(super) reasoning_content: Option<String>,
    #[serde(default)]
    pub(super) reasoning: Option<String>,
    #[serde(default)]
    pub(super) thinking: Option<ThinkingDelta>,
    #[serde(default, deserialize_with = "deserialize_null_as_empty_vec")]
    pub(super) tool_calls: Vec<DeltaToolCall>,
    /// From [`responses::Reader`].
    #[serde(default)]
    pub(super) responses_reasoning: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ThinkingDelta {
    #[serde(default)]
    pub(super) content: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct DeltaToolCall {
    #[serde(default)]
    pub(super) index: u32,
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) function: DeltaFunction,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct DeltaFunction {
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ErrorEnvelope {
    pub(super) error: ErrorBody,
}

#[derive(Debug, Deserialize)]
pub(super) struct ErrorBody {
    #[serde(rename = "type")]
    pub(super) error_type: Option<String>,
    pub(super) message: Option<String>,
}
pub(super) fn normalize_response(
    model: &str,
    response: ChatCompletionResponse,
) -> Result<MessageResponse, ApiError> {
    let choice = response
        .choices
        .into_iter()
        .next()
        .ok_or(ApiError::InvalidSseFrame(
            "chat completion response missing choices",
        ))?;
    let mut content = Vec::new();
    let (inline_thinking, text) = choice
        .message
        .content
        .as_deref()
        .map(super::super::think_scrubber::split_think_blocks)
        .unwrap_or_default();
    let signature = responses::signature(model, &choice.message.responses_reasoning);
    if let Some(thinking) = choice
        .message
        .reasoning_content
        .filter(|value| !value.is_empty())
        .or(choice.message.reasoning.filter(|value| !value.is_empty()))
        .or((!inline_thinking.is_empty()).then_some(inline_thinking))
        .or(signature.is_some().then(String::new))
    {
        content.push(OutputContentBlock::Thinking {
            thinking,
            signature,
        });
    }
    if !text.is_empty() {
        content.push(OutputContentBlock::Text { text });
    }
    for tool_call in choice.message.tool_calls {
        content.push(OutputContentBlock::ToolUse {
            id: tool_call.id,
            name: tool_call.function.name,
            input: parse_tool_arguments(&tool_call.function.arguments),
        });
    }

    Ok(MessageResponse {
        id: response.id,
        kind: "message".to_string(),
        role: choice.message.role,
        content,
        model: response.model.if_empty_then(model.to_string()),
        stop_reason: choice
            .finish_reason
            .map(|value| normalize_finish_reason(&value)),
        stop_sequence: None,
        stop_details: None,
        usage: response
            .usage
            .as_ref()
            .map_or_else(Usage::default, OpenAiUsage::normalized),
        request_id: None,
    })
}

pub(super) fn parse_tool_arguments(arguments: &str) -> Value {
    serde_json::from_str(arguments)
        .ok()
        .or_else(|| crate::repair_json(arguments))
        .unwrap_or_else(|| json!({ "raw": arguments }))
}

pub(super) fn next_sse_frame(buffer: &mut Vec<u8>) -> Option<String> {
    let separator = buffer
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|position| (position, 2))
        .or_else(|| {
            buffer
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .map(|position| (position, 4))
        })?;

    let (position, separator_len) = separator;
    let frame = buffer.drain(..position + separator_len).collect::<Vec<_>>();
    let frame_len = frame.len().saturating_sub(separator_len);
    Some(String::from_utf8_lossy(&frame[..frame_len]).into_owned())
}

pub(super) fn parse_sse_frame(
    frame: &str,
    provider: &str,
    model: &str,
) -> Result<Option<ChatCompletionChunk>, ApiError> {
    let trimmed = frame.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let mut data_lines = Vec::new();
    for line in trimmed.lines() {
        if line.starts_with(':') {
            continue;
        }
        if let Some(data) = line.strip_prefix("data:") {
            data_lines.push(data.trim_start());
        }
    }
    // If no SSE data lines found, check if the entire frame is raw JSON (error or otherwise)
    if data_lines.is_empty() {
        // Detect raw JSON error response (not SSE-framed)
        if let Ok(raw) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(err_obj) = raw.get("error").filter(|error| !error.is_null()) {
                let msg = err_obj
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("provider returned an error")
                    .to_string();
                let code = err_obj
                    .get("code")
                    .and_then(serde_json::Value::as_u64)
                    .map(|c| c as u16);
                let status = reqwest::StatusCode::from_u16(code.unwrap_or(500))
                    .unwrap_or(reqwest::StatusCode::INTERNAL_SERVER_ERROR);
                return Err(ApiError::Api {
                    status,
                    error_type: err_obj
                        .get("type")
                        .and_then(|t| t.as_str())
                        .map(str::to_owned),
                    message: Some(msg),
                    request_id: None,
                    body: trimmed.chars().take(500).collect(),
                    retryable: false,
                    suggested_action: suggested_action_for_status(status),
                    retry_after: None,
                });
            }
        }
        // Detect HTML responses
        if trimmed.starts_with('<') || trimmed.starts_with("<!") {
            return Err(ApiError::Api {
                status: reqwest::StatusCode::BAD_REQUEST,
                error_type: Some("invalid_response".to_string()),
                message: Some(
                    "provider returned HTML instead of JSON (check endpoint URL)".to_string(),
                ),
                request_id: None,
                body: trimmed.chars().take(200).collect(),
                retryable: false,
                suggested_action: Some("verify the API endpoint URL is correct".to_string()),
                retry_after: None,
            });
        }
        return Ok(None);
    }
    let payload = data_lines.join("\n");
    if payload == "[DONE]" {
        return Ok(None);
    }
    // Some backends embed an error object in a data: frame instead of using an
    // HTTP error status. Surface the error message directly rather than letting
    // ChatCompletionChunk deserialization fail with a cryptic 'missing field' error.
    if let Ok(raw) = serde_json::from_str::<serde_json::Value>(&payload) {
        if let Some(err_obj) = raw.get("error").filter(|error| !error.is_null()) {
            let msg = err_obj
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("provider returned an error in stream")
                .to_string();
            let code = err_obj
                .get("code")
                .and_then(serde_json::Value::as_u64)
                .map(|c| c as u16);
            let status = reqwest::StatusCode::from_u16(code.unwrap_or(400))
                .unwrap_or(reqwest::StatusCode::BAD_REQUEST);
            return Err(ApiError::Api {
                status,
                error_type: err_obj
                    .get("type")
                    .and_then(|t| t.as_str())
                    .map(str::to_owned),
                message: Some(msg),
                request_id: None,
                body: payload.clone(),
                retryable: false,
                suggested_action: suggested_action_for_status(status),
                retry_after: None,
            });
        }
    }
    // Detect HTML or other non-JSON responses early for better error messages
    let trimmed_payload = payload.trim();
    if trimmed_payload.starts_with('<') || trimmed_payload.starts_with("<!") {
        return Err(ApiError::Api {
            status: reqwest::StatusCode::BAD_REQUEST,
            error_type: Some("invalid_response".to_string()),
            message: Some(
                "provider returned HTML instead of JSON (check endpoint URL)".to_string(),
            ),
            request_id: None,
            body: payload.chars().take(200).collect(),
            retryable: false,
            suggested_action: Some("verify the API endpoint URL is correct".to_string()),
            retry_after: None,
        });
    }
    serde_json::from_str::<ChatCompletionChunk>(&payload)
        .map(Some)
        .map_err(|error| ApiError::json_deserialize(provider, model, &payload, error))
}

#[cfg(test)]
mod tests {
    use super::parse_sse_frame;

    #[test]
    fn a_chunk_whose_error_is_null_is_a_normal_chunk() {
        let chunk = |error: &str| {
            format!(
                r#"data: {{"id":"1","error":{error},"model":"m","choices":[{{"index":0,"delta":{{"content":"hi"}}}}]}}"#
            )
        };
        assert!(parse_sse_frame(&chunk("null"), "p", "m").unwrap().is_some());
        let error = parse_sse_frame(&chunk(r#"{"message":"no credit"}"#), "p", "m").unwrap_err();
        assert!(error.to_string().contains("no credit"), "{error}");
    }
}
