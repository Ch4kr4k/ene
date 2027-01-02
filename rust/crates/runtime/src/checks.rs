//! Evidence of the tests, builds and lints a session ran: what each ended
//! with, and whether code was edited after it ([`CheckLog`]). A check passes
//! only when that can be told from its exit status and output: `cargo test |
//! tail` exits 0 whatever the tests did.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

/// Runs kept; older ones are dropped.
const MAX_RUNS: usize = 50;
/// Failures named per run.
const MAX_FAILURES: usize = 50;
/// How much of a run's output is kept (its end).
const MAX_TAIL_CHARS: usize = 400;
/// CI commands offered as checks.
const MAX_RECIPES: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Test,
    Build,
    Lint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Passed,
    Failed,
    /// It ran but tested nothing.
    Skipped,
    /// It was not allowed to run.
    Blocked,
    TimedOut,
    /// Its own result was lost (piped into something else, interrupted).
    Unclear,
}

/// One run of a check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckRun {
    pub command: String,
    pub kind: CheckKind,
    pub dir: String,
    pub status: CheckStatus,
    pub exit_code: Option<i32>,
    pub seconds: u64,
    /// Tests and errors that failed, by name.
    pub failures: Vec<String>,
    /// Those of them that failed before the first edit too; `None` when this
    /// command was not run then.
    pub failed_before: Option<Vec<String>>,
    /// The end of the output. The whole of it is in the conversation.
    pub output_tail: String,
    /// Code edits made before it ran.
    pub after_edits: u32,
    /// Code was edited since, so it says nothing about the code as it is.
    pub stale: bool,
}

/// The checks of a session.
#[derive(Debug, Default)]
pub struct CheckLog {
    runs: Vec<CheckRun>,
    edits: u32,
    /// What failed before the first edit, by command.
    before: BTreeMap<String, BTreeSet<String>>,
}

impl CheckLog {
    /// Code was edited: earlier results no longer hold.
    pub fn edited(&mut self) {
        self.edits += 1;
        for run in &mut self.runs {
            run.stale = true;
        }
    }

    /// Records the shell command `command` that ended with `output` as the
    /// model is sent it. Returns a note for the model when some failures are
    /// its own and others are not.
    pub fn record(&mut self, command: &str, output: &str, took: Duration) -> Option<String> {
        let (kind, own_status) = check_in(command)?;
        if output.contains("[running in the background as ") {
            return None;
        }
        let (status, exit_code) = status_of(output, kind, own_status);
        let failures = failures_in(output);
        if self.edits == 0 {
            self.before
                .insert(command.to_string(), failures.iter().cloned().collect());
        }
        let failed_before = self.before.get(command).map(|before| {
            failures
                .iter()
                .filter(|name| before.contains(*name))
                .cloned()
                .collect::<Vec<_>>()
        });
        let note = failed_before
            .as_ref()
            .filter(|old| self.edits > 0 && !old.is_empty())
            .map(|old| {
                let new = failures
                    .iter()
                    .filter(|name| !old.contains(name))
                    .cloned()
                    .collect::<Vec<_>>();
                let listed = |names: &[String]| names[..names.len().min(5)].join(", ");
                if new.is_empty() {
                    format!(
                        "[ene: these failures were there before your edits: {}]",
                        listed(old)
                    )
                } else {
                    format!(
                        "[ene: new since your edits: {}. Failing before them too: {}]",
                        listed(&new),
                        listed(old)
                    )
                }
            });
        crate::event_log::record(
            "check",
            serde_json::json!({
                "command": command,
                "status": status,
                "seconds": took.as_secs(),
            }),
        );
        let skip = output.chars().count().saturating_sub(MAX_TAIL_CHARS);
        self.runs.push(CheckRun {
            command: command.to_string(),
            kind,
            dir: std::env::current_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
            status,
            exit_code,
            seconds: took.as_secs(),
            failures,
            failed_before,
            output_tail: output.chars().skip(skip).collect(),
            after_edits: self.edits,
            stale: false,
        });
        if self.runs.len() > MAX_RUNS {
            self.runs.remove(0);
        }
        note
    }

    /// The last run of each command, oldest first.
    #[must_use]
    pub fn latest(&self) -> Vec<&CheckRun> {
        let mut seen = BTreeSet::new();
        let mut runs = self
            .runs
            .iter()
            .rev()
            .filter(|run| seen.insert(run.command.as_str()))
            .collect::<Vec<_>>();
        runs.reverse();
        runs
    }

