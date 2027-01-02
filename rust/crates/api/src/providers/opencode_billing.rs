//! Who pays for an `opencode/` model, decided before each request: the Go
//! subscription, or the balance, and then only with the user's approval.
//!
//! Whether a model is in the plan ([`Eligibility`]) and whether ene may spend
//! on it (a grant, or the `opencodeBalance` setting) are separate questions.
//! What the workspace did not say is [`Eligibility::Unknown`], never "not in
//! the plan, so the balance": that once sent a request to the balance because
//! a lookup had failed.
//!
//! What was learned is kept per [`Scope`] (server, credential, workspace), so
//! one account's plan never answers for another's.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::opencode::{self, Session};
use crate::error::ApiError;

/// The user's standing approval, in `~/.ene/settings.json` only: a project's
/// settings come with its repository and must not spend the user's money.
pub const BALANCE_SETTING: &str = "opencodeBalance";

/// How long the workspace's answer counts.
const FRESH: Duration = Duration::from_secs(15 * 60);
/// The same for a failed or partial one. Requests made together share it.
const RETRY_AFTER: Duration = Duration::from_secs(10);
/// Accounts remembered at a time.
const MAX_SCOPES: usize = 4;

/// Whether the workspace can use a model, and through what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Eligibility {
    Go,
    BalanceOnly,
    /// Neither offers it, or the workspace turned it off.
    Unavailable,
    Unknown(DiscoveryFailure),
}

/// Why the workspace's models are not known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryFailure {
    /// No answer: the network, a timeout, a server error.
    Unreachable(String),
    /// The Console did not accept the sign-in or key.
    Refused(String),
    /// An answer ene cannot read.
    Malformed(&'static str),
    /// Another account or workspace was chosen in the meantime.
    AccountChanged,
}

impl std::fmt::Display for DiscoveryFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Worded as the connection problem it is: a fallback model the
            // user configured for those may take over.
            Self::Unreachable(why) => write!(f, "no connection to OpenCode ({why})"),
            Self::Refused(why) => write!(f, "OpenCode refused to list them: {why}"),
            Self::Malformed(what) => write!(f, "OpenCode sent {what}"),
            Self::AccountChanged => f.write_str("the OpenCode account or workspace changed"),
        }
    }
}

/// Why a request was not sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockReason {
    ApprovalRequired,
    Unavailable,
    Unknown(DiscoveryFailure),
}

/// A request ene did not send, because nobody agreed to pay for it or it is
/// not known who would.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    /// Without the `opencode/`.
    pub model: String,
    pub workspace: String,
    pub reason: BlockReason,
}

impl Blocked {
    /// The kind in JSON errors, and the start of the message.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self.reason {
            BlockReason::ApprovalRequired => "opencode_approval_required",
            BlockReason::Unavailable => "opencode_model_unavailable",
            BlockReason::Unknown(_) => "opencode_billing_unknown",
        }
    }
}

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            model, workspace, ..
        } = self;
        write!(f, "{}: ", self.kind())?;
        match &self.reason {
            BlockReason::ApprovalRequired => write!(
                f,
                "opencode/{model} is not in the Go plan of {workspace}; it would be paid from the balance, which was not approved. Nothing was sent.\nApprove it when ene asks, or allow it for good in ~/.ene/settings.json: \"{BALANCE_SETTING}\": {{\"models\": [\"{model}\"]}}. /model lists what the plan includes."
            ),
            BlockReason::Unavailable => write!(
                f,
                "{workspace} does not offer opencode/{model}. Nothing was sent.\nPick another with /model, or enable it in the OpenCode Console."
            ),
            BlockReason::Unknown(why) => write!(
                f,
                "it is not known whether the Go plan of {workspace} includes opencode/{model}: {why}. Nothing was sent, as it could have been charged to the balance.\nTry again in a moment; if it stays, sign in again with /login or pick another model with /model."
            ),
        }
    }
}

/// Whose models and whose money: no answer or approval counts outside it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Scope {
    server: String,
    /// The account, or a digest of the API key. Never the key itself.
    identity: String,
    workspace_id: Option<String>,
    workspace_name: Option<String>,
}

