//! Using a `ChatGPT` plan (Plus, Pro) through `OpenAI`'s "Sign in with
//! `ChatGPT`" for open-source apps
//! (<https://developers.openai.com/siwc/token-sharing-open-source>).
//!
//! The user approves ene in the browser; the first time, that registers a
//! client of their own, whose id comes back with the code (OAuth with PKCE, a
//! loopback callback and no secret). The access token then goes to `OpenAI`'s
//! public Responses API, which takes it instead of an API key and counts the
//! requests against the plan. It is not the Codex CLI's sign-in, and
//! `ChatGPT`'s private API is not used.
//!
//! Everything is kept in `~/.ene/credentials.json`: this machine's id, and a
//! registration with its tokens per account. Signing out drops the tokens and
//! keeps the registration, which the next sign-in to the account reuses.
//!
//! Access tokens last an hour and each refresh token works once, so refreshes
//! hold a lock file and run on a thread of their own, as for `OpenCode`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::rand::SecureRandom as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::ApiError;

/// The provider's id, `chatgpt/<model>`.
pub const PROVIDER: &str = "chatgpt";
pub(crate) const PROVIDER_NAME: &str = "ChatGPT";
/// Names the provider where others name their key variable. Nothing reads it:
/// there is no key, only the sign-in.
pub const SIGN_IN_ONLY: &str = "CHATGPT_ACCOUNT";
/// Where users see and limit what ene uses of their plan.
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";
pub(crate) const API_URL: &str = "https://api.openai.com/v1";

const ISSUER: &str = "https://auth.openai.com";
/// Stands for a client that is not registered yet.
const REGISTER_CLIENT: &str = "dynamic_agent_client";
const AGENT_NAME: &str = "ene";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const CALLBACK_PATH: &str = "/auth/callback";
/// The port `OpenAI`'s guide uses, and one to forward over SSH. Any other
/// works too, when it is taken.
const CALLBACK_PORT: u16 = 1455;
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);

const USER_AGENT: &str = concat!("ene/", env!("CARGO_PKG_VERSION"));
const CREDENTIALS_ENTRY: &str = "chatgpt";
const REFRESH_MARGIN_SECS: u64 = 120;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const SIGNED_OUT: &str = "the ChatGPT sign-in has expired or was revoked";

/// Whether `model` is one the `ChatGPT` plan serves.
#[must_use]
pub fn is_model(model: &str) -> bool {
    model
        .split_once('/')
        .is_some_and(|(prefix, _)| prefix.eq_ignore_ascii_case(PROVIDER))
}

/// An account ene is registered with. No `Debug`: it holds tokens.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// The sign-in server and the API its tokens are for; they go nowhere else.
    auth_url: String,
    api_url: String,
    /// Issued for this account and its workspace.
    client_id: String,
    subject: String,
    #[serde(default)]
    email: Option<String>,
    /// The user signed in without letting ene use the plan.
    #[serde(default)]
    plan_declined: bool,
    /// `None` when signed out.
    #[serde(default)]
    tokens: Option<Tokens>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tokens {
    access: String,
    refresh: String,
    /// Unix seconds.
    expires_at: u64,
}

impl Account {
    #[must_use]
    pub fn label(&self) -> &str {
        self.email.as_deref().unwrap_or("ChatGPT account")
    }

    /// Tells registrations with the same email (two workspaces) apart.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.client_id
    }

    #[must_use]
    pub const fn signed_in(&self) -> bool {
        self.tokens.is_some()
    }

    /// The user signed in, but did not let ene use the plan.
    #[must_use]
    pub const fn plan_declined(&self) -> bool {
        self.plan_declined
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    /// This machine, to `OpenAI`: a random id, the same for every sign-in.
    host_id: Option<String>,
    /// The client id of the account in use.
    active: Option<String>,
    accounts: Vec<Account>,
    /// A client `OpenAI` registered in a sign-in that then got no token. The
    /// next new sign-in uses it, once: if that fails too, ene registers anew.
    unfinished: Option<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn http() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
}

// --- What is saved -------------------------------------------------------

fn read(entry: Option<Value>) -> Saved {
    entry
        .and_then(|entry| serde_json::from_value(entry).ok())
        .unwrap_or_default()
}

