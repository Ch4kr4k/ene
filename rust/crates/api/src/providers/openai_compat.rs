use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::http_client::{build_http_client_for_local_server, shared_http_client};
use crate::types::{
    ContentBlockDelta, ContentBlockDeltaEvent, ContentBlockStartEvent, ContentBlockStopEvent,
    InputContentBlock, InputMessage, MessageDelta, MessageDeltaEvent, MessageRequest,
    MessageResponse, MessageStartEvent, MessageStopEvent, OutputContentBlock, StreamEvent,
    ToolChoice, ToolDefinition, ToolResultContentBlock, Usage,
};

use super::{preflight_message_request, resolve_model_alias, responses, Provider, ProviderFuture};

mod request;
#[allow(unused_imports)]
pub use request::*;

mod stream;
#[allow(unused_imports)]
pub use stream::*;

pub const DEFAULT_XAI_BASE_URL: &str = "https://api.x.ai/v1";
pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_DASHSCOPE_BASE_URL: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
const REQUEST_ID_HEADER: &str = "request-id";
const ALT_REQUEST_ID_HEADER: &str = "x-request-id";
const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(128);
const DEFAULT_MAX_RETRIES: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenAiCompatConfig {
    pub provider_name: &'static str,
    pub api_key_env: &'static str,
    pub base_url_env: &'static str,
    pub default_base_url: &'static str,
    /// Maximum request body size in bytes. Provider-specific limits:
    /// - `DashScope`: 6MB (`6_291_456` bytes) - observed in dogfood testing
    /// - `OpenAI`: 100MB (`104_857_600` bytes)
    /// - `xAI`: 50MB (`52_428_800` bytes)
    pub max_request_body_bytes: usize,
}

const XAI_ENV_VARS: &[&str] = &["XAI_API_KEY"];
const OPENAI_ENV_VARS: &[&str] = &["OPENAI_API_KEY"];
const DASHSCOPE_ENV_VARS: &[&str] = &["DASHSCOPE_API_KEY"];

// Provider-specific request body size limits in bytes
const XAI_MAX_REQUEST_BODY_BYTES: usize = 52_428_800; // 50MB
const OPENAI_MAX_REQUEST_BODY_BYTES: usize = 104_857_600; // 100MB
const DASHSCOPE_MAX_REQUEST_BODY_BYTES: usize = 6_291_456; // 6MB (observed limit in dogfood)

pub const OLLAMA_CONFIG: OpenAiCompatConfig = OpenAiCompatConfig {
    provider_name: "Ollama",
    api_key_env: "OLLAMA_HOST",
    base_url_env: "OLLAMA_HOST",
    default_base_url: "http://127.0.0.1:11434/v1",
    max_request_body_bytes: 104_857_600,
};

impl OpenAiCompatConfig {
    #[must_use]
    pub const fn xai() -> Self {
        Self {
            provider_name: "xAI",
            api_key_env: "XAI_API_KEY",
            base_url_env: "XAI_BASE_URL",
            default_base_url: DEFAULT_XAI_BASE_URL,
            max_request_body_bytes: XAI_MAX_REQUEST_BODY_BYTES,
        }
    }

    #[must_use]
    pub const fn openai() -> Self {
        Self {
            provider_name: "OpenAI",
            api_key_env: "OPENAI_API_KEY",
            base_url_env: "OPENAI_BASE_URL",
            default_base_url: DEFAULT_OPENAI_BASE_URL,
            max_request_body_bytes: OPENAI_MAX_REQUEST_BODY_BYTES,
        }
    }

    /// Alibaba `DashScope` compatible-mode endpoint (Qwen family models).
    /// Uses the OpenAI-compatible REST shape at /compatible-mode/v1.
    /// Requested via Discord #clawcode-get-help: native Alibaba API for
    /// higher rate limits than going through `OpenRouter`.
    #[must_use]
    pub const fn dashscope() -> Self {
        Self {
            provider_name: "DashScope",
            api_key_env: "DASHSCOPE_API_KEY",
            base_url_env: "DASHSCOPE_BASE_URL",
            default_base_url: DEFAULT_DASHSCOPE_BASE_URL,
            max_request_body_bytes: DASHSCOPE_MAX_REQUEST_BODY_BYTES,
        }
    }

