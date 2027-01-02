//! What happened in a session, for `/inspect`: `~/.ene/events/<session>.jsonl`,
//! a line per event with names and figures, and nothing of what was said.
//!
//! Each line has `v` (the format's version), `id`, `at` (milliseconds since
//! 1970) and `kind`:
//!
//! | kind | fields |
//! |---|---|
//! | `run` | `model`, `route` (why this model) |
//! | `request` | `model` |
//! | `usage` | `model`, `input`, `output`, `cache_write`, `cache_read` |
//! | `retry` | `error`, `wait_ms`, `attempt` |
//! | `switch` | `from`, `to`, `reason` |
//! | `tool` | `name`, `ok`, `ms`, `path` (of a file it changed) |
//! | `check` | `command`, `status`, `seconds` |
//! | `compaction` | `removed` (messages) |
//! | `run_end` | `continues`, `interrupted`, `failed`, `stopped_looping` |
//!
//! Credentials are masked before a line is written. A session's file loses
//! its older half past [`MAX_BYTES`], and only the newest [`MAX_FILES`]
//! files stay. Only the session's process writes; reading has no effects.
//! On by default; `"eventLog": false` or `ENE_EVENT_LOG=0` turns it off.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

pub const VERSION: u64 = 1;
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_FILES: usize = 100;
/// Longest text in an event.
const MAX_TEXT: usize = 300;

/// Where this process's events go; nothing is kept before a session runs.
static FILE: Mutex<Option<PathBuf>> = Mutex::new(None);
static COUNT: AtomicU64 = AtomicU64::new(0);

/// Whether events are kept.
#[must_use]
pub fn enabled() -> bool {
    if let Ok(value) = std::env::var("ENE_EVENT_LOG") {
        return !matches!(value.trim(), "0" | "false" | "off" | "no");
    }
    crate::read_user_setting_value("eventLog")
        .and_then(|value| value.as_bool())
        .unwrap_or(true)
}

fn folder() -> PathBuf {
    crate::default_config_home().join("events")
}

/// The file of `session`; `None` for what is no session id.
fn file_of(folder: &Path, session: &str) -> Option<PathBuf> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    (!session.is_empty() && !session.starts_with('.') && session.chars().all(plain))
        .then(|| folder.join(format!("{session}.jsonl")))
}

/// Events from now on are those of `session`.
pub fn begin(session: &str) {
    let file = file_of(&folder(), session).filter(|_| enabled());
    let mut current = FILE.lock().unwrap_or_else(PoisonError::into_inner);
    if *current == file {
        return;
    }
    if let Some(file) = &file {
        let _ = fs::create_dir_all(folder());
        prune(&folder(), MAX_FILES, file);
    }
    *current = file;
}

/// Adds an event; `fields` must be an object.
pub fn record(kind: &str, fields: Value) {
    let Some(file) = FILE.lock().unwrap_or_else(PoisonError::into_inner).clone() else {
        return;
    };
    // Keeping a log must never get in the way of the work.
    let _ = append(&file, kind, fields, MAX_BYTES);
}

fn append(file: &Path, kind: &str, fields: Value, max: u64) -> std::io::Result<()> {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(0));
    let number = COUNT.fetch_add(1, Ordering::Relaxed);
    let mut event = Map::new();
    event.insert("v".into(), VERSION.into());
    event.insert(
        "id".into(),
        format!("{at:x}-{:x}-{number}", std::process::id()).into(),
    );
    event.insert("at".into(), at.into());
    event.insert("kind".into(), kind.into());
    if let Value::Object(fields) = fields {
        event.extend(fields.into_iter().map(|(key, value)| (key, clean(value))));
    }
    let line = format!("{}\n", Value::Object(event));
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(file)?.write_all(line.as_bytes())?;
    if fs::metadata(file)?.len() > max {
        let log = fs::read_to_string(file)?;
        let lines = log.lines().collect::<Vec<_>>();
        let kept = lines[lines.len() / 2..].join("\n") + "\n";
        fs::write(file, kept)?;
    }
    Ok(())
}

/// `value` with credentials masked and long texts cut.
fn clean(value: Value) -> Value {
    match value {
        Value::String(text) => {
            let text = crate::redact::redact_secrets(&text);
            let text = crate::redact::mask_credentials(&text);
            Value::String(text.chars().take(MAX_TEXT).collect())
        }
        Value::Array(values) => values.into_iter().map(clean).collect(),
        other => other,
    }
}

/// Removes the oldest files but the newest `keep`, never `current`.
fn prune(folder: &Path, keep: usize, current: &Path) {
    let mut files = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl") && path != current)
        .filter_map(|path| Some((fs::metadata(&path).ok()?.modified().ok()?, path)))
        .collect::<Vec<_>>();
    files.sort();
    let extra = (files.len() + 1).saturating_sub(keep);
    for (_, path) in files.into_iter().take(extra) {
        let _ = fs::remove_file(path);
    }
}

/// The events of `session`, oldest first; those of a newer ene are left out.
#[must_use]
pub fn read(session: &str) -> Vec<Value> {
    file_of(&folder(), session).map_or_else(Vec::new, |file| read_from(&file))
}

fn read_from(file: &Path) -> Vec<Value> {
    fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["v"].as_u64().is_some_and(|v| v <= VERSION))
        .collect()
}

/// Deletes the events of `session`; false when there were none.
pub fn forget(session: &str) -> bool {
    file_of(&folder(), session).is_some_and(|file| fs::remove_file(file).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_are_clean_bounded_and_survive_a_torn_line() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_of(dir.path(), "session-1").unwrap();
        for _ in 0..3 {
            let fields = json!({"error": "401 for sk-proj-abcdefghijklmnop1234567890", "command": "curl --token hunter2x"});
            append(&file, "retry", fields, MAX_BYTES).unwrap();
        }
        let text = fs::read_to_string(&file).unwrap();
        assert!(
            !text.contains("sk-proj") && !text.contains("hunter2x"),
            "{text}"
        );
        fs::write(
            &file,
            format!("{text}{{\"v\":99,\"kind\":\"x\"}}\n{{\"v\":1,\"ki"),
        )
        .unwrap();
        let events = read_from(&file);
        assert_eq!(events.len(), 3);
        assert_ne!(events[0]["id"], events[1]["id"]);
        for _ in 0..50 {
            append(&file, "tool", json!({"name": "bash"}), 1000).unwrap();
        }
        assert!(fs::metadata(&file).unwrap().len() <= 1000);
    }

    #[test]
    fn old_files_go_and_only_ids_name_files() {
        let dir = tempfile::tempdir().unwrap();
        for number in 0..5 {
            fs::write(dir.path().join(format!("{number}.jsonl")), "").unwrap();
        }
        let current = dir.path().join("0.jsonl");
        prune(dir.path(), 3, &current);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        assert!(current.exists());
        for bad in ["", "../x", "a/b", ".hidden"] {
            assert_eq!(file_of(dir.path(), bad), None);
        }
    }
}
