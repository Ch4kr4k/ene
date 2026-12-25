//! What ene keeps outside a project's folder (auto memory, checkpoints) is
//! named after the folder's path, so a renamed project would lose it. The
//! sessions inside the folder record the path they were saved under; when
//! that path is gone, it is this project's old one. The same rule as
//! [`crate::SessionStore`]'s: a copy, whose original still exists, takes
//! nothing.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

/// Longest first line of a session file that is read.
const MAX_HEADER: u64 = 256 * 1024;

/// The paths `folder` had before, going by its sessions; the last used first.
#[must_use]
pub(crate) fn old_paths(folder: &Path) -> Vec<PathBuf> {
    let sessions = folder.join(".ene").join("sessions");
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    // The home folder's holds the sessions of every project.
    if real(&sessions) == real(&crate::session_control::global_sessions_root()) {
        return Vec::new();
    }
    let own = crate::session_control::workspace_fingerprint(folder);
    let mut files: Vec<_> = fs::read_dir(&sessions)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name() != own.as_str())
        .filter_map(|entry| fs::read_dir(entry.path()).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|path| Some((fs::metadata(&path).ok()?.modified().ok()?, path)))
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    let mut old: Vec<PathBuf> = Vec::new();
    for (_, file) in files {
        if let Some(path) = recorded_workspace(&file) {
            let gone = matches!(path.try_exists(), Ok(false));
            if path.is_absolute() && gone && !old.contains(&path) {
                old.push(path);
            }
        }
    }
    old
}

fn recorded_workspace(session: &Path) -> Option<PathBuf> {
    let mut line = String::new();
    BufReader::new(File::open(session).ok()?.take(MAX_HEADER))
        .read_line(&mut line)
        .ok()?;
    let header: serde_json::Value = serde_json::from_str(&line).ok()?;
    header.get("workspace_root")?.as_str().map(PathBuf::from)
}

/// `old` without the end `below`, the part of the path under the project's
/// root: the root's own old path.
pub(crate) fn old_root(old: &Path, below: &Path) -> Option<PathBuf> {
    if !old.ends_with(below) {
        return None;
    }
    old.ancestors()
        .nth(below.components().count())
        .map(Path::to_path_buf)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Leaves in `folder` a session saved when its path was `old`.
    pub(crate) fn save_session_of(folder: &Path, old: &Path) {
        let dir = folder
            .join(".ene/sessions")
            .join(crate::session_control::workspace_fingerprint(old));
        fs::create_dir_all(&dir).unwrap();
        let header = serde_json::json!({"type": "session_meta", "workspace_root": old});
        fs::write(dir.join("session-1.jsonl"), format!("{header}\n")).unwrap();
    }

    #[test]
    fn only_a_path_that_is_gone_is_an_old_one() {
        let base = tempfile::tempdir().unwrap();
        let (old, new) = (base.path().join("old"), base.path().join("new"));
        save_session_of(&new, &old);
        assert_eq!(old_paths(&new), vec![old.clone()]);
        fs::create_dir(&old).unwrap();
        assert!(old_paths(&new).is_empty(), "a copy");
    }

    #[test]
    fn the_root_is_found_from_a_folder_below_it() {
        let root = |old: &str, below: &str| old_root(Path::new(old), Path::new(below));
        assert_eq!(root("/a/old/sub/x", "sub/x"), Some("/a/old".into()));
        assert_eq!(root("/a/old", ""), Some("/a/old".into()));
        assert_eq!(root("/a/old/other", "sub"), None);
    }
}
