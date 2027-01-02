//! Auto memory: notes the model keeps for itself across sessions, so it
//! does not have to be told the same things again (how the user likes to
//! work, corrections, project decisions, where things are).
//!
//! Each project has a folder `projects/<project>/memory/` with one markdown
//! file per memory and an index, `MEMORY.md`, with one line per memory, in
//! ene's own config home (`$ENE_CONFIG_HOME`, else `~/.ene`). The layout
//! and format are Claude Code's, but the folder is ene's: ene no longer
//! writes into `~/.claude`, where its memories got mixed with Claude
//! Code's. The index and the instructions for keeping memories are added to
//! the system prompt; the model reads a memory file when it is relevant and
//! writes memories with the ordinary file tools. The folder is created
//! when the prompt is built (so the model can write to it, or read from it,
//! without checking first); the index is created with the first memory.
//!
//! Next to the project folders is one shared by all projects,
//! `~/.ene/memory/` ([`shared_memory_dir`]), in the same format: who the
//! user is, how they like to work, and facts about this machine. Both
//! indexes are in the system prompt, and the memories that match a prompt
//! are added to it whole ([`crate::memory_recall`]).
//!
//! On by default; `"autoMemoryEnabled": false` in settings or
//! `ENE_AUTO_MEMORY=0` turns it off.
//!
//! Beyond Claude Code's format, two optional additions (Claude Code ignores
//! them, so the folder stays shared):
//! - **Anchors**: a memory about specific code lists
//!   `anchors: path#symbol, path` in its frontmatter (paths relative to the
//!   project root). ene adds a fingerprint (`@hash`) of that code the first
//!   time it sees an anchor; when the code changes or disappears, the
//!   memory is marked stale in the index the model sees, and ranked last,
//!   so outdated notes are not cited with confidence.
//! - **Activity**: `.ene-activity.json` counts sessions in the project
//!   and when each memory was last read or written. Memories unused for
//!   many sessions are shown as dormant and ranked after the active ones;
//!   time away from the project does not age them. `MEMORY.md` itself is
//!   never rewritten.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::config::{default_config_home, RuntimeConfig};

/// When the model should save, in the memory section.
pub const WHEN_TO_SAVE: &str = "When to save: when the user corrects you or states a preference, when you learn something about the project that will matter later, and when a task failed for a reason worth avoiding next time. Save it right away, with write_file or edit_file.";
/// The same with the learning loop on ([`crate::learning`]).
pub const WHEN_TO_SAVE_WITH_REVIEW: &str = "When to save: a review after each turn that taught something files the durable memories and skills itself, so do not break off your work to save passing facts. Save yourself, right away, only when the user asks you to remember, update or forget something (and say so plainly if that write fails).";

/// The index file inside the memory folder.
pub const MEMORY_INDEX: &str = "MEMORY.md";
/// The index is cut after this many lines or characters, so a long one
/// cannot crowd out the rest of the prompt.
const MAX_INDEX_LINES: usize = 200;
const MAX_INDEX_CHARS: usize = 25_000;

/// Whether auto memory is on for this configuration.
#[must_use]
pub fn memory_enabled(config: &RuntimeConfig) -> bool {
    if let Ok(value) = std::env::var("ENE_AUTO_MEMORY") {
        if matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ) {
            return false;
        }
    }
    config
        .get("autoMemoryEnabled")
        .and_then(crate::json::JsonValue::as_bool)
        .unwrap_or(true)
}

/// The memory folder for the project containing `cwd` (its git root, or
/// `cwd` itself outside a repository).
#[must_use]
pub fn memory_dir(cwd: &Path) -> PathBuf {
    project_folder(&default_config_home().join("projects"), &project_root(cwd)).join("memory")
}

/// Names the project a folder under `projects` belongs to.
const OWNER_FILE: &str = "project";

/// The folder of the project at `root`. Two paths can have the same name
/// there (`my-app` and `my_app`): the second project gets a folder with a
/// hash, so that neither sees the other's memories.
fn project_folder(projects: &Path, root: &Path) -> PathBuf {
    let slug = project_slug(root);
    let folder = projects.join(&slug);
    let others = fs::read_to_string(folder.join(OWNER_FILE)).is_ok_and(|owner| {
        let owner = Path::new(owner.trim_end_matches('\n'));
        owner != root && owner.exists()
    });
    if !others {
        return folder;
    }
    let hash = crate::session_control::workspace_fingerprint(root);
    projects.join(format!("{slug}-{hash}"))
}

/// Notes whose the memory folder of the project at `cwd` is, once it exists.
pub(crate) fn claim_project_folder(cwd: &Path) {
    let root = project_root(cwd);
    let folder = project_folder(&default_config_home().join("projects"), &root);
    let owner = format!("{}\n", root.display());
    let file = folder.join(OWNER_FILE);
    if folder.join("memory").is_dir()
        && fs::read_to_string(&file).map_or(true, |found| found != owner)
    {
        let _ = fs::write(file, owner);
    }
}

