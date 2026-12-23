//! ene used to be called claw. This keeps what was set up under the old name
//! working: `CLAW_*` variables are read as `ENE_*`, and `.claw` folders and
//! `.claw.json` files become `.ene` and `.ene.json` the first time ene runs
//! where they are. Nothing is ever overwritten.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const NAMES: [(&str, &str); 4] = [
    (".claw", ".ene"),
    (".claw.json", ".ene.json"),
    (".clawd-todos.json", ".ene-todos.json"),
    (".clawd-agents", ".ene-agents"),
];
const TRUST_FILE: &str = "trusted-project-configs.json";

/// Call first thing in `main`, before any other thread runs. Returns what
/// was moved, one line each.
pub fn adopt() -> Vec<String> {
    let renamed: Vec<_> = std::env::vars_os()
        .filter_map(|(name, value)| Some((new_variable(name.to_str()?)?, value)))
        .filter(|(name, _)| std::env::var_os(name).is_none())
        .collect();
    for (name, value) in renamed {
        std::env::set_var(name, value);
    }
    let mut notes = Vec::new();
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return notes;
    };
    if std::env::var_os("ENE_CONFIG_HOME").is_none() {
        adopt_home(&home, &mut notes);
        adopt_dot_config(&home, &mut notes);
    }
    if let Ok(cwd) = std::env::current_dir() {
        // The project's folder and those above it, below the home folder.
        for dir in cwd
            .ancestors()
            .take_while(|dir| *dir != home && dir.starts_with(&home))
        {
            adopt_project(dir, &mut notes);
        }
    }
    notes
}

fn new_variable(name: &str) -> Option<String> {
    let rest = name
        .strip_prefix("CLAW_")
        .or_else(|| name.strip_prefix("CLAWD_"))?;
    Some(format!("ENE_{rest}"))
}

/// Whether `old` is there under its own name and `new` is free.
fn movable(old: &Path, new: &Path) -> bool {
    new.symlink_metadata().is_err()
        && old
            .symlink_metadata()
            .is_ok_and(|meta| !meta.file_type().is_symlink())
}

/// `~/.config/claw` becomes `~/.config/ene`, with a link like `~/.claw`'s.
fn adopt_dot_config(home: &Path, notes: &mut Vec<String>) {
    let config = home.join(".config");
    let (old, new) = (config.join("claw"), config.join("ene"));
    if movable(&old, &new) && std::fs::rename(&old, &new).is_ok() {
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink("ene", &old);
        notes.push("moved ~/.config/claw to ~/.config/ene (the old path still works)".to_string());
    }
}

/// `~/.claw` becomes `~/.ene`; a link keeps the old path working for
/// scripts and skills that name it.
fn adopt_home(home: &Path, notes: &mut Vec<String>) {
    let (old, new) = (home.join(".claw"), home.join(".ene"));
    if !movable(&old, &new) || std::fs::rename(&old, &new).is_err() {
        return;
    }
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(".ene", &old);
    // Project files trusted under their old names stay trusted: the store
    // also holds a digest of each file's contents.
    let trust = new.join(TRUST_FILE);
    if let Ok(text) = std::fs::read_to_string(&trust) {
        let text = text
            .replace("/.claw.json\"", "/.ene.json\"")
            .replace("/.claw/", "/.ene/");
        let _ = std::fs::write(&trust, text);
    }
    notes.push("moved ~/.claw to ~/.ene (the old path still works)".to_string());
}

fn adopt_project(dir: &Path, notes: &mut Vec<String>) {
    for (old_name, new_name) in NAMES {
        let (old, new) = (dir.join(old_name), dir.join(new_name));
        if !movable(&old, &new) {
            continue;
        }
        // Files under version control are the project's to rename.
        if tracked_by_git(dir, old_name) {
            notes.push(format!(
                "{} is in git, so it was not renamed; ene reads {new_name}",
                old.display()
            ));
        } else if std::fs::rename(&old, &new).is_ok() {
            repair_worktrees(dir, &new.join("worktrees"));
            notes.push(format!("moved {} to {new_name}", old.display()));
        }
    }
}

