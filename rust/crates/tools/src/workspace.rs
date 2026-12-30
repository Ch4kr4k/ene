//! Where the tools may work: the workspace and its extra roots, and the
//! permission a path needs.

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn classify_file_path_permission(path: &str, allow_missing: bool) -> PermissionMode {
    if path_within_current_workspace(path, allow_missing) {
        PermissionMode::WorkspaceWrite
    } else {
        PermissionMode::DangerFullAccess
    }
}

pub(crate) fn classify_read_path_permission(path: &str, allow_missing: bool) -> PermissionMode {
    // Saved long tool output (see runtime::tool_spill) is read like the
    // workspace: the model was told to read it there.
    if path_within_current_workspace(path, allow_missing) || runtime::is_spill_path(path) {
        PermissionMode::ReadOnly
    } else {
        PermissionMode::DangerFullAccess
    }
}

pub(crate) fn classify_glob_permission(input: &GlobSearchInputValue) -> PermissionMode {
    let base_allowed = input
        .path
        .as_deref()
        .is_none_or(|path| path_within_current_workspace(path, false));
    let pattern_allowed = path_within_current_workspace(&input.pattern, true);
    if base_allowed && pattern_allowed {
        PermissionMode::ReadOnly
    } else {
        PermissionMode::DangerFullAccess
    }
}

pub(crate) fn classify_grep_permission(input: &GrepSearchInput) -> PermissionMode {
    if input.path.as_deref().is_none_or(|path| {
        path_within_current_workspace(path, false) || runtime::is_spill_path(path)
    }) {
        PermissionMode::ReadOnly
    } else {
        PermissionMode::DangerFullAccess
    }
}

pub(crate) fn path_within_current_workspace(path: &str, allow_missing: bool) -> bool {
    workspace_root_for(path, allow_missing).is_some()
}

/// Workspace root containing `path`: the current directory, or a directory
/// added with `/add-dir`. `None` if the path is outside all of them.
pub(crate) fn workspace_root_for(path: &str, allow_missing: bool) -> Option<PathBuf> {
    let trimmed = path.trim_matches(|ch: char| {
        matches!(
            ch,
            '"' | '\'' | '`' | ',' | ';' | ')' | '(' | '[' | ']' | '{' | '}'
        )
    });
    if looks_like_windows_absolute_path(trimmed) {
        return None;
    }

    let cwd = std::env::current_dir().ok()?;
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    let candidate = PathBuf::from(trimmed);
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        cwd.join(candidate)
    };

    let resolved = if allow_missing {
        absolute
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .map(|parent| parent.join(absolute.file_name().unwrap_or_default()))
            .unwrap_or(absolute)
    } else {
        match absolute.canonicalize() {
            Ok(path) => path,
            Err(_) => absolute,
        }
    };

    if resolved.starts_with(&cwd) {
        return Some(cwd);
    }
    additional_workspace_roots()
        .into_iter()
        .find(|root| resolved.starts_with(root))
}

/// Root to enforce the workspace boundary against for a file tool call: the
/// workspace containing `path`, or `/` for paths outside every workspace.
/// Whether such a call may run at all is decided by the permission policy
/// before the tool executes (writes outside the workspace need approval).
pub(crate) fn tool_workspace(path: &str, allow_missing: bool) -> Result<PathBuf, String> {
    Ok(workspace_root_for(path, allow_missing).unwrap_or_else(|| PathBuf::from("/")))
}

/// Expands a leading `~` in the path-like fields of a tool input, so
/// `~/notes.txt` means the home directory rather than a folder named `~`.
pub(crate) fn expand_home_in_paths(input: &Value) -> Value {
    let mut input = input.clone();
    if let Value::Object(fields) = &mut input {
        for key in [
            "path",
            "file_path",
            "filePath",
            "filename",
            "notebook_path",
            "pattern",
        ] {
            if let Some(Value::String(value)) = fields.get_mut(key) {
                if value == "~" || value.starts_with("~/") {
                    *value = runtime::expand_home(value).display().to_string();
                }
            }
        }
    }
    input
}

pub(crate) fn additional_roots_store() -> &'static Mutex<Vec<PathBuf>> {
    static ROOTS: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    ROOTS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Directories added with `/add-dir`. File tools treat paths inside them like
