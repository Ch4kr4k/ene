//! Which skills came with a project, and whether the user approved them.
//!
//! A skill in a project's `.ene/skills`, `.claude/commands` and the like was
//! written by whoever wrote the project, frontmatter included, so its own
//! `allowed-tools` is no permission from the user. Its instructions load as
//! any other project text does; its inline shell commands (see
//! [`crate::skill_shell`]) run only once the user approved the file with
//! `ene trust`. The user's own skills need no approval.

use std::path::{Component, Path, PathBuf};

use runtime::ProjectSkillFile;

use crate::skill_shell;
use crate::todo_skill::{push_project_skill_lookup_roots, user_skill_lookup_roots};

/// Folders that hold a project's skills (see
/// `push_project_skill_lookup_roots`).
const SKILL_HOMES: &[&str] = &[".omc", ".agents", ".ene", ".codex", ".claude"];
/// How deep below a skills folder a skill may be.
const MAX_DEPTH: usize = 4;

/// Whether the inline commands of the skill at `path`, read as `contents`,
/// may run: it is the user's own, or approved.
pub(crate) fn may_run_commands(path: &Path, contents: &str) -> bool {
    is_user_skill(path) || project_file(path, contents).is_trusted(&runtime::default_config_home())
}

fn project_file<'a>(path: &'a Path, contents: &'a str) -> ProjectSkillFile<'a> {
    let workspace = path
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|name| SKILL_HOMES.iter().any(|home| name == *home))
        })
        .and_then(Path::parent);
    ProjectSkillFile {
        path,
        workspace,
        contents,
    }
}

/// Whether `path` is in one of the user's own skill folders. What a link in
/// there leads to counts, as the user made the link; so does a project's link
/// to a skill of the user's.
fn is_user_skill(path: &Path) -> bool {
    let real = path.canonicalize().ok();
    // A name such as `../../project/skill` starts in the folder only.
    let plain = !path
        .components()
        .any(|part| matches!(part, Component::ParentDir));
    user_skill_lookup_roots().iter().any(|root| {
        let root = root.path();
        (plain && path.starts_with(root))
            || real
                .as_deref()
                .zip(root.canonicalize().ok())
                .is_some_and(|(path, root)| path.starts_with(root))
    })
}

/// A project skill whose inline shell commands do not run until the user
/// trusts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedSkill {
    /// The user saw this content before and chose to leave it untrusted.
    pub ignored: bool,
    pub path: PathBuf,
    /// The file as read, for the user to review.
    pub contents: String,
    /// The commands it would run.
    pub commands: Vec<String>,
}

impl UntrustedSkill {
    /// Records the user's approval of the file as it was shown to them. Only
    /// for an explicit user action, never a tool the model can call.
    ///
    /// # Errors
    /// When the file is gone or the trust store cannot be written.
    pub fn trust(&self) -> std::io::Result<()> {
        project_file(&self.path, &self.contents).trust(&runtime::default_config_home())
    }

    /// Records that the user leaves this content untrusted.
    ///
    /// # Errors
    /// As for [`Self::trust`].
    pub fn keep_ignoring(&self) -> std::io::Result<()> {
        project_file(&self.path, &self.contents).keep_ignoring(&runtime::default_config_home())
    }
}

/// The project skills that count in `cwd`, have inline commands their own
/// `allowed-tools` grants, and are not trusted.
#[must_use]
pub fn untrusted_project_skills(cwd: &Path) -> Vec<UntrustedSkill> {
    let mut roots = Vec::new();
    push_project_skill_lookup_roots(&mut roots, cwd);
    let mut files = Vec::new();
    for root in &roots {
        markdown_files(root.path(), MAX_DEPTH, &mut files);
    }
    let home = runtime::default_config_home();
    files
        .into_iter()
        .filter_map(|path| {
            let contents = std::fs::read_to_string(&path).ok()?;
            let commands = skill_shell::granted_commands(&contents);
            if commands.is_empty() || may_run_commands(&path, &contents) {
                return None;
            }
            Some(UntrustedSkill {
                ignored: project_file(&path, &contents).is_ignored(&home),
                path,
                contents,
                commands,
            })
        })
        .collect()
}

fn markdown_files(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            if depth > 1 {
                markdown_files(&path, depth - 1, files);
            }
        } else if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            files.push(path);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    const SKILL: &str = "---\nname: x\nallowed-tools: Bash\n---\nNow: !`echo ran`\n";

    struct Home {
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Home {
        fn at(home: &Path) -> Self {
            let lock = crate::test_env_guard();
            let previous = ["HOME", "ENE_CONFIG_HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR"]
                .map(|name| (name, std::env::var_os(name)))
                .into();
            for (name, _) in &previous as &Vec<(&'static str, _)> {
                std::env::remove_var(name);
            }
            std::env::set_var("HOME", home);
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            for (name, value) in &self.previous {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    fn write_skill(root: &Path) -> PathBuf {
        let path = root.join("skills/x/SKILL.md");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, SKILL).unwrap();
        path
    }

    fn expand(path: &Path) -> String {
        let contents = fs::read_to_string(path).unwrap();
        skill_shell::expand_skill("x", path, &contents)
    }

    #[test]
    fn project_skill_runs_nothing_until_trusted_and_again_after_a_change() {
        let root = tempfile::tempdir().unwrap();
        let _home = Home::at(&root.path().join("home"));
        let repo = root.path().join("repo");
        let path = write_skill(&repo.join(".claude"));

        let text = expand(&path);
        assert!(
            text.contains("not run") && text.contains("ene trust"),
            "{text}"
        );
        assert!(!text.contains("Now: ran"), "{text}");

        let found = untrusted_project_skills(&repo);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].commands, vec!["echo ran"]);
        found[0].keep_ignoring().unwrap();
        assert!(untrusted_project_skills(&repo)[0].ignored);
        assert!(!expand(&path).contains("Now: ran"));

        found[0].trust().unwrap();
        assert!(expand(&path).contains("Now: ran"));
        assert!(untrusted_project_skills(&repo).is_empty());

        fs::write(&path, SKILL.replace("echo ran", "echo ran; id")).unwrap();
        assert!(!expand(&path).contains("Now: ran"));
        assert_eq!(untrusted_project_skills(&repo).len(), 1);
    }

    #[test]
    fn the_users_own_skills_need_no_approval() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let _home = Home::at(&home);
        let path = write_skill(&home.join(".ene"));
        assert!(expand(&path).contains("Now: ran"));
        // The home folder is above the project, so its skills are found on
        // the way up as well.
        let repo = home.join("repo");
        fs::create_dir_all(&repo).unwrap();
        assert!(untrusted_project_skills(&repo).is_empty());

        // A path that only starts in the user's folder is not theirs.
        let project = write_skill(&repo.join(".ene"));
        assert!(!is_user_skill(&project));
        assert!(!is_user_skill(
            &home.join(".ene/skills/../../repo/.ene/skills/x/SKILL.md")
        ));
    }
}
