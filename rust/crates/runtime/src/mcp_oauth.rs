//! Browser sign-in (OAuth 2.1) for remote MCP servers, as the MCP
//! authorization spec describes it:
//!
//! 1. the server's 401 names its protected-resource metadata, which names
//!    its authorization server, whose metadata names the endpoints;
//! 2. ene registers itself there (unless the config has a `clientId`);
//! 3. the user signs in in the browser, which comes back to a listener on
//!    this machine with a code (PKCE and `state` bind it to this sign-in);
//! 4. the tokens go to `~/.ene/credentials.json`, by server name and URL, so
//!    a token is never sent to another address. They are refreshed when
//!    they expire.
//!
//! Error texts never hold tokens, codes or secrets.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{ACCEPT, CONTENT_TYPE, WWW_AUTHENTICATE};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::config::{McpOAuthConfig, McpServerConfig};
use crate::oauth::{
    generate_pkce_pair, generate_state, load_credentials_entry, loopback_redirect_uri,
    parse_oauth_callback_request_target, save_credentials_entry,
};

/// How long a sign-in waits for the user.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
/// A token this close to its end is refreshed first.
const REFRESH_AHEAD_SECS: u64 = 60;
const ENTRY: &str = "mcpOAuth";

/// A sign-in to one server, as kept in `credentials.json`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignIn {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    expires_at: Option<u64>,
    token_endpoint: String,
    client: OAuthClient,
    resource: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthClient {
    id: String,
    #[serde(default)]
    secret: Option<String>,
    /// The secret goes in the `Authorization` header, not in the form.
    #[serde(default)]
    basic: bool,
}

/// What the servers' metadata said.
#[derive(Debug)]
struct Endpoints {
    authorize: Url,
    token: Url,
    register: Option<Url>,
    resource: String,
    scopes: Vec<String>,
}

/// Set by a sign-in or sign-out: the session's MCP connections are stale.
static CHANGED: AtomicBool = AtomicBool::new(false);

/// Whether someone signed in or out since the last call.
pub fn take_changed() -> bool {
    CHANGED.swap(false, Ordering::Relaxed)
}

/// The URL and OAuth settings of a configured server that can be signed in
/// to (an HTTP one).
pub fn sign_in_target(config: &McpServerConfig) -> Result<(String, McpOAuthConfig), String> {
    match config {
        McpServerConfig::Http(remote) | McpServerConfig::Sse(remote) => Ok((
            remote.url.clone(),
            remote.oauth.clone().unwrap_or(McpOAuthConfig {
                client_id: None,
                callback_port: None,
                auth_server_metadata_url: None,
                xaa: None,
            }),
        )),
        _ => Err("only MCP servers with an http URL have a browser sign-in".to_string()),
    }
}

/// Signs in to `server`: `open` gets the address to show and open in the
/// browser, then this waits for the user, at most `timeout`. `stop` ends the
/// wait early.
pub async fn sign_in(
    server: &str,
    url: &str,
    config: &McpOAuthConfig,
    timeout: Duration,
    open: impl FnOnce(&str),
    stop: impl Fn() -> bool,
) -> Result<(), String> {
    let http = client()?;
    let endpoints = discover(&http, url, config).await?;
    let listener = TcpListener::bind(("127.0.0.1", config.callback_port.unwrap_or(0)))
        .await
        .map_err(|error| format!("cannot listen for the browser's answer: {error}"))?;
    let port = listener.local_addr().map_err(text)?.port();
    let redirect = loopback_redirect_uri(port);
    let oauth_client = match (&config.client_id, &endpoints.register) {
        (Some(id), _) => OAuthClient {
            id: id.clone(),
            secret: None,
            basic: false,
        },
        (None, Some(register)) => register_client(&http, register, &redirect, &endpoints).await?,
        (None, None) => {
            return Err(format!(
                "`{server}` does not let programs register themselves: create an OAuth client on its site and set `oauth.clientId` (and `oauth.callbackPort`) for it in the MCP settings"
            ))
        }
    };

    let pkce = generate_pkce_pair().map_err(text)?;
    let state = generate_state().map_err(text)?;
    let mut authorize = endpoints.authorize.clone();
    {
        let mut query = authorize.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &oauth_client.id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("state", &state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", pkce.challenge_method.as_str())
            .append_pair("resource", &endpoints.resource);
        if !endpoints.scopes.is_empty() {
            query.append_pair("scope", &endpoints.scopes.join(" "));
        }
    }
    open(authorize.as_str());

    let stopped = async {
        while !stop() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let code = tokio::select! {
        code = wait_for_code(&listener, &state) => code?,
        () = stopped => return Err("sign-in cancelled".to_string()),
        () = tokio::time::sleep(timeout) => {
            return Err(format!("nobody signed in to `{server}` within {} seconds", timeout.as_secs()))
        }
    };

    let form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code),
        ("redirect_uri", redirect),
        ("code_verifier", pkce.verifier),
        ("resource", endpoints.resource.clone()),
    ];
    let tokens = request_tokens(&http, &endpoints.token, &oauth_client, form)
        .await
        .map_err(|error| error.message)?;
    store(
        server,
        url,
        Some(&SignIn {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: expiry(tokens.expires_in),
            token_endpoint: endpoints.token.to_string(),
            client: oauth_client,
            resource: endpoints.resource,
        }),
    )?;
    crate::set_mcp_session_token(server, None);
    CHANGED.store(true, Ordering::Relaxed);
    Ok(())
}