impl std::fmt::Debug for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Scope({})", self.workspace())
    }
}

impl Scope {
    /// Of `api_key`, or without one of the signed-in account.
    fn of(api_key: Option<&str>) -> Result<Self, ApiError> {
        if let Some(key) = api_key {
            let digest = ring::digest::digest(&ring::digest::SHA256, key.as_bytes());
            let identity = digest.as_ref().iter().map(|byte| format!("{byte:02x}"));
            return Ok(Self {
                server: opencode::console_server(),
                identity: identity.collect(),
                workspace_id: None,
                workspace_name: None,
            });
        }
        opencode::saved_session()
            .map(|session| Self::of_session(&session))
            .ok_or_else(|| ApiError::Auth(opencode::SIGNED_OUT.to_string()))
    }

    pub(super) fn of_session(session: &Session) -> Self {
        Self {
            server: session.server.clone(),
            identity: format!("account {}", session.email.as_deref().unwrap_or_default()),
            workspace_id: session.org_id.clone(),
            workspace_name: session.org_name.clone(),
        }
    }

    fn workspace(&self) -> String {
        match self.workspace_name.as_ref().or(self.workspace_id.as_ref()) {
            Some(workspace) => format!("the workspace {workspace}"),
            None => "your OpenCode workspace".to_string(),
        }
    }

    fn blocked(&self, model: &str, reason: BlockReason) -> ApiError {
        ApiError::OpenCodeBlocked(Box::new(Blocked {
            model: model.to_string(),
            workspace: self.workspace(),
            reason,
        }))
    }

    pub(super) fn account_changed(&self, model: &str) -> ApiError {
        self.blocked(
            model,
            BlockReason::Unknown(DiscoveryFailure::AccountChanged),
        )
    }
}

/// What the workspace says about one of the two APIs.
#[derive(Debug, Clone, Default)]
struct Offer {
    /// The workspace has it at all.
    enabled: bool,
    /// The models the workspace added (`true`) or turned off.
    changes: BTreeMap<String, bool>,
    /// The models served to everyone.
    listed: Option<Result<BTreeSet<String>, DiscoveryFailure>>,
}

impl Offer {
    fn read(config: &Value, provider: &str) -> Result<Self, DiscoveryFailure> {
        const BAD: DiscoveryFailure =
            DiscoveryFailure::Malformed("a workspace configuration ene cannot read");
        let providers = config.get("providers").and_then(Value::as_object);
        let Some(entry) = providers.ok_or(BAD)?.get(provider) else {
            return Ok(Self::default());
        };
        let entry = entry.as_object().ok_or(BAD)?;
        let mut changes = BTreeMap::new();
        match entry.get("models") {
            None | Some(Value::Null) => {}
            Some(Value::Object(models)) => {
                for (id, model) in models {
                    let model = model.as_object().ok_or(BAD)?;
                    let disabled = match model.get("disabled") {
                        None | Some(Value::Null) => false,
                        Some(disabled) => disabled.as_bool().ok_or(BAD)?,
                    };
                    changes.insert(id.clone(), !disabled);
                }
            }
            Some(_) => return Err(BAD),
        }
        Ok(Self {
            enabled: true,
            changes,
            listed: None,
        })
    }

    /// Whether it serves `id`; the reason when that is not known.
    fn serves(&self, id: &str) -> Result<bool, &DiscoveryFailure> {
        if !self.enabled {
            return Ok(false);
        }
        if let Some(offered) = self.changes.get(id) {
            return Ok(*offered);
        }
        match &self.listed {
            None => Ok(false),
            Some(Ok(listed)) => Ok(listed.contains(id)),
            Some(Err(why)) => Err(why),
        }
    }

    /// The ids it is known to serve.
    fn ids(&self) -> BTreeSet<String> {
        let listed = self.listed.iter().flatten().flatten();
        let ids = listed.chain(self.changes.keys());
        ids.filter(|id| self.serves(id) == Ok(true))
            .cloned()
            .collect()
    }

