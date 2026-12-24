//! Reads, searches and commands made one after the other are shown as one
//! line, like Claude Code's: `Read 2 files, ran 1 shell command`. In
//! full-screen mode the line grows as calls finish, and a click or Ctrl+O
//! shows the calls and their results.

use std::collections::BTreeSet;
use std::io::{self, Write};

use runtime::turn_keys::screen;

use crate::render::MarginWriter;
use crate::tool_display::{
    bold_numbers, extract_tool_path, format_tool_call_start, format_tool_result, render_full,
    write_fold, STYLE_RESET, TOOL_BULLET_STYLE, TOOL_DIM_STYLE, TOOL_ERROR_STYLE,
};

/// What a grouped call does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Read,
    Search,
    Command,
}

/// The kind of a tool whose calls are grouped; `None` for one that gets a
/// block of its own (an edit, an agent).
pub(crate) fn kind_of(name: &str) -> Option<Kind> {
    match name {
        "read_file" | "Read" => Some(Kind::Read),
        "grep_search" | "Grep" | "glob_search" | "Glob" => Some(Kind::Search),
        "bash" | "Bash" => Some(Kind::Command),
        _ => None,
    }
}

/// The calls of the group being shown.
#[derive(Debug, Default)]
pub(crate) struct ToolGroup {
    files: BTreeSet<String>,
    searches: usize,
    commands: usize,
    failed: usize,
    /// Each call with its whole result.
    calls: Vec<String>,
    /// The line is on screen and is replaced by the next one.
    shown: bool,
}

impl ToolGroup {
    /// Adds a finished call and, in full-screen mode, redraws the line.
    pub(crate) fn add(&mut self, kind: Kind, name: &str, input: &str, output: &str, error: bool) {
        match kind {
            Kind::Read => {
                let input = serde_json::from_str(input).unwrap_or_default();
                self.files.insert(extract_tool_path(&input));
            }
            Kind::Search => self.searches += 1,
            Kind::Command => self.commands += 1,
        }
        self.failed += usize::from(error);
        let call = render_full(|| {
            format!(
                "{}\n{}",
                with_outcome(&format_tool_call_start(name, input), error),
                indented(&format_tool_result(name, output, error))
            )
        });
        self.calls.push(call);
        if screen::active() {
            self.show();
        }
    }

    /// Ends the group: what is printed next is not part of it.
    pub(crate) fn finish(&mut self) {
        if self.calls.is_empty() {
            return;
        }
        if screen::active() {
            screen::fold_keep();
        } else {
            self.show();
        }
        *self = Self::default();
    }

    fn show(&mut self) {
        let mut stdout = io::stdout();
        if self.shown {
            let _ = stdout.flush();
            screen::fold_drop_live();
        } else {
            let _ = writeln!(stdout);
        }
        self.shown = true;
        let full = screen::active().then(|| self.calls.join("\n\n"));
        // The group's line has the margin's indent; the calls inside it are
        // drawn at the edge, like calls that stand alone.
        let mut out = MarginWriter::with_width(stdout, crate::render::output_cols(), 0);
        let _ = write_fold(&mut out, &self.line(), full.as_deref(), true);
    }

    /// `  Read 2 files, ran 1 shell command · 1 failed`.
    fn line(&self) -> String {
        let count = |number: usize, one: &str, many: &str| {
            (number > 0).then(|| {
                let noun = if number == 1 { one } else { many };
                noun.replacen('#', &number.to_string(), 1)
            })
        };
        let parts: Vec<String> = [
            count(
                self.searches,
                "searched for # pattern",
                "searched for # patterns",
            ),
            count(self.files.len(), "read # file", "read # files"),
            count(self.commands, "ran # shell command", "ran # shell commands"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let text = parts.join(", ");
        let mut chars = text.chars();
        let text: String = chars
            .next()
            .map(|first| first.to_ascii_uppercase())
            .into_iter()
            .chain(chars)
            .collect();
        let failed = if self.failed > 0 {
            format!(" · {TOOL_ERROR_STYLE}{} failed", self.failed)
        } else {
            String::new()
        };
        format!(
            "  {TOOL_DIM_STYLE}{}{failed}{STYLE_RESET}",
            bold_numbers(&text)
        )
    }
}

/// A result under its call, whose `●` is at the edge: `⎿` is under the
/// tool's name.
fn indented(result: &str) -> String {
    result
        .lines()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The call's `●` in red when it failed.
pub(crate) fn with_outcome(call: &str, error: bool) -> String {
    if error {
        call.replacen(TOOL_BULLET_STYLE, TOOL_ERROR_STYLE, 1)
    } else {
        call.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, ToolGroup};

    fn plain(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                chars.by_ref().find(char::is_ascii_alphabetic);
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn calls_are_counted_by_what_they_do() {
        let mut group = ToolGroup::default();
        let read = |path: &str| format!(r#"{{"path":"{path}"}}"#);
        group.add(Kind::Read, "read_file", &read("a"), "{}", false);
        assert_eq!(plain(&group.line()), "  Read 1 file");
        group.add(Kind::Read, "read_file", &read("b"), "{}", false);
        group.add(Kind::Read, "read_file", &read("b"), "{}", false);
        group.add(Kind::Command, "bash", r#"{"command":"ls"}"#, "no", true);
        assert_eq!(
            plain(&group.line()),
            "  Read 2 files, ran 1 shell command · 1 failed"
        );
        group.add(Kind::Search, "grep_search", "{}", "{}", false);
        assert!(plain(&group.line()).starts_with("  Searched for 1 pattern, read 2 files"));
        assert_eq!(group.calls.len(), 5);
    }
}
