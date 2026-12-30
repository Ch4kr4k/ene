//! Where the harness is (`docs/harness-hooks.md`): the directory with its
//! hooks and skills, and the log of what a turn used of them.

use std::io::Write;
use std::path::{Path, PathBuf};

pub const HARNESS_DIR_ENV: &str = "ENE_HARNESS_DIR";
pub const HARNESS_LOG_ENV: &str = "ENE_HARNESS_LOG";

/// The directory `ENE_HARNESS_DIR` or the user setting `harnessDir` names.
#[must_use]
pub fn harness_dir() -> Option<PathBuf> {
    std::env::var_os(HARNESS_DIR_ENV)
        .map(PathBuf::from)
        .filter(|dir| !dir.as_os_str().is_empty())
        .or_else(|| crate::read_user_setting("harnessDir").map(PathBuf::from))
}

/// The harness's own skills, `<harness>/skills/<name>/SKILL.md`.
#[must_use]
pub fn harness_skills_dir() -> Option<PathBuf> {
    harness_dir()
        .map(|dir| dir.join("skills"))
        .filter(|dir| dir.is_dir())
}

/// The file of the harness skill `name`.
#[must_use]
pub fn harness_skill(name: &str) -> Option<PathBuf> {
    // One folder name, so that nothing outside the harness can be named.
    let plain = Path::new(name).file_name()? == std::ffi::OsStr::new(name);
    let path = harness_skills_dir()?.join(name).join("SKILL.md");
    (plain && path.is_file()).then_some(path)
}

/// The JSON-lines file `ENE_HARNESS_LOG` names.
#[must_use]
pub fn harness_log() -> Option<PathBuf> {
    std::env::var_os(HARNESS_LOG_ENV).map(PathBuf::from)
}

/// Adds a line to the harness log. A log that cannot be written is no reason
/// to stop a turn.
pub fn append_harness_log(path: &Path, line: &serde_json::Value) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(format!("{line}\n").as_bytes());
    }
}