/// Removes a project's folder when nothing but the owner's name is in it.
fn remove_project_folder(folder: &Path) {
    let only_owner = fs::read_dir(folder).is_ok_and(|entries| {
        entries
            .flatten()
            .all(|entry| entry.file_name() == OWNER_FILE)
    });
    if only_owner {
        let _ = fs::remove_file(folder.join(OWNER_FILE));
        let _ = fs::remove_dir(folder);
    }
}

/// The memory folder every project shares.
#[must_use]
pub fn shared_memory_dir() -> PathBuf {
    default_config_home().join("memory")
}

fn project_root(cwd: &Path) -> PathBuf {
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    cwd.ancestors()
        .find(|dir| dir.join(".git").exists())
        .map_or_else(|| cwd.clone(), Path::to_path_buf)
}

/// `/home/me/src/my_app` → `-home-me-src-my-app`, as Claude Code names
/// its project folders.
fn project_slug(root: &Path) -> String {
    root.to_string_lossy()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect()
}

/// Whether `path` (absolute, `~/…`, or relative to the current directory)
/// is inside the current project's memory folder or the shared one. Paths with `..` never
/// are, so this cannot be used to reach anything else.
#[must_use]
pub fn is_memory_path(path: &str) -> bool {
    let Ok(cwd) = std::env::current_dir() else {
        return false;
    };
    let expanded = crate::expand_home(path);
    if expanded
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return false;
    }
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    };
    [memory_dir(&cwd), shared_memory_dir()].iter().any(|dir| {
        if absolute.starts_with(dir) {
            return true;
        }
        // The config home may be reached through a symlink.
        let canonical_dir = dir
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .map(|parent| parent.join("memory"));
        canonical_dir.is_some_and(|canonical| absolute.starts_with(canonical))
    })
}

/// The memory section for the project containing `cwd`, with anchors
/// checked and the index ranked (stale and dormant memories last).
#[must_use]
pub fn render_memory_section_for(cwd: &Path) -> String {
    let dir = memory_dir(cwd);
    // Not created here: every folder ene (or a test) was ever started in
    // would leave an empty one behind. The file tools create it.
    let shared = shared_memory_dir();
    let root = project_root(cwd);
    let mut section = render_with(&dir, Some(&root));
    section.push_str(&format!(
        "\n\n## Shared memory (all projects)\n\nA second folder, `{0}/`, has the same format and its own `{MEMORY_INDEX}`, and is loaded in every project. Save there what holds everywhere: memories of type user, feedback about how the user likes to work in general, and facts about this machine and its setup (containers, VPN, installed tools, accounts and wikis). Keep what is about this project in the project's folder. If a shared and a project memory disagree, the project one wins here.\n\n",
        shared.display()
    ));
    // Anchors are paths in one project, so shared memories have none checked.
    let index = rank_index(&visible_index(&shared), &shared, None);
    let index = truncate_index(&index);
    if index.trim().is_empty() {
        section.push_str("(No shared memories saved yet.)");
    } else {
        section.push_str(index.trim_end());
    }
    section
}

/// The prompt section about the memory of a custom agent (`memory:` in its
/// definition), kept in `dir`.
#[must_use]
pub fn render_agent_memory(dir: &Path) -> String {
    let index = truncate_index(&visible_index(dir));
    let index = index.trim();
    format!(
        "# Your memory\n\nYou keep notes between runs in `{}/`: what helps you do this job better next time (what you learned about the code, conventions, recurring problems, what the caller wants). One fact per Markdown file, and one line per file in its `{MEMORY_INDEX}`: `- [Title](file.md): when it matters`. write_file creates the folder. Read the files whose line fits the task before you start; before you finish, save what is new and correct what turned out wrong. Never save secrets.\n\n{}",
        dir.display(),
        if index.is_empty() {
            "(No notes yet.)"
        } else {
            index
        }
    )
}

