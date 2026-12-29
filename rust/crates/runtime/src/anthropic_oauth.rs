//! Claude Pro/Max subscription login for Anthropic, via the claude.ai OAuth
//! flow (the one Claude Code uses). Lets ene bill a subscription instead of an
//! API key: the access token is sent as a bearer with the
//! `anthropic-beta: oauth-2025-04-20` header (see `api::providers::anthropic`).
//!
//! Two credential sources, tried in order by [`load_subscription`]: ene's own
//! login (stored under the ene config home) and the credentials Claude Code
//! already wrote to `~/.claude/.credentials.json` (the `claudeAiOauth` block),
//! so a user who runs Claude Code needs no separate login.
//!
//! Constants and the refresh contract follow the reference flow (client id,
//! endpoints, scopes). Refresh tokens are single-use and rotate: a refresh
//! returns a new refresh token that must be persisted, or the next refresh
//! fails. The token endpoint 429s a `claude-code/` or `Mozilla` User-Agent, so
//! a neutral one is used.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::oauth::{
    code_challenge_s256, generate_pkce_pair, generate_state, OAuthAuthorizationRequest,
    PkceChallengeMethod, PkceCodePair,
};

/// Claude Code's public OAuth client id (PKCE, no secret).
pub const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
/// The live token host first, the older console host as a fallback.
const TOKEN_URLS: [&str; 2] = [
    "https://platform.claude.com/v1/oauth/token",
    "https://console.anthropic.com/v1/oauth/token",
];
const REDIRECT_URI: &str = "https://console.anthropic.com/oauth/code/callback";
const SCOPES: [&str; 3] = ["org:create_api_key", "user:profile", "user:inference"];
/// Neutral UA: the endpoint 429s `claude-code/` and `Mozilla` user agents.
const USER_AGENT: &str = "ene";

/// A subscription token bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix epoch milliseconds the access token expires at.
    pub expires_at_ms: Option<u64>,
    pub scopes: Vec<String>,
}