fn load() -> Saved {
    read(
        runtime::load_credentials_entry(CREDENTIALS_ENTRY)
            .ok()
            .flatten(),
    )
}

fn change<T>(edit: impl FnOnce(&mut Saved) -> T) -> std::io::Result<T> {
    let mut result = None;
    runtime::update_credentials_entry(CREDENTIALS_ENTRY, |entry| {
        let mut saved = read(entry);
        result = Some(edit(&mut saved));
        serde_json::to_value(saved).ok()
    })?;
    result.ok_or_else(|| std::io::Error::other("the credentials were not changed"))
}

/// Every account ene is registered with, signed in or not.
#[must_use]
pub fn accounts() -> Vec<Account> {
    load().accounts
}

/// The signed-in account in use, if any.
#[must_use]
pub fn active_account() -> Option<Account> {
    let saved = load();
    let active = saved.active?;
    saved
        .accounts
        .into_iter()
        .find(|account| account.client_id == active && account.signed_in())
}

/// Uses another signed-in account from now on.
pub fn use_account(id: &str) -> std::io::Result<()> {
    forget_models();
    change(|saved| saved.active = Some(id.to_string()))
}

/// Keeps a finished sign-in, and uses it when it may use the plan.
pub fn save_account(account: Account) -> std::io::Result<()> {
    let _lock = lock()?;
    forget_models();
    change(|saved| {
        if account.signed_in() {
            saved.active = Some(account.client_id.clone());
        }
        match saved
            .accounts
            .iter_mut()
            .find(|known| known.client_id == account.client_id)
        {
            Some(known) => *known = account,
            None => saved.accounts.push(account),
        }
    })
}

/// Held while a token is refreshed and saved; released on drop.
fn lock() -> std::io::Result<std::fs::File> {
    let path = runtime::credentials_path()?.with_file_name("chatgpt.lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

/// This machine's id, made and saved on first use.
fn host_id() -> Result<String, String> {
    let mut bytes = [0_u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no random numbers".to_string())?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = |part: &[u8]| {
        part.iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let new = format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        hex(&bytes[..4]),
        hex(&bytes[4..6]),
        hex(&bytes[6..8]),
        hex(&bytes[8..10]),
        hex(&bytes[10..])
    );
    change(|saved| saved.host_id.get_or_insert(new).clone()).map_err(text)
}

// --- Signing in ----------------------------------------------------------

/// A sign-in waiting for the user in the browser.
pub struct Login {
    /// The page to open.
    pub url: String,
    pub port: u16,
    listener: std::net::TcpListener,
    redirect: String,
    auth_url: String,
    api_url: String,
    /// The account to sign in to again; `None` for a new one.
    account: Option<Account>,
    /// The client registered before, by `account` or by a sign-in that got no
    /// token; `None` registers one.
    client_id: Option<String>,
    state: String,
    nonce: String,
    verifier: String,
}

/// Whether the last new sign-in was registered but got no token. `OpenAI`'s
/// guide has such a sign-in done once more with the client it registered,
/// which [`start_login`] then does.
#[must_use]
pub fn sign_in_unfinished() -> bool {
    load().unfinished.is_some()
}

/// Prepares a sign-in: to `account` again, or to one not registered yet.
pub fn start_login(account: Option<Account>) -> Result<Login, String> {
    start_at(account, ISSUER, API_URL)
}

fn start_at(account: Option<Account>, auth_url: &str, api_url: &str) -> Result<Login, String> {
    let host = host_id()?;
    let listener = std::net::TcpListener::bind(("127.0.0.1", CALLBACK_PORT))
        .or_else(|_| std::net::TcpListener::bind(("127.0.0.1", 0)))
        .map_err(|error| format!("cannot listen for the browser's answer: {error}"))?;
    listener.set_nonblocking(true).map_err(text)?;
    let port = listener.local_addr().map_err(text)?.port();
    let redirect = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let pkce = runtime::generate_pkce_pair().map_err(text)?;
    let state = runtime::generate_state().map_err(text)?;
    let nonce = runtime::generate_state().map_err(text)?;
    let client_id = match &account {
        Some(account) => Some(account.client_id.clone()),
        None => change(|saved| saved.unfinished.take()).map_err(text)?,
    };
    let mut url =
        reqwest::Url::parse(&format!("{auth_url}/api/accounts/authorize")).map_err(text)?;
    {
        let mut query = url.query_pairs_mut();
        if let Some(client_id) = &client_id {
            query.append_pair("client_id", client_id);
        } else {
            query
                .append_pair("client_id", REGISTER_CLIENT)
                .append_pair("agent_name_hint", AGENT_NAME);
        }
        if let Some(account) = &account {
            if let Some(email) = &account.email {
                query.append_pair("login_hint", email);
            }
            // Asks again for what was declined; else OpenAI would just
            // sign in as before.
            if account.plan_declined {
                query.append_pair("prompt", "consent");
            }
        }
        query
            .append_pair("ext_agent_host_id", &host)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &redirect)
            .append_pair("scope", SCOPES)
            .append_pair("resource", api_url)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &pkce.challenge);
    }
    Ok(Login {
        url: url.to_string(),
        port,
        listener,
        redirect,
        auth_url: auth_url.to_string(),
        api_url: api_url.to_string(),
        account,
        client_id,
        state,
        nonce,
        verifier: pkce.verifier,
    })
}

