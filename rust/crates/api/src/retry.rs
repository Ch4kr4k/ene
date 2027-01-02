//! What waiting between attempts of a request tells the user, and when
//! another attempt is pointless.

use std::sync::OnceLock;
use std::time::Duration;

use crate::error::ApiError;

static NOTICE: OnceLock<fn(&str)> = OnceLock::new();

/// Attempts at a server on this machine or network that nothing listens on:
/// one that is starting gets a few seconds.
const ATTEMPTS_WHEN_REFUSED: u32 = 3;
/// Shorter waits are not worth a line.
const LONG_WAIT: Duration = Duration::from_secs(4);

/// Has `show` told of long waits before a request is sent again. The first
/// call counts.
pub fn set_retry_notice(show: fn(&str)) {
    let _ = NOTICE.set(show);
}

pub(crate) fn announce(delay: Duration, attempt: u32, max_retries: u32, error: &ApiError) {
    runtime::event_log::record(
        "retry",
        serde_json::json!({
            "error": error.to_string().lines().next(),
            "wait_ms": u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            "attempt": attempt,
        }),
    );
    if delay < LONG_WAIT {
        return;
    }
    if let Some(show) = NOTICE.get() {
        show(&notice(delay, attempt, max_retries, error));
    }
}

fn notice(delay: Duration, attempt: u32, max_retries: u32, error: &ApiError) -> String {
    let why = error.to_string();
    let line = why.lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(160).collect();
    if short.len() < line.len() {
        short.push('…');
    }
    format!(
        "The model did not answer ({short}); trying again in {} s ({attempt} of {max_retries})",
        delay.as_secs()
    )
}

/// Whether to stop after `attempts`: nothing listens at a local address.
pub(crate) fn is_hopeless(local: bool, attempts: u32, error: &ApiError) -> bool {
    local && attempts >= ATTEMPTS_WHEN_REFUSED && refused(error)
}

fn refused(error: &ApiError) -> bool {
    let mut cause = Some(error as &dyn std::error::Error);
    if let ApiError::Http(error) = error {
        cause = Some(error);
    }
    while let Some(error) = cause {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
        {
            return true;
        }
        cause = error.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_local_address_nothing_listens_on_is_given_up_early() {
        let port = {
            let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            free.local_addr().unwrap().port()
        };
        let error = reqwest::get(format!("http://127.0.0.1:{port}/"))
            .await
            .map_err(ApiError::from)
            .unwrap_err();
        assert!(!is_hopeless(true, 1, &error));
        assert!(is_hopeless(true, 3, &error));
        assert!(!is_hopeless(false, 3, &error));
        assert!(!is_hopeless(true, 3, &ApiError::Auth("no".to_string())));
        let text = notice(Duration::from_secs(8), 4, 8, &error);
        assert!(text.ends_with("trying again in 8 s (4 of 8)"), "{text}");
    }
}