    #[must_use]
    pub fn credential_env_vars(self) -> &'static [&'static str] {
        match self.provider_name {
            "xAI" => XAI_ENV_VARS,
            "OpenAI" => OPENAI_ENV_VARS,
            "DashScope" => DASHSCOPE_ENV_VARS,
            name => super::hosted::all_hosted_providers()
                .find(|hosted| hosted.config.provider_name == name)
                .map_or(&[], |hosted| hosted.credential_env_vars),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenAiCompatClient {
    http: reqwest::Client,
    api_key: String,
    /// Send the saved OpenCode account's token instead of `api_key`. It is
    /// read per request, since it expires during long sessions.
    opencode_account: bool,
    /// The conversation, named to providers that route by it (`OpenCode`).
    session_id: Option<String>,
    config: OpenAiCompatConfig,
    base_url: String,
    max_retries: u32,
    initial_backoff: Duration,
    max_backoff: Duration,
    /// See [`Self::claude_client`].
    claude_history_edited: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// The API that serves a request.
struct Route {
    base_url: String,
    /// The Responses API instead of chat completions.
    responses: bool,
    /// The `OpenCode` workspace the request was approved for, and the model.
    approved_for: Option<(super::opencode_billing::Scope, String)>,
}

impl OpenAiCompatClient {
    /// Whether requests go through the user's `ChatGPT` plan.
    fn on_chatgpt_plan(&self) -> bool {
        self.config.api_key_env == super::chatgpt::SIGN_IN_ONLY
    }

    const fn config(&self) -> OpenAiCompatConfig {
        self.config
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }
    #[must_use]
    pub fn new(api_key: impl Into<String>, config: OpenAiCompatConfig) -> Self {
        Self {
            http: shared_http_client(),
            api_key: api_key.into(),
            opencode_account: false,
            session_id: None,
            config,
            base_url: read_base_url(config),
            max_retries: DEFAULT_MAX_RETRIES,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            claude_history_edited: std::sync::Arc::default(),
        }
    }

    pub fn from_env(config: OpenAiCompatConfig) -> Result<Self, ApiError> {
        let base_url = read_base_url(config);
        if config.api_key_env == super::chatgpt::SIGN_IN_ONLY {
            if !super::chatgpt::account_serves(&base_url) {
                return Err(ApiError::missing_credentials_with_hint(
                    config.provider_name,
                    config.credential_env_vars(),
                    "Run /login in ene and pick ChatGPT to sign in with your browser.",
                ));
            }
            return Ok(Self::new("", config).with_base_url(base_url));
        }
        let mut opencode_account = false;
        let api_key = match read_env_non_empty(config.api_key_env)? {
            Some(api_key) => api_key,
            None if super::opencode::account_serves(config.api_key_env, &base_url) => {
                opencode_account = true;
                String::new()
            }
            None if config.provider_name == "OpenAI"
                && is_local_openai_compatible_base_url(&base_url) =>
            {
                "local-dev-token".to_string()
            }
            None => {
                return Err(ApiError::missing_credentials(
                    config.provider_name,
                    config.credential_env_vars(),
                ));
            }
        };
        let mut client = Self::new(api_key, config);
        client.opencode_account = opencode_account;
        let client = if is_local_openai_compatible_base_url(&base_url) {
            client.with_http_client(build_http_client_for_local_server())
        } else {
            client
        };
        Ok(client.with_base_url(base_url))
    }
    /// A client for `local/` models. `ENE_LOCAL_BASE_URL` (with an optional
    /// `ENE_LOCAL_API_KEY`) points them at a local or self-hosted server
    /// while `OPENAI_BASE_URL` / `OPENAI_API_KEY` keep serving `gpt-` models,
    /// so both work side by side. Without it, `local/` models use the OpenAI
    /// variables as before. The OpenAI key is never sent to the local server.
    pub fn from_local_env() -> Result<Self, ApiError> {
        let Some(base_url) = read_env_non_empty("ENE_LOCAL_BASE_URL")? else {
            return Self::from_env(OpenAiCompatConfig::openai());
        };
        let local = is_local_openai_compatible_base_url(&base_url);
        let api_key = match read_env_non_empty("ENE_LOCAL_API_KEY")? {
            Some(api_key) => api_key,
            None if local => "local-dev-token".to_string(),
            None => {
                return Err(ApiError::missing_credentials(
                    "local OpenAI-compatible server",
                    &["ENE_LOCAL_API_KEY"],
                ));
            }
        };
        let client = Self::new(api_key, OpenAiCompatConfig::openai());
        let client = if local {
            client.with_http_client(build_http_client_for_local_server())
        } else {
            client
        };
        Ok(client.with_base_url(base_url))
    }

    /// Create an Ollama client from `OLLAMA_HOST` env var.
    /// Ollama requires no API key; a placeholder is used for the Authorization header.
    pub fn from_ollama_env() -> Option<Self> {
        let host =
            std::env::var("OLLAMA_HOST").unwrap_or_else(|_| "http://127.0.0.1:11434".to_string());
        let base_url = format!("{}/v1", host.trim_end_matches('/'));
        Some(Self {
            http: build_http_client_for_local_server(),
            api_key: "ollama".to_string(),
            opencode_account: false,
            session_id: None,
            config: OLLAMA_CONFIG,
            base_url,
            max_retries: DEFAULT_MAX_RETRIES,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            claude_history_edited: std::sync::Arc::default(),
        })
    }

    /// Signed in with the saved `OpenCode` account, wherever it is from.
    #[cfg(test)]
    pub(crate) fn for_opencode_account(config: OpenAiCompatConfig) -> Self {
        let mut client = Self::new("", config);
        client.opencode_account = true;
        client
    }

    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    #[must_use]
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    #[must_use]
    pub fn with_http_client(mut self, http: reqwest::Client) -> Self {
        self.http = http;
        self
    }

    #[must_use]
    pub fn with_retry_policy(
        mut self,
        max_retries: u32,
        initial_backoff: Duration,
        max_backoff: Duration,
    ) -> Self {
        self.max_retries = max_retries;
        self.initial_backoff = initial_backoff;
        self.max_backoff = max_backoff;
        self
    }

    /// Replace the internal HTTP client with one that respects the given
    /// timeout configuration.
    #[must_use]
    pub fn with_timeout(mut self, timeout: &crate::http_client::TimeoutConfig) -> Self {
        self.http = crate::http_client::build_http_client_with_opts(
            &crate::http_client::ProxyConfig::from_env(),
            timeout,
        )
        .unwrap_or_else(|_| reqwest::Client::new());
        self
    }

    pub async fn send_message(
        &self,
        request: &MessageRequest,
    ) -> Result<MessageResponse, ApiError> {
        let original_model = request.model.clone();
        let canonical = resolve_model_alias(&request.model);

        let mut request = MessageRequest {
            stream: false,
            ..crate::deferred_tools::without(request).into_owned()
        };
        request.model = canonical;

        preflight_message_request(&request)?;
        let route = self.route(&request.model).await?;
        let response = self.send_with_retry(&request, &route).await?;
        let request_id = request_id_from_headers(response.headers());
        let mut body = response.text().await.map_err(ApiError::from)?;
        if self.on_chatgpt_plan() {
            // It only streams.
            body = match responses::collected(&body) {
                Some(response) => responses::completion(&response).to_string(),
                None => return Err(ApiError::InvalidSseFrame(responses::CUT_SHORT)),
            };
        } else if route.responses {
            if let Ok(raw) = serde_json::from_str::<Value>(&body) {
                body = responses::completion(&raw).to_string();
            }
        }
        if let Ok(raw) = serde_json::from_str::<serde_json::Value>(&body) {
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
                let error = ApiError::Api {
                    status: reqwest::StatusCode::from_u16(code.unwrap_or(400))
                        .unwrap_or(reqwest::StatusCode::BAD_REQUEST),
                    error_type: err_obj
                        .get("type")
                        .and_then(|t| t.as_str())
                        .map(str::to_owned),
                    message: Some(msg),
                    request_id,
                    body,
                    retryable: false,
                    suggested_action: suggested_action_for_status(
                        reqwest::StatusCode::from_u16(code.unwrap_or(400))
                            .unwrap_or(reqwest::StatusCode::BAD_REQUEST),
                    ),
                    retry_after: None,
                };
                return Err(self.explained(error));
            }
        }
        let payload = serde_json::from_str::<ChatCompletionResponse>(&body).map_err(|error| {
            ApiError::json_deserialize(self.config.provider_name, &original_model, &body, error)
        })?;
        let mut normalized = normalize_response(&request.model, payload)?;
        if normalized.request_id.is_none() {
            normalized.request_id = request_id;
        }
        normalized.model = original_model;
        Ok(normalized)
    }

    pub async fn stream_message(
        &self,
        request: &MessageRequest,
    ) -> Result<MessageStream, ApiError> {
        let original_model = request.model.clone();
        let canonical = resolve_model_alias(&request.model);

        let mut streaming_request = crate::deferred_tools::without(request)
            .into_owned()
            .with_streaming();
        streaming_request.model = canonical;

        preflight_message_request(&streaming_request)?;
        let route = self.route(&streaming_request.model).await?;
        let response = self.send_with_retry(&streaming_request, &route).await?;

        Ok(MessageStream {
            request_id: request_id_from_headers(response.headers()),
            response,
            chatgpt_plan: self.on_chatgpt_plan(),
            parser: OpenAiSseParser::with_context(
                self.config.provider_name,
                original_model.clone(),
            )
            .reading_responses(route.responses),
            pending: VecDeque::new(),
            done: false,
            state: StreamState::new(original_model),
        })
    }

    /// A client for `model` when it is a Claude model `OpenCode` serves with
    /// Anthropic's own API. Its chat completions serve Claude too, but
    /// without prompt caching (every step paid for the whole conversation
    /// again) and without handing back the model's thinking.
    pub(crate) async fn claude_client(
        &self,
        model: &str,
    ) -> Result<Option<super::anthropic::AnthropicClient>, ApiError> {
        if !self.on_managed_opencode() {
            return Ok(None);
        }
        let model = resolve_model_alias(model);
        let id = wire_model_for_base_url(&model, self.config, &self.base_url);
        if super::claude::traits(&id).is_none() {
            return Ok(None);
        }
        let key = (!self.opencode_account).then_some(self.api_key.as_str());
        let approved = super::opencode_billing::approve(&id, key).await?;
        let catalog_id = super::opencode::catalog_id(approved.go);
        if super::catalog::uses_messages_api(catalog_id, &id) == Some(false) {
            return Ok(None);
        }
        let auth = key.map_or(super::anthropic::AuthSource::None, |key| {
            super::anthropic::AuthSource::ApiKey(key.to_string())
        });
        let access = super::anthropic::OpenCodeAccess {
            account: self
                .opencode_account
                .then(|| (approved.scope, id.to_string())),
            session_id: self.session_id.clone(),
        };
        Ok(Some(
            super::anthropic::AnthropicClient::from_auth(auth)
                .with_base_url(super::opencode::inference_url(approved.go, true))
                .with_retry_policy(self.max_retries, self.initial_backoff, self.max_backoff)
                .through_opencode(access, std::sync::Arc::clone(&self.claude_history_edited)),
        ))
    }

    /// Whether `OpenCode` itself answers, not a base URL of the user's own,
    /// which is used as it is.
    fn on_managed_opencode(&self) -> bool {
        self.config.api_key_env == super::opencode::API_KEY_ENV
            && self.base_url == self.config.default_base_url
    }

    /// Where requests for `model` go: `OpenCode` has an API for its
    /// subscription and one for its balance, and serves some models better
    /// through the Responses API.
    async fn route(&self, model: &str) -> Result<Route, ApiError> {
        let mut route = Route {
            base_url: self.base_url.clone(),
            responses: self.on_chatgpt_plan(),
            approved_for: None,
        };
        if self.config.api_key_env == super::opencode::API_KEY_ENV {
            let id = wire_model_for_base_url(model, self.config, &self.base_url);
            let mut go = false;
            if self.on_managed_opencode() {
                let key = (!self.opencode_account).then_some(self.api_key.as_str());
                let approved = super::opencode_billing::approve(&id, key).await?;
                go = approved.go;
                route.base_url = super::opencode::inference_url(go, false);
                route.approved_for = Some((approved.scope, id.to_string()));
            }
            route.responses =
                super::catalog::uses_responses_api(super::opencode::catalog_id(go), &id);
        }
        Ok(route)
    }

    fn explained(&self, error: ApiError) -> ApiError {
        if self.on_chatgpt_plan() {
            super::chatgpt::explain(error)
        } else {
            error
        }
    }

    async fn send_with_retry(
        &self,
        request: &MessageRequest,
        route: &Route,
    ) -> Result<reqwest::Response, ApiError> {
        let mut attempts = 0;

        let last_error = loop {
            attempts += 1;
            let retryable_error = match self.send_raw_request(request, route).await {
                Ok(response) => match expect_success(response)
                    .await
                    .map_err(|error| self.explained(error))
                {
                    Ok(response) => return Ok(response),
                    Err(error) if error.is_retryable() && attempts <= self.max_retries + 1 => error,
                    Err(error) => return Err(error),
                },
                Err(error) if error.is_retryable() && attempts <= self.max_retries + 1 => error,
                Err(error) => return Err(error),
            };

            let local = request::is_local_openai_compatible_base_url(&route.base_url);
            if attempts > self.max_retries
                || crate::retry::is_hopeless(local, attempts, &retryable_error)
            {
                break retryable_error;
            }

            let delay = if let Some(retry_after) = retryable_error.retry_after() {
                retry_after
            } else {
                self.jittered_backoff_for_attempt(attempts)?
            };
            crate::retry::announce(delay, attempts, self.max_retries, &retryable_error);
            tokio::time::sleep(delay).await;
        };

        Err(ApiError::RetriesExhausted {
            attempts,
            last_error: Box::new(last_error),
        })
    }

    async fn send_raw_request(
        &self,
        request: &MessageRequest,
        route: &Route,
    ) -> Result<reqwest::Response, ApiError> {
        // Pre-flight check: verify request body size against provider limits
        check_request_body_size_for_base_url(request, self.config(), &route.base_url)?;

        let (endpoint, body) = if route.responses {
            let body = build_request_body(request, self.config(), &route.base_url, true);
            (
                responses::endpoint(&route.base_url),
                responses::request(body),
            )
        } else {
            (
                chat_completions_endpoint(&route.base_url),
                build_request_body(request, self.config(), &route.base_url, false),
            )
        };
        let post = self
            .http
            .post(endpoint)
            .header("content-type", "application/json");
        let mut post = if self.on_chatgpt_plan() {
            let session = self.session_id.as_deref();
            let body = super::chatgpt::fit_body(body, session);
            super::chatgpt::with_body(post, &body, session)?
        } else {
            post.json(&body)
        };
        for (header_name, header_value) in crate::custom_headers::helper_headers() {
            post = post.header(header_name, header_value);
        }
        let post = if self.config.api_key_env == super::opencode::API_KEY_ENV {
            super::opencode::identify(post, self.session_id.as_deref())
        } else {
            post
        };
        if self.opencode_account {
            return match &route.approved_for {
                Some((scope, model)) => super::opencode::send_approved(post, scope, model).await,
                None => super::opencode::send_with_account(post).await,
            };
        }
        if self.on_chatgpt_plan() {
            return super::chatgpt::send_with_account(post).await;
        }
        crate::http_client::send(post.bearer_auth(&self.api_key))
            .await
            .map_err(ApiError::from)
    }

    fn backoff_for_attempt(&self, attempt: u32) -> Result<Duration, ApiError> {
        let Some(multiplier) = 1_u32.checked_shl(attempt.saturating_sub(1)) else {
            return Err(ApiError::BackoffOverflow {
                attempt,
                base_delay: self.initial_backoff,
            });
        };
        Ok(self
            .initial_backoff
            .checked_mul(multiplier)
            .map_or(self.max_backoff, |delay| delay.min(self.max_backoff)))
    }

    fn jittered_backoff_for_attempt(&self, attempt: u32) -> Result<Duration, ApiError> {
        let base = self.backoff_for_attempt(attempt)?;
        Ok(base + jitter_for_base(base))
    }
}

/// Process-wide counter that guarantees distinct jitter samples even when
/// the system clock resolution is coarser than consecutive retry sleeps.
static JITTER_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns a random additive jitter in `[0, base]` to decorrelate retries
/// Deserialize a JSON field as a `Vec<T>`, treating an explicit `null` value
/// the same as a missing field (i.e. as an empty vector).
/// Some OpenAI-compatible providers emit `"tool_calls": null` instead of
/// omitting the field or using `[]`, which serde's `#[serde(default)]` alone
/// does not tolerate — `default` only handles absent keys, not null values.
fn deserialize_null_as_empty_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

/// from multiple concurrent clients. Entropy is drawn from the nanosecond
/// wall clock mixed with a monotonic counter and run through a splitmix64
/// finalizer; adequate for retry jitter (no cryptographic requirement).
fn jitter_for_base(base: Duration) -> Duration {
    let base_nanos = u64::try_from(base.as_nanos()).unwrap_or(u64::MAX);
    if base_nanos == 0 {
        return Duration::ZERO;
    }
    let raw_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
        });
    let tick = JITTER_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut mixed = raw_nanos
        .wrapping_add(tick)
        .wrapping_add(0x9E37_79B9_7F4A_7C15);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    mixed ^= mixed >> 31;
    let jitter_nanos = mixed % base_nanos.saturating_add(1);
    Duration::from_nanos(jitter_nanos)
}