/// Waits for the browser to come back (or takes the address it ended at from
/// `pasted`) and gets the tokens. Nothing is saved yet: see [`save_account`].
pub async fn finish_login(
    login: Login,
    pasted: Option<String>,
    cancelled: &AtomicBool,
) -> Result<Account, String> {
    let (code, client_id) = if let Some(address) = pasted {
        let url = reqwest::Url::parse(address.trim())
            .ok()
            .filter(|url| url.path() == CALLBACK_PATH)
            .ok_or_else(|| {
                format!(
                    "that is not the address the browser ends at; it starts with {}",
                    login.redirect
                )
            })?;
        login
            .answer(&url)
            .ok_or("that address is from another sign-in")??
    } else {
        let stopped = async {
            while !cancelled.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::select! {
            answer = login.browser_answer() => answer?,
            () = stopped => return Err("cancelled".to_string()),
            () = tokio::time::sleep(SIGN_IN_TIMEOUT) => {
                return Err("nobody signed in within 10 minutes".to_string())
            }
        }
    };
    login.exchange(code, client_id).await
}

impl Login {
    /// The code and client id in the address the browser came back to. `None`
    /// when it does not belong to this sign-in.
    fn answer(&self, url: &reqwest::Url) -> Option<Result<(String, String), String>> {
        let query = url.query_pairs().into_owned().collect::<BTreeMap<_, _>>();
        let get = |key: &str| query.get(key).filter(|value| !value.is_empty());
        if get("state") != Some(&self.state) {
            return None;
        }
        if let Some(error) = get("error") {
            return Some(Err(if error == "access_denied" {
                "it was declined in the browser".to_string()
            } else {
                shown(get("error_description").unwrap_or(error))
            }));
        }
        let Some(code) = get("code") else {
            return Some(Err("no code came back".to_string()));
        };
        let issued = get("client_id");
        let client_id = match (&self.client_id, issued) {
            (Some(known), Some(issued)) if issued != known => {
                return Some(Err("ChatGPT answered for another account".to_string()));
            }
            (Some(known), _) => known.clone(),
            (None, Some(issued)) if issued != REGISTER_CLIENT => issued.clone(),
            (None, _) => {
                return Some(Err(
                    "ChatGPT did not register ene (no client id)".to_string()
                ));
            }
        };
        Some(Ok((code.clone(), client_id)))
    }

    async fn browser_answer(&self) -> Result<(String, String), String> {
        use runtime::mcp_oauth::{read_target, respond};
        let listener = self.listener.try_clone().map_err(text)?;
        let listener = tokio::net::TcpListener::from_std(listener).map_err(text)?;
        loop {
            let (mut stream, _) = listener.accept().await.map_err(text)?;
            let target = tokio::time::timeout(Duration::from_secs(5), read_target(&mut stream))
                .await
                .ok()
                .flatten();
            let answer = target
                .and_then(|target| {
                    reqwest::Url::parse(&format!("http://127.0.0.1:{}{target}", self.port)).ok()
                })
                .filter(|url| url.path() == CALLBACK_PATH)
                .and_then(|url| self.answer(&url));
            let Some(answer) = answer else {
                respond(&mut stream, "404 Not Found", "Nothing here.").await;
                continue;
            };
            let page = if answer.is_ok() {
                "Almost done: go back to ene. You can close this tab."
            } else {
                "The sign-in was not completed. You can close this tab."
            };
            respond(&mut stream, "200 OK", page).await;
            return answer;
        }
    }

    async fn exchange(self, code: String, client_id: String) -> Result<Account, String> {
        let http = http().map_err(text)?;
        let response = http
            .post(format!("{}/api/accounts/oauth/token", self.auth_url))
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", &client_id),
                ("code", &code),
                ("code_verifier", &self.verifier),
                ("redirect_uri", &self.redirect),
                ("resource", &self.api_url),
            ])
            .send()
            .await
            .map_err(text)?;
        let status = response.status();
        let request_id = request_id(&response);
        let body: Value = response.json().await.unwrap_or_default();
        if !status.is_success() {
            let error = oauth_error(&body);
            // The code is spent, but the registration is good for another try.
            if self.client_id.is_none() && error.as_deref() != Some("invalid_client") {
                change(|saved| saved.unfinished = Some(client_id)).map_err(text)?;
            }
            return Err(format!(
                "OpenAI did not exchange the sign-in code for a token: {}",
                refusal(status, &body, request_id.as_deref())
            ));
        }
        let reply: TokenReply = serde_json::from_value(body)
            .map_err(|_| "OpenAI's token reply is incomplete".to_string())?;
        let keys: Value = http
            .get(format!("{}/.well-known/jwks.json", self.auth_url))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(text)?
            .json()
            .await
            .map_err(text)?;
        let id_token = reply.id_token.as_deref().ok_or("OpenAI sent no ID token")?;
        let (subject, email) = verify_id_token(id_token, &keys, &client_id, &self.nonce)
            .map_err(|why| format!("OpenAI's ID token is not valid: {why}"))?;
        if let Some(account) = &self.account {
            if account.subject != subject {
                return Err(format!(
                    "the browser is signed in to another account than {}",
                    account.label()
                ));
            }
        }
        let plan = reply
            .scope
            .as_deref()
            .unwrap_or_default()
            .split(' ')
            .any(|scope| scope == PLAN_SCOPE);
        let refresh = reply.refresh_token.filter(|token| !token.is_empty());
        let tokens = match (plan, refresh) {
            (true, Some(refresh)) => Some(Tokens {
                access: reply.access_token,
                refresh,
                expires_at: now() + reply.expires_in,
            }),
            (true, None) => return Err("OpenAI sent no refresh token".to_string()),
            (false, _) => None,
        };
        Ok(Account {
            auth_url: self.auth_url,
            api_url: self.api_url,
            client_id,
            subject,
            email,
            plan_declined: !plan,
            tokens,
        })
    }
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default = "an_hour")]
    expires_in: u64,
    #[serde(default)]
    scope: Option<String>,
}

