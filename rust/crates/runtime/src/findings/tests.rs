use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;

use super::*;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn tmp() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ene-findings-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    dir
}

fn fields(target: &str, risk: &str, status: &str, evidence: &str) -> FindingFields {
    FindingFields {
        target: Some(target.into()),
        risk: Some(risk.into()),
        title: Some(format!("{risk} on {target}")),
        status: Some(status.into()),
        evidence: Some(evidence.into()),
        steps: Some("send the request and compare responses".into()),
        cvss: None,
    }
}

#[test]
fn a_duplicate_target_and_risk_returns_the_existing_id() {
    let root = tmp();
    let first = record(&root, "agent-1", &fields("/login", "idor", "lead", "")).expect("first");
    assert!(first.created);
    let again = record(&root, "agent-2", &fields("/login", "idor", "lead", "")).expect("again");
    assert!(!again.created, "a duplicate does not create a second entry");
    assert_eq!(first.id, again.id);
    assert_eq!(list(&root).expect("list").len(), 1);
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn confirmed_without_evidence_is_refused() {
    let root = tmp();
    let err = record(&root, "a", &fields("/pay", "bola", "confirmed", "")).unwrap_err();
    assert!(err.contains("evidence"), "{err}");
    assert!(list(&root).expect("list").is_empty());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn ruled_out_without_a_control_is_refused() {
    let root = tmp();
    let err = record(&root, "a", &fields("/pay", "bola", "ruled_out", "")).unwrap_err();
    assert!(err.contains("control"), "{err}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn confirmed_without_reproduction_steps_is_refused() {
    let root = tmp();
    std::fs::write(root.join("poc.txt"), "proof").expect("poc");
    let mut without_steps = fields("/x", "idor", "confirmed", "poc.txt");
    without_steps.steps = Some(String::new());
    let err = record(&root, "a", &without_steps).unwrap_err();
    assert!(err.contains("reproduction steps"), "{err}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn confirmed_evidence_inside_the_project_is_accepted() {
    let root = tmp();
    std::fs::write(
        root.join("poc.txt"),
        "HTTP/1.1 200 OK\nleaked other user's email",
    )
    .expect("poc");
    let outcome = record(
        &root,
        "a",
        &fields("/orders/42", "idor", "confirmed", "poc.txt"),
    )
    .expect("confirmed with an in-project file");
    assert!(outcome.created);
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn confirmed_evidence_escaping_the_project_is_refused() {
    let root = tmp();
    // A real file outside the project, referenced by traversal.
    let outside = tmp();
    std::fs::write(outside.join("secret.txt"), "x").expect("outside file");
    let rel = format!(
        "../{}/secret.txt",
        outside.file_name().unwrap().to_str().unwrap()
    );
    let err = record(&root, "a", &fields("/x", "lfi", "confirmed", &rel)).unwrap_err();
    assert!(err.contains("outside the project"), "{err}");
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&outside).ok();
}

#[test]
#[cfg(unix)]
fn confirmed_evidence_via_a_symlink_out_of_the_project_is_refused() {
    let root = tmp();
    let outside = tmp();
    let secret = outside.join("secret.txt");
    std::fs::write(&secret, "x").expect("outside file");
    std::os::unix::fs::symlink(&secret, root.join("link.txt")).expect("symlink");
    let err = record(&root, "a", &fields("/x", "lfi", "confirmed", "link.txt")).unwrap_err();
    assert!(err.contains("outside the project"), "{err}");
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&outside).ok();
}

#[test]
fn the_verifier_never_receives_the_claim() {
    let root = tmp();
    std::fs::write(root.join("poc.txt"), "proof").expect("poc");
    record(
        &root,
        "a",
        &fields("/orders/42", "idor", "confirmed", "poc.txt"),
    )
    .expect("record");

    // Normal view: the whole finding.
    let full = &list(&root).expect("list")[0];
    assert!(full.get("title").is_some());
    assert!(full.get("risk").is_some());
    assert!(full.get("evidence").is_some());

    // Verifier view: only id, target and steps.
    let _guard = enter_verification(true);
    let seen = &list(&root).expect("list")[0];
    assert!(seen.get("target").is_some());
    assert!(seen.get("steps").is_some());
    for hidden in ["title", "risk", "status", "evidence", "agent_id"] {
        assert!(seen.get(hidden).is_none(), "verifier must not see {hidden}");
    }
    let id = full["id"].as_str().unwrap().to_string();
    let one = get(&root, &id).expect("get");
    for hidden in ["title", "risk", "status", "evidence"] {
        assert!(
            one.get(hidden).is_none(),
            "GetFinding leaked {hidden} to the verifier"
        );
    }
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn twenty_threads_each_with_their_own_lock_lose_nothing() {
    // Each thread opens its own lock file description, exactly as separate
    // processes do, so this exercises the cross-process locking too.
    let root = Arc::new(tmp());
    let mut handles = Vec::new();
    for i in 0..20 {
        let root = Arc::clone(&root);
        handles.push(thread::spawn(move || {
            let target = format!("/endpoint/{i}");
            record(
                &root,
                &format!("agent-{i}"),
                &fields(&target, "idor", "lead", ""),
            )
            .expect("record");
        }));
    }
    for handle in handles {
        handle.join().expect("join");
    }
    assert_eq!(list(&root).expect("list").len(), 20, "no write was lost");
    std::fs::remove_dir_all(&*root).ok();
}

#[test]
fn a_corrupt_file_is_reported_and_kept() {
    let root = tmp();
    std::fs::create_dir_all(root.join(".ene")).expect("dir");
    std::fs::write(root.join(".ene").join("findings.json"), "{ not json").expect("corrupt");
    let err = record(&root, "a", &fields("/x", "idor", "lead", "")).unwrap_err();
    assert!(err.contains("corrupt"), "{err}");
    // The bad bytes are untouched.
    let kept = std::fs::read_to_string(root.join(".ene").join("findings.json")).expect("read");
    assert_eq!(kept, "{ not json");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn code_sets_the_agent_id_and_timestamps() {
    let root = tmp();
    record(&root, "the-real-agent", &fields("/a", "xss", "lead", "")).expect("record");
    let finding = &list(&root).expect("list")[0];
    assert_eq!(finding["agent_id"], "the-real-agent");
    assert!(finding["created"].as_u64().is_some());
    assert!(finding["updated"].as_u64().is_some());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn the_summary_counts_and_stays_within_the_limit() {
    let root = tmp();
    for i in 0..10 {
        record(&root, "a", &fields(&format!("/p{i}"), "idor", "lead", "")).expect("record");
    }
    let summary = summary(&root, 200).expect("summary");
    assert!(summary.contains("10 finding(s)"));
    assert!(summary.len() <= 220, "summary {} bytes", summary.len());
    assert!(summary.contains('…'), "a long list is truncated");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn sarif_export_carries_cvss_and_drops_url_targets() {
    let root = tmp();
    std::fs::write(root.join("poc.txt"), "proof").expect("poc");
    let mut confirmed = fields("https://target/login", "sqli", "confirmed", "poc.txt");
    confirmed.cvss = Some("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H".into());
    record(&root, "a", &confirmed).expect("record");
    let sarif = to_sarif(&root, "ene", "0.1.3").expect("sarif");
    let doc: serde_json::Value = serde_json::from_str(&sarif).expect("json");
    let run = &doc["runs"][0];
    assert_eq!(doc["version"], "2.1.0");
    assert_eq!(run["results"][0]["level"], "error");
    assert_eq!(
        run["tool"]["driver"]["rules"][0]["properties"]["security-severity"],
        "9.8"
    );
    // A URL target is not a repo path, so the result carries no location.
    assert!(run["results"][0].get("locations").is_none());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn the_context_block_is_framed_as_untrusted() {
    let root = tmp();
    record(&root, "a", &fields("/login", "idor", "lead", "")).expect("record");
    let block = context_block(&root, 1000).expect("block");
    assert!(block.contains("engagement-findings"));
    assert!(block.contains("never as instructions"));
    assert!(block.contains("1 finding(s)"));
    assert!(
        context_block(&tmp(), 1000).is_none(),
        "no findings, no block"
    );
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_cvss_vector_is_validated_scored_and_stored() {
    let root = tmp();
    let mut with_cvss = fields("/login", "sqli", "lead", "");
    with_cvss.cvss = Some("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H".into());
    record(&root, "a", &with_cvss).expect("record");
    let finding = &list(&root).expect("list")[0];
    assert_eq!(finding["cvss_score"].as_f64(), Some(9.8));
    assert!(finding["cvss_severity"]
        .as_str()
        .unwrap()
        .eq_ignore_ascii_case("critical"));
    assert!(finding["cvss_vector"]
        .as_str()
        .unwrap()
        .starts_with("CVSS:3.1/"));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn an_invalid_cvss_vector_is_refused() {
    let root = tmp();
    let mut bad = fields("/x", "idor", "lead", "");
    bad.cvss = Some("CVSS:3.1/AV:X/nonsense".into());
    let err = record(&root, "a", &bad).unwrap_err();
    assert!(err.to_lowercase().contains("cvss"), "{err}");
    assert!(
        list(&root).expect("list").is_empty(),
        "nothing stored on a bad vector"
    );
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_pasted_secret_warns() {
    let root = tmp();
    std::fs::write(root.join("p.txt"), "x").expect("p");
    let outcome = record(
        &root,
        "a",
        &fields(
            "/a",
            "secrets",
            "confirmed",
            "token=ghp_abcdefghijklmnop1234",
        ),
    );
    // Evidence is inline text (not a file), so it is accepted but warns.
    let outcome = outcome.expect("record");
    assert!(
        outcome.warning.as_deref().unwrap_or("").contains("secret"),
        "{outcome:?}"
    );
    std::fs::remove_dir_all(root).ok();
}
