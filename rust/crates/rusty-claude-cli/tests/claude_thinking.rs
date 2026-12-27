//! `ene` on a Claude model with signed thinking, against a server in this
//! process that checks what the real API checks: every thinking block sent
//! back must follow exactly the system prompt, tools and blocks it followed
//! when it was written.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

struct Request {
    betas: String,
    body: Value,
    status: u16,
}

#[derive(Default)]
struct State {
    requests: Vec<Request>,
    /// What came before each thinking block when it was "written".
    written: Vec<(String, Value)>,
}

/// The blocks a reply holds, by the number of the reply (from 1).
type Script = fn(usize) -> (Vec<Value>, &'static str);

struct Api {
    url: String,
    state: Arc<Mutex<State>>,
}

fn api(script: Script) -> Api {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(Mutex::new(State::default()));
    let shared = Arc::clone(&state);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || serve(stream, &shared, script));
        }
    });
    Api { url, state }
}

/// The request without what is no part of the conversation.
fn plain(value: &Value) -> Value {
    match value {
        Value::Object(fields) => fields
            .iter()
            .filter(|(key, _)| *key != "cache_control")
            .map(|(key, value)| (key.clone(), plain(value)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        Value::Array(items) => items.iter().map(plain).collect(),
        other => other.clone(),
    }
}

/// Every block of `body`'s messages, with its role, in order.
fn blocks(body: &Value) -> Vec<Value> {
    let mut found = Vec::new();
    for message in body["messages"].as_array().into_iter().flatten() {
        for block in message["content"].as_array().into_iter().flatten() {
            found.push(json!([message["role"], plain(block)]));
        }
    }
    found
}

/// What a block after `before` is signed for. Thinking is not content.
fn prefix(body: &Value, before: &[Value]) -> Value {
    let before = before
        .iter()
        .filter(|block| block[1]["type"] != "thinking")
        .collect::<Vec<_>>();
    // A deferred tool is outside the conversation until a result refers to it.
    let tools = body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|tool| tool["defer_loading"] != true)
        .map(plain)
        .collect::<Vec<_>>();
    json!([plain(&body["system"]), tools, before])
}

fn serve(mut stream: TcpStream, state: &Mutex<State>, script: Script) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let (mut line, mut length, mut betas) = (String::new(), 0, String::new());
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        if let Some(value) = lower.strip_prefix("anthropic-beta:") {
            betas = value.trim().to_string();
        }
        if lower.trim().is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let (status, kind, reply) = answer(&mut state.lock().unwrap(), betas, body, script);
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

fn answer(
    state: &mut State,
    betas: String,
    body: Value,
    script: Script,
) -> (u16, &'static str, String) {
    let sent = blocks(&body);
    let may_drop = body["thinking"]["block_binding"]["prefix_mismatch_behavior"] == "drop_block";
    let edited = sent.iter().enumerate().any(|(at, block)| {
        let written = state
            .written
            .iter()
            .find(|(signature, _)| block[1]["signature"] == signature.as_str());
        written.is_some_and(|(_, before)| *before != prefix(&body, &sent[..at]))
    });
    let status = if edited && !may_drop { 400 } else { 200 };
    if status == 400 {
        state.requests.push(Request {
            betas,
            body,
            status,
        });
        let error = json!({"type": "error", "error": {"type": "invalid_request_error", "message":
            "messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation."}});
        return (400, "application/json", error.to_string());
    }
    let number = 1 + state
        .requests
        .iter()
        .filter(|request| request.status == 200)
        .count();
    let (reply, stop_reason) = script(number);
    let mut events = vec![json!({"type": "message_start", "message": {
        "id": "msg", "type": "message", "role": "assistant", "model": "claude-opus-5-6",
        "content": [], "usage": {"input_tokens": 10, "output_tokens": 1}}})];
    let mut before = sent;
    for (index, mut block) in reply.into_iter().enumerate() {
        if block["type"] == "thinking" {
            let signature = format!("sig-{number}-{index}");
            state
                .written
                .push((signature.clone(), prefix(&body, &before)));
            block["signature"] = json!(signature);
        }
        before.push(json!(["assistant", block]));
        let (start, delta) = match block["type"].as_str().unwrap() {
            "thinking" => (
                json!({"type": "thinking", "thinking": "", "signature": ""}),
                json!({"type": "signature_delta", "signature": block["signature"]}),
            ),
            "text" => (
                json!({"type": "text", "text": ""}),
                json!({"type": "text_delta", "text": block["text"]}),
            ),
            _ => (
                json!({"type": "tool_use", "id": block["id"], "name": block["name"], "input": {}}),
                json!({"type": "input_json_delta", "partial_json": block["input"].to_string()}),
            ),
        };
        events.push(json!({"type": "content_block_start", "index": index, "content_block": start}));
        events.push(json!({"type": "content_block_delta", "index": index, "delta": delta}));
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    let details = (stop_reason == "refusal")
        .then(|| json!({"type": "refusal", "category": "cyber", "explanation": "Not this."}));
    events.push(json!({"type": "message_delta",
        "delta": {"stop_reason": stop_reason, "stop_sequence": null, "stop_details": details},
        "usage": {"output_tokens": 9}}));
    events.push(json!({"type": "message_stop"}));
    state.requests.push(Request {
        betas,
        body,
        status,
    });
    let reply = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect();
    (200, "text/event-stream", reply)
}

fn thinking() -> Value {
    json!({"type": "thinking", "thinking": ""})
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn call(id: &str, name: &str, input: &Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("ene-thinking-{name}-{}", std::process::id()));
    std::fs::create_dir_all(root.join("work")).unwrap();
    std::fs::write(root.join("work/a.txt"), "alpha\n").unwrap();
    root
}

fn command(root: &Path, api: &Api) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ene"));
    command
        .current_dir(root.join("work"))
        .env_clear()
        .env("HOME", root)
        .env("ENE_CONFIG_HOME", root.join("config"))
        .env("ENE_LEARNING", "0")
        .env("ENE_AUTO_MEMORY", "0")
        .env("ENE_MODELS_CATALOG", "0")
        .env("ANTHROPIC_API_KEY", "test")
        .env("ANTHROPIC_BASE_URL", &api.url)
        .env("PATH", "/usr/bin:/bin")
        .args(["--model", "opus", "--dangerously-skip-permissions"]);
    command
}

fn ene(root: &Path, api: &Api, args: &[&str]) -> Output {
    command(root, api)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("ene runs")
}

/// Thinks and talks between its calls, one of which fails.
fn works(reply: usize) -> (Vec<Value>, &'static str) {
    match reply {
        1 => (
            vec![
                thinking(),
                text("Looking."),
                call("t1", "read_file", &json!({"path": "a.txt"})),
                text("And the other."),
                call("t2", "read_file", &json!({"path": "missing.txt"})),
                thinking(),
                call("t3", "bash", &json!({"command": "echo hi"})),
            ],
            "tool_use",
        ),
        2 => (
            vec![
                thinking(),
                call("t4", "bash", &json!({"command": "exit 3"})),
            ],
            "tool_use",
        ),
        _ => (vec![thinking(), text("Done.")], "end_turn"),
    }
}

#[test]
fn thinking_goes_back_as_it_was_written() {
    let api = api(works);
    let root = root("turn");
    let output = ene(&root, &api, &["--reasoning-effort", "xhigh", "-p", "go"]);
    let _ = std::fs::remove_dir_all(&root);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(statuses(&api), [200; 3], "no request was refused");
    let state = api.state.lock().unwrap();
    let body = &state.requests[2].body;
    assert_eq!(body["model"], "claude-opus-5-6");
    assert_eq!(body["max_tokens"], 128_000);
    assert_eq!(body["thinking"]["type"], "adaptive");
    assert_eq!(body["output_config"]["effort"], "xhigh");
    let first_reply = body["messages"][1]["content"].as_array().unwrap();
    let kinds = first_reply
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        ["thinking", "text", "tool_use", "text", "tool_use", "thinking", "tool_use"]
    );
}