const fn an_hour() -> u64 {
    3600
}

/// Text from the server or the browser, fit for the terminal.
fn shown(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control())
        .take(300)
        .collect()
}

/// The code of an OAuth error, as `{"error": "code"}` or `{"error": {"code"}}`.
fn oauth_error(body: &Value) -> Option<String> {
    let error = &body["error"];
    error.as_str().or_else(|| error["code"].as_str()).map(shown)
}

fn request_id(response: &reqwest::Response) -> Option<String> {
    let id = response.headers().get("x-request-id")?.to_str().ok()?;
    Some(shown(id)).filter(|id| !id.is_empty())
}

/// Why the token endpoint said no, with what `OpenAI`'s support needs to look
/// it up. Nothing that was sent is in it.
fn refusal(status: reqwest::StatusCode, body: &Value, request_id: Option<&str>) -> String {
    let mut why = oauth_error(body).unwrap_or_else(|| "no reason given".to_string());
    if let Some(description) = oauth_description(body) {
        why = format!("{why}: {description}");
    }
    why = format!("{why} (HTTP {}", status.as_u16());
    if let Some(id) = request_id {
        why = format!("{why}, request {id}");
    }
    why + ")"
}

/// What the server says about that error, if anything.
fn oauth_description(body: &Value) -> Option<String> {
    body["error_description"]
        .as_str()
        .or_else(|| body["error"]["message"].as_str())
        .map(|description| shown(description.trim().trim_end_matches('.')))
        .filter(|description| !description.is_empty())
}