impl Subscription {
    /// Whether the access token has expired (or is within `skew_ms` of it).
    #[must_use]
    pub fn is_expired(&self, skew_ms: u64) -> bool {
        match self.expires_at_ms {
            Some(expiry) => now_ms().saturating_add(skew_ms) >= expiry,
            None => false,
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The PKCE pair and state for a fresh login. Keep them to finish the exchange.
pub fn start_login() -> std::io::Result<(PkceCodePair, String)> {
    Ok((generate_pkce_pair()?, generate_state()?))
}

/// The URL to open in a browser for a fresh login. claude.ai shows a code to
/// paste back (the `code=true` parameter asks for the paste flow).
#[must_use]
pub fn authorize_url(pkce: &PkceCodePair, state: &str) -> String {
    OAuthAuthorizationRequest {
        authorize_url: AUTHORIZE_URL.to_string(),
        client_id: CLIENT_ID.to_string(),
        redirect_uri: REDIRECT_URI.to_string(),
        scopes: SCOPES.iter().map(|s| (*s).to_string()).collect(),
        state: state.to_string(),
        code_challenge: pkce.challenge.clone(),
        code_challenge_method: PkceChallengeMethod::S256,
        extra_params: BTreeMap::new(),
    }
    .with_extra_param("code", "true")
    .build_url()
}

/// claude.ai returns the code as `code#state`; split it (the state after `#`
/// overrides the one we sent, matching the reference clients).
#[must_use]
pub fn split_pasted_code(pasted: &str) -> (String, Option<String>) {
    let pasted = pasted.trim();
    match pasted.split_once('#') {
        Some((code, state)) => (code.to_string(), Some(state.to_string())),
        None => (pasted.to_string(), None),
    }
}

/// Exchanges an authorization code for tokens.
pub async fn exchange_code(
    code: &str,
    verifier: &str,
    state: &str,
) -> Result<Subscription, String> {
    let (code, pasted_state) = split_pasted_code(code);
    let state = pasted_state.unwrap_or_else(|| state.to_string());
    let body = BTreeMap::from([
        ("grant_type", "authorization_code".to_string()),
        ("code", code),
        ("state", state),
        ("client_id", CLIENT_ID.to_string()),
        ("redirect_uri", REDIRECT_URI.to_string()),
        ("code_verifier", verifier.to_string()),
    ]);
    post_token(&body).await
}

/// Refreshes an access token. The response carries a *new* refresh token; the
/// caller must persist it (the old one is now spent).
pub async fn refresh(refresh_token: &str) -> Result<Subscription, String> {
    if refresh_token.is_empty() {
        return Err("no refresh token".to_string());
    }
    let body = BTreeMap::from([
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.to_string()),
        ("client_id", CLIENT_ID.to_string()),
    ]);
    let mut result = post_token(&body).await?;
    // Keep refreshing with the same token if the server did not rotate it.
    if result.refresh_token.is_none() {
        result.refresh_token = Some(refresh_token.to_string());
    }
    Ok(result)
}

async fn post_token(body: &BTreeMap<&str, String>) -> Result<Subscription, String> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let mut last_error = String::new();
    for url in TOKEN_URLS {
        match client.post(url).form(body).send().await {
            Ok(response) => {
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                if status.is_success() {
                    return parse_token_response(&text);
                }
                // A 4xx from the live host is authoritative; do not try the
                // fallback (it would mask the real error).
                if status.is_client_error() {
                    return Err(format!("token endpoint {status}: {}", text.trim()));
                }
                last_error = format!("token endpoint {status}");
            }
            Err(e) => last_error = e.to_string(),
        }
    }
    Err(format!("could not reach the token endpoint: {last_error}"))
}

fn parse_token_response(text: &str) -> Result<Subscription, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|e| format!("bad token response: {e}"))?;
    let access_token = value
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("token response had no access_token")?
        .to_string();
    let refresh_token = value
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::to_string);
    let expires_at_ms = value
        .get("expires_in")
        .and_then(Value::as_u64)
        .map(|secs| now_ms().saturating_add(secs.saturating_mul(1000)));
    let scopes = value
        .get("scope")
        .and_then(Value::as_str)
        .map(|s| s.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();
    Ok(Subscription {
        access_token,
        refresh_token,
        expires_at_ms,
        scopes,
    })
}

/// Claude Code's credentials file (`~/.claude/.credentials.json`).
#[must_use]
pub fn claude_code_credentials_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join(".claude")
            .join(".credentials.json"),
    )
}

/// Reads the subscription token Claude Code stored, if any — the borrowed
/// source, so a Claude Code user needs no separate login.
#[must_use]
pub fn read_claude_code_credentials() -> Option<Subscription> {
    let text = std::fs::read_to_string(claude_code_credentials_path()?).ok()?;
    parse_claude_code_credentials(&text)
}