impl Provider for OpenAiCompatClient {
    type Stream = MessageStream;

    fn send_message<'a>(
        &'a self,
        request: &'a MessageRequest,
    ) -> ProviderFuture<'a, MessageResponse> {
        Box::pin(async move { self.send_message(request).await })
    }

    fn stream_message<'a>(
        &'a self,
        request: &'a MessageRequest,
    ) -> ProviderFuture<'a, Self::Stream> {
        Box::pin(async move { self.stream_message(request).await })
    }
}

fn read_env_non_empty(key: &str) -> Result<Option<String>, ApiError> {
    match std::env::var(key) {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Ok(_) | Err(std::env::VarError::NotPresent) => {
            Ok(super::dotenv_value(key).or_else(|| super::hosted::custom_api_key(key)))
        }
        Err(error) => Err(ApiError::from(error)),
    }
}

#[must_use]
pub fn has_api_key(key: &str) -> bool {
    read_env_non_empty(key)
        .ok()
        .and_then(std::convert::identity)
        .is_some()
}

#[must_use]
pub fn read_base_url(config: OpenAiCompatConfig) -> String {
    std::env::var(config.base_url_env).unwrap_or_else(|_| config.default_base_url.to_string())
}

fn chat_completions_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

fn request_id_from_headers(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get(REQUEST_ID_HEADER)
        .or_else(|| headers.get(ALT_REQUEST_ID_HEADER))
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

async fn expect_success(response: reqwest::Response) -> Result<reqwest::Response, ApiError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    let headers = response.headers().clone();
    let request_id = request_id_from_headers(&headers);
    let body = response.text().await.unwrap_or_default();
    let parsed_error = serde_json::from_str::<ErrorEnvelope>(&body).ok();
    let retry_after = parse_retry_after(&headers, status);
    let retryable = is_retryable_status(status) && ApiError::lifts_soon(retry_after);

    let suggested_action = suggested_action_for_status(status);

    Err(ApiError::Api {
        status,
        error_type: parsed_error
            .as_ref()
            .and_then(|error| error.error.error_type.clone()),
        message: parsed_error
            .as_ref()
            .and_then(|error| error.error.message.clone()),
        request_id,
        body,
        retryable,
        suggested_action,
        retry_after,
    })
}