/// The index of `dir` without the memories held for review.
fn visible_index(dir: &Path) -> String {
    let index = fs::read_to_string(dir.join(MEMORY_INDEX)).unwrap_or_default();
    // Memories written with untrusted content in context wait for review
    // (see `memory_provenance`): the model does not see them meanwhile.
    let held: Vec<String> = crate::memory_provenance::quarantined_memories(dir)
        .into_iter()
        .map(|memory| format!("{}.md", memory.title))
        .collect();
    if held.is_empty() {
        return index;
    }
    index
        .lines()
        .filter(|line| linked_file(line).is_none_or(|file| !held.contains(&file)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The system prompt section: how to keep memories, then the index.
#[must_use]
pub fn render_memory_section(dir: &Path) -> String {
    render_with(dir, None)
}

fn render_with(dir: &Path, root: Option<&Path>) -> String {
    let index = visible_index(dir);
    let index = match root {
        Some(root) => rank_index(&index, dir, Some(root)),
        None => index,
    };
    let index = truncate_index(&index);
    let dir_display = dir.display();
    let mut section = format!(
        "# Memory

You have a persistent, file-based memory at `{dir_display}/`. It carries what you learn about this user and project from one session to the next. Write to it directly with write_file, which creates the folder if this is the first memory; do not check for it. Its index, `{MEMORY_INDEX}`, is shown at the end of this section, so do not read it before saving; if it does not exist yet, create it with write_file when you save the first memory.

Each memory is one markdown file holding one fact, with frontmatter:

```markdown
---
name: <short-kebab-case-slug>
description: <one-line summary, used to decide relevance later>
metadata:
  type: user | feedback | project | reference
  anchors: <optional: path#symbol, path — the code this memory is about>
---

<the fact. For feedback and project memories add a **Why:** line and a **How to apply:** line.>
```

Anchors: when a memory describes specific code (where something lives, how a function behaves, an architecture decision tied to a module), list it under `anchors:` as comma-separated `path#symbol` (path relative to the project root; just `path` for a whole file). ene adds a fingerprint (`@…`) to each; when that code changes or disappears, the memory shows as stale in the index below. A stale memory may be outdated: check the code, then rewrite the memory (anchors without the `@…` part, so ene takes a new fingerprint) or delete it. Memories marked dormant have not been used for many sessions; prefer fresher ones when they conflict.

Types:
- user: who the user is, their role, expertise and preferences.
- feedback: how the user wants you to work: corrections (\"don't do X\") and approaches they confirmed. Include why.
- project: goals, decisions and constraints that the code and git history do not show. Write dates as absolute dates.
- reference: where to find things (URLs, dashboards, tickets, docs).

After writing a memory file, add one line for it to `{dir_display}/{MEMORY_INDEX}`: `- [Title](file.md) — short hook`. The index is loaded into every session; keep it to one line per memory and never put memory content in it.

{WHEN_TO_SAVE}
What not to save: what the code, git history or instruction files already record; details that only matter to the current task; secrets such as API keys, passwords or tokens.
Before saving, check whether an existing memory covers it, and update that file instead of adding a duplicate. Delete memories that turn out to be wrong.
Memories are what was true when they were written. If one names a file, function or flag, check that it still exists before relying on it.
If the user asks you to remember something, save it; if they ask you to forget something, delete it."
    );
    section.push_str("\n\n## MEMORY.md\n\n");
    if index.trim().is_empty() {
        section.push_str("(No memories saved yet.)");
    } else {
        section.push_str(index.trim_end());
    }
    section
}

/// Computes a fingerprint of an anchor's code: `(project root, path,
/// symbol)` → a short hash, `None` when the file or symbol is gone. The CLI
/// sets it (the symbol parser lives in the tools crate); without one,
/// anchors are kept but not checked.
pub type AnchorHasher = fn(&Path, &str, Option<&str>) -> Option<String>;

static HASHER: OnceLock<AnchorHasher> = OnceLock::new();

pub fn set_anchor_hasher(hasher: AnchorHasher) {
    let _ = HASHER.set(hasher);
}

/// Hidden file in the memory folder with the activity counts.
const ACTIVITY_FILE: &str = ".ene-activity.json";
/// Sessions without use after which a memory counts as dormant.
const DORMANT_AFTER: u64 = 40;

#[derive(Serialize, Deserialize, Default)]
struct Activity {
    /// Sessions started in this project.
    tick: u64,
    /// The session in which each memory file was last read or written.
    used: BTreeMap<String, u64>,
}

fn load_activity(dir: &Path) -> Activity {
    fs::read_to_string(dir.join(ACTIVITY_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_activity(dir: &Path, activity: &Activity) {
    if dir.is_dir() {
        if let Ok(text) = serde_json::to_string_pretty(activity) {
            let _ = fs::write(dir.join(ACTIVITY_FILE), text);
        }
    }
}

/// Counts a session started in the project containing `cwd` (and in the
/// shared memory), and clears away the memory folders nothing was saved in.
pub fn record_session(cwd: &Path) {
    let project = memory_dir(cwd);
    adopt_renamed(cwd, &project);
    claim_project_folder(cwd);
    for dir in [&project, &shared_memory_dir()] {
        if dir.is_dir() {
            let mut activity = load_activity(dir);
            activity.tick += 1;
            save_activity(dir, &activity);
        }
    }
    remove_empty_projects(&default_config_home().join("projects"), &project);
}

/// Brings the memories of the project at `cwd` along from the folder named
/// after its old path, if it was renamed or moved. Where both have memories
/// they are put together; one whose name is taken stays where it is.
fn adopt_renamed(cwd: &Path, to: &Path) {
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let root = project_root(&cwd);
    let mut folders = vec![cwd];
    if folders[0] != root {
        folders.push(root.clone());
    }
    for folder in folders {
        let below = folder.strip_prefix(&root).unwrap_or(Path::new(""));
        for old in crate::project_rename::old_paths(&folder) {
            let Some(old_root) = crate::project_rename::old_root(&old, below) else {
                continue;
            };
            // Only this folder was moved, out of a project that still exists.
            if !matches!(old_root.try_exists(), Ok(false)) {
                continue;
            }
            let projects = default_config_home().join("projects");
            let from = project_folder(&projects, &old_root).join("memory");
            if from != to && from.is_dir() {
                merge_memory_dir(&from, to);
            }
        }
    }
}

fn merge_memory_dir(from: &Path, to: &Path) {
    // Fails on a folder with anything in it.
    let _ = fs::remove_dir(to);
    if !to.exists() {
        let moved = to.parent().is_some_and(|parent| {
            fs::create_dir_all(parent).is_ok() && fs::rename(from, to).is_ok()
        });
        if moved {
            let _ = from.parent().map(remove_project_folder);
        }
        return;
    }
    for memory in list_memories(from) {
        if let Some(stem) = memory.path.file_stem() {
            let _ = move_memory(from, to, &stem.to_string_lossy());
        }
    }
}

/// How old an empty memory folder is before it is removed.
const EMPTY_PROJECT_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Removes the folders under `projects` that hold no file at all: building
/// a prompt creates one for every folder ene is run in, throwaway ones
/// included. `keep` (this session's) stays. Only empty folders are removed.
fn remove_empty_projects(projects: &Path, keep: &Path) {
    let Ok(entries) = fs::read_dir(projects) else {
        return;
    };
    for project in entries.flatten().map(|entry| entry.path()) {
        let memory = project.join("memory");
        let old = fs::metadata(&memory)
            .and_then(|meta| meta.modified())
            .is_ok_and(|time| time.elapsed().is_ok_and(|age| age > EMPTY_PROJECT_AGE));
        // `remove_dir` fails on a folder with anything in it.
        if memory != keep && old && fs::remove_dir(&memory).is_ok() {
            remove_project_folder(&project);
        }
    }
}

/// Every project's memory folder that exists, and the shared one.
#[must_use]
pub fn all_memory_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(default_config_home().join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("memory"))
        .filter(|dir| dir.is_dir())
        .collect();
    dirs.sort();
    dirs.push(shared_memory_dir());
    dirs
}

/// Moves memory `name` of the project at `cwd` to the shared folder, with
/// its index line. Returns its new path.
pub fn share_memory(cwd: &Path, name: &str) -> Result<PathBuf, String> {
    move_memory(&memory_dir(cwd), &shared_memory_dir(), name)
}

fn move_memory(from: &Path, to: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim().trim_end_matches(".md");
    let memory = list_memories(from)
        .into_iter()
        .find(|memory| {
            memory.name == name || memory.path.file_stem().is_some_and(|stem| stem == name)
        })
        .ok_or_else(|| format!("this project has no memory `{name}`"))?;
    let file = memory
        .path
        .file_name()
        .map(|file| file.to_string_lossy().into_owned())
        .unwrap_or_default();
    let target = to.join(&file);
    if target.exists() {
        return Err(format!("the shared memory already has `{file}`"));
    }
    fs::create_dir_all(to).map_err(|error| error.to_string())?;
    let index_path = from.join(MEMORY_INDEX);
    let index = fs::read_to_string(&index_path).unwrap_or_default();
    let (moved, kept): (Vec<&str>, Vec<&str>) = index
        .lines()
        .partition(|line| linked_file(line).is_some_and(|linked| linked == file));
    let line = moved.first().map_or_else(
        || format!("- [{}]({file}) — {}", memory.name, memory.description),
        ToString::to_string,
    );
    let shared_index = to.join(MEMORY_INDEX);
    let mut text = fs::read_to_string(&shared_index).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&line);
    text.push('\n');
    // Copied before anything is removed, so a failure loses nothing.
    fs::copy(&memory.path, &target).map_err(|error| error.to_string())?;
    fs::write(&shared_index, text).map_err(|error| error.to_string())?;
    fs::remove_file(&memory.path).map_err(|error| error.to_string())?;
    if !moved.is_empty() {
        fs::write(&index_path, kept.join("\n") + "\n").map_err(|error| error.to_string())?;
    }
    Ok(target)
}

/// Notes that the memory file at `path` was read or written now.
pub fn touch_memory(path: &str) {
    if !is_memory_path(path) {
        return;
    }
    let path = crate::expand_home(path);
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let name = name.to_string_lossy().into_owned();
    if name == MEMORY_INDEX || !name.ends_with(".md") {
        return;
    }
    let dir = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(dir)
    };
    let mut activity = load_activity(&dir);
    activity.used.insert(name, activity.tick);
    save_activity(&dir, &activity);
}

/// One `anchors:` entry: `path#symbol@hash`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Anchor {
    path: String,
    symbol: Option<String>,
    hash: Option<String>,
}

fn parse_anchors(value: &str) -> Vec<Anchor> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| {
            let (target, hash) = match item.rsplit_once('@') {
                Some((target, hash)) if !hash.is_empty() => (target, Some(hash.to_string())),
                _ => (item, None),
            };
            let (path, symbol) = match target.split_once('#') {
                Some((path, symbol)) if !symbol.is_empty() => (path, Some(symbol.to_string())),
                _ => (target, None),
            };
            Anchor {
                path: path.trim().to_string(),
                symbol,
                hash,
            }
        })
        .collect()
}

fn format_anchor(anchor: &Anchor) -> String {
    let mut text = anchor.path.clone();
    if let Some(symbol) = &anchor.symbol {
        text.push('#');
        text.push_str(symbol);
    }
    if let Some(hash) = &anchor.hash {
        text.push('@');
        text.push_str(hash);
    }
    text
}

/// What the anchors of one memory say.
#[derive(Debug, PartialEq, Eq)]
enum Freshness {
    Fresh,
    /// The anchored code changed or is gone: what to tell the model.
    Stale(String),
}

/// Checks the anchors in a memory file, recording fingerprints for new
/// anchors (the file's `anchors:` line is rewritten for that).
fn check_anchors(file: &Path, root: &Path, hasher: AnchorHasher) -> Freshness {
    let Ok(content) = fs::read_to_string(file) else {
        return Freshness::Fresh;
    };
    let Some(value) = frontmatter_field(&content, "anchors") else {
        return Freshness::Fresh;
    };
    let mut anchors = parse_anchors(&value);
    let mut problems = Vec::new();
    let mut recorded = false;
    for anchor in &mut anchors {
        let target = anchor.symbol.as_ref().map_or_else(
            || anchor.path.clone(),
            |symbol| format!("{}#{symbol}", anchor.path),
        );
        match (
            hasher(root, &anchor.path, anchor.symbol.as_deref()),
            &anchor.hash,
        ) {
            (None, _) => problems.push(format!("{target} no longer exists")),
            (Some(now), None) => {
                anchor.hash = Some(now);
                recorded = true;
            }
            (Some(now), Some(then)) if now != *then => {
                problems.push(format!("{target} changed since this was saved"));
            }
            _ => {}
        }
    }
    if recorded {
        let line = format!(
            "anchors: {}",
            anchors
                .iter()
                .map(format_anchor)
                .collect::<Vec<_>>()
                .join(", ")
        );
        let updated: Vec<String> = content
            .lines()
            .map(|existing| {
                if existing.trim_start().starts_with("anchors:") {
                    let indent = &existing[..existing.len() - existing.trim_start().len()];
                    format!("{indent}{line}")
                } else {
                    existing.to_string()
                }
            })
            .collect();
        let mut text = updated.join("\n");
        if content.ends_with('\n') {
            text.push('\n');
        }
        let _ = fs::write(file, text);
    }
    if problems.is_empty() {
        Freshness::Fresh
    } else {
        Freshness::Stale(problems.join("; "))
    }
}

/// The index with each line's memory checked: active memories first (in
/// their order), then stale ones (anchored code changed), then dormant ones
/// (unused for many sessions), each marked for the model.
fn rank_index(index: &str, dir: &Path, root: Option<&Path>) -> String {
    let hasher = HASHER.get().copied().zip(root);
    let mut activity = load_activity(dir);
    let mut seen_new = false;
    let (mut active, mut stale, mut dormant) = (Vec::new(), Vec::new(), Vec::new());
    for line in index.lines() {
        let Some(file) = linked_file(line) else {
            active.push(line.to_string());
            continue;
        };
        let path = dir.join(&file);
        if let Some(Freshness::Stale(why)) =
            hasher.map(|(hasher, root)| check_anchors(&path, root, hasher))
        {
            stale.push(format!(
                "{line} ⚠ stale: {why}; verify before relying on it"
            ));
            continue;
        }
        let last = *activity.used.entry(file).or_insert_with(|| {
            seen_new = true;
            activity.tick
        });
        let idle = activity.tick.saturating_sub(last);
        if idle > DORMANT_AFTER {
            dormant.push(format!("{line} (dormant: not used in {idle} sessions)"));
        } else {
            active.push(line.to_string());
        }
    }
    if seen_new {
        save_activity(dir, &activity);
    }
    let mut out = active;
    out.extend(stale);
    out.extend(dormant);
    let mut text = out.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    text
}

/// The memory file an index line links to: `- [Title](file.md) — hook`.
fn linked_file(line: &str) -> Option<String> {
    let start = line.find("](")? + 2;
    let end = start + line[start..].find(')')?;
    let file = &line[start..end];
    (file.ends_with(".md") && !file.contains('/')).then(|| file.to_string())
}

fn truncate_index(index: &str) -> String {
    let mut out = String::new();
    for (count, line) in index.lines().enumerate() {
        if count == MAX_INDEX_LINES || out.len() + line.len() + 1 > MAX_INDEX_CHARS {
            out.push_str("… (index cut short; keep it to one line per memory)\n");
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// One memory file, as `/memory` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntry {
    pub path: PathBuf,
    pub name: String,
    pub description: String,
    pub kind: String,
}

/// The memory files in `dir` (everything but the index), sorted by name.
#[must_use]
pub fn list_memories(dir: &Path) -> Vec<MemoryEntry> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut memories = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "md")
                && path.file_name().is_some_and(|name| name != MEMORY_INDEX)
        })
        .map(|path| {
            let content = fs::read_to_string(&path).unwrap_or_default();
            let field = |key: &str| frontmatter_field(&content, key).unwrap_or_default();
            let mut name = field("name");
            if name.is_empty() {
                name = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
            }
            MemoryEntry {
                name,
                description: field("description"),
                kind: field("type"),
                path,
            }
        })
        .collect::<Vec<_>>();
    memories.sort_by(|a, b| a.name.cmp(&b.name));
    memories
}