    const fn complete(&self) -> bool {
        !matches!(self.listed, Some(Err(_)))
    }
}

/// What a workspace's models are, as far as it said.
#[derive(Debug, Default)]
struct Evidence {
    go: Offer,
    balance: Offer,
}

impl Evidence {
    fn eligibility(&self, id: &str) -> Eligibility {
        match (self.go.serves(id), self.balance.serves(id)) {
            (Ok(true), _) => Eligibility::Go,
            // Not finding it in the balance's list does not help when the
            // plan may have it, and finding it there proves nothing.
            (Err(why), _) | (Ok(false), Err(why)) => Eligibility::Unknown(why.clone()),
            (Ok(false), Ok(true)) => Eligibility::BalanceOnly,
            (Ok(false), Ok(false)) => Eligibility::Unavailable,
        }
    }
}

type Found = Result<Arc<Evidence>, DiscoveryFailure>;

struct Known {
    scope: Scope,
    at: Instant,
    found: Found,
    /// The last answer, kept over a failed refresh: it can still say that the
    /// plan has a model, which spends nothing. It never allows the balance.
    last: Option<Arc<Evidence>>,
}

impl Known {
    fn is_fresh(&self, max_age: Duration) -> bool {
        let complete = matches!(&self.found, Ok(it) if it.go.complete() && it.balance.complete());
        clock().saturating_duration_since(self.at)
            < if complete {
                max_age
            } else {
                max_age.min(RETRY_AFTER)
            }
    }
}

/// How long an approval lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// For the message being answered, until [`end_message`].
    Message,
    /// Until ene exits, or the account changes.
    Session,
}

struct Grant {
    scope: Scope,
    model: String,
    lasts: Approval,
}

#[derive(Default)]
struct State {
    known: Vec<Known>,
    grants: Vec<Grant>,
    /// Goes up at each sign-in and sign-out. What was asked before one is not
    /// kept after it.
    generation: u64,
}

static STATE: Mutex<State> = Mutex::new(State {
    known: Vec::new(),
    grants: Vec::new(),
    generation: 0,
});

/// Held while the workspace is asked: requests made together ask once.
static ASKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn clock() -> Instant {
    #[cfg(test)]
    return Instant::now() + tests::clock_offset();
    #[cfg(not(test))]
    Instant::now()
}

/// Forgets models and approvals: the account is another one now.
pub(super) fn forget() {
    let mut state = state();
    state.known.clear();
    state.grants.clear();
    state.generation += 1;
}

/// A decision to send a request: where, and as whom.
#[derive(Debug, Clone)]
pub(crate) struct Approved {
    pub go: bool,
    pub scope: Scope,
}

/// Who pays for `id`, as the owner of `api_key` or the signed-in account.
/// [`ApiError::OpenCodeBlocked`] when nobody agreed to, or it is not known.
pub(crate) async fn approve(id: &str, api_key: Option<&str>) -> Result<Approved, ApiError> {
    let (scope, eligibility) = eligibility(id, api_key).await?;
    let reason = match eligibility {
        Eligibility::Go => return Ok(Approved { go: true, scope }),
        Eligibility::BalanceOnly if may_spend(&scope, id) => {
            return Ok(Approved { go: false, scope })
        }
        Eligibility::BalanceOnly => BlockReason::ApprovalRequired,
        Eligibility::Unavailable => BlockReason::Unavailable,
        // The plan's own API never charges the balance, so a model the
        // catalog lists in the plan may be tried there.
        Eligibility::Unknown(why)
            if why != DiscoveryFailure::AccountChanged && catalog_says_go(id) =>
        {
            return Ok(Approved { go: true, scope })
        }
        Eligibility::Unknown(why) => BlockReason::Unknown(why),
    };
    Err(scope.blocked(id, reason))
}

fn catalog_says_go(id: &str) -> bool {
    super::catalog::lists_model(opencode::GO, id).unwrap_or(false)
}

