//! `ene desktop-agent` against the mock Anthropic service: the app's event
//! stream for text, a two-call batch, and bash approved and denied.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mock_anthropic_service::{MockAnthropicService, SCENARIO_PREFIX};
use serde_json::{json, Value};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct Agent {
    child: Child,
    stdin: ChildStdin,
    events: mpsc::Receiver<Value>,
}

impl Agent {
    fn start(root: &Path, base_url: &str, mode: &str, tools: &str) -> Self {
        let config_home = root.join("config-home");
        let home = root.join("home");
        fs::create_dir_all(&config_home).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(
            config_home.join("settings.json"),
            r#"{"permissions":{"bashApproval":"always"}}"#,
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_ene"))
            .current_dir(root)
            .env_clear()
            .env("ANTHROPIC_API_KEY", "test-desktop-key")
            .env("ANTHROPIC_BASE_URL", base_url)
            .env("ENE_CONFIG_HOME", &config_home)
            .env("HOME", &home)
            .env("NO_COLOR", "1")
            .env("PATH", "/usr/bin:/bin")
            .args([
                "--model",
                "sonnet",
                "--permission-mode",
                mode,
                "--allowedTools",
                tools,
                "desktop-agent",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("ene desktop-agent should launch");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                // Lines that are not JSON events are ene's own notices.
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if value.get("ev").is_some() && tx.send(value).is_err() {
                        break;
                    }
                }
            }
        });
        let mut agent = Self {
            child,
            stdin,
            events,
        };
        agent.until("ready");
        agent
    }

    fn send(&mut self, command: &Value) {
        writeln!(self.stdin, "{command}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Events up to and including the first `ev` == `last`.
    fn until(&mut self, last: &str) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let event = self
                .events
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|_| panic!("no `{last}` event; saw {seen:#?}"));
            let done = event["ev"] == last;
            seen.push(event);
            if done {
                return seen;
            }
        }
    }

    /// One prompt's turn, permission requests answered with `decision`.
    fn turn(&mut self, scenario: &str, decision: &str) -> Vec<Value> {
        self.send(&json!({"cmd": "prompt", "text": format!("{SCENARIO_PREFIX}{scenario}")}));
        let mut seen = Vec::new();
        loop {
            let event = self
                .events
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|_| panic!("no turn_end; saw {seen:#?}"));
            if event["ev"] == "permission" {
                self.send(&json!({"cmd": "permission", "id": event["id"], "decision": decision}));
            }
            if event["ev"] == "question" {
                self.send(&json!({"cmd": "answer", "id": event["id"], "text": decision}));
            }
            let done = event["ev"] == "turn_end";
            seen.push(event);
            if done {
                return seen;
            }
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn of(events: &[Value], ev: &str) -> Vec<Value> {
    events.iter().filter(|e| e["ev"] == ev).cloned().collect()
}

fn text(events: &[Value]) -> String {
    of(events, "text")
        .iter()
        .filter_map(|e| e["text"].as_str())
        .collect()
}

fn names(events: &[Value], ev: &str) -> Vec<String> {
    of(events, ev)
        .iter()
        .map(|e| e["name"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ene-desktop-{label}-{nanos}-{n}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Saved session lines of `root`'s agent: the messages' roles.
fn saved_roles(root: &Path) -> Vec<String> {
    let mut roles = Vec::new();
    for entry in walk(root) {
        if entry.extension().is_some_and(|ext| ext == "jsonl") {
            for line in fs::read_to_string(&entry).unwrap_or_default().lines() {
                if let Ok(value) = serde_json::from_str::<Value>(line) {
                    if let Some(role) = value["message"]["role"].as_str() {
                        roles.push(role.to_string());
                    }
                }
            }
        }
    }
    roles
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}

#[test]
fn desktop_agent_streams_turn_events_to_the_app() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(MockAnthropicService::spawn()).unwrap();
    let base_url = server.base_url();

    {
        let engine = "engine";
        // Plain streamed text.
        let root = temp_dir("text");
        let mut agent = Agent::start(&root, &base_url, "read-only", "read_file");
        let events = agent.turn("streaming_text", "deny");
        assert_eq!(of(&events, "turn_start").len(), 1, "{engine}");
        assert_eq!(of(&events, "turn_end")[0]["status"], "done", "{engine}");
        assert!(!text(&events).is_empty(), "{engine}: {events:#?}");
        assert_eq!(of(&events, "usage").len(), 1, "{engine}");
        drop(agent);

        // Two calls in one reply (a batch on the engine): each is listed
        // and gets its result, once.
        let root = temp_dir("multi");
        fs::write(
            root.join("fixture.txt"),
            "alpha parity line\nbeta line\ngamma parity line\n",
        )
        .unwrap();
        let mut agent = Agent::start(&root, &base_url, "read-only", "read_file,grep_search");
        let events = agent.turn("multi_tool_turn_roundtrip", "deny");
        assert_eq!(
            names(&events, "tool_call"),
            ["read_file", "grep_search"],
            "{engine}: {events:#?}"
        );
        let mut results = names(&events, "tool_result");
        results.sort();
        assert_eq!(results, ["grep_search", "read_file"], "{engine}");
        assert!(text(&events).contains("2 occurrences"), "{engine}");
        drop(agent);

        // A bash call the app approves, then one it denies.
        for (scenario, decision, expect) in [
            (
                "bash_permission_prompt_approved",
                "allow",
                "approved via prompt",
            ),
            ("bash_permission_prompt_denied", "deny", "declined"),
        ] {
            let root = temp_dir("bash");
            let mut agent = Agent::start(&root, &base_url, "workspace-write", "bash");
            let events = agent.turn(scenario, decision);
            assert_eq!(of(&events, "permission").len(), 1, "{engine} {scenario}");
            assert_eq!(names(&events, "tool_call"), ["bash"], "{engine} {scenario}");
            let results = of(&events, "tool_result");
            assert_eq!(results.len(), 1, "{engine} {scenario}: {events:#?}");
            assert!(
                results[0]["output"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(expect),
                "{engine} {scenario}: {results:#?}"
            );
            assert_eq!(
                results[0]["is_error"],
                decision == "deny",
                "{engine} {scenario}"
            );
            assert_eq!(of(&events, "turn_end")[0]["status"], "done");
            drop(agent);
            // The turn is saved: prompt, call, result, answer.
            let roles = saved_roles(&root);
            assert!(roles.len() >= 4, "{engine} {scenario}: saved {roles:?}");
        }
    }
}

/// The model's question reaches the app, and the app's answer the model.
/// A request the provider refuses ends the turn as an error, said once; the
/// next turn is a normal one again.
#[test]
fn a_refused_request_ends_the_turn_as_an_error() {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for (index, socket) in listener.incoming().enumerate() {
            let mut socket = BufReader::new(socket.unwrap());
            let mut length = 0;
            let mut line = String::new();
            while socket.read_line(&mut line).unwrap_or(0) > 2 {
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                line.clear();
            }
            let _ = socket.read_exact(&mut vec![0; length]);
            let (status, kind, body) = if index == 0 {
                (
                    "400 Bad Request",
                    "application/json",
                    json!({"type": "error", "error": {"type": "invalid_request_error", "message": "not like this"}}).to_string(),
                )
            } else {
                let events = [
                    json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "content": [], "model": "x", "stop_reason": null, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
                    json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
                    json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "better"}}),
                    json!({"type": "content_block_stop", "index": 0}),
                    json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 1}}),
                    json!({"type": "message_stop"}),
                ];
                let mut body = String::new();
                for event in events {
                    body += &format!(
                        "event: {}\ndata: {event}\n\n",
                        event["type"].as_str().unwrap()
                    );
                }
                ("200 OK", "text/event-stream", body)
            };
            let _ = write!(
                socket.get_mut(),
                "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });

    let root = temp_dir("refused");
    let mut agent = Agent::start(&root, &base_url, "read-only", "read_file");
    let events = agent.turn("streaming_text", "allow");
    assert_eq!(of(&events, "turn_end")[0]["status"], "error");
    let errors = of(&events, "error");
    assert_eq!(errors.len(), 1, "{events:#?}");
    assert!(errors[0]["message"]
        .as_str()
        .unwrap()
        .contains("not like this"));
    assert!(of(&events, "info").is_empty(), "said twice: {events:#?}");

    let events = agent.turn("streaming_text", "allow");
    assert_eq!(of(&events, "turn_end")[0]["status"], "done");
    assert_eq!(text(&events), "better");
    assert!(of(&events, "error").is_empty());
    drop(agent);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn desktop_agent_asks_the_app_the_models_question() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(MockAnthropicService::spawn()).unwrap();
    let root = temp_dir("question");
    let mut agent = Agent::start(&root, &server.base_url(), "read-only", "AskUserQuestion");
    let events = agent.turn("ask_user_question", "blue");
    let questions = of(&events, "question");
    assert_eq!(questions.len(), 1, "{events:#?}");
    assert_eq!(questions[0]["question"], "Which colour?");
    assert_eq!(questions[0]["options"], json!(["red", "blue"]));
    let results = of(&events, "tool_result");
    assert_eq!(results.len(), 1, "{events:#?}");
    assert!(results[0]["output"].as_str().unwrap().contains("\"blue\""));
    assert!(text(&events).contains("answered"), "{events:#?}");
    assert_eq!(of(&events, "turn_end")[0]["status"], "done");
}