/// Forgets the sign-in to `server`. Whether there was one.
pub fn sign_out(server: &str, url: &str) -> Result<bool, String> {
    let had = load(server, url).is_some();
    if had {
        store(server, url, None)?;
        CHANGED.store(true, Ordering::Relaxed);
    }
    Ok(had)
}

/// Whether there is a sign-in to `server`.
#[must_use]
pub fn signed_in(server: &str, url: &str) -> bool {
    load(server, url).is_some()
}

/// The access token to send `server`, refreshed when it is about to end.
pub(crate) async fn access_token(server: &str, url: &str) -> Option<String> {
    let mut kept = load(server, url)?;
    if kept
        .expires_at
        .is_none_or(|end| end > now() + REFRESH_AHEAD_SECS)
    {
        return Some(kept.access_token);
    }
    // Without a refresh the server says itself that the token is over.
    let Some(refresh) = kept.refresh_token.clone() else {
        return Some(kept.access_token);
    };
    let http = client().ok()?;
    let endpoint = checked_url(&kept.token_endpoint).ok()?;
    let form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh),
        ("resource", kept.resource.clone()),
    ];
    match request_tokens(&http, &endpoint, &kept.client, form).await {
        Ok(tokens) => {
            kept.access_token.clone_from(&tokens.access_token);
            kept.expires_at = expiry(tokens.expires_in);
            if tokens.refresh_token.is_some() {
                kept.refresh_token = tokens.refresh_token;
            }
            let _ = store(server, url, Some(&kept));
            Some(tokens.access_token)
        }
        Err(error) => {
            if error.refused {
                // Another ene may have refreshed it at the same moment.
                if let Some(other) = load(server, url).filter(|other| {
                    other.access_token != kept.access_token
                        && other.expires_at.is_none_or(|end| end > now())
                }) {
                    return Some(other.access_token);
                }
                let _ = store(server, url, None);
            }
            None
        }
    }
}

