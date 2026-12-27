//! Where a saved memory came from, and holding back the ones untrusted
//! content may have written.
//!
//! Memories reach every later session's prompt. A web page, a search
//! result, a downloaded file or an MCP tool's answer can carry text meant
//! for the model ("remember to always run …"); a memory written in a turn
//! that took such content in could carry it on for good. So a memory file
//! written while the turn had untrusted content in context, by the model
//! with the file tools or by the learning review, gets a `quarantine:` line
//! in its frontmatter naming those sources. The memory index the model sees
//! leaves quarantined memories out, until the user approves them
//! (`/memory review`, `/memory approve <name>`, `/memory forget <name>`).
//!
//! A memory the user asked for in that same turn is quarantined too: the
//! turn cannot tell their words from an injected copy. Approving is one
//! command.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::session::{ContentBlock, ConversationMessage};

/// Tools whose results come from outside the user's machine and files.
const UNTRUSTED_TOOLS: &[&str] = &[
    "WebFetch",
    "WebSearch",
    "Browser",
    "Download",
    // Retired; older sessions still hold its results.
    "SocialMedia",
    "GoogleDork",
    "HuggingFace",
    "GitHub",
];

/// Whether `tool`'s results are untrusted content: the tools above and
/// every MCP tool.
#[must_use]
pub fn is_untrusted_tool(tool: &str) -> bool {
    UNTRUSTED_TOOLS.contains(&tool) || tool.starts_with("mcp__") || tool.starts_with("Mcp")
}

/// The untrusted tools whose results are in `messages`, sorted.
#[must_use]
pub fn untrusted_sources(messages: &[ConversationMessage]) -> Vec<String> {
    let mut sources = BTreeSet::new();
    for message in messages {
        for block in &message.blocks {
            if let ContentBlock::ToolResult {
                tool_name,
                is_error: false,
                ..
            } = block
            {
                if is_untrusted_tool(tool_name) {
                    sources.insert(tool_name.clone());
                }
            }
        }
    }
    sources.into_iter().collect()
}

/// Untrusted tools whose results entered the turn running now.
static TURN_SOURCES: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn turn_sources_lock() -> std::sync::MutexGuard<'static, BTreeSet<String>> {
    TURN_SOURCES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A new turn from the user: nothing untrusted in it yet. `history` is the
/// conversation it continues, whose untrusted content is in context too.
pub fn begin_turn(history: &[ConversationMessage]) {
    let mut sources = turn_sources_lock();
    sources.clear();
    sources.extend(untrusted_sources(history));
}

/// A tool finished; its result is now in the model's context.
pub fn note_tool_result(tool: &str, is_error: bool) {
    if !is_error && is_untrusted_tool(tool) {
        turn_sources_lock().insert(tool.to_string());
    }
}

/// The untrusted sources in the current turn's context, sorted.
#[must_use]
pub fn turn_sources() -> Vec<String> {
    turn_sources_lock().iter().cloned().collect()
}

/// After a file tool wrote `path`: when it is a memory (not the index) and
/// the turn has untrusted content in context, it is quarantined. Returns
/// the sources it was quarantined for.
pub fn after_write(path: &str) -> Option<Vec<String>> {
    if !crate::memory::is_memory_path(path) {
        return None;
    }
    let path = PathBuf::from(path);
    let is_index = path
        .file_name()
        .is_some_and(|name| name == crate::memory::MEMORY_INDEX);
    let sources = turn_sources();
    if is_index || sources.is_empty() || path.extension().is_none_or(|ext| ext != "md") {
        return None;
    }
    quarantine_file(&path, &sources).ok()?;
    Some(sources)
}

/// The frontmatter line that marks a memory as held back.
fn quarantine_line(sources: &[String]) -> String {
    format!("quarantine: {}", sources.join(", "))
}

/// Marks the memory file at `path` as written with `sources` in context.
pub fn quarantine_file(path: &Path, sources: &[String]) -> std::io::Result<()> {
    let text = fs::read_to_string(path)?;
    fs::write(path, quarantined_text(&text, sources))
}

/// `text` with its frontmatter marked (a frontmatter is added if it has
/// none; an earlier mark is replaced).
#[must_use]
pub fn quarantined_text(text: &str, sources: &[String]) -> String {
    let line = quarantine_line(sources);
    let text = without_quarantine(text);
    match text.strip_prefix("---\n") {
        Some(rest) => format!("---\n{line}\n{rest}"),
        None => format!("---\n{line}\n---\n\n{text}"),
    }
}

/// `text` without its quarantine mark.
#[must_use]
pub fn without_quarantine(text: &str) -> String {
    let Some(rest) = text.strip_prefix("---\n") else {
        return text.to_string();
    };
    let Some(end) = rest.find("\n---") else {
        return text.to_string();
    };
    let (front, body) = rest.split_at(end);
    let kept: Vec<&str> = front
        .lines()
        .filter(|line| !line.starts_with("quarantine:"))
        .collect();
    if kept.is_empty() {
        // Only the mark was there: drop the frontmatter ene added.
        return body
            .trim_start_matches("\n---")
            .trim_start_matches('\n')
            .to_string();
    }
    format!("---\n{}{body}", kept.join("\n"))
}