async fn eligibility(id: &str, api_key: Option<&str>) -> Result<(Scope, Eligibility), ApiError> {
    let mut scope = Scope::of(api_key)?;
    // Asking can itself move the account to the workspace its new token is
    // for; then ask once more, for that one.
    for _ in 0..2 {
        let (found, last) = evidence(&scope, api_key, FRESH).await;
        let now = Scope::of(api_key)?;
        if now != scope {
            scope = now;
            continue;
        }
        let eligibility = match found {
            Ok(evidence) => evidence.eligibility(id),
            Err(_) if last.is_some_and(|last| last.go.serves(id) == Ok(true)) => Eligibility::Go,
            Err(why) => Eligibility::Unknown(why),
        };
        return Ok((scope, eligibility));
    }
    Ok((
        scope,
        Eligibility::Unknown(DiscoveryFailure::AccountChanged),
    ))
}

/// What is known for `scope`, asked anew when older than `max_age`, and the
/// answer before a failure.
async fn evidence(
    scope: &Scope,
    api_key: Option<&str>,
    max_age: Duration,
) -> (Found, Option<Arc<Evidence>>) {
    let fresh = || {
        let state = state();
        let known = state.known.iter().find(|known| known.scope == *scope)?;
        known
            .is_fresh(max_age)
            .then(|| (known.found.clone(), known.last.clone()))
    };
    if let Some(known) = fresh() {
        return known;
    }
    let _asking = ASKING.lock().await;
    if let Some(known) = fresh() {
        return known;
    }
    let generation = state().generation;
    let found = ask(scope, api_key).await.map(Arc::new);
    let mut state = state();
    if state.generation != generation {
        return (Err(DiscoveryFailure::AccountChanged), None);
    }
    let before = state
        .known
        .iter()
        .position(|known| known.scope == *scope)
        .map(|at| state.known.remove(at));
    let last = match &found {
        Ok(evidence) => Some(Arc::clone(evidence)),
        Err(_) => before.and_then(|known| known.last),
    };
    if state.known.len() >= MAX_SCOPES {
        state.known.remove(0);
    }
    state.known.push(Known {
        scope: scope.clone(),
        at: clock(),
        found: found.clone(),
        last: last.clone(),
    });
    (found, last)
}

/// Asks the workspace for its configuration and `OpenCode` for both lists.
async fn ask(scope: &Scope, api_key: Option<&str>) -> Result<Evidence, DiscoveryFailure> {
    let unreachable = |error: reqwest::Error| DiscoveryFailure::Unreachable(error_text(&error));
    let http = opencode::http().map_err(unreachable)?;
    let request = http.get(format!("{}/api/v2/config", scope.server));
    let response = match api_key {
        Some(key) => request.bearer_auth(key).send().await.map_err(unreachable)?,
        None => opencode::send_with_account(request)
            .await
            .map_err(|error| match error {
                ApiError::Auth(why) => DiscoveryFailure::Refused(why),
                other => DiscoveryFailure::Unreachable(other.to_string()),
            })?,
    };
    let status = response.status();
    let body = response.text().await.map_err(unreachable)?;
    let config = serde_json::from_str::<Value>(&body).ok();
    let tag = config.as_ref().and_then(|config| config["_tag"].as_str());
    if tag == Some("SsoRequired") {
        return Err(DiscoveryFailure::Refused(format!(
            "your workspace requires SSO; sign in at {} and try again",
            scope.server
        )));
    }
    if !status.is_success() {
        let why = format!("HTTP {}", status.as_u16());
        return Err(if status.is_client_error() && status.as_u16() != 429 {
            DiscoveryFailure::Refused(why)
        } else {
            DiscoveryFailure::Unreachable(why)
        });
    }
    let config = config.ok_or(DiscoveryFailure::Malformed("something that is not JSON"))?;
    let mut go = Offer::read(&config, opencode::GO)?;
    let mut balance = Offer::read(&config, opencode::BALANCE)?;
    let list = async |offer: &Offer, go| match offer.enabled {
        true => Some(listed(&http, &opencode::inference_url(go, false)).await),
        false => None,
    };
    (go.listed, balance.listed) = tokio::join!(list(&go, true), list(&balance, false));
    Ok(Evidence { go, balance })
}

