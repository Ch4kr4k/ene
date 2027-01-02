//! `/inspect`: what a session did, from its event log
//! ([`runtime::event_log`]). Only reads: looking at an old session calls no
//! model, runs no tool and changes no file.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// Most events the timeline shows.
const MAX_SHOWN: usize = 200;

fn text<'a>(event: &'a Value, key: &str) -> &'a str {
    event[key].as_str().unwrap_or("?")
}

fn of<'a>(events: &'a [Value], kind: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
    events.iter().filter(move |event| event["kind"] == kind)
}

fn seconds(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds < 60 {
        format!("{}.{} s", seconds, ms % 1000 / 100)
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

/// The totals of `events`. What was not recorded is called that, not 0.
#[must_use]
pub fn report(session: &str, events: &[Value]) -> String {
    if events.is_empty() {
        return format!("No events recorded for {session} (recorded from the first message on, unless eventLog is off).");
    }
    let mut lines = vec![format!("Session {session}")];
    let mut line = |label: &str, value: String| lines.push(format!("  {label:<14} {value}"));

    let ended = of(events, "run_end")
        .filter(|event| event["continues"] != true)
        .collect::<Vec<_>>();
    let mut running = None;
    let mut worked = 0;
    for event in events {
        let at = event["at"].as_u64();
        match event["kind"].as_str() {
            Some("run") => running = at,
            Some("run_end") => {
                if let (Some(start), Some(end)) = (running.take(), at) {
                    worked += end.saturating_sub(start);
                }
            }
            _ => {}
        }
    }
    let interrupted = ended
        .iter()
        .filter(|event| event["interrupted"] == true)
        .count();
    line(
        "Turns",
        format!(
            "{} in {}{}",
            ended.len(),
            seconds(worked),
            if interrupted > 0 {
                format!(", {interrupted} interrupted")
            } else {
                String::new()
            }
        ),
    );
    if let Some(run) = of(events, "run").last() {
        line(
            "Model",
            format!("{} ({})", text(run, "model"), text(run, "route")),
        );
    }

    let requests = of(events, "request").count();
    let counted = of(events, "usage").count();
    let unknown = requests.saturating_sub(counted);
    line(
        "Requests",
        format!(
            "{requests}{}",
            if unknown > 0 {
                format!(", {unknown} without token counts (failed, cut off, or not reported)")
            } else {
                String::new()
            }
        ),
    );
    let mut models: BTreeMap<&str, ([u64; 4], usize)> = BTreeMap::new();
    for event in of(events, "usage") {
        let sum = models.entry(text(event, "model")).or_default();
        for (at, key) in ["input", "cache_read", "cache_write", "output"]
            .iter()
            .enumerate()
        {
            sum.0[at] += event[*key].as_u64().unwrap_or(0);
        }
        sum.1 += 1;
    }
    if models.is_empty() {
        line("Tokens", "not reported by the provider".to_string());
    }
    for (model, ([input, read, write, output], count)) in &models {
        let clamp = |count: &u64| u32::try_from(*count).unwrap_or(u32::MAX);
        let billing = crate::cost::Price::of(model).describe(runtime::TokenUsage {
            input_tokens: clamp(input),
            output_tokens: clamp(output),
            cache_creation_input_tokens: clamp(write),
            cache_read_input_tokens: clamp(read),
        });
        line(
            "Tokens",
            format!("{model}: {input} new, {read} cached, {write} written to the cache, {output} out in {count} requests; {billing}"),
        );
    }

    let mut tools: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for event in of(events, "tool") {
        let count = tools.entry(text(event, "name")).or_default();
        count.0 += 1;
        count.1 += usize::from(event["ok"] == false);
    }
    let total: usize = tools.values().map(|count| count.0).sum();
    let listed = tools
        .iter()
        .map(|(name, (count, failed))| match failed {
            0 => format!("{name} {count}"),
            failed => format!("{name} {count} ({failed} failed)"),
        })
        .collect::<Vec<_>>();
    line(
        "Tool calls",
        if total == 0 {
            "0".to_string()
        } else {
            format!("{total}: {}", listed.join(", "))
        },
    );
    let changed = of(events, "tool")
        .filter(|event| event["ok"] == true)
        .filter_map(|event| event["path"].as_str())
        .collect::<BTreeSet<_>>();
    if !changed.is_empty() {
        line(
            "Files edited",
            changed.into_iter().collect::<Vec<_>>().join(", "),
        );
    }
    let checks = of(events, "check").collect::<Vec<_>>();
    if !checks.is_empty() {
        let failed = checks
            .iter()
            .filter(|check| check["status"] != "passed")
            .map(|check| format!("{} ({})", text(check, "command"), text(check, "status")))
            .collect::<Vec<_>>();
        line(
            "Checks",
            if failed.is_empty() {
                format!("{}, all passed", checks.len())
            } else {
                format!(
                    "{}, {} did not pass: {}",
                    checks.len(),
                    failed.len(),
                    failed.join("; ")
                )
            },
        );
    }
    line("Retries", of(events, "retry").count().to_string());
    for event in of(events, "switch") {
        line(
            "Switched",
            format!(
                "{} → {}: {}",
                text(event, "from"),
                text(event, "to"),
                text(event, "reason")
            ),
        );
    }
    let compactions = of(events, "compaction").count();
    if compactions > 0 {
        line("Compactions", compactions.to_string());
    }
    for event in &ended {
        if let Some(error) = event["failed"].as_str() {
            line("Failed turn", error.to_string());
        }
        if let Some(tool) = event["stopped_looping"].as_str() {
            line("Stopped", format!("the model kept repeating {tool}"));
        }
    }
    lines.join("\n")
}

/// `events` one a line, with the time since the first.
#[must_use]
pub fn timeline(events: &[Value]) -> String {
    let start = events.first().and_then(|event| event["at"].as_u64());
    let skipped = events.len().saturating_sub(MAX_SHOWN);
    let mut lines = Vec::new();
    if skipped > 0 {
        lines.push(format!("… {skipped} earlier events"));
    }
    for event in &events[skipped..] {
        let since = event["at"]
            .as_u64()
            .unwrap_or(0)
            .saturating_sub(start.unwrap_or(0));
        let fields = event
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, value)| {
                !matches!(key.as_str(), "v" | "id" | "at" | "kind")
                    && !value.is_null()
                    && *value != false
            })
            .map(|(key, value)| match value.as_str() {
                Some(text) => format!("{key}={text}"),
                None => format!("{key}={value}"),
            })
            .collect::<Vec<_>>();
        lines.push(format!(
            "{:>12}  {:<10} {}",
            format!("+{}", seconds(since)),
            text(event, "kind"),
            fields.join("  ")
        ));
    }
    lines.join("\n")
}

