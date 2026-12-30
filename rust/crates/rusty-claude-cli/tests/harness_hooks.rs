//! The harness hooks (`ENE_HARNESS_DIR`, see docs/harness-hooks.md) run in a
//! real `ene` turn: a tool-using scenario of the mock Anthropic service
//! goes through all five stages, and `ENE_HARNESS_LOG` records them.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use mock_anthropic_service::{MockAnthropicService, SCENARIO_PREFIX};
use serde_json::Value;

fn hook(dir: &Path, stage: &str, answer: &str) {
    let path = dir.join(stage);
    fs::write(&path, format!("#!/bin/sh\ncat >/dev/null\n{answer}\n")).expect("write hook");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod hook");
}

struct Run {
    entries: Vec<Value>,
    requests: Vec<String>,
}

/// Runs the read_file scenario with the hooks `(stage, script)`; what the
/// harness log and the mock service saw.
fn run_with(name: &str, hooks: &[(&str, &str)]) -> Run {
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = runtime
        .block_on(MockAnthropicService::spawn())
        .expect("mock service");
    let root = std::env::temp_dir().join(format!("ene-harness-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let workspace = root.join("workspace");
    let config_home = root.join("config-home");
    let home = root.join("home");
    let harness = root.join("harness");
    for dir in [&workspace, &config_home, &home, &harness] {
        fs::create_dir_all(dir).expect("dir");
    }
    fs::write(workspace.join("fixture.txt"), "alpha parity line\n").expect("fixture");
    for (stage, answer) in hooks {
        hook(&harness, stage, answer);
    }
    let log = root.join("harness.jsonl");

    let output = Command::new(env!("CARGO_BIN_EXE_ene"))
        .current_dir(&workspace)
        .env_clear()
        .env("ANTHROPIC_API_KEY", "test-harness-key")
        .env("ANTHROPIC_BASE_URL", server.base_url())
        .env("ENE_CONFIG_HOME", &config_home)
        .env("HOME", &home)
        .env("NO_COLOR", "1")
        .env("PATH", "/usr/bin:/bin")
        .env("ENE_HARNESS_DIR", &harness)
        .env("ENE_HARNESS_LOG", &log)
        .args([
            "--model",
            "sonnet",
            "--permission-mode",
            "read-only",
            "--allowedTools",
            "read_file",
            "--output-format",
            "json",
            "prompt",
            &format!("{SCENARIO_PREFIX}read_file_roundtrip"),
        ])
        .output()
        .expect("ene runs");
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let entries = fs::read_to_string(&log)
        .expect("the harness log is written")
        .lines()
        .map(|line| serde_json::from_str(line).expect("log line is JSON"))
        .collect();
    let requests = runtime
        .block_on(server.captured_requests())
        .into_iter()
        .map(|request| request.raw_body)
        .collect();
    fs::remove_dir_all(&root).expect("cleanup");
    Run { entries, requests }
}

#[test]
fn pre_stop_holds_a_turn_twice_and_never_for_ever() {
    let run = run_with(
        "pre-stop",
        &[
            ("init_context", r#"echo '{"context":"project notes"}'"#),
            (
                "pre_stop",
                r#"echo '{"decision":"hold","reason":"run the tests again"}'"#,
            ),
        ],
    );
    let of_stage = |stage: &str| -> Vec<&Value> {
        run.entries
            .iter()
            .filter(|entry| entry["stage"] == stage)
            .collect()
    };
    let holds: Vec<&Value> = of_stage("pre_stop")
        .iter()
        .map(|entry| &entry["input"]["holds"])
        .collect();
    assert_eq!(holds, [0, 1]);
    assert!(of_stage("pre_stop")[0]["input"]["last_message"]
        .as_str()
        .is_some_and(|text| text.contains("alpha parity line")));
    assert_eq!(of_stage("init_context").len(), 1, "it is still one turn");
    let last = run.requests.last().expect("a request");
    assert_eq!(last.matches("run the tests again").count(), 2);
}

#[test]
fn a_turn_runs_every_harness_stage() {
    let Run { entries, .. } = run_with(
        "stages",
        &[
            ("init_context", r#"echo '{"context":"project notes"}'"#),
            ("hint", "true"),
            ("check_action", r#"echo '{"decision":"allow"}'"#),
            ("recover", r#"echo '{"note":"checked"}'"#),
            ("pre_stop", "true"),
        ],
    );
    let stages: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry["stage"].as_str())
        .collect();
    for stage in [
        "init_context",
        "hint",
        "check_action",
        "recover",
        "pre_stop",
    ] {
        assert!(stages.contains(&stage), "{stage} ran: {stages:?}");
    }
    assert_eq!(stages[0], "init_context", "context comes first: {stages:?}");
    assert!(
        entries.iter().all(|entry| entry["error"].is_null()),
        "no hook failed: {entries:?}"
    );
    let check = entries
        .iter()
        .find(|entry| entry["stage"] == "check_action")
        .expect("check_action entry");
    assert_eq!(check["input"]["tool"], "read_file");
    let recover = entries
        .iter()
        .find(|entry| entry["stage"] == "recover")
        .expect("recover entry");
    assert!(
        recover["input"]["output"]
            .as_str()
            .is_some_and(|output| output.contains("alpha parity line")),
        "recover sees the tool's output: {recover}"
    );
}
