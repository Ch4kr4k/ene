//! A workflow from start to resume, with a scripted sub-agent runner. In a
//! test binary of its own: the runner and the config folder are process-wide.
#![cfg(unix)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tools::workflow;

const SCRIPT: &str = r#"
phase("Find")
found = parallel([lambda n=n: agent(f"find {n}", label=f"finder {n}") for n in range(3)])
phase("Check")
answer = agent("check", label="checker", schema={"type": "object", "required": ["ok"]})
log("checked", answer["ok"])
print("RESULT", found, answer["ok"], args["word"])
"#;

fn wait_for_end(id: &str) -> workflow::Run {
    let started = Instant::now();
    loop {
        let run = workflow::find(id).expect("run");
        if run.status != "running" {
            return run;
        }
        assert!(started.elapsed() < Duration::from_secs(40), "{run:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_failed_workflow_resumes_without_running_finished_agents_again() {
    let base = std::env::temp_dir().join(format!("ene-workflow-{}", std::process::id()));
    let work = base.join("work");
    std::fs::create_dir_all(&work).expect("dirs");
    std::env::set_var("ENE_CONFIG_HOME", base.join("home"));
    std::env::set_current_dir(&work).expect("cwd");

    let calls = Arc::new(AtomicUsize::new(0));
    let broken = Arc::new(AtomicBool::new(true));
    let runner: tools::SubagentRunner = {
        let (calls, broken) = (Arc::clone(&calls), Arc::clone(&broken));
        Arc::new(move |turn| {
            calls.fetch_add(1, Ordering::SeqCst);
            let result = if turn.prompt.starts_with("find") {
                Ok(format!("found by {}", turn.prompt))
            } else if broken.load(Ordering::SeqCst) {
                Err("no connection".to_string())
            } else {
                Ok("Here it is:\n```json\n{\"ok\": \"yes\"}\n```".to_string())
            };
            (result, turn.session)
        })
    };
    tools::set_subagent_runner(Some(runner));

    let input = serde_json::json!({
        "description": "Demo", "script": SCRIPT, "args": {"word": "it's \"fine\" \u{e9}"}
    });
    let started = tools::execute_tool("Workflow", &input).expect("starts");
    let id = started
        .split_whitespace()
        .find(|word| word.starts_with("wf-"))
        .expect("id")
        .to_string();
    let run = wait_for_end(&id);
    assert_eq!(run.status, "failed", "{run:?}");
    assert!(run.output.contains("no connection"), "{}", run.output);
    assert_eq!(calls.load(Ordering::SeqCst), 4, "{run:#?}");

    broken.store(false, Ordering::SeqCst);
    workflow::resume(&id, None).expect("resumes");
    let run = wait_for_end(&id);
    assert_eq!(run.status, "done", "{}", run.output);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        5,
        "only the failed agent ran again"
    );
    assert!(
        run.output
            .contains("RESULT ['found by find 0', 'found by find 1', 'found by find 2'] yes it's \"fine\" \u{e9}"),
        "{}",
        run.output
    );
    let statuses: Vec<_> = run.agents.iter().map(|a| a.status.as_str()).collect();
    assert_eq!(statuses, ["kept", "kept", "kept", "done"]);
    assert_eq!(run.agents[3].phase, "Check");
    assert_eq!(run.log, ["checked yes"]);

    let path = workflow::save_as(&id, "demo").expect("saved");
    assert!(path.ends_with("workflows/demo.py"));
    assert_eq!(workflow::saved(), ["demo"]);
    assert!(workflow::save_as(&id, "demo").is_err(), "not overwritten");

    std::env::set_current_dir(std::env::temp_dir()).expect("cwd");
    let _ = std::fs::remove_dir_all(base);
}