fn parse_retry_after(
    headers: &reqwest::header::HeaderMap,
    status: reqwest::StatusCode,
) -> Option<std::time::Duration> {
    if status != reqwest::StatusCode::TOO_MANY_REQUESTS {
        return None;
    }
    headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .map(std::time::Duration::from_secs)
}

const fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 409 | 429 | 500 | 502 | 503 | 504)
}

/// Some providers return HTTP 400 with an unparseable body when a gateway
/// or proxy flakes (e.g. "HTTP 400 from backend (no parseable body)").
/// These are transient network blips, not actual bad requests, and should
/// be retried.
fn is_retryable_400(status: reqwest::StatusCode, body: &str) -> bool {
    if status != reqwest::StatusCode::BAD_REQUEST {
        return false;
    }
    let lowered = body.to_ascii_lowercase();
    lowered.contains("no parseable body")
        || lowered.contains("connection reset")
        || lowered.contains("broken pipe")
        || lowered.contains("empty reply from server")
}

/// Generate a suggested user action based on the HTTP status code and error context.
/// This provides actionable guidance when API requests fail.
fn suggested_action_for_status(status: reqwest::StatusCode) -> Option<String> {
    match status.as_u16() {
        401 => Some("Check API key is set correctly and has not expired".to_string()),
        403 => Some("Verify API key has required permissions for this operation".to_string()),
        413 => Some("Reduce prompt size or context window before retrying".to_string()),
        429 => Some("Wait a moment before retrying; consider reducing request rate".to_string()),
        500 => Some("Provider server error - retry after a brief wait".to_string()),
        502..=504 => Some("Provider gateway error - retry after a brief wait".to_string()),
        _ => None,
    }
}

fn normalize_finish_reason(value: &str) -> String {
    match value {
        "stop" => "end_turn",
        "tool_calls" => "tool_use",
        other => other,
    }
    .to_string()
}

trait StringExt {
    fn if_empty_then(self, fallback: String) -> String;
}

impl StringExt for String {
    fn if_empty_then(self, fallback: String) -> String {
        if self.is_empty() {
            fallback
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests;