/// Runs `/inspect [timeline|forget] [session]`; `current` is the session
/// asked from.
pub fn run(args: &str, current: &str) -> Result<String, String> {
    let words = args.split_whitespace().collect::<Vec<_>>();
    let (action, session) = match words.as_slice() {
        [] => ("report", current),
        [action @ ("timeline" | "forget")] => (*action, current),
        [action @ ("timeline" | "forget"), session] => (*action, *session),
        [session] => ("report", *session),
        _ => return Err("usage: /inspect [timeline|forget] [session id]".to_string()),
    };
    if action == "forget" {
        return Ok(if runtime::event_log::forget(session) {
            format!("Deleted the events of {session}.")
        } else {
            format!("No events recorded for {session}.")
        });
    }
    let events = runtime::event_log::read(session);
    Ok(if action == "timeline" && !events.is_empty() {
        timeline(&events)
    } else {
        report(session, &events)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn totals_match_the_trace_and_missing_is_not_zero() {
        let usage = |model: &str, input: u64, read: u64| json!({"v": 1, "at": 0, "kind": "usage", "model": model, "input": input, "output": 5, "cache_write": 0, "cache_read": read});
        let events = [
            json!({"kind": "run", "at": 1000, "model": "a/m", "route": "your choice"}),
            json!({"kind": "request", "model": "a/m"}),
            usage("a/m", 100, 20),
            json!({"kind": "tool", "name": "edit_file", "ok": true, "path": "x.rs"}),
            json!({"kind": "tool", "name": "bash", "ok": false}),
            json!({"kind": "check", "command": "cargo test", "status": "failed"}),
            json!({"kind": "request", "model": "a/m"}),
            json!({"kind": "switch", "from": "a/m", "to": "b/m", "reason": "429"}),
            json!({"kind": "request", "model": "b/m"}),
            usage("b/m", 7, 0),
            json!({"kind": "run_end", "at": 3500, "continues": true}),
            json!({"kind": "run", "at": 4000, "model": "a/m", "route": "your choice"}),
            json!({"kind": "request", "model": "b/m"}),
            usage("b/m", 3, 0),
            json!({"kind": "run_end", "at": 5000, "continues": false}),
        ];
        let report = super::report("s", &events);
        for expected in [
            "1 in 3.5 s",
            "4, 1 without token counts",
            "a/m: 100 new, 20 cached, 0 written to the cache, 5 out in 1 requests; ",
            "b/m: 10 new, 0 cached, 0 written to the cache, 10 out in 2 requests",
            "2: bash 1 (1 failed), edit_file 1",
            "x.rs",
            "1, 1 did not pass: cargo test (failed)",
            "a/m → b/m: 429",
        ] {
            assert!(report.contains(expected), "{expected}\n{report}");
        }
        let none = super::report("s", &events[..2]);
        assert!(none.contains("not reported by the provider"), "{none}");
        assert!(super::report("s", &[]).contains("No events recorded"));
        assert_eq!(super::timeline(&events).lines().count(), events.len());
    }
}
