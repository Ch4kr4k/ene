//! What the user is shown when a tool call needs approval.

#[allow(clippy::wildcard_imports)]
use crate::*;
use ene_session::approvals;

/// What the permission box shows for a request: a title and a preview of
/// what the tool will do (the command, the file and its change, the query).
pub(crate) fn approval_request(
    request: &runtime::PermissionRequest,
    command: Option<&str>,
    session_scope: &str,
) -> approval::Request {
    let input = serde_json::from_str::<serde_json::Value>(&request.input).ok();
    let field = |key: &str| {
        input
            .as_ref()
            .and_then(|value| value.get(key))
            .and_then(serde_json::Value::as_str)
    };
    let used = runtime::file_tool_path(&request.tool_name, &request.input);
    let path = used
        .as_deref()
        .or_else(|| field("file_path"))
        .or_else(|| field("filePath"))
        .or_else(|| field("path"));
    let (title, subject) = match (request.tool_name.as_str(), command) {
        ("bash" | "Bash", Some(command)) => {
            let subject = command.lines().map(str::to_string).collect::<Vec<_>>();
            let title = if runtime::is_host_execution_request(&request.tool_name, &request.input) {
                "Host command (outside sandbox)"
            } else {
                "Bash command"
            };
            (title.to_string(), subject)
        }
        ("edit_file" | "Edit", _) => ("Edit file".to_string(), Vec::new()),
        ("write_file" | "Write", _) => {
            let title = if path.is_some_and(|path| Path::new(path).exists()) {
                "Overwrite file"
            } else {
                "Create file"
            };
            (title.to_string(), Vec::new())
        }
        ("web_search" | "WebSearch", _) => (
            "Web search".to_string(),
            vec![field("query").unwrap_or("?").to_string()],
        ),
        ("web_fetch" | "WebFetch", _) => (
            "Fetch".to_string(),
            vec![field("url").unwrap_or("?").to_string()],
        ),
        ("download" | "Download", _) => (
            "Download".to_string(),
            vec![
                field("url").unwrap_or("?").to_string(),
                format!("to {}", field("save_to").unwrap_or("~/Downloads")),
            ],
        ),
        ("Workflow", _) => {
            // The whole script: it runs like a shell command.
            let script = input.as_ref().and_then(tools::workflow::script_of);
            let mut subject = vec![field("description").unwrap_or("workflow").to_string()];
            subject.extend(
                script
                    .unwrap_or_else(|| request.input.clone())
                    .lines()
                    .map(str::to_string),
            );
            ("Run a workflow (many sub-agents)".to_string(), subject)
        }
        (name, _) => (
            format!("Tool: {name}"),
            truncate_for_summary(&request.input, 600)
                .lines()
                .map(str::to_string)
                .collect(),
        ),
    };
    let shown_path = path.map(|path| {
        env::current_dir()
            .ok()
            .and_then(|cwd| {
                Path::new(path)
                    .strip_prefix(cwd)
                    .ok()
                    .map(Path::to_path_buf)
            })
            .map_or_else(|| path.to_string(), |path| path.display().to_string())
    });
    let file_name = path
        .and_then(|path| Path::new(path).file_name())
        .map_or_else(
            || "this file".to_string(),
            |name| name.to_string_lossy().to_string(),
        );
    let (question, diff) = match title.as_str() {
        "Edit file" => (
            ("Do you want to make this edit to ", file_name.clone()),
            path.map(|path| {
                edit_preview(
                    path,
                    field("old_string").unwrap_or_default(),
                    field("new_string").unwrap_or_default(),
                )
            }),
        ),
        "Create file" | "Overwrite file" => (
            (
                if title == "Create file" {
                    "Do you want to create "
                } else {
                    "Do you want to overwrite "
                },
                file_name.clone(),
            ),
            field("content").map(|content| diff_view::Hunk {
                old_start: 0,
                new_start: 1,
                lines: content.lines().map(|line| format!("+{line}")).collect(),
            }),
        ),
        _ => (("Do you want to proceed", String::new()), None),
    };
    let always = if diff.is_some() {
        Some((
            "Yes, allow all edits during this session".to_string(),
            String::new(),
        ))
    } else if approvals::yes_lasts(request) {
        None
    } else {
        Some((
            "Yes, for this session: ".to_string(),
            session_scope.to_string(),
        ))
    };
    let project = approvals::can_approve_for_project().then(|| {
        (
            "Yes, always in this project: ".to_string(),
            if diff.is_some() {
                "all edits".to_string()
            } else {
                session_scope.to_string()
            },
        )
    });
    approval::Request {
        title,
        description: shown_path.clone().filter(|_| diff.is_some()).or_else(|| {
            field("description")
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
        }),
        subject,
        deletes: approvals::deleted_paths(request),
        diff: diff.map(|hunk| (hunk, path.unwrap_or_default().to_string())),
        note: request.reason.clone(),
        question: (question.0.to_string(), question.1),
        always,
        project,
    }
}

/// An edit as a hunk of the file it is for, with the lines around it.
fn edit_preview(path: &str, old: &str, new: &str) -> diff_view::Hunk {
    const CONTEXT: usize = 3;
    let content = fs::read_to_string(path).unwrap_or_default();
    let (before, after) = content
        .find(old)
        .filter(|_| !old.is_empty())
        .map_or(("", ""), |at| (&content[..at], &content[at + old.len()..]));
    // The edit may start or end inside a line: show whole lines.
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let (above, head) = before.split_at(line_start);
    let tail = after.split('\n').next().unwrap_or_default();
    let below = after.get(tail.len() + 1..).unwrap_or_default();
    let above: Vec<&str> = above.lines().collect();
    let shown = &above[above.len().saturating_sub(CONTEXT)..];
    let start = above.len() - shown.len() + 1;
    let whole = |text: &str| format!("{head}{text}{tail}");
    let mut lines: Vec<String> = shown.iter().map(|line| format!(" {line}")).collect();
    lines.extend(whole(old).lines().map(|line| format!("-{line}")));
    lines.extend(whole(new).lines().map(|line| format!("+{line}")));
    lines.extend(below.lines().take(CONTEXT).map(|line| format!(" {line}")));
    diff_view::Hunk {
        old_start: start,
        new_start: start,
        lines,
    }
}

#[cfg(test)]
mod edit_preview_tests {
    #[test]
    fn an_edit_inside_a_line_shows_whole_lines_with_their_numbers() {
        let file = std::env::temp_dir().join(format!("ene-edit-preview-{}", std::process::id()));
        std::fs::write(&file, "a\nb\nc\nd\nlet x = 1;\nend\n").expect("write");
        let hunk = super::edit_preview(&file.display().to_string(), "x = 1", "x = 2");
        std::fs::remove_file(&file).expect("remove");
        assert_eq!(hunk.new_start, 2);
        assert_eq!(
            hunk.lines,
            [" b", " c", " d", "-let x = 1;", "+let x = 2;", " end"]
        );
    }
}
