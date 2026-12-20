//! OpenTelemetry export: claw's events as OTLP log records, sent over
//! OTLP/HTTP with a JSON body (`http/json`), for a collector you run.
//!
//! Off unless `CLAW_ENABLE_TELEMETRY=1` (or `CLAUDE_CODE_ENABLE_TELEMETRY=1`)
//! and an endpoint are set:
//! - `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` (used as is), or
//!   `OTEL_EXPORTER_OTLP_ENDPOINT` (`/v1/logs` is added);
//! - `OTEL_EXPORTER_OTLP_HEADERS` / `OTEL_EXPORTER_OTLP_LOGS_HEADERS`:
//!   `key=value,key=value`, e.g. an `Authorization` header;
//! - `OTEL_RESOURCE_ATTRIBUTES`: `key=value,…` added to the resource;
//! - `OTEL_SERVICE_NAME` (default `claw`).
//!
//! What is sent: `claw.user_prompt` (its length; the text only with
//! `OTEL_LOG_USER_PROMPTS=1`), `claw.tool_result` (tool, success, duration;
//! an MCP tool's name only with `OTEL_LOG_TOOL_NAMES=1`), `claw.api_request`
//! (model, tokens, duration) and `claw.assistant_response` (its length).
//! Records are batched and sent from a background thread every few
//! seconds; a collector that cannot be reached drops them quietly.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// How often queued records are sent.
const FLUSH_EVERY: Duration = Duration::from_secs(5);
/// Records sent in one request at most.
const BATCH_MAX: usize = 100;

struct Exporter {
    /// `None` once [`shutdown`] has closed it.
    queue: Mutex<Option<Sender<Value>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

fn exporter() -> Option<&'static Exporter> {
    static EXPORTER: OnceLock<Option<Exporter>> = OnceLock::new();
    EXPORTER.get_or_init(start).as_ref()
}

/// Whether events are exported (telemetry on and an endpoint set).
#[must_use]
pub fn enabled() -> bool {
    exporter().is_some()
}

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes"))
}

/// The OTLP logs endpoint from the environment, if telemetry is on.
#[must_use]
pub fn logs_endpoint() -> Option<String> {
    if !flag("CLAW_ENABLE_TELEMETRY") && !flag("CLAUDE_CODE_ENABLE_TELEMETRY") {
        return None;
    }
    if let Ok(url) = std::env::var("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT") {
        let url = url.trim().to_string();
        if !url.is_empty() {
            return Some(url);
        }
    }
    let base = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").ok()?;
    let base = base.trim().trim_end_matches('/');
    (!base.is_empty()).then(|| format!("{base}/v1/logs"))
}

/// `key=value,key=value` (values may be percent-encoded) as pairs.
#[must_use]
pub fn parse_pairs(text: &str) -> BTreeMap<String, String> {
    text.split(',')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            let key = key.trim();
            (!key.is_empty()).then(|| (key.to_string(), percent_decode(value.trim())))
        })
        .collect()
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn start() -> Option<Exporter> {
    let endpoint = logs_endpoint()?;
    let mut headers = parse_pairs(&std::env::var("OTEL_EXPORTER_OTLP_HEADERS").unwrap_or_default());
    headers.extend(parse_pairs(
        &std::env::var("OTEL_EXPORTER_OTLP_LOGS_HEADERS").unwrap_or_default(),
    ));
    let resource = resource_attributes();
    let (sender, receiver) = mpsc::channel::<Value>();
    let thread = std::thread::Builder::new()
        .name("claw-otel".to_string())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            let client = reqwest::Client::new();
            let mut batch = Vec::new();
            loop {
                let closed = match receiver.recv_timeout(FLUSH_EVERY) {
                    Ok(record) => {
                        batch.push(record);
                        while batch.len() < BATCH_MAX {
                            match receiver.try_recv() {
                                Ok(record) => batch.push(record),
                                Err(_) => break,
                            }
                        }
                        false
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => false,
                    Err(mpsc::RecvTimeoutError::Disconnected) => true,
                };
                if !batch.is_empty() {
                    let body = export_body(&resource, std::mem::take(&mut batch));
                    let mut request = client
                        .post(&endpoint)
                        .header("content-type", "application/json")
                        .timeout(Duration::from_secs(10))
                        .body(body.to_string());
                    for (name, value) in &headers {
                        request = request.header(name, value);
                    }
                    let _ = runtime.block_on(request.send());
                }
                if closed {
                    return;
                }
            }
        })
        .ok()?;
    Some(Exporter {
        queue: Mutex::new(Some(sender)),
        thread: Mutex::new(Some(thread)),
    })
}

