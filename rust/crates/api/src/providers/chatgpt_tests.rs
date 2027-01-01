use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

/// A token signed with a throwaway key: for `oaiapp_test`, with the nonce
/// `test-nonce`, good until 2100.
const ID_TOKEN: &str = "eyJhbGciOiAiUlMyNTYiLCAia2lkIjogInRlc3QifQ.eyJpc3MiOiAiaHR0cHM6Ly9hdXRoLm9wZW5haS5jb20iLCAiYXVkIjogIm9haWFwcF90ZXN0IiwgInN1YiI6ICJ1c2VyLTEiLCAiZW1haWwiOiAibWVAZXhhbXBsZS5jb20iLCAibm9uY2UiOiAidGVzdC1ub25jZSIsICJleHAiOiA0MTAyNDQ0ODAwfQ.SZpvItvT7X5EobQePWct3ePAnXk1MGSNakBVtxTIO2XqS9UD_1gv-yFtwhQh6d_Hms6b-JhLpijzVtjZpi1oTMShS6uTMt2dOLGbrUa-KWxRMOGUv6De-mBnBHevMF5h9bIwKjOlqr-Kqb6fn2tIP-iOaIj_9x0FgVCCvtV7GNQAc-0rHC9Kpl-RWnJASsQ3oSoge1wPglednGVDESHmeEjjtLbVfnnZyiEW2dNgPjOfbyu5G4MBxGNupiR_QwqSGyn32g5pMUvzfbA9CdIoZLDXaGCUrUeE2gp0RKjAy4adBVAJgEzviVDOF9JzA2_9_xgk5pPcwzfl-OuYu6npag";
/// That key's public half.
const KEY: &str = "jx8Vft6TI3exBc8UXY8NXmTYJneaBJE4Tkq-iwgm-yVgewH6H6wIebum7cGVsY8w6HsJXcpek1hct_6U-il12apmHMtFjf4BbxJoNIB0cND641qrQwRW6e-kbw566CQPIjjI76HDohGinadZty3GHRF12IGW-CXAb1pdSKTYw_kXPmm-sy3rCSqjTdrP5kkvUHU4E2LPWT7MUjpSOMGILt-55kn4z-ndbXkPFskErIbrco76zbbI7u7TA0jOKhfc8VwhPAcJUbOJfDnIPABnjSsju9ZAiaVPUYu1afTnwHZLPb-di-wCATEh4U63SgR0ijahDPObN5Y9OWvqAwr7Vw";

fn keys() -> Value {
    json!({"keys": [{"kty": "RSA", "kid": "test", "alg": "RS256", "n": KEY, "e": "AQAB"}]})
}

/// What the server got, one entry per request.
type Requests = Arc<Mutex<Vec<String>>>;

/// Answers each request with the next `(status, body)`, and records them.
async fn server(replies: Vec<(u16, String)>) -> (String, Requests) {
    let count = replies.len();
    let mut replies = replies.into_iter();
    serve(count, move |_| replies.next().unwrap()).await
}

