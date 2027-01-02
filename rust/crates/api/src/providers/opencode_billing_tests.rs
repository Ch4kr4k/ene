//! Where `opencode/` requests go, and who pays, against a mock `OpenCode`.

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::client::ProviderClient;
use crate::types::{InputMessage, MessageRequest};

/// How far the clock was moved on.
static LATER: Mutex<Duration> = Mutex::new(Duration::ZERO);

pub(super) fn clock_offset() -> Duration {
    *LATER.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wait(time: Duration) {
    *LATER.lock().unwrap_or_else(PoisonError::into_inner) += time;
}

static ORIGIN: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn origin() -> Option<String> {
    ORIGIN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// A catalog naming an API for each protocol; `hinted` is in the Go plan.
fn catalog() -> String {
    let model = |npm: Option<&str>| {
        let mut model = json!({"limit": {"context": 100_000, "output": 8_000},
            "cost": {"input": 1.0, "output": 2.0}});
        if let Some(npm) = npm {
            model["provider"] = json!({ "npm": npm });
        }
        model
    };
    let models = || {
        json!({
            "glm": model(None),
            "gpt-x": model(Some("@ai-sdk/openai")),
            "claude-opus-5-6": model(Some("@ai-sdk/anthropic")),
        })
    };
    let mut go = models();
    go["hinted"] = model(None);
    json!({
        "opencode": {"id": "opencode", "npm": "@ai-sdk/openai-compatible",
            "api": "https://opencode.ai/inference/openai/v1", "env": ["OPENCODE_API_KEY"],
            "models": models()},
        "opencode-go": {"id": "opencode-go", "npm": "@ai-sdk/openai-compatible",
            "api": "https://opencode.ai/inference/go/openai/v1", "env": ["OPENCODE_API_KEY"],
            "models": go},
    })
    .to_string()
}

/// What the mock answers to a path: a status and a body.
type Answer = (u16, String);
type Answers = Arc<dyn Fn(&str, &str) -> Answer + Send + Sync>;

/// A mock `OpenCode`: the Console, both model lists and both APIs.
struct Mock {
    seen: Arc<Mutex<Vec<String>>>,
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    home: std::path::PathBuf,
    _lock: std::sync::MutexGuard<'static, ()>,
}

const INFERENCE: [&str; 3] = ["/chat/completions", "/responses", "/v1/messages"];

impl Mock {
    async fn start(answers: impl Fn(&str, &str) -> Answer + Send + Sync + 'static) -> Self {
        let lock = crate::test_env_lock();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let home = std::env::temp_dir().join(format!("ene-routing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let mut saved = Vec::new();
        for (name, value) in [
            ("ENE_CONFIG_HOME", Some(home.as_os_str().to_owned())),
            (
                "ENE_OPENCODE_CONSOLE_URL",
                Some(format!("{origin}/console").into()),
            ),
            ("OPENCODE_API_KEY", Some("key-a".into())),
            ("OPENCODE_BASE_URL", None),
            ("OLLAMA_HOST", None),
        ] {
            saved.push((name, std::env::var_os(name)));
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        *ORIGIN.lock().unwrap_or_else(PoisonError::into_inner) = Some(origin);
        forget();
        super::super::catalog::use_in_test(Some(&catalog()));
        let seen = Arc::<Mutex<Vec<String>>>::default();
        let answers: Answers = Arc::new(answers);
        let requests = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(answer(socket, Arc::clone(&answers), Arc::clone(&requests)));
            }
        });
        Self {
            seen,
            saved,
            home,
            _lock: lock,
        }
    }

    fn count(&self, matches: impl Fn(&str) -> bool) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|path| matches(path)).count()
    }

    /// Model requests to the Go API and to the balance's.
    fn calls(&self) -> (usize, usize) {
        let inference = |path: &str| INFERENCE.iter().any(|end| path.ends_with(end));
        let go = |path: &str| path.starts_with("/inference/go/");
        (
            self.count(|path| inference(path) && go(path)),
            self.count(|path| inference(path) && !go(path)),
        )
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        *ORIGIN.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *LATER.lock().unwrap_or_else(PoisonError::into_inner) = Duration::ZERO;
        forget();
        super::super::catalog::use_in_test(None);
        for (name, value) in self.saved.drain(..) {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

async fn answer(
    mut socket: tokio::net::TcpStream,
    answers: Answers,
    seen: Arc<Mutex<Vec<String>>>,
) {
    let mut text = Vec::new();
    let mut chunk = [0_u8; 4096];
    let request = loop {
        let read = socket.read(&mut chunk).await.unwrap_or(0);
        text.extend_from_slice(&chunk[..read]);
        let request = String::from_utf8_lossy(&text).to_string();
        let complete = request.split_once("\r\n\r\n").is_some_and(|(head, body)| {
            let length = head.lines().find_map(|line| {
                let line = line.to_ascii_lowercase();
                line.strip_prefix("content-length:")?.trim().parse().ok()
            });
            body.len() >= length.unwrap_or(0)
        });
        if complete || read == 0 {
            break request;
        }
    };
    let path = request.split(' ').nth(1).unwrap_or_default().to_string();
    seen.lock().unwrap().push(path.clone());
    let (status, body) = answers(&path, &request);
    let reply = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(reply.as_bytes()).await;
}

fn config(go: &Value, balance: &Value) -> Answer {
    let providers = json!({"opencode-go": {"models": go}, "opencode": {"models": balance}});
    (200, json!({ "providers": providers }).to_string())
}

fn list(ids: &[&str]) -> Answer {
    let data = ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>();
    (200, json!({ "data": data }).to_string())
}

/// A reply in the protocol of `path`.
fn reply(path: &str) -> Answer {
    let body = if path.ends_with("/v1/messages") {
        json!({"id": "m", "type": "message", "role": "assistant", "model": "x",
            "content": [{"type": "text", "text": "hi"}], "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}})
    } else if path.ends_with("/responses") {
        json!({"id": "r", "object": "response", "status": "completed", "model": "x",
            "output": [{"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": "hi"}]}],
            "usage": {"input_tokens": 1, "output_tokens": 1}})
    } else {
        json!({"id": "c", "model": "x", "choices": [{"index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": "hi"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}})
    };
    (200, body.to_string())
}

fn request(model: &str) -> MessageRequest {
    MessageRequest {
        model: model.to_string(),
        max_tokens: 100,
        messages: vec![InputMessage::user_text("hi")],
        ..Default::default()
    }
}

fn client(model: &str) -> ProviderClient {
    ProviderClient::from_model(model)
        .unwrap()
        .with_retry_policy(2, Duration::from_millis(1), Duration::from_millis(1))
}

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

/// The protocols `OpenCode` serves models through.
const MODELS: [&str; 3] = ["glm", "gpt-x", "claude-opus-5-6"];
const CONFIG: &str = "/console/api/v2/config";
const GO_LIST: &str = "/inference/go/openai/v1/models";
const BALANCE_LIST: &str = "/inference/openai/v1/models";

/// A workspace with both, serving these models.
fn workspace(go: &[&str], balance: &[&str]) -> impl Fn(&str, &str) -> Answer + use<> {
    let (go, balance) = (list(go), list(balance));
    move |path, _| match path {
        CONFIG => config(&json!({}), &json!({})),
        GO_LIST => go.clone(),
        BALANCE_LIST => balance.clone(),
        _ => reply(path),
    }
}

async fn send(id: &str) -> Result<(), ApiError> {
    let model = format!("opencode/{id}");
    let sent = client(&model).send_message(&request(&model)).await;
    sent.map(|_| ())
}

async fn stream(id: &str) -> Result<(), ApiError> {
    let model = format!("opencode/{id}");
    let sent = client(&model).stream_message(&request(&model)).await;
    sent.map(|_| ())
}

fn why(sent: Result<(), ApiError>) -> BlockReason {
    match sent {
        Err(ApiError::OpenCodeBlocked(blocked)) => blocked.reason,
        other => panic!("not blocked: {other:?}"),
    }
}

async fn grant(id: &str, lasts: Approval) {
    let needed = needs_approval(&format!("opencode/{id}")).await;
    needed.expect("needs approval").grant(lasts);
}

fn allow(mock: &Mock, policy: &Value) {
    let settings = json!({ BALANCE_SETTING: policy }).to_string();
    std::fs::write(mock.home.join("settings.json"), settings).unwrap();
}

fn sign_in(org: &str) {
    std::env::remove_var("OPENCODE_API_KEY");
    let session = json!({"server": opencode::console_server(), "accessToken": "token",
        "refreshToken": "refresh", "expiresAt": u64::MAX, "orgId": org,
        "email": "me@example.com"});
    opencode::save_session(&serde_json::from_value(session).unwrap()).unwrap();
}

/// As the signed-in account: the mock is on another host than the real
/// provider, which `ProviderClient::from_model` checks.
async fn send_as_account(id: &str) -> Result<(), ApiError> {
    let model = format!("opencode/{id}");
    let config = crate::providers::hosted::hosted_openai_provider("opencode")
        .unwrap()
        .config;
    let client = crate::OpenAiCompatClient::for_opencode_account(config);
    let client = ProviderClient::OpenAi(client);
    client.send_message(&request(&model)).await.map(|_| ())
}

#[test]
fn a_failed_lookup_never_spends_the_balance() {
    block_on(async {
        for failure in [
            (503, "{}"),
            (401, "{}"),
            (200, "not json"),
            (200, "{}"),
            (200, r#"{"providers": []}"#),
            (
                200,
                r#"{"providers": {"opencode": {"models": {"new": {"disabled": "no"}}}}}"#,
            ),
        ] {
            let mock = Mock::start(move |path, _| match path {
                CONFIG => (failure.0, failure.1.to_string()),
                GO_LIST | BALANCE_LIST => list(&["new"]),
                _ => reply(path),
            })
            .await;
            // Nothing says the plan has this one.
            assert!(matches!(why(send("new").await), BlockReason::Unknown(_)));
            assert!(matches!(why(stream("new").await), BlockReason::Unknown(_)));
            assert_eq!(mock.calls(), (0, 0), "{failure:?}");
        }
    });
}

#[test]
fn a_failed_lookup_is_not_kept() {
    block_on(async {
        let down = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let is_down = Arc::clone(&down);
        let up = workspace(&["new"], &[]);
        let mock = Mock::start(move |path, request| {
            if path == CONFIG && is_down.load(std::sync::atomic::Ordering::Relaxed) {
                return (200, "{}".to_string());
            }
            up(path, request)
        })
        .await;
        assert!(matches!(why(send("new").await), BlockReason::Unknown(_)));
        down.store(false, std::sync::atomic::Ordering::Relaxed);
        wait(RETRY_AFTER);
        send("new").await.unwrap();
        assert_eq!(mock.calls(), (1, 0));
    });
}

#[test]
fn a_model_the_catalog_has_in_the_plan_is_tried_there_when_the_lookup_fails() {
    block_on(async {
        let mock = Mock::start(|path, _| match path {
            CONFIG => (503, String::new()),
            _ => reply(path),
        })
        .await;
        send("hinted").await.unwrap();
        assert_eq!(mock.calls(), (1, 0));
        assert_eq!(funding("opencode/hinted"), Some(Funding::Unverified));
    });
}

#[test]
fn the_plan_comes_first_on_every_protocol() {
    block_on(async {
        for id in MODELS {
            let mock = Mock::start(workspace(&MODELS, &MODELS)).await;
            send(id).await.unwrap();
            assert_eq!(mock.calls(), (1, 0), "{id}");
            stream(id).await.unwrap();
            assert_eq!(mock.calls(), (2, 0), "{id}");
            // The old prefix means the same.
            let old = format!("opencode-go/{id}");
            client(&old).send_message(&request(&old)).await.unwrap();
            assert_eq!(mock.calls(), (3, 0), "{id}");
            assert_eq!(funding(&old), Some(Funding::Go));
        }
    });
}

#[test]
fn the_balance_needs_an_approval_on_every_protocol() {
    block_on(async {
        for id in MODELS {
            let mock = Mock::start(workspace(&["other"], &MODELS)).await;
            assert_eq!(why(send(id).await), BlockReason::ApprovalRequired);
            assert_eq!(why(stream(id).await), BlockReason::ApprovalRequired);
            // The old name of the prefix is no promise of the plan.
            let old = format!("opencode-go/{id}");
            let sent = client(&old).send_message(&request(&old)).await;
            assert_eq!(why(sent.map(|_| ())), BlockReason::ApprovalRequired);
            assert_eq!(mock.calls(), (0, 0), "{id}");

            grant(id, Approval::Message).await;
            send(id).await.unwrap();
            assert_eq!(mock.calls(), (0, 1), "{id}");
            assert_eq!(funding(&old), Some(Funding::Balance));
            // For this model and message only.
            let other = MODELS.iter().find(|other| **other != id).unwrap();
            assert_eq!(why(send(other).await), BlockReason::ApprovalRequired);
            end_message();
            assert_eq!(why(stream(id).await), BlockReason::ApprovalRequired);
            assert_eq!(mock.calls(), (0, 1), "{id}");
        }
    });
}

#[test]
fn a_session_approval_outlasts_the_message() {
    block_on(async {
        let mock = Mock::start(workspace(&["other"], &["glm"])).await;
        grant("glm", Approval::Session).await;
        end_message();
        send("glm").await.unwrap();
        assert_eq!(mock.calls(), (0, 1));
        assert!(needs_approval("opencode/glm").await.is_none());
    });
}

#[test]
fn the_setting_allows_its_models_and_workspace_only() {
    block_on(async {
        let mock = Mock::start(workspace(&["other"], &["glm", "gpt-x"])).await;
        allow(&mock, &json!({"models": ["opencode/glm"]}));
        send("glm").await.unwrap();
        assert_eq!(why(send("gpt-x").await), BlockReason::ApprovalRequired);
        allow(&mock, &json!({"models": ["*"], "workspace": "org_1"}));
        assert_eq!(why(send("glm").await), BlockReason::ApprovalRequired);
        for malformed in [json!(true), json!({"models": "*"}), json!("allow")] {
            allow(&mock, &malformed);
            assert_eq!(why(send("glm").await), BlockReason::ApprovalRequired);
        }
        assert_eq!(mock.calls(), (0, 1));
        sign_in("org_1");
        allow(&mock, &json!({"models": ["*"], "workspace": "org_1"}));
        send_as_account("glm").await.unwrap();
        assert_eq!(mock.calls(), (0, 2));
    });
}

#[test]
fn a_model_turned_off_everywhere_is_unavailable() {
    block_on(async {
        let off = json!({"glm": {"disabled": true}});
        let mock = Mock::start(move |path, _| match path {
            CONFIG => config(&off, &off),
            GO_LIST | BALANCE_LIST => list(&MODELS),
            _ => reply(path),
        })
        .await;
        allow(&mock, &json!({"models": ["*"]}));
        assert_eq!(why(send("glm").await), BlockReason::Unavailable);
        assert_eq!(mock.calls(), (0, 0));
    });
}

#[test]
fn one_failed_list_leaves_what_the_other_proves() {
    block_on(async {
        for broken in [
            (500, String::new()),
            (200, "{}".to_string()),
            (200, r#"{"data": []}"#.to_string()),
            (200, r#"{"data": [{"id": "glm"}, {"name": 3}]}"#.to_string()),
        ] {
            let bad = broken.clone();
            let mock = Mock::start(move |path, _| match path {
                CONFIG => config(&json!({}), &json!({})),
                GO_LIST => list(&["glm"]),
                BALANCE_LIST => bad.clone(),
                _ => reply(path),
            })
            .await;
            send("glm").await.unwrap();
            assert!(matches!(why(send("new").await), BlockReason::Unknown(_)));
            assert_eq!(mock.calls(), (1, 0));
            drop(mock);

            // Without the plan's list, the balance having it proves nothing,
            // whatever was approved.
            let mock = Mock::start(move |path, _| match path {
                CONFIG => config(&json!({}), &json!({})),
                GO_LIST => broken.clone(),
                BALANCE_LIST => list(&["new"]),
                _ => reply(path),
            })
            .await;
            allow(&mock, &json!({"models": ["*"]}));
            assert!(matches!(why(send("new").await), BlockReason::Unknown(_)));
            assert_eq!(mock.calls(), (0, 0));
        }
    });
}

#[test]
fn a_used_up_plan_is_not_moved_to_the_balance() {
    block_on(async {
        for id in MODELS {
            let listing = workspace(&MODELS, &MODELS);
            let mock = Mock::start(move |path, request| {
                if INFERENCE.iter().any(|end| path.ends_with(end)) {
                    let error = json!({"error": {"type": "limit", "message": "usage limit"}});
                    return (429, error.to_string());
                }
                listing(path, request)
            })
            .await;
            allow(&mock, &json!({"models": ["*"]}));
            let error = send(id).await.unwrap_err();
            assert!(!matches!(error, ApiError::OpenCodeBlocked(_)), "{error}");
            let (go, balance) = mock.calls();
            assert!(go >= 1);
            assert_eq!(balance, 0, "{id}");
        }
    });
}

#[test]
fn one_accounts_plan_does_not_answer_for_another() {
    block_on(async {
        let mock = Mock::start(|path, request| match path {
            CONFIG if request.contains("Bearer key-a") => config(&json!({"glm": {}}), &json!({})),
            CONFIG => config(&json!({"glm": {"disabled": true}}), &json!({"glm": {}})),
            GO_LIST | BALANCE_LIST => list(&["other"]),
            _ => reply(path),
        })
        .await;
        send("glm").await.unwrap();
        assert_eq!(funding("opencode/glm"), Some(Funding::Go));
        std::env::set_var("OPENCODE_API_KEY", "key-b");
        assert_eq!(funding("opencode/glm"), Some(Funding::Unverified));
        assert_eq!(why(send("glm").await), BlockReason::ApprovalRequired);
        assert_eq!(funding("opencode/glm"), Some(Funding::Balance));
        assert_eq!(mock.calls(), (1, 0));
    });
}

#[test]
fn an_answer_from_before_a_sign_out_is_not_kept() {
    block_on(async {
        let mock = Mock::start(|path, request| {
            if path == CONFIG {
                // The account changes while the workspace is being asked.
                forget();
            }
            workspace(&["glm"], &["glm"])(path, request)
        })
        .await;
        let sent = why(send("glm").await);
        // The catalog lists it in the plan, which must not count here.
        assert_eq!(sent, BlockReason::Unknown(DiscoveryFailure::AccountChanged));
        assert!(state().known.is_empty());
        assert_eq!(mock.calls(), (0, 0));
    });
}

#[test]
fn requests_made_together_ask_once_and_old_answers_expire() {
    block_on(async {
        let mock = Mock::start(workspace(&["glm"], &["paid"])).await;
        let asked = || mock.count(|path| path == CONFIG);
        let (a, b, c) = tokio::join!(send("glm"), send("glm"), send("paid"));
        assert!(a.is_ok() && b.is_ok());
        assert_eq!(why(c), BlockReason::ApprovalRequired);
        assert_eq!(asked(), 1);
        wait(FRESH);
        send("glm").await.unwrap();
        assert_eq!(asked(), 2);
    });
}

#[test]
fn an_old_answer_still_serves_the_plan_but_never_the_balance() {
    block_on(async {
        let up = workspace(&["new"], &["paid"]);
        let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let is_down = Arc::clone(&down);
        let mock = Mock::start(move |path, request| {
            if path == CONFIG && is_down.load(std::sync::atomic::Ordering::Relaxed) {
                return (503, String::new());
            }
            up(path, request)
        })
        .await;
        allow(&mock, &json!({"models": ["*"]}));
        send("new").await.unwrap();
        send("paid").await.unwrap();
        assert_eq!(mock.calls(), (1, 1));
        down.store(true, std::sync::atomic::Ordering::Relaxed);
        wait(FRESH);
        send("new").await.unwrap();
        assert!(matches!(why(send("paid").await), BlockReason::Unknown(_)));
        assert_eq!(mock.calls(), (2, 1));
    });
}

#[test]
fn an_approval_ends_with_the_account_or_workspace() {
    block_on(async {
        let mock = Mock::start(workspace(&["other"], &MODELS)).await;
        for id in MODELS {
            sign_in("org_1");
            grant(id, Approval::Session).await;
            send_as_account(id).await.unwrap();
            let paid = mock.calls();
            // Another ene process may have signed in to another workspace:
            // nothing tells this one.
            let scope = Scope::of(None).unwrap();
            let credentials = mock.home.join("credentials.json");
            let text = std::fs::read_to_string(&credentials).unwrap();
            std::fs::write(&credentials, text.replace("org_1", "org_2")).unwrap();
            assert_eq!(
                why(send_as_account(id).await),
                BlockReason::ApprovalRequired
            );
            // Also between the decision and the request.
            let late = opencode::http()
                .unwrap()
                .post(opencode::inference_url(false, false));
            let late = opencode::send_approved(late, &scope, id).await;
            assert_eq!(
                why(late.map(|_| ())),
                BlockReason::Unknown(DiscoveryFailure::AccountChanged)
            );
            // Signing in again, even to the same one, starts over.
            sign_in("org_1");
            assert_eq!(
                why(send_as_account(id).await),
                BlockReason::ApprovalRequired
            );
            opencode::sign_out().unwrap();
            assert!(matches!(send_as_account(id).await, Err(ApiError::Auth(_))));
            assert_eq!(mock.calls(), paid, "{id}");
        }
    });
}

#[test]
fn a_base_url_of_the_users_own_is_used_as_it_is() {
    block_on(async {
        let mock = Mock::start(|path, _| reply(path)).await;
        std::env::set_var(
            "OPENCODE_BASE_URL",
            format!("{}/mine/v1", origin().unwrap()),
        );
        for id in ["glm", "claude-opus-5-6"] {
            send(id).await.unwrap();
        }
        assert_eq!(mock.count(|path| path.starts_with("/mine/v1/")), 2);
        assert_eq!(mock.count(|_| true), 2, "nothing else is asked or tried");
        assert_eq!(funding("opencode/glm"), Some(Funding::Unverified));
        assert!(needs_approval("opencode/glm").await.is_none());
    });
}

#[test]
fn the_picker_says_who_pays() {
    block_on(async {
        let _mock = Mock::start(|path, _| match path {
            CONFIG => config(
                &json!({"ours": {}, "off": {"disabled": true}}),
                &json!({"glm": {}}),
            ),
            // `voice` is served, but the catalog has no such text model.
            GO_LIST => list(&["glm", "off", "voice"]),
            BALANCE_LIST => list(&["glm", "gpt-x", "voice"]),
            _ => reply(path),
        })
        .await;
        let models = workspace_models(Some("key-a")).await.unwrap();
        let found = models
            .iter()
            .map(|model| (model.id.as_str(), model.funding))
            .collect::<Vec<_>>();
        let expected = [
            ("glm", Funding::Go),
            ("ours", Funding::Go),
            ("gpt-x", Funding::Balance),
        ];
        assert_eq!(found, expected);
    });
}

#[test]
fn keys_stay_out_of_what_is_kept_and_said() {
    block_on(async {
        let _mock = Mock::start(workspace(&["other"], &["glm"])).await;
        let error = send("glm").await.unwrap_err();
        let scope = Scope::of(Some("key-a")).unwrap();
        for text in [
            format!("{error} {error:?}"),
            format!("{scope:?}"),
            scope.identity,
        ] {
            assert!(!text.contains("key-a"), "{text}");
        }
        assert!(!error.is_retryable());
        assert_eq!(error.safe_failure_class(), "opencode_approval_required");
    });
}