/// A `key: value` line from the frontmatter (also inside a `metadata:`
/// block, as Claude Code writes `type`).
pub(crate) fn frontmatter_field(content: &str, key: &str) -> Option<String> {
    let mut lines = content.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    lines
        .take_while(|line| line.trim() != "---")
        .find_map(|line| {
            let (found, value) = line.trim().split_once(':')?;
            (found.trim() == key).then(|| value.trim().trim_matches('"').to_string())
        })
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{
        frontmatter_field, is_memory_path, list_memories, memory_dir, project_slug,
        render_memory_section, truncate_index, MAX_INDEX_LINES, MEMORY_INDEX,
    };
    use std::fs;
    use std::path::{Path, PathBuf};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ene-memory-{label}-{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn slug_replaces_separators() {
        assert_eq!(
            project_slug(Path::new("/home/me/src/my_app.v2")),
            "-home-me-src-my-app-v2"
        );
    }

    #[test]
    fn projects_named_alike_have_their_own_folders() {
        let base = tempfile::tempdir().unwrap();
        let projects = base.path().join("projects");
        let (dash, underscore) = (base.path().join("my-app"), base.path().join("my_app"));
        fs::create_dir_all(&dash).unwrap();
        fs::create_dir_all(&underscore).unwrap();
        let folder = super::project_folder(&projects, &dash);
        assert_eq!(folder, super::project_folder(&projects, &underscore));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("project"), format!("{}\n", dash.display())).unwrap();
        assert_eq!(super::project_folder(&projects, &dash), folder);
        assert_ne!(super::project_folder(&projects, &underscore), folder);
        // Renamed from one to the other: the memories stay its own.
        fs::remove_dir(&dash).unwrap();
        assert_eq!(super::project_folder(&projects, &underscore), folder);
    }

    #[test]
    fn section_has_instructions_and_index() {
        let dir = temp_dir("section");
        let empty = render_memory_section(&dir);
        assert!(empty.contains("# Memory"));
        assert!(empty.contains("(No memories saved yet.)"));

        fs::write(
            dir.join(MEMORY_INDEX),
            "- [Formatting](fmt.md) — use scripts/fmt.sh\n",
        )
        .expect("write index");
        let section = render_memory_section(&dir);
        assert!(section.ends_with("- [Formatting](fmt.md) — use scripts/fmt.sh"));
        assert!(section.contains(&format!("`{}/`", dir.display())));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn long_index_is_cut() {
        let index = "- line\n".repeat(MAX_INDEX_LINES + 50);
        let cut = truncate_index(&index);
        assert_eq!(cut.lines().count(), MAX_INDEX_LINES + 1);
        assert!(cut.contains("index cut short"));
    }

    #[test]
    fn lists_memories_from_frontmatter() {
        let dir = temp_dir("list");
        fs::write(dir.join(MEMORY_INDEX), "- [x](x.md)\n").expect("write index");
        fs::write(
            dir.join("fmt.md"),
            "---\nname: use-fmt-script\ndescription: run scripts/fmt.sh\nmetadata:\n  type: feedback\n---\n\nbody\n",
        )
        .expect("write memory");
        fs::write(dir.join("bare.md"), "no frontmatter\n").expect("write memory");
        let memories = list_memories(&dir);
        assert_eq!(memories.len(), 2);
        assert_eq!(memories[0].name, "bare");
        assert_eq!(memories[1].name, "use-fmt-script");
        assert_eq!(memories[1].description, "run scripts/fmt.sh");
        assert_eq!(memories[1].kind, "feedback");
        assert_eq!(frontmatter_field("body only", "name"), None);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn anchors_turn_stale_when_their_code_changes() {
        use super::{check_anchors, parse_anchors, Freshness};
        fn hasher(root: &Path, path: &str, symbol: Option<&str>) -> Option<String> {
            let text = fs::read_to_string(root.join(path)).ok()?;
            let wanted = symbol.map_or_else(
                || text.clone(),
                |s| {
                    text.lines()
                        .find(|l| l.contains(s))
                        .unwrap_or("")
                        .to_string()
                },
            );
            (!wanted.is_empty()).then(|| format!("{:x}", wanted.len()))
        }
        let root = temp_dir("anchor-root");
        let dir = temp_dir("anchor-mem");
        fs::write(root.join("lib.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();
        let memory = dir.join("m.md");
        fs::write(&memory, "---\nname: m\nmetadata:\n  type: project\n  anchors: lib.rs#alpha, lib.rs\n---\n\nbody\n").unwrap();
        // First sight: fingerprints are recorded in the file.
        assert_eq!(check_anchors(&memory, &root, hasher), Freshness::Fresh);
        let saved = fs::read_to_string(&memory).unwrap();
        let anchors = parse_anchors(&frontmatter_field(&saved, "anchors").unwrap());
        assert!(anchors.iter().all(|a| a.hash.is_some()), "{saved}");
        assert!(saved.contains("  anchors: lib.rs#alpha@"), "{saved}");
        // The code changes: stale.
        fs::write(root.join("lib.rs"), "fn alpha(x: u8) {}\nfn beta() {}\n").unwrap();
        assert!(
            matches!(check_anchors(&memory, &root, hasher), Freshness::Stale(why) if why.contains("lib.rs#alpha changed"))
        );
        // The symbol goes away.
        fs::write(root.join("lib.rs"), "fn beta() {}\n").unwrap();
        assert!(
            matches!(check_anchors(&memory, &root, hasher), Freshness::Stale(why) if why.contains("no longer exists"))
        );
        fs::remove_dir_all(root).ok();
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn index_ranks_dormant_memories_last() {
        use super::{rank_index, Activity, ACTIVITY_FILE};
        let dir = temp_dir("rank");
        let root = temp_dir("rank-root");
        let mut activity = Activity {
            tick: 100,
            ..Activity::default()
        };
        activity.used.insert("old.md".to_string(), 10);
        activity.used.insert("new.md".to_string(), 99);
        fs::write(
            dir.join(ACTIVITY_FILE),
            serde_json::to_string(&activity).unwrap(),
        )
        .unwrap();
        let index =
            "- [Old](old.md) — old\n- [New](new.md) — new\n- [Fresh](fresh.md) — never seen\n";
        let ranked = rank_index(index, &dir, Some(&root));
        let lines: Vec<&str> = ranked.lines().collect();
        assert_eq!(lines[0], "- [New](new.md) — new");
        assert_eq!(lines[1], "- [Fresh](fresh.md) — never seen");
        assert!(
            lines[2].starts_with("- [Old](old.md) — old (dormant: not used in 90 sessions)"),
            "{ranked}"
        );
        fs::remove_dir_all(dir).ok();
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn memory_lives_in_enes_home_even_when_claude_code_is_installed() {
        let _env = crate::test_env_lock();
        let base = std::env::temp_dir().join(format!("ene-memory-home-{}", std::process::id()));
        let ene = base.join("ene");
        let claude = base.join("claude");
        fs::create_dir_all(&claude).expect("claude home");
        let original = std::env::var_os("ENE_CONFIG_HOME");
        let original_claude = std::env::var_os("CLAUDE_CONFIG_DIR");
        std::env::set_var("ENE_CONFIG_HOME", &ene);
        std::env::set_var("CLAUDE_CONFIG_DIR", &claude);
        let dir = memory_dir(&std::env::current_dir().expect("cwd"));
        match original {
            Some(value) => std::env::set_var("ENE_CONFIG_HOME", value),
            None => std::env::remove_var("ENE_CONFIG_HOME"),
        }
        match original_claude {
            Some(value) => std::env::set_var("CLAUDE_CONFIG_DIR", value),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
        fs::remove_dir_all(&base).ok();
        assert!(dir.starts_with(ene.join("projects")), "{}", dir.display());
        assert!(!dir.starts_with(&claude));
    }

    #[test]
    fn memory_paths_are_recognized_without_escapes() {
        let _env = crate::test_env_lock();
        let cwd = std::env::current_dir().expect("cwd");
        let dir = memory_dir(&cwd);
        let inside = dir.join("note.md").display().to_string();
        assert!(is_memory_path(&inside));
        let escape = dir.join("..").join("..").join("x.md").display().to_string();
        assert!(!is_memory_path(&escape));
        assert!(!is_memory_path("src/lib.rs"));
    }

    #[test]
    fn a_renamed_project_keeps_its_memories() {
        let _env = crate::test_env_lock();
        let base = tempfile::tempdir().expect("tempdir");
        let base = base.path().canonicalize().unwrap();
        let original = std::env::var_os("ENE_CONFIG_HOME");
        std::env::set_var("ENE_CONFIG_HOME", base.join("home"));
        let save = |project: &std::path::Path, name: &str| {
            let dir = memory_dir(project);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("{name}.md")), name).unwrap();
            fs::write(
                dir.join("MEMORY.md"),
                format!("- [{name}]({name}.md) — x\n"),
            )
            .unwrap();
        };
        let names = |project: &std::path::Path| {
            let mut names: Vec<_> = super::list_memories(&memory_dir(project))
                .into_iter()
                .map(|memory| memory.name)
                .collect();
            names.sort();
            names
        };
        // Used from a folder below the project's root.
        let (old, new) = (base.join("old"), base.join("new"));
        fs::create_dir_all(old.join(".git")).unwrap();
        fs::create_dir_all(old.join("sub")).unwrap();
        save(&old, "first");
        crate::project_rename::tests::save_session_of(&old.join("sub"), &old.join("sub"));
        fs::rename(&old, &new).unwrap();
        super::record_session(&new.join("sub"));
        let moved = names(&new);
        // Renamed again, and used before ene could bring them along.
        let newest = base.join("newest");
        crate::project_rename::tests::save_session_of(&new, &new);
        fs::rename(&new, &newest).unwrap();
        save(&newest, "second");
        super::record_session(&newest);
        let merged = names(&newest);
        let index = fs::read_to_string(memory_dir(&newest).join("MEMORY.md")).unwrap();
        // A copy of a project that still exists takes nothing.
        let copy = base.join("copy");
        crate::project_rename::tests::save_session_of(&copy, &newest);
        super::record_session(&copy);
        let (copied, kept) = (names(&copy), names(&newest));
        match original {
            Some(value) => std::env::set_var("ENE_CONFIG_HOME", value),
            None => std::env::remove_var("ENE_CONFIG_HOME"),
        }
        assert_eq!(moved, ["first"]);
        assert_eq!(merged, ["first", "second"]);
        assert!(index.contains("first.md") && index.contains("second.md"));
        assert!(copied.is_empty());
        assert_eq!(kept, ["first", "second"]);
    }

    #[test]
    fn sharing_moves_a_memory_with_its_index_line() {
        let root = tempfile::tempdir().expect("tempdir");
        let (from, to) = (root.path().join("p"), root.path().join("shared"));
        fs::create_dir_all(&from).unwrap();
        fs::write(
            from.join("kali.md"),
            "---\nname: kali\ndescription: d\n---\n\nbody\n",
        )
        .unwrap();
        fs::write(
            from.join("MEMORY.md"),
            "- [Kali](kali.md) — box\n- [Other](o.md) — x\n",
        )
        .unwrap();
        super::move_memory(&from, &to, "kali").expect("moved");
        assert!(to.join("kali.md").is_file() && !from.join("kali.md").exists());
        assert_eq!(
            fs::read_to_string(to.join("MEMORY.md")).unwrap(),
            "- [Kali](kali.md) — box\n"
        );
        assert_eq!(
            fs::read_to_string(from.join("MEMORY.md")).unwrap(),
            "- [Other](o.md) — x\n"
        );
        assert!(super::move_memory(&from, &to, "kali").is_err());
    }

    #[test]
    fn only_old_empty_project_folders_are_removed() {
        let root = tempfile::tempdir().expect("tempdir");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 60 * 60);
        for name in ["empty", "used", "current", "fresh"] {
            let dir = root.path().join(name).join("memory");
            fs::create_dir_all(&dir).unwrap();
            if name == "used" {
                fs::write(dir.join("MEMORY.md"), "- x\n").unwrap();
            }
            if name != "fresh" {
                fs::File::open(&dir).unwrap().set_modified(old).unwrap();
            }
        }
        super::remove_empty_projects(root.path(), &root.path().join("current/memory"));
        assert!(!root.path().join("empty").exists());
        for kept in ["used", "current", "fresh"] {
            assert!(root.path().join(kept).join("memory").is_dir(), "{kept}");
        }
    }
}