/// paths inside the current workspace when classifying permissions.
#[must_use]
pub fn additional_workspace_roots() -> Vec<PathBuf> {
    additional_roots_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Adds a directory to the workspace roots. Returns the canonical path.
pub fn add_workspace_root(path: &Path) -> Result<PathBuf, String> {
    let canonical = path
        .canonicalize()
        .map_err(|error| format!("cannot add {}: {error}", path.display()))?;
    if !canonical.is_dir() {
        return Err(format!("not a directory: {}", canonical.display()));
    }
    let mut roots = additional_roots_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !roots.contains(&canonical) {
        roots.push(canonical.clone());
    }
    Ok(canonical)
}

/// Check if a path is within the current workspace.
pub(crate) fn is_within_workspace(path: &str) -> bool {
    let trimmed = path.trim_matches(|ch: char| {
        matches!(
            ch,
            '"' | '\'' | '`' | ',' | ';' | ')' | '(' | '[' | ']' | '{' | '}'
        )
    });
    if looks_like_windows_absolute_path(trimmed) {
        return false;
    }

    let path = PathBuf::from(trimmed);

    // Reject any parent-directory traversal. Callers never need `..` to refer
    // to files inside the workspace, and `..` defeats both checks below: the
    // relative branch only inspects the leading component, and the absolute
    // branch's `canonicalize()` silently falls back to the literal `..` path
    // when the target does not exist yet (e.g. a file about to be created).
    // Returning false here is the safe direction: it classifies the command as
    // requiring full-access permission rather than workspace-write.
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return false;
    }

    // If path is absolute, check if it starts with CWD
    if path.is_absolute() {
        if let Ok(cwd) = std::env::current_dir() {
            let cwd = cwd.canonicalize().unwrap_or(cwd);
            let resolved = path.canonicalize().unwrap_or(path);
            return resolved.starts_with(&cwd);
        }
    }

    // Relative paths are assumed to be within workspace
    !path.starts_with("/") && !path.starts_with("\\") && !path.starts_with("..")
}

/// Check if command has dangerous paths (outside workspace).
pub(crate) fn has_dangerous_paths(command: &str) -> bool {
    // Look for absolute paths
    let tokens: Vec<&str> = command.split_whitespace().collect();
    let cwd = std::env::current_dir()
        .ok()
        .map(|cwd| cwd.canonicalize().unwrap_or(cwd));

    for token in tokens {
        let token = token.trim_matches(|ch: char| {
            matches!(
                ch,
                '"' | '\'' | '`' | ',' | ';' | ')' | '(' | '[' | ']' | '{' | '}'
            )
        });
        // Skip flags/options
        if token.starts_with('-') {
            continue;
        }

        if token.contains('$') {
            return true;
        }

        if looks_like_windows_absolute_path(token) {
            return true;
        }

        // Check for absolute paths
        if token.starts_with('/') || token.starts_with("~/") {
            // Check if it's within CWD
            let path =
                PathBuf::from(token.replace('~', &std::env::var("HOME").unwrap_or_default()));
            if let Some(cwd) = cwd.as_ref() {
                let resolved = path.canonicalize().unwrap_or(path);
                if !resolved.starts_with(cwd) {
                    return true; // Path outside workspace
                }
            }
        }

        // Check for parent directory traversal that escapes workspace
        if token.contains("../..") || token.starts_with("../") && !token.starts_with("./") {
            return true;
        }

        if let Some(cwd) = cwd.as_ref() {
            if token.starts_with('.') || token.contains('/') || Path::new(token).exists() {
                let candidate = if Path::new(token).is_absolute() {
                    PathBuf::from(token)
                } else {
                    cwd.join(token)
                };
                if let Ok(canonical) = candidate.canonicalize() {
                    if !canonical.starts_with(cwd) {
                        return true;
                    }
                }
            }
        }
    }

    false
}

pub(crate) fn looks_like_windows_absolute_path(token: &str) -> bool {
    let bytes = token.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\'))
        || token.starts_with(r"\\")
}

#[cfg(test)]
mod workspace_traversal_guard_tests {
    use super::is_within_workspace;

    #[test]
    fn rejects_parent_traversal_components() {
        // Leading and embedded `..` must both be rejected (was previously a hole
        // because only the leading component was inspected).
        assert!(!is_within_workspace("../secrets"));
        assert!(!is_within_workspace("src/../../etc/passwd"));
        assert!(!is_within_workspace("a/b/../../../etc/crontab"));
    }

    #[test]
    fn allows_plain_relative_paths() {
        assert!(is_within_workspace("src/main.rs"));
        assert!(is_within_workspace("Cargo.toml"));
    }
}
