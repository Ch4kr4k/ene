//! `ene -p` with `--max-turns`, `--max-budget-usd` and `--json-schema`,
//! against model servers in this process.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use mock_anthropic_service::{MockAnthropicService, SCENARIO_PREFIX};
use serde_json::{json, Value};

/// What the fake model says to its nth request (from 1).
type Script = fn(usize) -> Value;

fn text(text: &str) -> Value {
    json!({"role": "assistant", "content": text})
}

/// A model that never gets done: a new command each time.
fn works_for_ever(step: usize) -> Value {
    json!({"role": "assistant", "content": format!("Step {step}."), "tool_calls": [{
        "index": 0, "id": format!("call-{step}"), "type": "function",
        "function": {"name": "bash", "arguments": json!({"command": format!("echo step {step}")}).to_string()},
    }]})
}

struct Model {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

fn model(script: Script) -> Model {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || serve(stream, &seen, script));
        }
    });
    Model { url, requests }
}

fn serve(mut stream: TcpStream, seen: &Mutex<Vec<String>>, script: Script) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let (mut line, mut length, mut post) = (String::new(), 0, false);
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let lower = line.to_ascii_lowercase();
        post |= lower.starts_with("post ");
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        if lower.trim().is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let (kind, reply) = if post {
        let step = {
            let mut seen = seen.lock().unwrap();
            seen.push(String::from_utf8_lossy(&body).into_owned());
            seen.len()
        };
        let delta = script(step);
        let finish = if delta.get("tool_calls").is_some() {
            "tool_calls"
        } else {
            "stop"
        };
        let chunk = |delta: &Value, finish: Value| {
            let chunk = json!({
                "id": "chunk", "object": "chat.completion.chunk", "model": "fake",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 10, "total_tokens": 110},
            });
            format!("data: {chunk}\n\n")
        };
        let reply = [
            chunk(&delta, Value::Null),
            chunk(&json!({}), json!(finish)),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        ("text/event-stream", reply)
    } else {
        ("application/json", json!({"data": []}).to_string())
    };
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

/// Runs ene in a folder of its own named `name`.
fn ene(name: &str, envs: &[(&str, &str)], args: &[&str]) -> Output {
    let root = root(name);
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("fixture.txt"), "alpha parity line\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ene"))
        .current_dir(&work)
        .env_clear()
        .env("HOME", &root)
        .env("ENE_CONFIG_HOME", root.join("config"))
        .env("PATH", "/usr/bin:/bin")
        .envs(envs.iter().copied())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("ene runs");
    let _ = std::fs::remove_dir_all(&root);
    output
}

fn root(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("ene-limits-{name}-{}", std::process::id()))
}

fn ene_with(model: &Model, name: &str, args: &[&str]) -> Output {
    let mut all = vec!["--model", "local/fake", "--dangerously-skip-permissions"];
    all.extend(args);
    ene(
        name,
        &[
            ("OPENAI_API_KEY", "test-key"),
            ("ENE_LOCAL_BASE_URL", &model.url),
        ],
        &all,
    )
}