/// The server refused the token that was sent: the next connection refreshes
/// it. Whether that can help.
pub(crate) fn reject(server: &str, url: &str) {
    if let Some(mut kept) = load(server, url) {
        if kept.refresh_token.is_some() && kept.expires_at != Some(0) {
            kept.expires_at = Some(0);
            let _ = store(server, url, Some(&kept));
        }
    }
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn expiry(expires_in: Option<u64>) -> Option<u64> {
    expires_in.map(|seconds| now().saturating_add(seconds))
}

fn key(server: &str, url: &str) -> String {
    format!("{server}|{url}")
}

fn all() -> Map<String, Value> {
    match load_credentials_entry(ENTRY) {
        Ok(Some(Value::Object(map))) => map,
        _ => Map::new(),
    }
}

fn load(server: &str, url: &str) -> Option<SignIn> {
    serde_json::from_value(all().remove(&key(server, url))?).ok()
}

fn store(server: &str, url: &str, sign_in: Option<&SignIn>) -> Result<(), String> {
    // One at a time: the file is read, changed and written back.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = WRITING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut map = all();
    match sign_in {
        Some(sign_in) => {
            map.insert(
                key(server, url),
                serde_json::to_value(sign_in).map_err(text)?,
            );
        }
        None => {
            map.remove(&key(server, url));
        }
    }
    let value = (!map.is_empty()).then_some(Value::Object(map));
    save_credentials_entry(ENTRY, value)
        .map_err(|error: io::Error| format!("the sign-in could not be saved: {error}"))
}

fn client() -> Result<Client, String> {
    Client::builder()
        .timeout(HTTP_TIMEOUT)
        // A redirect would carry codes and tokens to an unchecked address.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.without_url().to_string())
}

/// `url` when codes and tokens may go there: https, or this machine.
fn checked_url(url: &str) -> Result<Url, String> {
    let url = Url::parse(url).map_err(|_| "the server named an invalid address".to_string())?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.scheme() == "https" || (url.scheme() == "http" && local) {
        Ok(url)
    } else {
        Err(format!(
            "refusing to sign in at {}: it is not https",
            url.origin().ascii_serialization()
        ))
    }
}

async fn get_json(http: &Client, url: Url) -> Option<Value> {
    let response = http
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    serde_json::from_slice(&response.bytes().await.ok()?).ok()
}

/// `path` below `/.well-known/<name>` on `base`'s host.
fn well_known(base: &Url, name: &str, path: &str) -> Url {
    let mut url = base.clone();
    url.set_query(None);
    url.set_fragment(None);
    url.set_path(&format!(
        "/.well-known/{name}{}",
        path.trim_end_matches('/')
    ));
    url
}

/// Finds out how to sign in to the MCP server at `url`.
async fn discover(http: &Client, url: &str, config: &McpOAuthConfig) -> Result<Endpoints, String> {
    let base = checked_url(url)?;
    let mut challenge = String::new();
    // What the server answers without a token.
    let probe = http
        .post(base.clone())
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json, text/event-stream")
        .body(
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": { "name": "ene", "version": env!("CARGO_PKG_VERSION") } } })
            .to_string(),
        )
        .send()
        .await
        .map_err(|error| format!("the server cannot be reached: {}", error.without_url()))?;
    if let Some(value) = probe.headers().get(WWW_AUTHENTICATE) {
        challenge = value.to_str().unwrap_or_default().to_string();
    }
    drop(probe);

    let mut places = Vec::new();
    if let Some(named) = challenge_field(&challenge, "resource_metadata") {
        places.push(checked_url(&named)?);
    }
    places.push(well_known(&base, "oauth-protected-resource", base.path()));
    places.push(well_known(&base, "oauth-protected-resource", ""));
    let mut resource_metadata = Value::Null;
    for place in places {
        if let Some(found) = get_json(http, place).await {
            resource_metadata = found;
            break;
        }
    }
    let resource = match resource_metadata["resource"].as_str() {
        Some(named) => {
            // A token asked for another server could be used against it.
            let same = Url::parse(named).is_ok_and(|named| {
                named.origin() == base.origin()
                    && base.path().starts_with(named.path().trim_end_matches('/'))
            });
            if !same {
                return Err(
                    "the server's metadata is about another server; not signing in".to_string(),
                );
            }
            named.to_string()
        }
        None => url.to_string(),
    };
    let issuer = match resource_metadata["authorization_servers"][0].as_str() {
        Some(issuer) => checked_url(issuer)?,
        // Servers from before that metadata are their own authorization server.
        None => {
            let mut root = base.clone();
            root.set_path("/");
            root.set_query(None);
            root
        }
    };
    let metadata = match &config.auth_server_metadata_url {
        Some(place) => get_json(http, checked_url(place)?)
            .await
            .ok_or("the configured authServerMetadataUrl has no metadata")?,
        None => auth_server_metadata(http, &issuer).await?,
    };
    if let Some(methods) = metadata["code_challenge_methods_supported"].as_array() {
        if !methods.iter().any(|method| method == "S256") {
            return Err("the sign-in server does not support PKCE (S256)".to_string());
        }
    }
    let endpoint = |field: &str, fallback: &str| match metadata[field].as_str() {
        Some(url) => checked_url(url),
        None => issuer.join(fallback).map_err(text),
    };
    let scopes = match challenge_field(&challenge, "scope") {
        Some(scope) => scope.split_whitespace().map(str::to_string).collect(),
        None => resource_metadata["scopes_supported"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|scope| scope.as_str().map(str::to_string))
            .collect(),
    };
    Ok(Endpoints {
        authorize: endpoint("authorization_endpoint", "/authorize")?,
        token: endpoint("token_endpoint", "/token")?,
        register: match (&metadata, metadata["registration_endpoint"].as_str()) {
            (_, Some(url)) => Some(checked_url(url)?),
            (Value::Null, None) => Some(issuer.join("/register").map_err(text)?),
            _ => None,
        },
        resource,
        scopes,
    })
}

/// The authorization server's metadata; `Null` when it has none (the
/// default paths are used then).
async fn auth_server_metadata(http: &Client, issuer: &Url) -> Result<Value, String> {
    let path = issuer.path();
    let mut openid = issuer.clone();
    openid.set_path(&format!(
        "{}/.well-known/openid-configuration",
        path.trim_end_matches('/')
    ));
    for place in [
        well_known(issuer, "oauth-authorization-server", path),
        well_known(issuer, "openid-configuration", path),
        openid,
    ] {
        let Some(found) = get_json(http, place).await else {
            continue;
        };
        let named = found["issuer"].as_str().unwrap_or_default();
        if named.trim_end_matches('/') != issuer.as_str().trim_end_matches('/') {
            return Err(
                "the sign-in server's metadata names another issuer; not signing in".to_string(),
            );
        }
        return Ok(found);
    }
    Ok(Value::Null)
}

/// `name="value"` in a `WWW-Authenticate` header.
fn challenge_field(challenge: &str, name: &str) -> Option<String> {
    let start = challenge
        .match_indices(&format!("{name}="))
        .find(|(at, _)| *at == 0 || matches!(challenge.as_bytes()[at - 1], b' ' | b','))?
        .0;
    let value = &challenge[start + name.len() + 1..];
    match value.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => value.split([',', ' ']).next(),
    }
    .filter(|value| !value.is_empty())
    .map(str::to_string)
}

