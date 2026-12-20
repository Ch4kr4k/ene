//! `customHeadersHelper`: a command whose output (a JSON object of header
//! names to values) is sent as extra headers on every model request, for
//! gateways that want a short-lived token or a per-user tag. The output is
//! kept for `customHeadersHelperTtlSecs` (default 300) before the command
//! runs again. A failing helper adds no headers and says why once.
//!
//! The setting is read through claw's settings, so a project's helper only
//! runs once the project is trusted.

use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const HELPER_TIMEOUT: Duration = Duration::from_secs(10);

struct Cached {
    command: String,
    at: Instant,
    headers: Vec<(String, String)>,
}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

/// The helper's headers, from the cache while it is fresh.
pub(crate) fn helper_headers() -> Vec<(String, String)> {
    let Some((command, ttl)) = configured_helper() else {
        return Vec::new();
    };
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(cached) = cache
        .as_ref()
        .filter(|cached| cached.command == command && cached.at.elapsed() < ttl)
    {
        return cached.headers.clone();
    }
    let headers = match run_helper(&command) {
        Ok(headers) => headers,
        Err(error) => {
            eprintln!("\x1b[2m(customHeadersHelper: {error})\x1b[0m");
            Vec::new()
        }
    };
    *cache = Some(Cached {
        command,
        at: Instant::now(),
        headers: headers.clone(),
    });
    headers
}

/// The configured helper, looked up at most every 30 seconds.
fn configured_helper() -> Option<(String, Duration)> {
    type Lookup = Option<(Instant, Option<(String, Duration)>)>;
    static LOOKUP: Mutex<Lookup> = Mutex::new(None);
    let mut lookup = LOOKUP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, found)) = lookup.as_ref() {
        if at.elapsed() < Duration::from_secs(30) {
            return found.clone();
        }
    }
    let found = read_helper_setting();
    *lookup = Some((Instant::now(), found.clone()));
    found
}

fn read_helper_setting() -> Option<(String, Duration)> {
    let cwd = std::env::current_dir().ok()?;
    let config = runtime::ConfigLoader::default_for(&cwd).load().ok()?;
    let command = config
        .get("customHeadersHelper")?
        .as_str()?
        .trim()
        .to_string();
    if command.is_empty() {
        return None;
    }
    let ttl = config
        .get("customHeadersHelperTtlSecs")
        .and_then(|value| value.as_i64())
        .and_then(|secs| u64::try_from(secs).ok())
        .unwrap_or(300);
    Some((command, Duration::from_secs(ttl)))
}

/// Runs `command` with `sh -c` and reads its JSON object of headers.
pub(crate) fn run_helper(command: &str) -> Result<Vec<(String, String)>, String> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start `{command}`: {error}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > HELPER_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "`{command}` took over {}s",
                    HELPER_TIMEOUT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => return Err(error.to_string()),
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "`{command}` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    parse_headers(&String::from_utf8_lossy(&output.stdout))
}

pub(crate) fn parse_headers(text: &str) -> Result<Vec<(String, String)>, String> {
    let value: serde_json::Value = serde_json::from_str(text.trim())
        .map_err(|error| format!("output is not JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or("output must be a JSON object of header names to values")?;
    let mut headers = Vec::new();
    for (name, value) in object {
        let value = match value {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let valid_name = !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte));
        if !valid_name || value.contains(['\r', '\n']) {
            return Err(format!("invalid header `{name}`"));
        }
        headers.push((name.clone(), value));
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_header_objects_and_rejects_bad_ones() {
        assert_eq!(
            parse_headers(r#"{"X-Team": "infra", "X-Seq": 3}"#).unwrap(),
            vec![
                ("X-Seq".to_string(), "3".to_string()),
                ("X-Team".to_string(), "infra".to_string())
            ]
        );
        assert!(parse_headers("[1]").is_err());
        assert!(parse_headers(r#"{"Bad Header": "x"}"#).is_err());
        assert!(parse_headers(r#"{"X": "a\nb"}"#).is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn runs_the_helper() {
        assert_eq!(
            run_helper(r#"printf '{"X-Token":"abc"}'"#).unwrap(),
            vec![("X-Token".to_string(), "abc".to_string())]
        );
        assert!(run_helper("exit 3").is_err());
    }
}