fn parse_claude_code_credentials(text: &str) -> Option<Subscription> {
    let value: Value = serde_json::from_str(text).ok()?;
    let oauth = value.get("claudeAiOauth")?;
    let access_token = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    Some(Subscription {
        access_token,
        refresh_token: oauth
            .get("refreshToken")
            .and_then(Value::as_str)
            .map(str::to_string),
        expires_at_ms: oauth.get("expiresAt").and_then(Value::as_u64),
        scopes: oauth
            .get("scopes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// Where ene stores its own subscription login (a named entry in ene's
/// credentials file), kept apart from the generic oauth credentials.
const STORE_KEY: &str = "anthropic-subscription";

/// Persists ene's own subscription login.
pub fn store_subscription(sub: &Subscription) -> std::io::Result<()> {
    let value = serde_json::json!({
        "accessToken": sub.access_token,
        "refreshToken": sub.refresh_token,
        "expiresAt": sub.expires_at_ms,
        "scopes": sub.scopes,
    });
    crate::oauth::save_credentials_entry(STORE_KEY, Some(value))
}

/// Clears ene's own subscription login (`ene auth logout`).
pub fn clear_subscription() -> std::io::Result<()> {
    crate::oauth::save_credentials_entry(STORE_KEY, None)
}

fn load_stored_subscription() -> Option<Subscription> {
    let value = crate::oauth::load_credentials_entry(STORE_KEY).ok()??;
    Some(Subscription {
        access_token: value
            .get("accessToken")
            .and_then(Value::as_str)?
            .to_string(),
        refresh_token: value
            .get("refreshToken")
            .and_then(Value::as_str)
            .map(str::to_string),
        expires_at_ms: value.get("expiresAt").and_then(Value::as_u64),
        scopes: value
            .get("scopes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// Refreshes on a scratch thread with its own runtime, so it is safe to call
/// from either a sync or an async context (credential resolution is sync).
fn blocking_refresh(refresh_token: &str) -> Result<Subscription, String> {
    let token = refresh_token.to_string();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(refresh(&token))
    })
    .join()
    .map_err(|_| "the refresh thread panicked".to_string())?
}

/// Resolves a usable subscription access token, newest-valid first: ene's own
/// login (refreshed and re-stored if expired), then the token borrowed from
/// Claude Code (used only while fresh — ene does not rotate Claude Code's).
/// `None` means no subscription is available (fall back to an API key).
#[must_use]
pub fn load_subscription() -> Option<Subscription> {
    const SKEW_MS: u64 = 60_000;
    if let Some(sub) = load_stored_subscription() {
        if !sub.is_expired(SKEW_MS) {
            return Some(sub);
        }
        if let Some(refresh_token) = &sub.refresh_token {
            if let Ok(fresh) = blocking_refresh(refresh_token) {
                let _ = store_subscription(&fresh);
                return Some(fresh);
            }
        }
    }
    read_claude_code_credentials().filter(|sub| !sub.is_expired(SKEW_MS))
}

/// A login in progress keeps its PKCE verifier and state between the two
/// `/login` steps (print the URL, then paste the code back).
const PENDING_KEY: &str = "anthropic-login-pending";

/// Records the verifier and state while the user approves the login in a
/// browser.
pub fn store_pending(verifier: &str, state: &str) -> std::io::Result<()> {
    crate::oauth::save_credentials_entry(
        PENDING_KEY,
        Some(serde_json::json!({ "verifier": verifier, "state": state })),
    )
}

/// Takes (and clears) the pending login's verifier and state.
#[must_use]
pub fn take_pending() -> Option<(String, String)> {
    let value = crate::oauth::load_credentials_entry(PENDING_KEY).ok()??;
    let verifier = value.get("verifier").and_then(Value::as_str)?.to_string();
    let state = value.get("state").and_then(Value::as_str)?.to_string();
    let _ = crate::oauth::save_credentials_entry(PENDING_KEY, None);
    Some((verifier, state))
}

/// [`complete_login`] on a scratch thread with its own runtime, for sync
/// callers (the `/login` command handler).
pub fn blocking_complete_login(
    code: &str,
    verifier: &str,
    state: &str,
) -> Result<Subscription, String> {
    let (code, verifier, state) = (code.to_string(), verifier.to_string(), state.to_string());
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(complete_login(&code, &verifier, &state))
    })
    .join()
    .map_err(|_| "the login thread panicked".to_string())?
}

/// Finishes a fresh login: exchanges the pasted code and stores the tokens.
pub async fn complete_login(
    code: &str,
    verifier: &str,
    state: &str,
) -> Result<Subscription, String> {
    let sub = exchange_code(code, verifier, state).await?;
    store_subscription(&sub).map_err(|e| format!("could not save credentials: {e}"))?;
    Ok(sub)
}

/// A valid S256 challenge for a verifier (re-exported for callers/tests).
#[must_use]
pub fn challenge_for(verifier: &str) -> String {
    code_challenge_s256(verifier)
}

#[cfg(test)]
mod tests;