/// Loads a tool in the middle of the turn, then uses it.
fn loads_a_tool(reply: usize) -> (Vec<Value>, &'static str) {
    match reply {
        1 => (
            vec![
                thinking(),
                call("t1", "ToolSearch", &json!({"query": "select:GitBlame"})),
            ],
            "tool_use",
        ),
        2 => (
            vec![
                thinking(),
                call("t2", "GitBlame", &json!({"path": "a.txt"})),
            ],
            "tool_use",
        ),
        _ => (vec![thinking(), text("Done.")], "end_turn"),
    }
}

#[test]
fn loading_a_tool_keeps_the_thinking_before_it() {
    let api = api(loads_a_tool);
    let root = root("loads");
    let output = ene(&root, &api, &["-p", "go"]);
    let _ = std::fs::remove_dir_all(&root);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(statuses(&api), [200; 3], "no request was refused");
    let state = api.state.lock().unwrap();
    let body = &state.requests[2].body;
    assert_eq!(state.requests[0].body["tools"], body["tools"]);
    let blame = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "GitBlame")
        .expect("sent from the start");
    assert_eq!(blame["defer_loading"], true);
    assert!(!body.to_string().contains("x-ene-defer-loading"));
    let result = &body["messages"][2]["content"][0]["content"];
    assert_eq!(
        *result,
        json!([{"type": "tool_reference", "tool_name": "GitBlame"}])
    );
}