/// The subject and email in an ID token, once its signature, issuer,
/// audience, expiry and nonce are checked.
fn verify_id_token(
    token: &str,
    keys: &Value,
    client_id: &str,
    nonce: &str,
) -> Result<(String, Option<String>), &'static str> {
    let (signed, signature) = token.rsplit_once('.').ok_or("not a token")?;
    let (head, claims) = signed.split_once('.').ok_or("not a token")?;
    let bytes = |part: &str| URL_SAFE_NO_PAD.decode(part).map_err(|_| "not a token");
    let json =
        |part: &str| serde_json::from_slice::<Value>(&bytes(part)?).map_err(|_| "not a token");
    let head = json(head)?;
    if head["alg"] != "RS256" {
        return Err("unexpected algorithm");
    }
    let key = keys["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|key| key["kid"] == head["kid"] && key["kty"] == "RSA")
        .ok_or("unknown signing key")?;
    let number = |name: &str| bytes(key[name].as_str().unwrap_or_default());
    ring::signature::RsaPublicKeyComponents {
        n: number("n")?,
        e: number("e")?,
    }
    .verify(
        &ring::signature::RSA_PKCS1_2048_8192_SHA256,
        signed.as_bytes(),
        &bytes(signature)?,
    )
    .map_err(|_| "wrong signature")?;

    let claims = json(claims)?;
    if claims["iss"] != ISSUER {
        return Err("wrong issuer");
    }
    let audience = &claims["aud"];
    let for_ene = audience == client_id
        || audience
            .as_array()
            .is_some_and(|all| all.iter().any(|one| one == client_id));
    if !for_ene {
        return Err("meant for another app");
    }
    // A clock that is a minute off is fine.
    if claims["exp"].as_u64().is_none_or(|exp| exp + 60 < now()) {
        return Err("expired");
    }
    if claims["nonce"] != nonce {
        return Err("from another sign-in");
    }
    let subject = claims["sub"]
        .as_str()
        .filter(|subject| !subject.is_empty())
        .ok_or("no subject")?;
    Ok((
        subject.to_string(),
        claims["email"].as_str().map(str::to_string),
    ))
}

/// What signing out came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedOut {
    /// There was no sign-in.
    NotSignedIn,
    Done,
    /// The tokens are gone here, but `OpenAI` did not confirm that it ended
    /// the session.
    HereOnly,
}

/// Ends the session of the account in use and forgets its tokens.
pub async fn sign_out() -> std::io::Result<SignedOut> {
    let Some(account) = active_account() else {
        return Ok(SignedOut::NotSignedIn);
    };
    // A refresh that is under way ends first, so its new token is the one
    // that is revoked. Two short tries must not hold up the user for long.
    let _lock = lock()?;
    let account = find(&account.client_id).unwrap_or(account);
    let mut revoked = false;
    for wait in [0, 1] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        revoked = revoke(&account).await.unwrap_or(false);
        if revoked {
            break;
        }
    }
    drop_tokens(&account.client_id)?;
    Ok(if revoked {
        SignedOut::Done
    } else {
        SignedOut::HereOnly
    })
}

async fn revoke(account: &Account) -> reqwest::Result<bool> {
    let Some(tokens) = &account.tokens else {
        return Ok(true);
    };
    let response = http()?
        .post(format!("{}/api/accounts/oauth/revoke", account.auth_url))
        .timeout(Duration::from_secs(5))
        .form(&[
            ("token", tokens.refresh.as_str()),
            ("token_type_hint", "refresh_token"),
            ("client_id", &account.client_id),
        ])
        .send()
        .await?;
    Ok(response.status().is_success())
}

fn find(client_id: &str) -> Option<Account> {
    accounts()
        .into_iter()
        .find(|account| account.client_id == client_id)
}