/// Git records where linked worktrees are; tells it they moved.
fn repair_worktrees(repo: &Path, worktrees: &Path) {
    let moved: Vec<PathBuf> = std::fs::read_dir(worktrees)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.join(".git").is_file())
        .collect();
    if !moved.is_empty() {
        let _ = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["worktree", "repair"])
            .args(moved)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn tracked_by_git(dir: &Path, name: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["ls-files", "--", name])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|output| !output.stdout.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ene-legacy-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn old_variables_map_to_new_ones() {
        assert_eq!(new_variable("CLAW_THEME").as_deref(), Some("ENE_THEME"));
        assert_eq!(
            new_variable("CLAWD_TODO_STORE").as_deref(),
            Some("ENE_TODO_STORE")
        );
        assert_eq!(new_variable("CLAUDE_CONFIG_DIR"), None);
    }

    #[test]
    fn the_home_folder_moves_once_and_stays_reachable() {
        let home = temp("home");
        fs::create_dir_all(home.join(".claw/sessions")).unwrap();
        fs::write(
            home.join(".claw").join(TRUST_FILE),
            r#"{"/p/.claw.json":"d1","/p/.claw/settings.json":"d2"}"#,
        )
        .unwrap();
        let mut notes = Vec::new();
        adopt_home(&home, &mut notes);
        assert_eq!(notes.len(), 1);
        assert!(home.join(".ene/sessions").is_dir());
        assert_eq!(
            fs::read_to_string(home.join(".ene").join(TRUST_FILE)).unwrap(),
            r#"{"/p/.ene.json":"d1","/p/.ene/settings.json":"d2"}"#
        );
        #[cfg(unix)]
        assert!(home.join(".claw/sessions").is_dir());
        adopt_home(&home, &mut notes);
        assert_eq!(notes.len(), 1);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn the_dot_config_folder_moves_but_never_over_another() {
        let home = temp("dot-config");
        fs::create_dir_all(home.join(".config/claw")).unwrap();
        fs::write(home.join(".config/claw/settings.json"), "{}").unwrap();
        let mut notes = Vec::new();
        adopt_dot_config(&home, &mut notes);
        assert!(home.join(".config/ene/settings.json").is_file());
        #[cfg(unix)]
        assert!(home.join(".config/claw/settings.json").is_file());
        adopt_dot_config(&home, &mut notes);
        assert_eq!(notes.len(), 1);

        let other = temp("dot-config-both");
        fs::create_dir_all(other.join(".config/claw")).unwrap();
        fs::create_dir_all(other.join(".config/ene")).unwrap();
        adopt_dot_config(&other, &mut notes);
        assert_eq!(notes.len(), 1);
        for dir in [home, other] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_project_moves_unless_something_is_in_the_way() {
        let dir = temp("project");
        fs::create_dir_all(dir.join(".claw")).unwrap();
        fs::write(dir.join(".claw.json"), "old").unwrap();
        fs::write(dir.join(".ene.json"), "new").unwrap();
        let mut notes = Vec::new();
        adopt_project(&dir, &mut notes);
        assert!(dir.join(".ene").is_dir() && !dir.join(".claw").exists());
        assert_eq!(fs::read_to_string(dir.join(".ene.json")).unwrap(), "new");
        assert_eq!(fs::read_to_string(dir.join(".claw.json")).unwrap(), "old");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn linked_worktrees_still_work_after_the_move() {
        let dir = temp("worktree");
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).to_string()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&["worktree", "add", "-q", ".claw/worktrees/side"]);
        adopt_project(&dir, &mut Vec::new());
        let list = git(&["worktree", "list", "--porcelain"]);
        assert!(list.contains(".ene/worktrees/side"), "{list}");
        assert!(!list.contains("prunable"), "{list}");
        let _ = fs::remove_dir_all(dir);
    }
}