    /// The checks of the code as it is now that did not pass.
    #[must_use]
    pub fn failing(&self) -> Vec<&CheckRun> {
        self.latest()
            .into_iter()
            .filter(|run| {
                !run.stale
                    && !matches!(run.status, CheckStatus::Passed)
                    // All of it failed before the first edit too.
                    && !(run.status == CheckStatus::Failed
                        && !run.failures.is_empty()
                        && run.failed_before.as_ref().map(Vec::len) == Some(run.failures.len()))
            })
            .collect()
    }

    /// What can be said of the code as it is: `not_needed` (nothing edited),
    /// `passed`, `failed` or `unverified`.
    #[must_use]
    pub fn verdict(&self) -> &'static str {
        if self.edits == 0 {
            return "not_needed";
        }
        let failing = self.failing();
        if failing
            .iter()
            .any(|run| matches!(run.status, CheckStatus::Failed | CheckStatus::TimedOut))
        {
            "failed"
        } else if failing.is_empty()
            && self
                .latest()
                .iter()
                .any(|run| !run.stale && run.status == CheckStatus::Passed)
        {
            "passed"
        } else {
            "unverified"
        }
    }
}

/// The kind of check `command` is and how it ended, by its `output`; `None`
/// when it is none or runs on in the background.
pub(crate) fn outcome_of(command: &str, output: &str) -> Option<(CheckKind, CheckStatus)> {
    let (kind, own_status) = check_in(command)?;
    (!output.contains("[running in the background as "))
        .then(|| (kind, status_of(output, kind, own_status).0))
}

/// The kind of check `command` runs, if it is one, and whether its exit
/// status is the check's own.
fn check_in(command: &str) -> Option<(CheckKind, bool)> {
    let mut found = None;
    let mut last = false;
    let mut joined_by = "";
    let mut rest = command;
    loop {
        // The shell's separators; quoting is not followed, as a command with
        // one inside quotes is rarely a check.
        let next = ["&&", "||", ";", "|", "\n"]
            .iter()
            .filter_map(|separator| rest.find(separator).map(|at| (at, *separator)))
            .min_by_key(|(at, separator)| (*at, usize::MAX - separator.len()));
        let (part, separator) = next.map_or((rest, ""), |(at, separator)| (&rest[..at], separator));
        if let Some(kind) = kind_of(part) {
            // The exit status of `a && b` is a failure of either.
            last = true;
            found = Some(match found {
                Some(CheckKind::Test) => CheckKind::Test,
                _ => kind,
            });
        } else if !part.trim().is_empty() && joined_by != "&&" {
            last = false;
        }
        joined_by = separator;
        match next {
            Some((at, separator)) => rest = &rest[at + separator.len()..],
            None => break,
        }
    }
    let piped = command.contains('|') && command.contains("pipefail") && !command.contains("||");
    found.map(|kind| (kind, last || piped))
}

fn kind_of(part: &str) -> Option<CheckKind> {
    use CheckKind::{Build, Lint, Test};
    let mut words = part.split_whitespace().skip_while(|word| {
        // `FOO=1 timeout 60 time cargo test`
        (word.contains('=') && !word.starts_with('-'))
            || word.chars().all(|c| c.is_ascii_digit() || c == 's')
            || matches!(
                *word,
                "timeout" | "time" | "env" | "nice" | "(" | "uv" | "poetry" | "npx"
            )
            || (*word == "run")
    });
    let program = words.next()?.trim_start_matches('(');
    let program = program.rsplit('/').next().unwrap_or(program);
    let args = words
        .filter(|word| !word.starts_with('+') && *word != "run")
        .collect::<Vec<_>>();
    let verb = args
        .iter()
        .find(|word| !word.starts_with('-'))
        .copied()
        .unwrap_or_default();
    let named = |verb: &str| match verb.split(':').next().unwrap_or(verb) {
        "test" | "tests" => Some(Test),
        "build" | "compile" => Some(Build),
        "lint" | "typecheck" | "type-check" | "check" => Some(Lint),
        _ => None,
    };
    match program {
        "cargo" => match verb {
            "test" | "nextest" => Some(Test),
            "check" | "build" => Some(Build),
            "clippy" => Some(Lint),
            "fmt" if args.contains(&"--check") => Some(Lint),
            _ => None,
        },
        "pytest" | "ctest" | "tox" | "jest" | "vitest" | "phpunit" | "rspec" => Some(Test),
        "python" | "python3" => match args.iter().skip_while(|word| **word != "-m").nth(1) {
            Some(&("pytest" | "unittest")) => Some(Test),
            Some(&("mypy" | "ruff" | "compileall" | "py_compile")) => Some(Lint),
            _ => None,
        },
        "ruff" if verb == "check" => Some(Lint),
        "mypy" | "pyright" | "tsc" | "eslint" | "flake8" | "shellcheck" | "golangci-lint" => {
            Some(Lint)
        }
        "go" => match verb {
            "test" => Some(Test),
            "build" => Some(Build),
            "vet" => Some(Lint),
            _ => None,
        },
        "npm" | "pnpm" | "yarn" | "bun" | "mvn" | "gradle" | "gradlew" | "dotnet" | "meson"
        | "just" => named(verb),
        "make" | "ninja" => Some(named(verb).unwrap_or(Build)),
        "cmake" if args.contains(&"--build") => Some(Build),
        "pio" | "platformio" => Some(if verb == "test" { Test } else { Build }),
        _ => None,
    }
}