fn drop_tokens(client_id: &str) -> std::io::Result<()> {
    forget_models();
    change(|saved| {
        for account in &mut saved.accounts {
            if account.client_id == client_id {
                account.tokens = None;
            }
        }
        if saved.active.as_deref() == Some(client_id) {
            saved.active = None;
        }
    })
}

// --- Requests ------------------------------------------------------------

/// Whether the account in use may be used at `base_url`: its token only goes
/// to the API it was issued for.
pub(crate) fn account_serves(base_url: &str) -> bool {
    active_account().is_some_and(|account| {
        account.api_url.trim_end_matches('/') == base_url.trim_end_matches('/')
    })
}

/// Sends `request` as the account in use. A token the server no longer takes
/// is refreshed once.
pub(crate) async fn send_with_account(
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, ApiError> {
    let again = request.try_clone();
    let token = fresh_token(None).await?;
    let response = crate::http_client::send(request.bearer_auth(&token)).await?;
    match again {
        Some(again) if response.status() == reqwest::StatusCode::UNAUTHORIZED => {
            let token = fresh_token(Some(token)).await?;
            Ok(crate::http_client::send(again.bearer_auth(&token)).await?)
        }
        _ => Ok(response),
    }
}

/// A usable access token, refreshed when it is about to expire or is the
/// `rejected` one.
async fn fresh_token(rejected: Option<String>) -> Result<String, ApiError> {
    let account = active_account().ok_or_else(signed_out)?;
    if let Some(token) = usable(&account, rejected.as_deref()) {
        return Ok(token);
    }
    let (done, refreshed) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = done.send(refresh(&account.client_id, rejected.as_deref()));
    });
    refreshed
        .await
        .unwrap_or_else(|_| Err(ApiError::Auth("the ChatGPT token refresh failed".into())))
}

fn signed_out() -> ApiError {
    ApiError::Auth(format!("{SIGNED_OUT}; run /login to sign in again"))
}

fn usable(account: &Account, rejected: Option<&str>) -> Option<String> {
    let tokens = account.tokens.as_ref()?;
    (tokens.expires_at > now() + REFRESH_MARGIN_SECS && rejected != Some(tokens.access.as_str()))
        .then(|| tokens.access.clone())
}

fn refresh(client_id: &str, rejected: Option<&str>) -> Result<String, ApiError> {
    let _lock = lock()?;
    let account = find(client_id).ok_or_else(signed_out)?;
    // Another ene may have refreshed it while this one waited.
    if let Some(token) = usable(&account, rejected) {
        return Ok(token);
    }
    let old = account.tokens.as_ref().ok_or_else(signed_out)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (status, request_id, body) = runtime.block_on(async {
        let response = http()?
            .post(format!("{}/api/accounts/oauth/token", account.auth_url))
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", &account.client_id),
                ("refresh_token", &old.refresh),
                ("resource", &account.api_url),
            ])
            .send()
            .await?;
        let status = response.status();
        let request_id = request_id(&response);
        let body = response.json::<Value>().await.unwrap_or_default();
        Ok::<_, reqwest::Error>((status, request_id, body))
    })?;
    if !status.is_success() {
        let code = oauth_error(&body).unwrap_or_default();
        if matches!(
            code.as_str(),
            "invalid_grant"
                | "invalid_refresh_token"
                | "token_expired"
                | "refresh_token_expired"
                | "refresh_token_invalidated"
                | "refresh_token_reused"
        ) {
            drop_tokens(client_id)?;
            return Err(ApiError::Auth(format!(
                "{SIGNED_OUT}; run /login to sign in again. OpenAI did not refresh the token: {}",
                refusal(status, &body, request_id.as_deref())
            )));
        }
        return Err(ApiError::Api {
            status,
            error_type: Some("chatgpt_token_refresh".to_string()),
            message: Some(format!(
                "OpenAI did not refresh the ChatGPT token: {}",
                refusal(status, &body, None)
            )),
            request_id,
            body: String::new(),
            retryable: status.is_server_error(),
            suggested_action: None,
            retry_after: None,
        });
    }
    let reply: TokenReply = serde_json::from_value(body)
        .map_err(|_| ApiError::Auth("OpenAI's token reply is incomplete".to_string()))?;
    let tokens = Tokens {
        access: reply.access_token,
        refresh: reply
            .refresh_token
            .filter(|token| !token.is_empty())
            .unwrap_or_else(|| old.refresh.clone()),
        expires_at: now() + reply.expires_in,
    };
    let token = tokens.access.clone();
    change(|saved| {
        for account in &mut saved.accounts {
            if account.client_id == client_id {
                account.tokens = Some(tokens.clone());
            }
        }
    })?;
    Ok(token)
}