/// Sends what is queued and stops the exporter (at exit). Waits two
/// seconds at most for the collector.
pub fn shutdown() {
    let Some(exporter) = exporter() else {
        return;
    };
    drop(
        exporter
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take(),
    );
    let thread = exporter
        .thread
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(thread) = thread {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !thread.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn resource_attributes() -> Vec<Value> {
    let mut attributes = vec![
        attribute(
            "service.name",
            &std::env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "claw".to_string()),
        ),
        attribute("service.version", env!("CARGO_PKG_VERSION")),
        attribute("os.type", std::env::consts::OS),
    ];
    for (key, value) in parse_pairs(&std::env::var("OTEL_RESOURCE_ATTRIBUTES").unwrap_or_default())
    {
        attributes.push(attribute(&key, &value));
    }
    attributes
}

fn attribute(key: &str, value: &str) -> Value {
    json!({ "key": key, "value": { "stringValue": value } })
}

fn any_value(value: &Value) -> Value {
    match value {
        Value::Bool(flag) => json!({ "boolValue": flag }),
        Value::Number(number) if number.is_i64() || number.is_u64() => {
            json!({ "intValue": number.to_string() })
        }
        Value::Number(number) => json!({ "doubleValue": number.as_f64() }),
        Value::String(text) => json!({ "stringValue": text }),
        other => json!({ "stringValue": other.to_string() }),
    }
}

/// The OTLP/JSON request body for `records`.
#[must_use]
pub fn export_body(resource: &[Value], records: Vec<Value>) -> Value {
    json!({
        "resourceLogs": [{
            "resource": { "attributes": resource },
            "scopeLogs": [{
                "scope": { "name": "claw", "version": env!("CARGO_PKG_VERSION") },
                "logRecords": records,
            }],
        }],
    })
}

/// One log record named `event` with `attributes`.
#[must_use]
pub fn log_record(event: &str, attributes: &[(&str, Value)]) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_string();
    let mut attrs = vec![attribute("event.name", event)];
    attrs.extend(
        attributes
            .iter()
            .map(|(key, value)| json!({ "key": key, "value": any_value(value) })),
    );
    json!({
        "timeUnixNano": now,
        "observedTimeUnixNano": now,
        "severityNumber": 9,
        "severityText": "INFO",
        "body": { "stringValue": event },
        "attributes": attrs,
    })
}

/// Queues event `event` for export; nothing when telemetry is off.
pub fn emit(event: &str, attributes: &[(&str, Value)]) {
    let Some(exporter) = exporter() else {
        return;
    };
    let record = log_record(event, attributes);
    if let Some(queue) = exporter
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
    {
        let _ = queue.send(record);
    }
}

/// A prompt the user sent.
pub fn user_prompt(prompt: &str) {
    if !enabled() {
        return;
    }
    let mut attributes = vec![("prompt_length", json!(prompt.chars().count()))];
    if flag("OTEL_LOG_USER_PROMPTS") {
        attributes.push(("prompt", json!(prompt)));
    }
    emit("claw.user_prompt", &attributes);
}

/// A tool call that finished.
pub fn tool_result(tool: &str, success: bool, duration: Duration) {
    if !enabled() {
        return;
    }
    let name = if tool.starts_with("mcp__") && !flag("OTEL_LOG_TOOL_NAMES") {
        "mcp_tool"
    } else {
        tool
    };
    emit(
        "claw.tool_result",
        &[
            ("tool_name", json!(name)),
            ("success", json!(success)),
            (
                "duration_ms",
                json!(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
            ),
        ],
    );
}

/// A model turn: the model, its tokens and how long it took.
pub fn api_request(model: &str, input_tokens: u64, output_tokens: u64, duration: Duration) {
    emit(
        "claw.api_request",
        &[
            ("model", json!(model)),
            ("input_tokens", json!(input_tokens)),
            ("output_tokens", json!(output_tokens)),
            (
                "duration_ms",
                json!(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
            ),
        ],
    );
}

/// The final reply of a turn (its length).
pub fn assistant_response(model: &str, text: &str) {
    emit(
        "claw.assistant_response",
        &[
            ("model", json!(model)),
            ("response_length", json!(text.chars().count())),
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_and_records_follow_otlp_json() {
        let pairs = parse_pairs("Authorization=Bearer%20abc, team = infra ,bad");
        assert_eq!(pairs["Authorization"], "Bearer abc");
        assert_eq!(pairs["team"], "infra");
        assert_eq!(pairs.len(), 2);

        let record = log_record(
            "claw.tool_result",
            &[("success", json!(true)), ("n", json!(3))],
        );
        let attributes = record["attributes"].as_array().expect("attributes");
        assert_eq!(attributes[0]["value"]["stringValue"], "claw.tool_result");
        assert_eq!(attributes[1]["value"]["boolValue"], true);
        assert_eq!(attributes[2]["value"]["intValue"], "3");
        let body = export_body(&[attribute("service.name", "claw")], vec![record]);
        assert_eq!(
            body["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
    }
}