fn status_of(output: &str, kind: CheckKind, own_status: bool) -> (CheckStatus, Option<i32>) {
    let ended = |mark: &str| output.contains(&format!("[{mark}]"));
    if ended("timeout") || ended("test.hung") {
        return (CheckStatus::TimedOut, None);
    }
    if ended("blocked") {
        return (CheckStatus::Blocked, None);
    }
    let exit_code = output
        .rsplit_once("exit code ")
        .and_then(|(_, code)| code.split(']').next())
        .and_then(|code| code.parse::<i32>().ok());
    let says_failed = !failures_in(output).is_empty()
        || [
            "test result: FAILED",
            "could not compile",
            "FAILED (",
            "FAIL\t",
        ]
        .iter()
        .any(|mark| output.contains(mark));
    let ran = tests_passed(output);
    let status = match exit_code {
        None => CheckStatus::Unclear,
        // pytest's own code for having collected nothing.
        Some(5) if output.contains("no tests ran") => CheckStatus::Skipped,
        Some(code) if own_status && code != 0 => CheckStatus::Failed,
        _ if says_failed => CheckStatus::Failed,
        _ if kind == CheckKind::Test && ran == Some(0) => CheckStatus::Skipped,
        _ if own_status || ran.is_some() => CheckStatus::Passed,
        _ => CheckStatus::Unclear,
    };
    (status, exit_code)
}

/// How many tests passed, when the output counts them.
fn tests_passed(output: &str) -> Option<u64> {
    let mut total = None;
    for line in output.lines() {
        let words = line
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '='))
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>();
        for pair in words.windows(2) {
            let count = match pair {
                [number, "passed"] => number.parse::<u64>().ok(),
                ["Ran", number] => number.parse::<u64>().ok(),
                _ => None,
            };
            if let Some(count) = count {
                total = Some(total.unwrap_or(0) + count);
            }
        }
        if line.contains("no tests ran") || line.contains("no test files") {
            total = Some(total.unwrap_or(0));
        }
    }
    total
}

/// The names of what failed: tests (Rust, pytest, unittest, Go) and
/// compiler errors.
fn failures_in(output: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        let name = if let Some(test) = line
            .strip_prefix("test ")
            .and_then(|rest| rest.strip_suffix(" ... FAILED"))
        {
            Some(test)
        } else if let Some(test) = line.strip_prefix("--- FAIL: ") {
            test.split_whitespace().next()
        } else if let Some(test) = line
            .strip_prefix("FAILED ")
            .filter(|rest| rest.contains("::"))
        {
            test.split(" - ").next()
        } else if let Some(test) = line
            .strip_prefix("FAIL: ")
            .or_else(|| line.strip_prefix("ERROR: "))
        {
            Some(test)
        } else if line.starts_with("error[") || line.contains(": error: ") {
            Some(line)
        } else {
            None
        };
        if let Some(name) = name {
            if names.len() < MAX_FAILURES && !names.iter().any(|known| known == name) {
                names.push(name.to_string());
            }
        }
    }
    names
}