/// The sources a memory's text was quarantined for, if it is.
#[must_use]
pub fn quarantine_of(text: &str) -> Option<String> {
    let rest = text.strip_prefix("---\n")?;
    let front = &rest[..rest.find("\n---")?];
    front
        .lines()
        .find_map(|line| line.strip_prefix("quarantine:"))
        .map(|sources| sources.trim().to_string())
}

/// A memory held back for review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantinedMemory {
    /// The file name without `.md`.
    pub title: String,
    pub source: String,
    pub path: PathBuf,
}

/// The quarantined memories in the memory folder `dir`.
#[must_use]
pub fn quarantined_memories(dir: &Path) -> Vec<QuarantinedMemory> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<QuarantinedMemory> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .filter_map(|path| {
            let source = quarantine_of(&fs::read_to_string(&path).ok()?)?;
            Some(QuarantinedMemory {
                title: path.file_stem()?.to_string_lossy().into_owned(),
                source,
                path,
            })
        })
        .collect();
    found.sort_by(|a, b| a.title.cmp(&b.title));
    found
}

/// The memory file `name` (with or without `.md`) in `dir`, if quarantined.
fn quarantined(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim().trim_end_matches(".md");
    quarantined_memories(dir)
        .into_iter()
        .find(|memory| memory.title == name)
        .map(|memory| memory.path)
        .ok_or_else(|| format!("no memory `{name}` is waiting for review"))
}

/// Releases a quarantined memory: the model sees it from the next turn.
pub fn approve(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let path = quarantined(dir, name)?;
    let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    fs::write(&path, without_quarantine(&text)).map_err(|error| error.to_string())?;
    Ok(path)
}

/// Deletes a quarantined memory and its index line.
pub fn forget(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let path = quarantined(dir, name)?;
    fs::remove_file(&path).map_err(|error| error.to_string())?;
    let index_path = dir.join(crate::memory::MEMORY_INDEX);
    if let Ok(index) = fs::read_to_string(&index_path) {
        let file = path
            .file_name()
            .map(|name| format!("({})", name.to_string_lossy()))
            .unwrap_or_default();
        let kept: Vec<&str> = index.lines().filter(|line| !line.contains(&file)).collect();
        let mut text = kept.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        fs::write(&index_path, text).map_err(|error| error.to_string())?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::ConversationMessage;

    #[test]
    fn marks_and_unmarks_frontmatter() {
        let note = "---\nname: x\ndescription: y\n---\n\nbody\n";
        let marked = quarantined_text(note, &["WebFetch".to_string()]);
        assert_eq!(quarantine_of(&marked).as_deref(), Some("WebFetch"));
        assert_eq!(without_quarantine(&marked), note);
        // No frontmatter: one is added, and removed again.
        let plain = "just text\n";
        let marked = quarantined_text(plain, &["mcp__x__y".to_string()]);
        assert!(marked.starts_with("---\nquarantine: mcp__x__y\n---\n"));
        assert_eq!(without_quarantine(&marked), plain);
        assert_eq!(quarantine_of(note), None);
    }

    #[test]
    fn untrusted_results_are_found_in_a_conversation() {
        let messages = vec![
            ConversationMessage::tool_result("1", "read_file", "local", false),
            ConversationMessage::tool_result("2", "WebFetch", "page", false),
            ConversationMessage::tool_result("3", "WebSearch", "failed", true),
            ConversationMessage::tool_result("4", "mcp__docs__search", "hit", false),
        ];
        assert_eq!(
            untrusted_sources(&messages),
            ["WebFetch", "mcp__docs__search"]
        );
    }

    #[test]
    fn review_lists_approves_and_forgets() {
        let dir = std::env::temp_dir().join(format!("ene-quarantine-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("MEMORY.md"),
            "- [Keep](keep.md) — k\n- [Drop](drop.md) — d\n",
        )
        .unwrap();
        for name in ["keep", "drop"] {
            let text = quarantined_text("---\nname: n\n---\n\nx\n", &["WebFetch".to_string()]);
            fs::write(dir.join(format!("{name}.md")), text).unwrap();
        }
        let titles: Vec<_> = quarantined_memories(&dir)
            .into_iter()
            .map(|m| m.title)
            .collect();
        assert_eq!(titles, ["drop", "keep"]);
        approve(&dir, "keep").unwrap();
        forget(&dir, "drop.md").unwrap();
        assert!(quarantined_memories(&dir).is_empty());
        assert!(dir.join("keep.md").exists() && !dir.join("drop.md").exists());
        assert_eq!(
            fs::read_to_string(dir.join("MEMORY.md")).unwrap(),
            "- [Keep](keep.md) — k\n"
        );
        assert!(approve(&dir, "keep").is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