/// `ene desktop-agent`, for conversations of several prompts.
struct Agent {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    session: String,
}

impl Agent {
    fn start(root: &Path, api: &Api, resume: Option<&str>) -> Self {
        let mut args = vec!["desktop-agent"];
        args.extend(resume.into_iter().flat_map(|session| ["--resume", session]));
        let mut child = command(root, api)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("ene desktop-agent starts");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut agent = Self {
            child,
            stdin,
            lines,
            session: String::new(),
        };
        let ready = agent.until("ready");
        agent.session = ready["session_path"].as_str().unwrap().to_string();
        agent
    }

    fn until(&mut self, event: &str) -> Value {
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|error| panic!("no `{event}` from ene: {error}"));
            let value = serde_json::from_str::<Value>(&line).unwrap_or_default();
            if value["ev"] == event {
                return value;
            }
        }
    }

    fn prompt(&mut self, text: &str) {
        writeln!(self.stdin, "{}", json!({"cmd": "prompt", "text": text})).unwrap();
        self.until("turn_end");
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn statuses(api: &Api) -> Vec<u16> {
    let state = api.state.lock().unwrap();
    state
        .requests
        .iter()
        .map(|request| request.status)
        .collect()
}

#[test]
fn a_conversation_keeps_its_thinking_from_prompt_to_prompt() {
    let api = api(works);
    let root = root("prompts");
    let mut agent = Agent::start(&root, &api, None);
    agent.prompt("go");
    agent.prompt("again");
    agent.prompt("and again");
    drop(agent);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(statuses(&api), [200; 5], "no request was refused");
    let state = api.state.lock().unwrap();
    let sent = blocks(&state.requests[4].body);
    let thinking = sent.iter().filter(|block| block[1]["type"] == "thinking");
    assert_eq!(thinking.count(), 5, "all of it is sent back");
}

#[test]
fn a_changed_system_prompt_costs_one_refused_request() {
    let api = api(works);
    let root = root("resume");
    let mut agent = Agent::start(&root, &api, None);
    agent.prompt("go");
    let session = agent.session.clone();
    drop(agent);
    std::fs::write(root.join("work/AGENTS.md"), "Be brief.\n").unwrap();
    let mut agent = Agent::start(&root, &api, Some(&session));
    agent.prompt("again");
    drop(agent);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(statuses(&api), [200, 200, 200, 400, 200]);
    let state = api.state.lock().unwrap();
    let last = state.requests.last().unwrap();
    assert!(last.betas.contains("thinking-binding-controls-2026-08-01"));
    assert_eq!(
        last.body["thinking"]["block_binding"]["prefix_mismatch_behavior"],
        "drop_block"
    );
}

#[test]
fn a_refusal_is_told_and_not_asked_again() {
    let api = api(|_| (vec![], "refusal"));
    let root = root("refusal");
    let output = ene(&root, &api, &["-p", "go"]);
    let _ = std::fs::remove_dir_all(&root);
    assert!(!output.status.success(), "{output:?}");
    let told = String::from_utf8_lossy(&output.stderr);
    assert!(told.contains("declined this request"), "{told}");
    assert!(told.contains("cyber"), "{told}");
    assert_eq!(api.state.lock().unwrap().requests.len(), 1);
}
