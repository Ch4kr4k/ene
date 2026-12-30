//! `sandbox.filesystem.ask`: paths a sandboxed command cannot open until the
//! user allows it.
//!
//! They are masked in the sandbox (opening one fails with "Permission
//! denied"). A command that names one asks before it runs. One that reaches
//! a path in another way fails first; the question comes then, and the
//! model is told to run the command again. It is not rerun by itself, since
//! what it did before failing would happen twice.

use std::collections::BTreeSet;
use std::env;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::sandbox::{expand_home_path, SandboxRequest, SandboxStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathAnswer {
    Once,
    Session,
    No,
}

/// Asks whether a command (second argument) may open a path (first).
type Asker = Box<dyn Fn(&Path, &str) -> PathAnswer + Send + Sync>;

static ASKER: OnceLock<Asker> = OnceLock::new();
/// Paths allowed for the session, and for the next command only.
static SESSION: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
static NEXT: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Sets who answers. Without one the paths stay closed.
pub fn set_asker(asker: impl Fn(&Path, &str) -> PathAnswer + Send + Sync + 'static) {
    let _ = ASKER.set(Box::new(asker));
}

/// The existing paths among `entries`, symlinks resolved, without those
/// inside another one.
pub(crate) fn resolve(entries: &[String], cwd: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = entries
        .iter()
        .filter_map(|entry| cwd.join(expand_home_path(entry)).canonicalize().ok())
        .filter(|path| path != Path::new("/"))
        .collect();
    paths.sort();
    paths.dedup();
    let all = paths.clone();
    paths.retain(|path| {
        !all.iter()
            .any(|other| other != path && path.starts_with(other))
    });
    paths
}

/// Before a command runs: opens the paths already allowed, and asks about
/// closed ones the command names.
pub(crate) fn before(command: &str, cwd: &Path, status: &mut SandboxStatus) {
    if !status.active || status.requested.ask.is_empty() {
        return;
    }
    let next = std::mem::take(&mut *NEXT.lock().unwrap_or_else(PoisonError::into_inner));
    for path in resolve(&status.requested.ask, cwd) {
        let allowed = next.contains(&path)
            || SESSION
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&path)
            || (names(command, &path, cwd) && ask(&path, command) != PathAnswer::No);
        if allowed {
            open(&mut status.requested, &path, cwd);
        }
    }
}

/// After a command failed: asks about a closed path its errors point to.
/// The note is for the model.
pub(crate) fn after(
    command: &str,
    stderr: &str,
    cwd: &Path,
    status: &SandboxStatus,
) -> Option<String> {
    if !status.active || status.requested.ask.is_empty() {
        return None;
    }
    let path = resolve(&status.requested.ask, cwd)
        .into_iter()
        .find(|path| denied(stderr, path))?;
    let shown = path.display();
    // It was asked about before the command ran, and refused.
    let answer = if names(command, &path, cwd) {
        PathAnswer::No
    } else {
        ask(&path, command)
    };
    if answer == PathAnswer::Once {
        NEXT.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.clone());
    }
    Some(if answer == PathAnswer::No {
        format!("[sandbox] The user has to allow commands to open {shown} (sandbox.filesystem.ask) and has not. Do not try to reach it another way; continue without it or ask the user.")
    } else {
        format!("[sandbox] The command could not open {shown}, but the user has allowed it now. Run the same command again if it is still needed.")
    })
}

fn ask(path: &Path, command: &str) -> PathAnswer {
    if crate::is_autonomous() {
        return PathAnswer::Once;
    }
    let answer = ASKER
        .get()
        .map_or(PathAnswer::No, |asker| asker(path, command));
    if answer == PathAnswer::Session {
        SESSION
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_path_buf());
    }
    answer
}

/// Takes `path` off the closed ones; with `hideSecrets` it may be hidden
/// for that reason too, so it is mounted back.
fn open(request: &mut SandboxRequest, path: &Path, cwd: &Path) {
    request
        .ask
        .retain(|entry| resolve(std::slice::from_ref(entry), cwd) != [path]);
    request.allow_read.push(path.to_string_lossy().into_owned());
}

/// Whether an error line says that `path`, or a file of that name, was
/// refused.
fn denied(stderr: &str, path: &Path) -> bool {
    let full = path.to_string_lossy();
    let name = path.file_name().map(|name| name.to_string_lossy());
    stderr
        .lines()
        .filter(|line| line.to_lowercase().contains("permission denied"))
        .any(|line| {
            contains_path(line, &full, true)
                || name
                    .as_deref()
                    .is_some_and(|name| contains_path(line, name, true))
        })
}

/// Whether `command` names `path`: in full, from the home folder, or from
/// the working directory.
fn names(command: &str, path: &Path, cwd: &Path) -> bool {
    if contains_path(command, &path.to_string_lossy(), false) {
        return true;
    }
    let home = env::var_os("HOME").map(PathBuf::from);
    if let Some(rest) = home.and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        let rest = rest.to_string_lossy();
        let prefixes = ["~/", "$HOME/", "${HOME}/", "\"$HOME\"/"];
        if prefixes
            .iter()
            .any(|prefix| contains_path(command, &format!("{prefix}{rest}"), false))
        {
            return true;
        }
    }
    path.strip_prefix(cwd)
        .is_ok_and(|rest| contains_path(command, &rest.to_string_lossy(), true))
}

/// `path` in `text` as a whole path: not the start of a longer name nor,
/// unless `anywhere`, the end of a longer path.
fn contains_path(text: &str, path: &str, anywhere: bool) -> bool {
    let in_name = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.');
    !path.is_empty()
        && text.match_indices(path).any(|(at, _)| {
            let before = text[..at].chars().next_back();
            let after = text[at + path.len()..].chars().next();
            let starts = !before.is_some_and(|ch| in_name(ch) || (!anywhere && ch == '/'));
            // "file." can end a sentence, "file.txt" is another file.
            starts && !after.is_some_and(in_name)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_names_a_path_in_any_usual_spelling() {
        let cwd = Path::new("/work/app");
        let env = Path::new("/work/app/.env");
        for command in ["cat .env", "cat ./.env", "cat '/work/app/.env'", "a<.env;b"] {
            assert!(names(command, env, cwd), "{command}");
        }
        for command in [
            "cat .env.example",
            "cat my.env",
            "ls",
            "cat /work/app/.envrc",
        ] {
            assert!(!names(command, env, cwd), "{command}");
        }
        assert!(names("ls /data/keys/a", Path::new("/data/keys"), cwd));
        assert!(!names("ls /old/data/keys", Path::new("/data/keys"), cwd));
    }

    #[test]
    fn only_a_refusal_of_that_path_counts() {
        let path = Path::new("/home/u/.aws/credentials");
        assert!(denied("cat: credentials: Permission denied", path));
        assert!(denied(
            "open /home/u/.aws/credentials: permission denied",
            path
        ));
        assert!(!denied("cat: other: Permission denied", path));
        assert!(!denied("cat: credentials: No such file", path));
    }
}
