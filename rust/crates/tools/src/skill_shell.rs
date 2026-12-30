//! A skill's inline shell commands: `` !`git status` `` in a SKILL.md is
//! replaced by the command's output when the Skill tool loads the skill, so
//! the instructions start from live facts (Claude Code's skill syntax).
//!
//! A command runs only when all of these allow it:
//! - `disableSkillShellExecution` is not set (a user-level `true` wins);
//! - the skill's `allowed-tools` frontmatter grants it: `Bash`, or a
//!   `Bash(<command>)` / `Bash(<prefix>:*)` entry that matches;
//! - the skill is the user's own, or a project's that the user trusted
//!   ([`crate::skill_trust`]);
//! - no `PreSkillShellCommand` hook denies it.
//!
//! Otherwise the snippet is replaced by a note saying why it did not run.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// How long one command may run.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// Output kept from one command.
const OUTPUT_LIMIT: usize = 10_000;

/// Asks the `PreSkillShellCommand` hooks: `Some(reason)` denies.
pub(crate) type HookCheck<'a> = &'a dyn Fn(&str) -> Option<String>;

/// What decides whether a command may run; the real one reads settings and
/// hooks, tests pass their own.
pub(crate) struct ShellGate<'a> {
    pub disabled: bool,
    pub allowed_tools: Vec<String>,
    /// The skill came with a project and the user has not approved it.
    pub untrusted: bool,
    pub hook: Option<HookCheck<'a>>,
}

impl ShellGate<'_> {
    fn check(&self, command: &str) -> Result<(), String> {
        if self.disabled {
            return Err("disableSkillShellExecution is set".to_string());
        }
        if !self
            .allowed_tools
            .iter()
            .any(|rule| bash_rule_allows(rule, command))
        {
            return Err("the skill's allowed-tools does not grant it".to_string());
        }
        if self.untrusted {
            return Err(
                "this skill came with the project and is not trusted; the user can review and approve it with `ene trust` in a terminal"
                    .to_string(),
            );
        }
        if let Some(reason) = self.hook.and_then(|hook| hook(command)) {
            return Err(format!("a PreSkillShellCommand hook denied it: {reason}"));
        }
        Ok(())
    }
}

/// The inline commands of `body`, in order.
pub(crate) fn inline_commands(body: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("!`") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('`') else { break };
        let command = after[..end].trim();
        if !command.is_empty() && !command.contains('\n') {
            commands.push(command.to_string());
        }
        rest = &after[end + 1..];
    }
    commands
}

/// The inline commands of a whole skill file that its own `allowed-tools`
/// grants.
pub(crate) fn granted_commands(contents: &str) -> Vec<String> {
    let rules = allowed_tools(contents);
    let mut commands = inline_commands(contents);
    commands.retain(|command| rules.iter().any(|rule| bash_rule_allows(rule, command)));
    commands
}

/// `body` with every inline command replaced by its output (or a note).
pub(crate) fn expand(body: &str, gate: &ShellGate<'_>, run: impl Fn(&str) -> String) -> String {
    if !body.contains("!`") {
        return body.to_string();
    }
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find("!`") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('`') else { break };
        let command = after[..end].trim();
        out.push_str(&rest[..start]);
        if command.is_empty() || command.contains('\n') {
            out.push_str(&rest[start..start + 2 + end + 1]);
        } else {
            match gate.check(command).map(|()| run(command)) {
                Ok(output) => out.push_str(&output),
                Err(reason) => {
                    out.push_str(&format!("[shell command `{command}` not run: {reason}]"))
                }
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Whether one `allowed-tools` entry lets `command` run.
pub(crate) fn bash_rule_allows(rule: &str, command: &str) -> bool {
    let rule = rule.trim();
    if rule == "Bash" || rule == "Bash(*)" {
        return true;
    }
    let Some(pattern) = rule
        .strip_prefix("Bash(")
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return false;
    };
    // Chained commands need a rule for the whole line.
    let chained = ["&&", "||", ";", "|", "`", "$(", ">", "<", "\n"]
        .iter()
        .any(|token| command.contains(token));
    if let Some(prefix) = pattern
        .strip_suffix(":*")
        .or_else(|| pattern.strip_suffix(" *"))
    {
        !chained
            && (command == prefix
                || command
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with(' ')))
    } else {
        command == pattern
    }
}

/// The `allowed-tools` frontmatter of a skill: a comma list or a YAML list.
pub(crate) fn allowed_tools(contents: &str) -> Vec<String> {
    let mut lines = contents.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Vec::new();
    }
    let mut tools = Vec::new();
    let mut in_list = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if in_list {
            if let Some(item) = trimmed.strip_prefix("- ") {
                tools.push(unquote(item));
                continue;
            }
            in_list = false;
        }
        if let Some(value) = trimmed
            .strip_prefix("allowed-tools:")
            .or_else(|| trimmed.strip_prefix("allowed_tools:"))
        {
            let value = value.trim();
            if value.is_empty() {
                in_list = true;
            } else {
                let value = value.trim_start_matches('[').trim_end_matches(']');
                tools.extend(split_tools(value));
            }
        }
    }
    tools
}

/// Splits `Bash(git diff:*), Read` on the commas outside parentheses.
fn split_tools(value: &str) -> Vec<String> {
    let mut tools = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for ch in value.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                tools.push(unquote(&current));
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(ch);
    }
    tools.push(unquote(&current));
    tools.retain(|tool| !tool.is_empty());
    tools
}

fn unquote(value: &str) -> String {
    value
        .trim()
        .trim_matches(|ch| matches!(ch, '"' | '\''))
        .trim()
        .to_string()
}