/// What this API does not take, besides what [`super::responses::request`]
/// leaves out.
const UNSUPPORTED: &[&str] = &[
    "background",
    "conversation",
    "max_output_tokens",
    "max_tool_calls",
    "metadata",
    "moderation",
    "multi_agent",
    "previous_response_id",
    "prompt",
    "prompt_cache_retention",
    "safety_identifier",
    "temperature",
    "top_logprobs",
    "top_p",
    "truncation",
    "user",
];

/// A Responses `body` as this API takes it: streamed, the system prompt as
/// `instructions`, and the tools in an `additional_tools` item (it refuses
/// plain functions in `tools`).
pub(crate) fn fit_body(mut body: Value, session_id: Option<&str>) -> Value {
    let Some(fields) = body.as_object_mut() else {
        return body;
    };
    for field in UNSUPPORTED {
        fields.remove(*field);
    }
    fields.insert("store".to_string(), json!(false));
    fields.insert("stream".to_string(), json!(true));
    if let Some(session) = session_id {
        fields.insert("prompt_cache_key".to_string(), json!(session));
    }
    let tools = match fields.remove("tools") {
        Some(Value::Array(tools)) => tools,
        _ => Vec::new(),
    };
    if tools.is_empty() {
        fields.remove("tool_choice");
    }
    let Some(input) = fields.get_mut("input").and_then(Value::as_array_mut) else {
        return body;
    };
    let mut instructions = Vec::new();
    while input.first().is_some_and(|item| item["role"] == "system") {
        let item = input.remove(0);
        instructions.extend(item["content"].as_str().map(str::to_string));
    }
    for item in input.iter_mut().filter(|item| item["role"] == "system") {
        item["role"] = json!("developer");
    }
    if !tools.is_empty() {
        input.insert(
            0,
            json!({"type": "additional_tools", "role": "developer", "tools": tools}),
        );
    }
    if !instructions.is_empty() {
        fields.insert("instructions".to_string(), json!(instructions.join("\n\n")));
    }
    body
}

/// Larger bodies are sent compressed: this API refuses plain ones over about
/// 1 MiB (a few images), and takes zstd.
const COMPRESS_OVER: usize = 256 * 1024;

/// Puts `body` and the conversation's id on `request`.
pub(crate) fn with_body(
    request: reqwest::RequestBuilder,
    body: &Value,
    session_id: Option<&str>,
) -> Result<reqwest::RequestBuilder, ApiError> {
    let mut request = request.header("user-agent", USER_AGENT);
    if let Some(session) = session_id {
        // The prompt cache is found by these, as for the Codex CLI.
        request = request
            .header("session-id", session)
            .header("thread-id", session);
    }
    let bytes = body.to_string().into_bytes();
    if bytes.len() <= COMPRESS_OVER {
        return Ok(request.body(bytes));
    }
    Ok(request
        .header("content-encoding", "zstd")
        .body(zstd::encode_all(bytes.as_slice(), 3)?))
}

