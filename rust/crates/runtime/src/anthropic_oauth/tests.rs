use super::*;

#[test]
fn the_authorize_url_is_the_paste_code_flow() {
    let pkce = generate_pkce_pair().expect("pkce");
    let url = authorize_url(&pkce, "state-123");
    assert!(url.starts_with("https://claude.ai/oauth/authorize?"));
    assert!(url.contains("code=true"));
    assert!(url.contains(&format!("client_id={CLIENT_ID}")));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("state=state-123"));
    assert!(url.contains(&format!("code_challenge={}", pkce.challenge)));
    // Scopes are space-joined then percent-encoded (space -> %20).
    assert!(url.contains("scope=org%3Acreate_api_key%20user%3Aprofile%20user%3Ainference"));
    // The redirect is the console callback (encoded).
    assert!(
        url.contains("redirect_uri=https%3A%2F%2Fconsole.anthropic.com%2Foauth%2Fcode%2Fcallback")
    );
}

#[test]
fn the_challenge_matches_the_verifier() {
    let pkce = generate_pkce_pair().expect("pkce");
    assert_eq!(challenge_for(&pkce.verifier), pkce.challenge);
}

#[test]
fn a_pasted_code_splits_on_the_hash() {
    assert_eq!(
        split_pasted_code("abc#xyz"),
        ("abc".into(), Some("xyz".into()))
    );
    assert_eq!(
        split_pasted_code("  just-code  "),
        ("just-code".into(), None)
    );
}

#[test]
fn token_response_parsing_requires_an_access_token() {
    let good = r#"{"access_token":"at","refresh_token":"rt","expires_in":3600,"scope":"a b"}"#;
    let sub = parse_token_response(good).expect("parse");
    assert_eq!(sub.access_token, "at");
    assert_eq!(sub.refresh_token.as_deref(), Some("rt"));
    assert_eq!(sub.scopes, vec!["a".to_string(), "b".to_string()]);
    assert!(sub.expires_at_ms.unwrap() > now_ms());
    assert!(parse_token_response(r#"{"refresh_token":"rt"}"#).is_err());
}

#[test]
fn claude_code_credentials_are_read_from_the_oauth_block() {
    let json = r#"{"claudeAiOauth":{"accessToken":"borrowed","refreshToken":"r",
        "expiresAt":9999999999999,"scopes":["user:inference"],"subscriptionType":"max"}}"#;
    let sub = parse_claude_code_credentials(json).expect("parse");
    assert_eq!(sub.access_token, "borrowed");
    assert_eq!(sub.refresh_token.as_deref(), Some("r"));
    assert_eq!(sub.scopes, vec!["user:inference".to_string()]);
    assert!(!sub.is_expired(0), "future expiry");
    // No oauth block -> nothing to borrow.
    assert!(parse_claude_code_credentials(r#"{"other":1}"#).is_none());
    assert!(parse_claude_code_credentials("not json").is_none());
}

#[test]
fn expiry_respects_the_skew() {
    let past = Subscription {
        access_token: "a".into(),
        refresh_token: None,
        expires_at_ms: Some(now_ms().saturating_sub(1)),
        scopes: vec![],
    };
    assert!(past.is_expired(0));
    let soon = Subscription {
        expires_at_ms: Some(now_ms() + 10_000),
        ..past.clone()
    };
    assert!(soon.is_expired(60_000), "within the 60s skew");
    assert!(!soon.is_expired(0));
    let never = Subscription {
        expires_at_ms: None,
        ..past
    };
    assert!(!never.is_expired(1_000_000));
}