/// Runs `command` with `sh -c` in the current directory, with a timeout.
pub(crate) fn run_shell(command: &str) -> String {
    let mut process = Command::new("sh");
    process
        .arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let run = runtime::own_process_group(&mut process)
        .spawn()
        .and_then(|child| runtime::run_child(child, Some(COMMAND_TIMEOUT)));
    let run = match run {
        Ok(run) => run,
        Err(error) => return format!("[shell command `{command}` failed to start: {error}]"),
    };
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    let mut output = stdout.trim_end().to_string();
    match run.end {
        runtime::ChildEnd::Stopped => {
            output.push_str(&format!(
                "\n[shell command `{command}` stopped by the user]"
            ));
        }
        runtime::ChildEnd::TimedOut => output.push_str(&format!(
            "\n[shell command `{command}` timed out after {}s]",
            COMMAND_TIMEOUT.as_secs()
        )),
        runtime::ChildEnd::Exited(status) if !status.success() => {
            if !stderr.trim().is_empty() {
                output.push('\n');
                output.push_str(stderr.trim_end());
            }
            output.push_str(&format!("\n[exit status {}]", status.code().unwrap_or(-1)));
        }
        runtime::ChildEnd::Exited(_) => {}
    }
    if output.len() > OUTPUT_LIMIT {
        let mut cut = OUTPUT_LIMIT;
        while !output.is_char_boundary(cut) {
            cut -= 1;
        }
        output.truncate(cut);
        output.push_str("\n[output truncated]");
    }
    output
}

/// Expands `contents` (a whole SKILL.md, read from `path`) for skill `skill`
/// with the session's settings and hooks.
pub(crate) fn expand_skill(skill: &str, path: &Path, contents: &str) -> String {
    if inline_commands(contents).is_empty() {
        return contents.to_string();
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let config = runtime::ConfigLoader::default_for(&cwd).load().ok();
    let disabled = config
        .as_ref()
        .is_some_and(|config| config.feature_config().skill_shell_disabled());
    let hooks = config
        .as_ref()
        .map(|config| runtime::HookRunner::from_feature_config(config.feature_config()));
    let hook_check = |command: &str| {
        let hooks = hooks.as_ref()?;
        let result = hooks.run_pre_skill_shell_command(skill, command);
        result.is_denied().then(|| result.messages().join("; "))
    };
    let gate = ShellGate {
        disabled,
        allowed_tools: allowed_tools(contents),
        untrusted: !crate::skill_trust::may_run_commands(path, contents),
        hook: Some(&hook_check),
    };
    expand(contents, &gate, run_shell)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(tools: &[&str]) -> ShellGate<'static> {
        ShellGate {
            disabled: false,
            allowed_tools: tools.iter().map(ToString::to_string).collect(),
            untrusted: false,
            hook: None,
        }
    }

    #[test]
    fn finds_inline_commands() {
        assert_eq!(
            inline_commands("Status: !`git status` and !`git diff --stat`, not `ls`."),
            vec!["git status".to_string(), "git diff --stat".to_string()]
        );
    }

    #[test]
    fn rules_match_exact_and_prefix_commands() {
        assert!(bash_rule_allows("Bash", "anything"));
        assert!(bash_rule_allows("Bash(git status)", "git status"));
        assert!(!bash_rule_allows("Bash(git status)", "git status -s"));
        assert!(bash_rule_allows("Bash(git diff:*)", "git diff --stat"));
        assert!(bash_rule_allows("Bash(git diff:*)", "git diff"));
        assert!(!bash_rule_allows("Bash(git diff:*)", "git diffx"));
        assert!(!bash_rule_allows("Bash(git diff:*)", "git diff; rm -rf ~"));
        assert!(!bash_rule_allows("Read", "git status"));
    }

    #[test]
    fn reads_allowed_tools_in_both_forms() {
        let inline =
            "---\nname: x\nallowed-tools: Bash(git add:*), Bash(git status), Read\n---\nbody";
        assert_eq!(
            allowed_tools(inline),
            vec!["Bash(git add:*)", "Bash(git status)", "Read"]
        );
        let list = "---\nallowed-tools:\n  - Bash(git log:*)\n  - Read\nname: y\n---\n";
        assert_eq!(allowed_tools(list), vec!["Bash(git log:*)", "Read"]);
    }

    #[test]
    fn expands_only_granted_commands() {
        let body = "a !`echo hi` b !`whoami` c";
        let expanded = expand(body, &gate(&["Bash(echo:*)"]), |command| {
            format!("<{command}>")
        });
        assert_eq!(
            expanded,
            "a <echo hi> b [shell command `whoami` not run: the skill's allowed-tools does not grant it] c"
        );
    }

    #[test]
    fn disabled_setting_and_hook_stop_commands() {
        let mut disabled = gate(&["Bash"]);
        disabled.disabled = true;
        assert!(
            expand("!`ls`", &disabled, |_| String::new()).contains("disableSkillShellExecution")
        );

        let deny = |_: &str| Some("not here".to_string());
        let hooked = ShellGate {
            disabled: false,
            allowed_tools: vec!["Bash".to_string()],
            untrusted: false,
            hook: Some(&deny),
        };
        assert!(expand("!`ls`", &hooked, |_| String::new()).contains("hook denied it: not here"));
    }

    #[cfg(not(windows))]
    #[test]
    fn runs_shell_commands_and_reports_failures() {
        assert_eq!(run_shell("printf hello"), "hello");
        // More than a pipe holds.
        let long = run_shell("head -c 200000 /dev/zero | tr '\\0' x");
        assert!(long.starts_with("xxx") && !long.contains("timed out"));
        assert!(run_shell("echo oops >&2; exit 3").contains("[exit status 3]"));
    }
}