/// The checks the project's own CI runs (GitHub workflows in `root`), as
/// commands. Only read: the model runs them, with the usual permissions.
#[must_use]
pub fn ci_recipes(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root.join(".github/workflows")) else {
        return Vec::new();
    };
    let mut files = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == "yml" || ext == "yaml")
        })
        .collect::<Vec<_>>();
    files.sort();
    let mut recipes: Vec<String> = Vec::new();
    for line in files
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .flat_map(|text| text.lines().map(str::to_string).collect::<Vec<_>>())
    {
        let line = line.trim().trim_start_matches("- ");
        let command = line.strip_prefix("run:").unwrap_or(line).trim();
        // A workflow expression means nothing outside of CI.
        if check_in(command).is_some()
            && !command.contains("${{")
            && recipes.len() < MAX_RECIPES
            && !recipes.iter().any(|known| known == command)
        {
            recipes.push(command.to_string());
        }
    }
    recipes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(command: &str, output: &str) -> Option<CheckStatus> {
        let mut log = CheckLog::default();
        log.record(command, output, Duration::ZERO);
        log.latest().first().map(|run| run.status)
    }

    #[test]
    fn a_check_passes_only_when_that_can_be_told() {
        use CheckStatus::{Blocked, Failed, Passed, Skipped, TimedOut, Unclear};
        let ok = "test result: ok. 3 passed; 0 failed\n[exit code 0]";
        let bad = "test a::b ... FAILED\ntest result: FAILED. 2 passed; 1 failed\n[exit code 0]";
        for (command, output, expected) in [
            ("cargo test -p api", ok, Passed),
            ("cd rust && RUST_LOG=x timeout 60 cargo test", ok, Passed),
            ("cargo test | tail -5", bad, Failed),
            ("cargo test | tail -5", ok, Passed),
            ("cargo test || true", bad, Failed),
            ("cargo clippy 2>&1 | tail -3", "x\n[exit code 0]", Unclear),
            (
                "set -o pipefail; cargo clippy | tail",
                "x\n[exit code 0]",
                Passed,
            ),
            ("cargo clippy && echo fine", "fine\n[exit code 0]", Passed),
            ("cargo check", "[exit code 101]", Failed),
            (
                "cargo test nothing",
                "0 passed; 0 failed\n[exit code 0]",
                Skipped,
            ),
            (
                "python3 -m unittest",
                "Ran 0 tests in 0.0s\n[exit code 0]",
                Skipped,
            ),
            ("pytest -q", "no tests ran in 0.1s\n[exit code 5]", Skipped),
            ("npm run test", "[timeout]", TimedOut),
            ("make", "[blocked]", Blocked),
            ("go vet ./...", "[interrupted]", Unclear),
        ] {
            assert_eq!(status(command, output), Some(expected), "{command}");
        }
        for command in [
            "ls",
            "git status",
            "cargo add serde",
            "echo cargo test",
            "python3 a.py",
        ] {
            assert_eq!(status(command, "[exit code 0]"), None, "{command}");
        }
        assert_eq!(
            status("cargo test", "[running in the background as bg1; x]"),
            None
        );
    }

    #[test]
    fn new_failures_are_told_from_old_ones_and_edits_make_results_stale() {
        let failed = |names: &[&str]| {
            let lines = names
                .iter()
                .map(|name| format!("test {name} ... FAILED\n"))
                .collect::<String>();
            format!("{lines}test result: FAILED. 1 passed\n[exit code 101]")
        };
        let mut log = CheckLog::default();
        assert_eq!(
            log.record("cargo test", &failed(&["old"]), Duration::ZERO),
            None
        );
        assert_eq!(log.verdict(), "not_needed");
        log.edited();
        assert!(log.latest()[0].stale);
        assert_eq!(log.verdict(), "unverified");
        let note = log
            .record("cargo test", &failed(&["old", "mine"]), Duration::ZERO)
            .expect("note");
        assert!(
            note.contains("new since your edits: mine. Failing before them too: old"),
            "{note}"
        );
        assert_eq!(log.verdict(), "failed");
        assert_eq!(log.failing().len(), 1);
        log.edited();
        log.record("cargo test", &failed(&["old"]), Duration::ZERO);
        // Only the old failure is left, which is no pass either.
        assert!(log.failing().is_empty());
        assert_eq!(log.verdict(), "unverified");
        log.record("cargo clippy", "[exit code 0]", Duration::ZERO);
        assert_eq!(log.verdict(), "passed");
        log.edited();
        assert_eq!(log.verdict(), "unverified");
    }

    #[test]
    fn ci_workflows_name_the_checks() {
        let dir = tempfile::tempdir().expect("dir");
        let workflows = dir.path().join(".github/workflows");
        std::fs::create_dir_all(&workflows).expect("dirs");
        std::fs::write(
            workflows.join("ci.yml"),
            "steps:\n  - name: cargo test\n    run: cargo test --workspace\n  - run: |\n      cargo clippy -- -D warnings\n      echo done\n  - run: cargo test ${{ matrix.x }}\n",
        )
        .expect("write");
        assert_eq!(
            ci_recipes(dir.path()),
            ["cargo test --workspace", "cargo clippy -- -D warnings"]
        );
        assert!(ci_recipes(&workflows).is_empty());
    }
}