/// A slash command's output is captured from stdout; an event sent
/// meanwhile (the first `background` one, by another thread) stays an event.
#[test]
fn slash_command_output_never_holds_an_event() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(MockAnthropicService::spawn()).unwrap();
    for _ in 0..8 {
        let root = temp_dir("slash");
        let mut agent = Agent::start(&root, &server.base_url(), "read-only", "read_file");
        agent.send(&json!({"cmd": "prompt", "text": "/cost"}));
        let mut events = agent.until("notice");
        let notice = events.last().unwrap()["text"].as_str().unwrap().to_string();
        assert!(notice.starts_with("Cost"), "{notice}");
        if of(&events, "background").is_empty() {
            events = agent.until("background");
        }
        assert_eq!(of(&events, "background").len(), 1);
    }
}

/// The binary hands its build date to the chat's system prompt.
#[test]
fn the_model_is_told_a_date() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(MockAnthropicService::spawn()).unwrap();
    let root = temp_dir("date");
    let mut agent = Agent::start(&root, &server.base_url(), "read-only", "read_file");
    agent.turn("streaming_text", "deny");
    let requests = runtime.block_on(server.captured_requests());
    let request = requests
        .iter()
        .find(|request| request.raw_body.contains("Today's date is"))
        .expect("a request with the date");
    assert!(!request.raw_body.contains("Today's date is unknown"));
}