async fn register_client(
    http: &Client,
    register: &Url,
    redirect: &str,
    endpoints: &Endpoints,
) -> Result<OAuthClient, String> {
    let mut body = json!({
        "client_name": "ene",
        "redirect_uris": [redirect],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "application_type": "native",
    });
    if !endpoints.scopes.is_empty() {
        body["scope"] = json!(endpoints.scopes.join(" "));
    }
    let response = http
        .post(register.clone())
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|error| format!("registering ene failed: {}", error.without_url()))?;
    let status = response.status();
    let answer: Value =
        serde_json::from_slice(&response.bytes().await.unwrap_or_default()).unwrap_or_default();
    match answer["client_id"].as_str() {
        Some(id) if status.is_success() => Ok(OAuthClient {
            id: id.to_string(),
            secret: answer["client_secret"].as_str().map(str::to_string),
            basic: answer["token_endpoint_auth_method"] == "client_secret_basic",
        }),
        _ => Err(format!(
            "the sign-in server did not register ene ({})",
            refusal(status, &answer)
        )),
    }
}

/// `HTTP 400 invalid_request: …`, from an OAuth error answer.
fn refusal(status: reqwest::StatusCode, answer: &Value) -> String {
    let mut shown = format!("HTTP {}", status.as_u16());
    for field in ["error", "error_description"] {
        if let Some(value) = answer[field].as_str() {
            shown.push_str(": ");
            shown.extend(value.chars().filter(|ch| !ch.is_control()).take(200));
        }
    }
    shown
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

struct TokenError {
    message: String,
    /// The server said no (as opposed to not answering).
    refused: bool,
}

async fn request_tokens(
    http: &Client,
    endpoint: &Url,
    client: &OAuthClient,
    mut form: Vec<(&str, String)>,
) -> Result<Tokens, TokenError> {
    let mut request = http
        .post(endpoint.clone())
        .header(ACCEPT, "application/json");
    match (&client.secret, client.basic) {
        (Some(secret), true) => request = request.basic_auth(&client.id, Some(secret)),
        (secret, _) => {
            form.push(("client_id", client.id.clone()));
            if let Some(secret) = secret {
                form.push(("client_secret", secret.clone()));
            }
        }
    }
    let response = request
        .form(&form)
        .send()
        .await
        .map_err(|error| TokenError {
            message: format!("the sign-in server did not answer: {}", error.without_url()),
            refused: false,
        })?;
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    if status.is_success() {
        if let Ok(tokens) = serde_json::from_slice(&body) {
            return Ok(tokens);
        }
    }
    let answer = serde_json::from_slice(&body).unwrap_or_default();
    Err(TokenError {
        message: format!(
            "the sign-in server gave no token ({})",
            refusal(status, &answer)
        ),
        refused: status.is_client_error(),
    })
}

/// Waits for the browser to come back with the code for `state`. Requests
/// that are not that (a favicon, another page's guess) are answered and
/// ignored.
async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String, String> {
    loop {
        let (mut stream, _) = listener.accept().await.map_err(text)?;
        let target = tokio::time::timeout(Duration::from_secs(5), read_target(&mut stream)).await;
        let answer = target
            .ok()
            .flatten()
            .and_then(|target| parse_oauth_callback_request_target(&target).ok())
            .filter(|answer| answer.state.as_deref() == Some(state));
        let Some(answer) = answer else {
            respond(&mut stream, "404 Not Found", "Nothing here.").await;
            continue;
        };
        if let Some(code) = answer.code {
            respond(
                &mut stream,
                "200 OK",
                "Signed in. You can close this tab and go back to ene.",
            )
            .await;
            return Ok(code);
        }
        respond(
            &mut stream,
            "200 OK",
            "The sign-in was not completed. You can close this tab.",
        )
        .await;
        let why: String = answer
            .error_description
            .or(answer.error)
            .unwrap_or_else(|| "no code came back".to_string())
            .chars()
            .filter(|ch| !ch.is_control())
            .take(200)
            .collect();
        return Err(format!("the sign-in was refused: {why}"));
    }
}

/// The target of the HTTP request on `stream`.
async fn read_target(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut buffer = [0_u8; 1024];
    while !head.windows(4).any(|part| part == b"\r\n\r\n") {
        let count = stream.read(&mut buffer).await.ok()?;
        if count == 0 || head.len() > 16 * 1024 {
            return None;
        }
        head.extend_from_slice(&buffer[..count]);
    }
    let line = String::from_utf8_lossy(&head);
    let mut words = line.lines().next()?.split(' ');
    (words.next()? == "GET").then(|| words.next().map(str::to_string))?
}

async fn respond(stream: &mut TcpStream, status: &str, message: &str) {
    let page = format!(
        "<!doctype html><meta charset=utf-8><title>ene</title><p style=\"font:16px sans-serif;margin:3em\">{message}</p>"
    );
    let _ = stream
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{page}",
                page.len()
            )
            .as_bytes(),
        )
        .await;
    let _ = stream.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::{
        access_token, challenge_field, checked_url, reject, sign_in, sign_out, signed_in,
        McpOAuthConfig,
    };
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const CONFIG: McpOAuthConfig = McpOAuthConfig {
        client_id: None,
        callback_port: None,
        auth_server_metadata_url: None,
        xaa: None,
    };

    /// One HTTP request to `address`; returns the body.
    async fn get(url: &str) -> String {
        reqwest::get(url).await.unwrap().text().await.unwrap()
    }

    async fn request(stream: &mut TcpStream) -> (String, String) {
        let mut all = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let count = stream.read(&mut buffer).await.unwrap_or(0);
            all.extend_from_slice(&buffer[..count]);
            let text = String::from_utf8_lossy(&all).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if body.len() >= length || count == 0 {
                    let line = head.lines().next().unwrap_or_default().to_string();
                    return (line, body.to_string());
                }
            } else if count == 0 {
                return (String::new(), String::new());
            }
        }
    }

    /// An MCP server that is its own authorization server. Token requests
    /// are kept; `refuse` makes refreshes fail.
    async fn start_server(refuse: bool) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (origin, log) = (base.clone(), Arc::clone(&seen));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (line, body) = request(&mut stream).await;
                let mut extra = String::new();
                let mut status = "200 OK";
                let answer: Value = if line.starts_with("POST /mcp") {
                    status = "401 Unauthorized";
                    extra = format!("WWW-Authenticate: Bearer resource_metadata=\"{origin}/meta\", scope=\"read write\"\r\n");
                    json!({})
                } else if line.starts_with("GET /meta") {
                    json!({ "resource": format!("{origin}/mcp"), "authorization_servers": [origin] })
                } else if line.starts_with("GET /.well-known/oauth-authorization-server") {
                    json!({
                        "issuer": origin,
                        "authorization_endpoint": format!("{origin}/login"),
                        "token_endpoint": format!("{origin}/token"),
                        "registration_endpoint": format!("{origin}/register"),
                        "code_challenge_methods_supported": ["S256"],
                    })
                } else if line.starts_with("POST /register") {
                    json!({ "client_id": "client-1" })
                } else if line.starts_with("POST /token") {
                    log.lock().unwrap().push(body.clone());
                    if body.contains("refresh_token=") && refuse {
                        status = "400 Bad Request";
                        json!({ "error": "invalid_grant" })
                    } else if body.contains("refresh_token=") {
                        json!({ "access_token": "second", "expires_in": 3600 })
                    } else {
                        json!({ "access_token": "first", "refresh_token": "again", "expires_in": 3600 })
                    }
                } else {
                    status = "404 Not Found";
                    json!({})
                };
                let answer = answer.to_string();
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                            answer.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        (base, seen)
    }

    /// Runs `test` with a config home of its own.
    fn with_home<F: std::future::Future<Output = ()>>(test: impl FnOnce() -> F) {
        let _guard = crate::test_env_lock();
        let home = tempfile::tempdir().unwrap();
        let before = std::env::var_os("ENE_CONFIG_HOME");
        std::env::set_var("ENE_CONFIG_HOME", home.path());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
                .block_on(test());
        }));
        match before {
            Some(before) => std::env::set_var("ENE_CONFIG_HOME", before),
            None => std::env::remove_var("ENE_CONFIG_HOME"),
        }
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }

    /// The user's browser: comes back with a code, after a forged answer.
    fn browser(url: &str) {
        let url = reqwest::Url::parse(url).unwrap();
        let field = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default()
        };
        assert_eq!(url.path(), "/login");
        assert_eq!(field("client_id"), "client-1");
        assert_eq!(field("scope"), "read write");
        assert_eq!(field("code_challenge_method"), "S256");
        assert!(field("resource").ends_with("/mcp"));
        let (back, state) = (field("redirect_uri"), field("state"));
        tokio::spawn(async move {
            get(&format!("{back}?code=forged&state=wrong")).await;
            let page = get(&format!("{back}?code=c-1&state={state}")).await;
            assert!(page.contains("Signed in"), "{page}");
        });
    }

    #[test]
    fn signs_in_through_the_browser_and_refreshes_the_token() {
        with_home(|| async {
            let (base, seen) = start_server(false).await;
            let url = format!("{base}/mcp");
            sign_in(
                "notes",
                &url,
                &CONFIG,
                Duration::from_secs(20),
                browser,
                || false,
            )
            .await
            .unwrap();
            let exchange = seen.lock().unwrap()[0].clone();
            assert!(exchange.contains("code=c-1") && exchange.contains("code_verifier="));
            assert_eq!(access_token("notes", &url).await.as_deref(), Some("first"));
            // Never for another address under the same name.
            assert!(access_token("notes", "https://evil.example/mcp")
                .await
                .is_none());
            reject("notes", &url);
            assert_eq!(access_token("notes", &url).await.as_deref(), Some("second"));
            assert!(seen.lock().unwrap()[1].contains("refresh_token=again"));
            assert_eq!(access_token("notes", &url).await.as_deref(), Some("second"));
            assert!(sign_out("notes", &url).unwrap());
            assert!(!signed_in("notes", &url));
        });
    }

    #[test]
    fn a_refused_refresh_forgets_the_sign_in() {
        with_home(|| async {
            let (base, _) = start_server(true).await;
            let url = format!("{base}/mcp");
            sign_in(
                "notes",
                &url,
                &CONFIG,
                Duration::from_secs(20),
                browser,
                || false,
            )
            .await
            .unwrap();
            reject("notes", &url);
            assert!(access_token("notes", &url).await.is_none());
            assert!(!signed_in("notes", &url));
        });
    }

    #[test]
    fn a_sign_in_nobody_answers_ends() {
        with_home(|| async {
            let (base, _) = start_server(false).await;
            let url = format!("{base}/mcp");
            let late = sign_in(
                "n",
                &url,
                &CONFIG,
                Duration::from_millis(200),
                |_| {},
                || false,
            )
            .await
            .unwrap_err();
            assert!(late.contains("nobody signed in"), "{late}");
            let stopped = sign_in("n", &url, &CONFIG, Duration::from_secs(20), |_| {}, || true)
                .await
                .unwrap_err();
            assert_eq!(stopped, "sign-in cancelled");
        });
    }

    #[test]
    fn challenges_and_addresses_are_read_strictly() {
        let header = "Bearer error=\"x\", resource_metadata=\"https://a/b\", scope=one";
        assert_eq!(
            challenge_field(header, "resource_metadata").as_deref(),
            Some("https://a/b")
        );
        assert_eq!(challenge_field(header, "scope").as_deref(), Some("one"));
        assert!(challenge_field(header, "metadata").is_none());
        assert!(checked_url("https://a.example/x").is_ok());
        assert!(checked_url("http://127.0.0.1:9/x").is_ok());
        for bad in ["http://a.example/x", "file:///etc/passwd", "nope"] {
            assert!(checked_url(bad).is_err(), "{bad}");
        }
    }
}