/// All of stdout as one JSON value.
fn report(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim()).unwrap_or_else(|error| {
        panic!(
            "{error}\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

const SCHEMA: &str =
    r#"{"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}}"#;

#[test]
fn max_turns_ends_a_run_that_is_not_done() {
    let model = model(works_for_ever);
    let output = ene_with(
        &model,
        "turns",
        &["--max-turns", "3", "--output-format", "json", "-p", "go"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(model.requests.lock().unwrap().len(), 3);
    let report = report(&output);
    assert_eq!(report["subtype"], "error_max_turns");
    assert_eq!(report["is_error"], true);
    assert_eq!(report["iterations"], 3);
    // The last command ran, and its result is in the report.
    assert_eq!(report["tool_results"].as_array().unwrap().len(), 3);
}

#[test]
fn max_turns_leaves_a_run_alone_that_gets_done() {
    let model = model(|step| {
        if step == 1 {
            works_for_ever(1)
        } else {
            text("Done.")
        }
    });
    let output = ene_with(
        &model,
        "turns-done",
        &["--max-turns=2", "--output-format", "json", "-p", "go"],
    );
    let report = report(&output);
    assert!(output.status.success(), "{report}");
    assert_eq!(report["message"], "Done.");
    assert!(report.get("is_error").is_none());
}

#[test]
fn max_turns_says_so_in_text_and_in_the_stream() {
    let text_model = model(works_for_ever);
    let output = ene_with(&text_model, "turns-text", &["--max-turns", "1", "-p", "go"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("max_turns_reached"), "{stderr}");
    assert_eq!(text_model.requests.lock().unwrap().len(), 1);

    let stream_model = model(works_for_ever);
    let output = ene_with(
        &stream_model,
        "turns-stream",
        &[
            "--max-turns",
            "1",
            "--output-format",
            "stream-json",
            "-p",
            "go",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last: Value = serde_json::from_str(stdout.trim().lines().last().unwrap()).unwrap();
    assert_eq!(last["type"], "result");
    assert_eq!(last["subtype"], "error_max_turns");
}

#[test]
fn an_answer_that_misses_the_schema_is_asked_for_again() {
    let model = model(|step| {
        text(match step {
            1 => "There are three.",
            2 => r#"{"count": "three"}"#,
            _ => "```json\n{\"count\": 3}\n```",
        })
    });
    let output = ene_with(
        &model,
        "schema",
        &["--json-schema", SCHEMA, "-p", "count them"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(report(&output), json!({"count": 3}));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].contains("matches this JSON schema"));
    assert!(requests[2].contains("/count: "), "{}", requests[2]);
}

#[test]
fn an_answer_that_never_fits_the_schema_is_an_error() {
    let model = model(|_| text("No."));
    let args = [
        "--json-schema",
        SCHEMA,
        "--output-format",
        "json",
        "-p",
        "x",
    ];
    let output = ene_with(&model, "schema-never", &args);
    assert_eq!(output.status.code(), Some(1));
    let report = report(&output);
    assert_eq!(report["subtype"], "error_max_structured_output_retries");
    assert!(report.get("structured_output").is_none());
    assert_eq!(model.requests.lock().unwrap().len(), 4);
}

#[test]
fn a_spent_budget_ends_the_run() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(MockAnthropicService::spawn()).unwrap();
    let url = server.base_url();
    let prompt = format!("{SCENARIO_PREFIX}read_file_roundtrip");
    let run = |name: &str, budget: &str| {
        ene(
            name,
            &[("ANTHROPIC_API_KEY", "test"), ("ANTHROPIC_BASE_URL", &url)],
            &[
                "--model",
                "sonnet",
                "--permission-mode",
                "read-only",
                "--max-budget-usd",
                budget,
                "--output-format",
                "json",
                "-p",
                &prompt,
            ],
        )
    };
    let output = run("budget-spent", "0.000001");
    let spent = report(&output);
    assert_eq!(output.status.code(), Some(1), "{spent}");
    assert_eq!(spent["subtype"], "error_max_budget_usd");
    assert_eq!(spent["iterations"], 1);
    assert!(spent["budget_spent_usd"].as_f64().unwrap() > 0.0);

    let output = run("budget-left", "5");
    let left = report(&output);
    assert!(output.status.success(), "{left}");
    assert_eq!(left["iterations"], 2);
}

#[test]
fn limits_need_a_one_shot_prompt_and_a_known_price() {
    let output = ene("limits-status", &[], &["--max-turns", "3", "status"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("need a one-shot prompt"), "{stderr}");

    let model = model(|_| text("Hi."));
    let output = ene(
        "limits-price",
        &[
            ("OPENAI_API_KEY", "test-key"),
            ("OPENAI_BASE_URL", &model.url),
        ],
        &[
            "--model",
            "openai/no-such-model",
            "--max-budget-usd",
            "1",
            "-p",
            "hi",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("budget_unavailable"), "{stderr}");
    assert!(model.requests.lock().unwrap().is_empty());
}