/// The models `base_url` serves. One entry ene cannot read makes the list
/// unknown: the missing model would look like one that is not in the plan.
async fn listed(
    http: &reqwest::Client,
    base_url: &str,
) -> Result<BTreeSet<String>, DiscoveryFailure> {
    const BAD: DiscoveryFailure = DiscoveryFailure::Malformed("a model list ene cannot read");
    let unreachable = |error: reqwest::Error| DiscoveryFailure::Unreachable(error_text(&error));
    let request = http.get(format!("{base_url}/models"));
    let response = request.send().await.map_err(unreachable)?;
    let status = response.status();
    if !status.is_success() {
        return Err(DiscoveryFailure::Unreachable(format!(
            "HTTP {} for the model list",
            status.as_u16()
        )));
    }
    let body = response.text().await.map_err(unreachable)?;
    let list: Value = serde_json::from_str(&body).map_err(|_| BAD)?;
    let entries = list["data"].as_array().ok_or(BAD)?;
    let ids = entries
        .iter()
        .map(|entry| entry["id"].as_str().filter(|id| !id.trim().is_empty()))
        .map(|id| id.map(str::to_string))
        .collect::<Option<BTreeSet<_>>>()
        .ok_or(BAD)?;
    if ids.is_empty() {
        return Err(DiscoveryFailure::Malformed("an empty model list"));
    }
    Ok(ids)
}

/// Short, and without the URL.
fn error_text(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "it timed out"
    } else if error.is_connect() {
        "it could not be reached"
    } else {
        "the answer was cut off"
    }
    .to_string()
}

/// Whether the user agreed to pay for `id` from the balance in `scope`.
fn may_spend(scope: &Scope, id: &str) -> bool {
    let granted = state()
        .grants
        .iter()
        .any(|grant| grant.scope == *scope && grant.model == id);
    granted
        || runtime::read_user_setting_value(BALANCE_SETTING)
            .is_some_and(|policy| allows(&policy, scope, id))
}

/// `{"models": ["claude-opus-5-6"], "workspace": "Lab"}`: the models (`"*"`
/// for all), and the one workspace it is for when given.
fn allows(policy: &Value, scope: &Scope, id: &str) -> bool {
    let for_this = match policy.get("workspace") {
        None | Some(Value::Null) => true,
        Some(wanted) => wanted.as_str().is_some_and(|wanted| {
            [&scope.workspace_id, &scope.workspace_name]
                .into_iter()
                .flatten()
                .any(|known| known == wanted)
        }),
    };
    let models = policy["models"].as_array().into_iter().flatten();
    for_this
        && models
            .filter_map(Value::as_str)
            .any(|model| model == "*" || model.strip_prefix("opencode/").unwrap_or(model) == id)
}

/// A model only the balance pays for, which the user has not agreed to yet.
/// Made by [`needs_approval`]; what is approved is exactly this model in this
/// workspace.
#[derive(Debug, Clone)]
pub struct SpendRequest {
    scope: Scope,
    model: String,
}

impl SpendRequest {
    /// Without the `opencode/`.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    #[must_use]
    pub fn workspace(&self) -> String {
        self.scope.workspace()
    }

    /// The user said yes. Only for answers of the user: nothing a model wrote
    /// may lead here.
    pub fn grant(self, lasts: Approval) {
        state().grants.push(Grant {
            scope: self.scope,
            model: self.model,
            lasts,
        });
    }
}

/// What the user has to approve before `model` can be used, if anything.
/// `None` also when that is not known: the request itself then says why.
pub async fn needs_approval(model: &str) -> Option<SpendRequest> {
    let model = crate::resolve_model_alias(model);
    let id = managed_id(&model)?;
    let key = environment_key();
    let (scope, eligibility) = eligibility(id, key.as_deref()).await.ok()?;
    (eligibility == Eligibility::BalanceOnly && !may_spend(&scope, id)).then(|| SpendRequest {
        scope,
        model: id.to_string(),
    })
}