/// Answers `count` requests with what `reply` makes of them.
async fn serve(
    count: usize,
    mut reply: impl FnMut(&str) -> (u16, String) + Send + 'static,
) -> (String, Requests) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let seen = Requests::default();
    let requests = Arc::clone(&seen);
    tokio::spawn(async move {
        for _ in 0..count {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut all = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                let count = socket.read(&mut chunk).await.unwrap();
                all.extend_from_slice(&chunk[..count]);
                let request = String::from_utf8_lossy(&all).to_string();
                let Some((head, sent)) = request.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|length| length.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if count == 0 || sent.len() >= length {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&all).to_string();
            let (status, body) = reply(&request);
            requests.lock().unwrap().push(request);
            let reply = format!(
                "HTTP/1.1 {status} X\r\nx-request-id: req-1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    (address, seen)
}

/// Points credentials at an empty directory for one test.
struct Home {
    dir: std::path::PathBuf,
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Home {
    fn new(name: &str) -> Self {
        let lock = crate::test_env_lock();
        let dir = std::env::temp_dir().join(format!("ene-chatgpt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let previous = ["ENE_CONFIG_HOME", "CHATGPT_BASE_URL"]
            .map(|name| (name, std::env::var_os(name)))
            .to_vec();
        std::env::set_var("ENE_CONFIG_HOME", &dir);
        std::env::remove_var("CHATGPT_BASE_URL");
        forget_models();
        Self {
            dir,
            previous,
            _lock: lock,
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for (name, value) in self.previous.drain(..) {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        forget_models();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn account(server: &str, expires_at: u64) -> Account {
    Account {
        auth_url: server.to_string(),
        api_url: format!("{server}/v1"),
        client_id: "oaiapp_test".to_string(),
        subject: "user-1".to_string(),
        email: Some("me@example.com".to_string()),
        plan_declined: false,
        tokens: Some(Tokens {
            access: "old".to_string(),
            refresh: "refresh-1".to_string(),
            expires_at,
        }),
    }
}

fn token_reply(scope: &str) -> (u16, String) {
    let reply = json!({"access_token": "new", "refresh_token": "refresh-2",
        "id_token": ID_TOKEN, "expires_in": 3600, "scope": scope});
    (200, reply.to_string())
}

fn query(url: &str) -> BTreeMap<String, String> {
    let url = reqwest::Url::parse(url).unwrap();
    url.query_pairs().into_owned().collect()
}

#[test]
fn the_first_sign_in_registers_ene_and_keeps_the_tokens() {
    let _home = Home::new("register");
    block_on(async {
        let (auth, requests) = server(vec![token_reply(SCOPES), (200, keys().to_string())]).await;
        let mut login = start_at(None, &auth, API_URL).unwrap();
        login.nonce = "test-nonce".to_string();
        let asked = query(&login.url);
        assert_eq!(asked["client_id"], REGISTER_CLIENT);
        assert_eq!(asked["agent_name_hint"], "ene");
        assert_eq!(asked["scope"], SCOPES);
        assert_eq!(asked["code_challenge_method"], "S256");
        assert_eq!(
            asked["code_challenge"],
            runtime::code_challenge_s256(&login.verifier)
        );
        assert_eq!(asked["ext_agent_host_id"], host_id().unwrap());
        assert_eq!(asked["ext_agent_host_id"].len(), "urn:uuid:".len() + 36);

        let (back, state) = (login.redirect.clone(), login.state.clone());
        let browser = tokio::spawn(async move {
            // Another page's guess does not end the wait.
            let guess = format!("{back}?code=evil&state=guess&client_id=oaiapp_evil");
            assert_eq!(reqwest::get(guess).await.unwrap().status(), 404);
            let answer = format!("{back}?code=c-1&state={state}&client_id=oaiapp_test");
            assert_eq!(reqwest::get(answer).await.unwrap().status(), 200);
        });
        let signed_in = finish_login(login, None, &AtomicBool::new(false))
            .await
            .unwrap();
        browser.await.unwrap();
        assert!(active_account().is_none(), "nothing is saved yet");
        save_account(signed_in).unwrap();

        let active = active_account().unwrap();
        assert_eq!(active.label(), "me@example.com");
        assert_eq!(active.client_id, "oaiapp_test");
        let sent = requests.lock().unwrap()[0].clone();
        assert!(sent.starts_with("POST /api/accounts/oauth/token"));
        assert!(sent.contains("client_id=oaiapp_test"), "{sent}");
        assert!(sent.contains("code=c-1"), "{sent}");
    });
}

#[test]
fn a_pasted_address_signs_in_and_one_without_the_plan_is_not_used() {
    let _home = Home::new("declined");
    block_on(async {
        let (auth, _) = server(vec![token_reply("openid email"), (200, keys().to_string())]).await;
        let mut login = start_at(None, &auth, API_URL).unwrap();
        login.nonce = "test-nonce".to_string();
        let pasted = format!(
            "{}?code=c&state={}&client_id=oaiapp_test\n",
            login.redirect, login.state
        );
        let declined = finish_login(login, Some(pasted), &AtomicBool::new(false))
            .await
            .unwrap();
        assert!(declined.plan_declined() && !declined.signed_in());
        save_account(declined.clone()).unwrap();
        assert!(active_account().is_none());

        // The next try reuses the registration and asks for consent again.
        let again = start_at(Some(declined), &auth, API_URL).unwrap();
        let asked = query(&again.url);
        assert_eq!(asked["client_id"], "oaiapp_test");
        assert_eq!(asked["prompt"], "consent");
        assert_eq!(asked["login_hint"], "me@example.com");
        assert!(!asked.contains_key("agent_name_hint"));
    });
}

#[test]
fn a_sign_in_without_a_token_keeps_its_registration_for_one_more_try() {
    let _home = Home::new("unfinished");
    block_on(async {
        let refused = json!({"error": "invalid_grant", "error_description": "Not eligible."});
        let (auth, requests) =
            server(vec![(400, refused.to_string()), (400, refused.to_string())]).await;
        let fail = |login: Login, client: &str| {
            let pasted = format!("{}?code=c&state={}{client}", login.redirect, login.state);
            async move { finish_login(login, Some(pasted), &AtomicBool::new(false)).await }
        };
        let first = start_at(None, &auth, API_URL).unwrap();
        let error = fail(first, "&client_id=oaiapp_test").await.err().unwrap();
        assert_eq!(
            error,
            "OpenAI did not exchange the sign-in code for a token: \
             invalid_grant: Not eligible (HTTP 400, request req-1)"
        );
        assert!(sign_in_unfinished());

        // The same client, which the answer need not name again.
        let second = start_at(None, &auth, API_URL).unwrap();
        let asked = query(&second.url);
        assert_eq!(asked["client_id"], "oaiapp_test");
        assert!(!asked.contains_key("agent_name_hint"));
        assert!(fail(second, "").await.is_err());
        assert!(requests.lock().unwrap()[1].contains("client_id=oaiapp_test"));
        assert!(!sign_in_unfinished(), "one more try, not a loop");

        let third = start_at(None, &auth, API_URL).unwrap();
        assert_eq!(query(&third.url)["client_id"], REGISTER_CLIENT);
        assert!(accounts().is_empty());
    });
}

/// Exchanges `code` with a server that checks the whole request against the
/// address the browser was sent to, after `tamper` changed the sign-in.
fn checked_exchange(name: &str, code: &str, tamper: fn(&mut Login)) -> Result<Account, String> {
    let _home = Home::new(name);
    block_on(async {
        let asked = Arc::new(Mutex::new(BTreeMap::<String, String>::new()));
        let authorized = Arc::clone(&asked);
        let (auth, _) = serve(2, move |request| {
            if request.starts_with("GET /.well-known/jwks.json") {
                return (200, keys().to_string());
            }
            let (head, form) = request.split_once("\r\n\r\n").unwrap();
            let head = head.to_ascii_lowercase();
            let form = query(&format!("http://form/?{form}"));
            let asked = authorized.lock().unwrap();
            let good = head.starts_with("post /api/accounts/oauth/token")
                && head.contains("content-type: application/x-www-form-urlencoded")
                && !head.contains("authorization:")
                && form.len() == 6
                && form["grant_type"] == "authorization_code"
                && form["client_id"] == "oaiapp_test"
                && form["code"] == GOOD_CODE
                && runtime::code_challenge_s256(&form["code_verifier"]) == asked["code_challenge"]
                && form["redirect_uri"] == asked["redirect_uri"]
                && form["resource"] == asked["resource"];
            if good {
                token_reply(SCOPES)
            } else {
                (400, json!({"error": "invalid_grant"}).to_string())
            }
        })
        .await;
        let mut login = start_at(None, &auth, API_URL).unwrap();
        *asked.lock().unwrap() = query(&login.url);
        login.nonce = "test-nonce".to_string();
        let mut back = reqwest::Url::parse(&login.redirect).unwrap();
        back.query_pairs_mut()
            .append_pair("code", code)
            .append_pair("scope", SCOPES)
            .append_pair("state", &login.state)
            .append_pair("client_id", "oaiapp_test");
        tamper(&mut login);
        finish_login(login, Some(back.to_string()), &AtomicBool::new(false)).await
    })
}

/// Has every character that encoding could spoil.
const GOOD_CODE: &str = "ac_good+/=.%2B code";

#[test]
fn the_exchange_matches_what_was_authorized() {
    let signed_in = checked_exchange("exchange", GOOD_CODE, |_| {})
        .map_err(|error| panic!("{error}"))
        .unwrap();
    assert!(signed_in.signed_in());
}

#[test]
fn an_exchange_that_does_not_match_is_refused() {
    let refused = |name: &str, code: &str, tamper: fn(&mut Login)| {
        let error = checked_exchange(name, code, tamper).err().unwrap();
        assert!(
            error.contains("invalid_grant (HTTP 400, request req-1)"),
            "{error}"
        );
        assert!(!error.contains(code), "{error}");
    };
    refused("verifier", GOOD_CODE, |login| {
        login.verifier = runtime::generate_state().unwrap();
    });
    refused("redirect", GOOD_CODE, |login| {
        login.redirect = "http://127.0.0.1:1/auth/callback".to_string();
    });
    refused("expired", "ac_expired", |_| {});
}

#[test]
fn an_answer_with_another_state_is_never_exchanged() {
    let _home = Home::new("state");
    let login = start_at(None, "http://127.0.0.1:1", API_URL).unwrap();
    let pasted = format!(
        "{}?code=c&state=other&client_id=oaiapp_test",
        login.redirect
    );
    let error = block_on(finish_login(login, Some(pasted), &AtomicBool::new(false)))
        .err()
        .unwrap();
    assert_eq!(error, "that address is from another sign-in");
}

#[test]
fn refreshes_at_the_same_time_use_the_refresh_token_once() {
    let _home = Home::new("concurrent");
    block_on(async {
        // A second refresh would find nobody listening.
        let (auth, requests) = server(vec![token_reply(SCOPES)]).await;
        save_account(account(&auth, 1)).unwrap();
        let tokens = tokio::join!(fresh_token(None), fresh_token(None), fresh_token(None));
        for token in [tokens.0, tokens.1, tokens.2] {
            assert_eq!(token.unwrap(), "new");
        }
        assert_eq!(requests.lock().unwrap().len(), 1);
    });
}

#[test]
fn a_refresh_without_a_new_refresh_token_keeps_the_old_one() {
    let _home = Home::new("empty");
    block_on(async {
        let reply = json!({"access_token": "new", "refresh_token": "", "expires_in": 3600});
        let (auth, _) = server(vec![(200, reply.to_string())]).await;
        save_account(account(&auth, 1)).unwrap();
        assert_eq!(fresh_token(None).await.unwrap(), "new");
        let tokens = active_account().unwrap().tokens.unwrap();
        assert_eq!(tokens.refresh, "refresh-1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let file = std::fs::metadata(runtime::credentials_path().unwrap()).unwrap();
            assert_eq!(file.permissions().mode() & 0o777, 0o600);
        }
    });
}

#[test]
fn answers_that_do_not_fit_the_sign_in_are_refused() {
    let _home = Home::new("refused");
    let known = account("http://auth", u64::MAX);
    let login = start_at(Some(known), "http://auth", API_URL).unwrap();
    let answer = |query: &str| {
        let url = format!("{}?{query}&state={}", login.redirect, login.state);
        login.answer(&reqwest::Url::parse(&url).unwrap()).unwrap()
    };
    assert_eq!(
        answer("code=c"),
        Ok(("c".to_string(), "oaiapp_test".to_string()))
    );
    assert!(answer("code=c&client_id=oaiapp_other").is_err());
    assert!(answer("error=access_denied")
        .unwrap_err()
        .contains("declined"));

    let new = start_at(None, "http://auth", API_URL).unwrap();
    let url = format!("{}?code=c&state={}", new.redirect, new.state);
    assert!(new
        .answer(&reqwest::Url::parse(&url).unwrap())
        .unwrap()
        .is_err());
}

#[test]
fn an_id_token_has_to_be_signed_and_meant_for_this_sign_in() {
    let check = |token: &str, client: &str, nonce: &str| {
        verify_id_token(token, &keys(), client, nonce).map(|(subject, _)| subject)
    };
    assert_eq!(
        check(ID_TOKEN, "oaiapp_test", "test-nonce"),
        Ok("user-1".to_string())
    );
    assert!(check(ID_TOKEN, "oaiapp_other", "test-nonce").is_err());
    assert!(check(ID_TOKEN, "oaiapp_test", "other").is_err());
    let mut parts = ID_TOKEN.split('.');
    let (head, signature) = (parts.next().unwrap(), parts.nth(1).unwrap());
    let claims = URL_SAFE_NO_PAD.encode(
        json!({"iss": ISSUER, "aud": "oaiapp_test", "sub": "someone-else",
            "nonce": "test-nonce", "exp": 4_102_444_800_u64})
        .to_string(),
    );
    let forged = format!("{head}.{claims}.{signature}");
    assert_eq!(
        check(&forged, "oaiapp_test", "test-nonce"),
        Err("wrong signature")
    );
    assert_eq!(
        verify_id_token(ID_TOKEN, &json!({"keys": []}), "oaiapp_test", "test-nonce"),
        Err("unknown signing key")
    );
}

#[test]
fn tokens_are_refreshed_and_a_revoked_sign_in_is_forgotten() {
    let _home = Home::new("refresh");
    block_on(async {
        let (auth, requests) = server(vec![
            token_reply(SCOPES),
            (200, "{}".to_string()),
            (400, json!({"error": "invalid_grant"}).to_string()),
        ])
        .await;
        save_account(account(&auth, 1)).unwrap();
        let get = || reqwest::Client::new().get(format!("{auth}/v1/models"));
        send_with_account(get()).await.unwrap();
        let sent = requests.lock().unwrap().clone();
        assert!(sent[0].contains("refresh_token=refresh-1"));
        assert!(sent[1].contains("authorization: Bearer new"), "{}", sent[1]);

        // The new refresh token was saved; once refused, all are dropped but
        // the registration stays.
        save_account(Account {
            tokens: Some(Tokens {
                expires_at: 1,
                ..active_account().unwrap().tokens.unwrap()
            }),
            ..active_account().unwrap()
        })
        .unwrap();
        let error = send_with_account(get()).await.unwrap_err();
        let error = error.to_string();
        assert!(error.contains("/login"), "{error}");
        assert!(
            error.contains("did not refresh the token: invalid_grant (HTTP 400, request req-1)"),
            "{error}"
        );
        assert!(requests.lock().unwrap()[2].contains("refresh_token=refresh-2"));
        assert!(active_account().is_none());
        assert_eq!(accounts()[0].client_id, "oaiapp_test");
    });
}

#[test]
fn signing_out_revokes_the_session() {
    let _home = Home::new("signout");
    block_on(async {
        let (auth, requests) = server(vec![(200, String::new())]).await;
        save_account(account(&auth, u64::MAX)).unwrap();
        assert_eq!(sign_out().await.unwrap(), SignedOut::Done);
        assert!(requests.lock().unwrap()[0].contains("token=refresh-1"));
        assert!(active_account().is_none() && accounts().len() == 1);
        assert_eq!(sign_out().await.unwrap(), SignedOut::NotSignedIn);
    });
}

#[test]
fn requests_take_the_shape_the_plan_accepts() {
    let body = fit_body(
        json!({
            "model": "gpt-6-sol", "stream": false, "max_output_tokens": 5, "temperature": 1,
            "reasoning": {"effort": "low"}, "tool_choice": "auto",
            "tools": [{"type": "function", "name": "read"}],
            "input": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "Hi"},
                {"role": "system", "content": "Note."},
            ],
        }),
        Some("s-1"),
    );
    assert_eq!(
        body,
        json!({
            "model": "gpt-6-sol", "stream": true, "store": false,
            "reasoning": {"effort": "low"}, "tool_choice": "auto",
            "prompt_cache_key": "s-1", "instructions": "Be brief.",
            "input": [
                {"type": "additional_tools", "role": "developer",
                 "tools": [{"type": "function", "name": "read"}]},
                {"role": "user", "content": "Hi"},
                {"role": "developer", "content": "Note."},
            ],
        })
    );
}

#[test]
fn large_bodies_are_compressed() {
    let build = |text: String| {
        let body = json!({ "input": text });
        let request = reqwest::Client::new().post("http://x/");
        let request = with_body(request, &body, None).unwrap().build().unwrap();
        let sent = request.body().unwrap().as_bytes().unwrap().to_vec();
        (
            body,
            request.headers().get("content-encoding").cloned(),
            sent,
        )
    };
    let (body, encoding, sent) = build("x".repeat(2 * COMPRESS_OVER));
    assert_eq!(encoding.unwrap(), "zstd");
    let plain = zstd::decode_all(sent.as_slice()).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&plain).unwrap(), body);
    assert!(build("short".to_string()).1.is_none());
}

#[test]
fn only_listed_models_are_offered_with_the_plans_window() {
    let body = json!({"models": [
        {"slug": "gpt-6-sol", "visibility": "list", "context_window": 272_000},
        {"slug": "internal", "visibility": "hide"},
        {"slug": "app-only", "visibility": "list", "supported_in_api": false},
    ]});
    assert_eq!(
        parse_models(&body.to_string()).unwrap(),
        [PlanModel {
            id: "gpt-6-sol".to_string(),
            context_window: Some(272_000)
        }]
    );
}

fn request(stream: bool) -> crate::types::MessageRequest {
    crate::types::MessageRequest {
        model: "chatgpt/gpt-6-sol".to_string(),
        max_tokens: 64,
        system: Some("Be brief.".to_string()),
        messages: vec![crate::types::InputMessage::user_text("hello")],
        stream,
        ..Default::default()
    }
}

/// Signs in at a server with `replies`, and a client for it.
async fn client(replies: Vec<(u16, String)>) -> (crate::ProviderClient, Requests) {
    let (address, requests) = server(replies).await;
    save_account(account(&address, u64::MAX)).unwrap();
    std::env::set_var("CHATGPT_BASE_URL", format!("{address}/v1"));
    let client = crate::ProviderClient::from_model("chatgpt/gpt-6-sol").unwrap();
    (client.with_session_id("s-1"), requests)
}

fn events(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

fn said(text: &str) -> Value {
    json!({"type": "response.output_item.done",
        "item": {"type": "message", "content": [{"type": "output_text", "text": text}]}})
}

fn completed() -> Value {
    json!({"type": "response.completed", "response": {
        "id": "r", "model": "gpt-6-sol", "status": "completed", "output": [],
        "usage": {"input_tokens": 7, "output_tokens": 2}}})
}

#[test]
fn a_request_goes_to_the_plan_and_comes_back() {
    let _home = Home::new("request");
    block_on(async {
        let (client, requests) = client(vec![(200, events(&[said("hi"), completed()]))]).await;
        let reply = client.send_message(&request(false)).await.unwrap();
        assert_eq!(reply.usage.input_tokens, 7);
        assert!(serde_json::to_string(&reply.content)
            .unwrap()
            .contains("hi"));
        let sent = requests.lock().unwrap()[0].clone();
        assert!(sent.starts_with("POST /v1/responses"), "{sent}");
        assert!(sent.contains("authorization: Bearer old"), "{sent}");
        assert!(sent.contains(r#""stream":true"#), "{sent}");
        assert!(sent.contains(r#""instructions":"Be brief.""#), "{sent}");
        assert!(!sent.contains("max_output_tokens"), "{sent}");
    });
}

#[test]
fn a_usage_limit_is_reported_at_once_with_where_to_change_it() {
    let _home = Home::new("limit");
    let code = "subscription_sharing_usage_limit_exceeded";
    let error = json!({"error": {"code": code, "type": "x", "message": "limit"}});
    block_on(async {
        // Before the stream; a second attempt would find no server.
        let (client, _) = client(vec![(429, error.to_string())]).await;
        let failed = client.stream_message(&request(true)).await.unwrap_err();
        assert!(failed.to_string().contains(USAGE_URL), "{failed}");
        assert!(!failed.is_retryable());
    });
    block_on(async {
        // And after it has begun.
        let failed = json!({"type": "response.failed", "response": error});
        let (client, _) = client(vec![(200, events(&[failed]))]).await;
        let mut stream = client.stream_message(&request(true)).await.unwrap();
        let failed = stream.next_event().await.unwrap_err();
        assert!(failed.to_string().contains(USAGE_URL), "{failed}");
        assert_eq!(failed.safe_failure_class(), "provider_rate_limit");
    });
}

#[test]
fn a_stream_without_its_end_is_an_error() {
    let _home = Home::new("cut");
    block_on(async {
        let (client, _) = client(vec![(200, events(&[said("half")]))]).await;
        let mut stream = client.stream_message(&request(true)).await.unwrap();
        let error = loop {
            match stream.next_event().await {
                Ok(Some(_)) => {}
                Ok(None) => panic!("the cut was not noticed"),
                Err(error) => break error,
            }
        };
        assert!(error.to_string().contains("cut off"), "{error}");
    });
}

#[test]
fn without_a_sign_in_or_at_another_server_the_token_stays_here() {
    let _home = Home::new("origin");
    let missing = |error: ApiError| matches!(error, ApiError::MissingCredentials { .. });
    let connect = || crate::ProviderClient::from_model("chatgpt/gpt-6-sol");
    let error = connect().unwrap_err();
    assert!(error.to_string().contains("/login"), "{error}");
    assert!(missing(error));
    save_account(account("http://127.0.0.1:1", u64::MAX)).unwrap();
    std::env::set_var("CHATGPT_BASE_URL", "https://elsewhere.example/v1");
    assert!(missing(connect().unwrap_err()));
}