/// An error of this API in terms of the plan. The general advice (check your
/// API key, try again in a moment) is wrong here.
pub(crate) fn explain(error: ApiError) -> ApiError {
    let ApiError::Api {
        mut status,
        error_type,
        message,
        request_id,
        body,
        mut retryable,
        suggested_action,
        retry_after,
    } = error
    else {
        return error;
    };
    let parsed: Value = serde_json::from_str(&body).unwrap_or_default();
    let code = [&parsed["error"]["code"], &parsed["error"]["type"]]
        .into_iter()
        .find_map(Value::as_str)
        .or(error_type.as_deref())
        .unwrap_or_default()
        .to_string();
    let mut said = message
        .or_else(|| parsed["detail"].as_str().map(shown))
        .unwrap_or_else(|| shown(&body));
    let trace = request_id
        .as_ref()
        .map(|id| format!(" [trace {id}]"))
        .unwrap_or_default();
    match code.as_str() {
        code if code.ends_with("usage_limit_exceeded") => {
            status = reqwest::StatusCode::TOO_MANY_REQUESTS;
            retryable = false;
            said = format!(
                "you reached a usage limit of your ChatGPT plan, or the limit you set for ene. See and change it at {USAGE_URL}, or switch with /model"
            );
        }
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => {
            status = reqwest::StatusCode::SERVICE_UNAVAILABLE;
            retryable = true;
        }
        "subscription_sharing_user_not_eligible" => {
            return ApiError::Auth(format!(
                "this ChatGPT account, workspace or region cannot use its plan in other apps: {said}{trace}"
            ));
        }
        "subscription_sharing_unsupported_capability" => retryable = false,
        _ if status == reqwest::StatusCode::UNAUTHORIZED => {
            return ApiError::Auth(format!(
                "ChatGPT did not accept the sign-in: {said}{trace}. Run /login to sign in again"
            ));
        }
        _ if status == reqwest::StatusCode::FORBIDDEN => {
            return ApiError::Auth(format!("ChatGPT refused the request: {said}{trace}"));
        }
        _ => {}
    }
    ApiError::Api {
        status,
        error_type: Some(if code.is_empty() {
            "chatgpt".to_string()
        } else {
            code
        }),
        message: Some(said),
        request_id,
        body,
        retryable,
        suggested_action,
        retry_after,
    }
}

// --- Models --------------------------------------------------------------

/// A model the plan offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanModel {
    pub id: String,
    /// The plan's window, smaller than the API's for the same model.
    pub context_window: Option<u32>,
}

/// How long a failed listing is remembered before trying again.
const RETRY_AFTER: Duration = Duration::from_secs(300);
/// When the models were last listed, and what came of it.
type Listed = Option<(Instant, Option<Vec<PlanModel>>)>;
static LISTED: Mutex<Listed> = Mutex::new(None);

fn listed() -> std::sync::MutexGuard<'static, Listed> {
    LISTED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn forget_models() {
    *listed() = None;
}

/// The models the account in use can choose, in `OpenAI`'s order.
pub async fn plan_models() -> Result<Vec<PlanModel>, String> {
    let models = fetch_models().await;
    *listed() = Some((Instant::now(), models.as_ref().ok().cloned()));
    models
}

async fn fetch_models() -> Result<Vec<PlanModel>, String> {
    let account = active_account().ok_or(SIGNED_OUT)?;
    let request = http()
        .map_err(text)?
        .get(format!("{}/models", account.api_url));
    let response = send_with_account(request).await.map_err(text)?;
    let status = response.status();
    let body = response.text().await.map_err(text)?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {}", shown(&body)));
    }
    parse_models(&body).ok_or_else(|| "unexpected reply: no model list".to_string())
}

fn parse_models(body: &str) -> Option<Vec<PlanModel>> {
    let body: Value = serde_json::from_str(body).ok()?;
    let models = body["models"].as_array()?;
    Some(
        models
            .iter()
            .filter(|model| model["visibility"] == "list" && model["supported_in_api"] != false)
            .filter_map(|model| {
                Some(PlanModel {
                    id: model["slug"].as_str()?.to_string(),
                    context_window: model["context_window"]
                        .as_u64()
                        .and_then(|window| u32::try_from(window).ok())
                        .filter(|window| *window > 0),
                })
            })
            .collect(),
    )
}

/// The context window of the plan's model `id`. Lists the models when that
/// has not been done yet.
pub(crate) fn context_window(id: &str) -> Option<u32> {
    let known = |listed: &Listed| {
        let (at, models) = listed.as_ref()?;
        (models.is_some() || at.elapsed() < RETRY_AFTER).then(|| {
            let model = models.as_ref()?.iter().find(|model| model.id == id)?;
            model.context_window
        })
    };
    if let Some(window) = known(&listed()) {
        return window;
    }
    active_account()?;
    std::thread::spawn(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map(|runtime| runtime.block_on(plan_models()).is_ok())
    })
    .join()
    .ok()?
    .ok()?;
    let window = known(&listed());
    window.flatten()
}

#[cfg(test)]
#[path = "chatgpt_tests.rs"]
mod tests;