/// Ends the approvals given for one message.
pub fn end_message() {
    state()
        .grants
        .retain(|grant| grant.lasts != Approval::Message);
}

/// The id of an `opencode/` model (or `opencode-go/`, its old name) that goes
/// to `OpenCode` itself, not to a base URL or local server of the user's.
fn managed_id(model: &str) -> Option<&str> {
    let (prefix, id) = model.split_once('/')?;
    let set = |name| std::env::var(name).is_ok_and(|value: String| !value.trim().is_empty());
    (matches!(prefix, opencode::BALANCE | opencode::GO)
        && !set("OPENCODE_BASE_URL")
        && std::env::var_os("OLLAMA_HOST").is_none())
    .then_some(id)
}

fn environment_key() -> Option<String> {
    std::env::var(opencode::API_KEY_ENV)
        .ok()
        .filter(|key| !key.is_empty())
}

/// Who pays for a model, for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Funding {
    Go,
    Balance,
    Unavailable,
    /// Not asked yet, no answer, or a server of the user's own.
    Unverified,
}

/// Who pays for `model`, as last heard from the workspace in use; `None` for
/// another provider's model. Does not ask.
#[must_use]
pub fn funding(model: &str) -> Option<Funding> {
    let prefix = model.split_once('/')?.0;
    if !matches!(prefix, opencode::BALANCE | opencode::GO) {
        return None;
    }
    let known = || {
        let id = managed_id(model)?;
        let scope = Scope::of(environment_key().as_deref()).ok()?;
        let state = state();
        let known = state.known.iter().find(|known| known.scope == scope)?;
        Some(known.last.as_ref()?.eligibility(id))
    };
    Some(
        known().map_or(Funding::Unverified, |eligibility| match eligibility {
            Eligibility::Go => Funding::Go,
            Eligibility::BalanceOnly => Funding::Balance,
            Eligibility::Unavailable => Funding::Unavailable,
            Eligibility::Unknown(_) => Funding::Unverified,
        }),
    )
}

/// A model the workspace can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceModel {
    pub id: String,
    pub funding: Funding,
}

/// The models the workspace can use for writing text: the subscription's,
/// then those only the balance pays for. Asks as the owner of `api_key`, or
/// without one as the signed-in account.
pub async fn workspace_models(api_key: Option<&str>) -> Result<Vec<WorkspaceModel>, String> {
    let scope = Scope::of(api_key).map_err(|error| error.to_string())?;
    let (found, _) = evidence(&scope, api_key, RETRY_AFTER).await;
    let evidence = found.map_err(|why| why.to_string())?;
    if let (Some(Err(why)), Some(Err(_)) | None) = (&evidence.go.listed, &evidence.balance.listed) {
        return Err(why.to_string());
    }
    // OpenCode's embedding, image and voice models are served, but not in the
    // catalog. What the workspace added itself is shown as it is.
    let writes_text = |offer: &Offer, provider, id: &str| {
        offer.changes.contains_key(id) || super::catalog::lists_model(provider, id).unwrap_or(true)
    };
    let go = evidence.go.ids();
    let balance = evidence.balance.ids();
    let plan = go
        .iter()
        .filter(|id| writes_text(&evidence.go, opencode::GO, id));
    let paid = balance.iter().filter(|id| {
        !go.contains(*id)
            && writes_text(&evidence.balance, opencode::BALANCE, id)
            // The balance's free models are served to OpenCode's app only.
            && !super::catalog::is_free(opencode::BALANCE, id)
    });
    Ok(plan
        .chain(paid)
        .map(|id| WorkspaceModel {
            id: id.clone(),
            funding: match evidence.eligibility(id) {
                Eligibility::Go => Funding::Go,
                Eligibility::BalanceOnly => Funding::Balance,
                Eligibility::Unavailable => Funding::Unavailable,
                Eligibility::Unknown(_) => Funding::Unverified,
            },
        })
        .collect())
}

#[cfg(test)]
#[path = "opencode_billing_tests.rs"]
pub(super) mod tests;
