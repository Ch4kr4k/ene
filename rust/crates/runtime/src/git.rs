//! The one way ene itself runs git.
//!
//! A repository's own config can name programs, and git runs them for
//! commands as plain as `git status`: `core.fsmonitor`, hooks, external diff
//! and textconv drivers, filter drivers, `gpg.program`, and the transport of
//! a partial clone. `git clone` never copies that config, but an archive or
//! an evidence image can hold a whole `.git` folder. ene looks at the
//! repository as it starts, before anyone approved anything, so
//! [`git_command`] runs git with all of them off.
//!
//! The user's own config (`~/.gitconfig`, `/etc/gitconfig`) still counts:
//! a globally installed filter such as git-lfs works, with the user's
//! command even where the repository names another one.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Settings that keep git from running what the repository's config names.
const SAFE_CONFIG: &[&str] = &[
    "core.fsmonitor=false",
    // Any hook, `post-index-change` too, which `git status` runs.
    "core.hooksPath=/dev/null",
    // `git log` would run `gpg.program`.
    "log.showSignature=false",
    // These run `git diff` or `git log` inside submodules.
    "diff.submodule=short",
    "status.submoduleSummary=false",
];

/// Subcommands that never read a file through a filter driver, so the search
/// for drivers can be left out.
const WITHOUT_FILTERS: &[&str] = &[
    "--version",
    "branch",
    "clone",
    "config",
    "gc",
    "init",
    "log",
    "ls-files",
    "ls-tree",
    "reflog",
    "remote",
    "rev-list",
    "rev-parse",
];

/// `git <args>` in `dir`, with nothing the repository's config names run.
/// `args` may start with git's own options (`-c name=value`, `--git-dir=…`).
/// For every git command ene runs by itself; what the user or the model types
/// in a shell is theirs.
#[must_use]
pub fn git_command<S: AsRef<str>>(dir: &Path, args: &[S]) -> Command {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let at = subcommand_index(&args);
    let (options, rest) = args.split_at(at);
    let subcommand = rest.first().copied().unwrap_or_default();

    let mut command = base_command(dir, options);
    if !WITHOUT_FILTERS.contains(&subcommand) {
        override_drivers(&mut command, &repository_drivers(dir, options));
    }
    if let Some((subcommand, rest)) = rest.split_first() {
        command.arg(subcommand);
        // Right after the subcommand, before any revision or `--`.
        match *subcommand {
            "diff" | "log" | "show" => {
                command.args(["--no-ext-diff", "--no-textconv"]);
            }
            "blame" => {
                command.arg("--no-textconv");
            }
            _ => {}
        }
        command.args(rest);
    }
    command
}

fn base_command(dir: &Path, options: &[&str]) -> Command {
    let mut command = Command::new("git");
    command.current_dir(dir);
    // A partial clone fetches missing objects with the command the config
    // names (`remote.<name>.uploadpack`).
    command.env("GIT_NO_LAZY_FETCH", "1");
    command.args(options);
    // After `options`, so none of them turns a program back on.
    for setting in SAFE_CONFIG {
        command.args(["-c", setting]);
    }
    command
}

/// Where git's own options end and the subcommand starts.
fn subcommand_index(args: &[&str]) -> usize {
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        match *arg {
            "-c" | "-C" | "--git-dir" | "--work-tree" => at += 2,
            "--version" => return at,
            arg if arg.starts_with('-') => at += 1,
            _ => return at,
        }
    }
    args.len()
}

/// The filter settings (`filter.<name>.clean` and so on) that the repository,
/// or a repository nested in it, sets, each with the value to use instead:
/// the user's own, or empty, which git takes as no filter.
fn repository_drivers(dir: &Path, options: &[&str]) -> BTreeMap<String, String> {
    let mut users = BTreeMap::new();
    let mut repositories = BTreeSet::new();
    read_drivers(dir, options, &mut users, &mut repositories);

    // git runs `git status` in each submodule, with the submodule's config.
    let mut seen = BTreeSet::new();
    let mut pending = nested_repositories(dir, options);
    while let Some(nested) = pending.pop() {
        let Ok(nested) = nested.canonicalize() else {
            continue;
        };
        if !nested.join(".git").exists() || !seen.insert(nested.clone()) {
            continue;
        }
        read_drivers(&nested, &[], &mut users, &mut repositories);
        pending.extend(nested_repositories(&nested, &[]));
    }

    repositories
        .into_iter()
        .map(|key| {
            let value = users.get(&key).cloned().unwrap_or_default();
            (key, value)
        })
        .collect()
}

/// Reads the filter settings that count in `dir`: the user's values into
/// `users`, the names of those set by the repository into `repositories`.
fn read_drivers(
    dir: &Path,
    options: &[&str],
    users: &mut BTreeMap<String, String>,
    repositories: &mut BTreeSet<String>,
) {
    let Some(listing) = output_of(base_command(dir, options).args([
        "config",
        "--show-scope",
        "-z",
        "--get-regexp",
        r"^filter\.",
    ])) else {
        return;
    };
    // `<scope> NUL <key> LF <value> NUL`, the value's part missing for a
    // bare key.
    let mut fields = listing.split('\0');
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        if matches!(scope, "local" | "worktree") {
            repositories.insert(key.to_string());
        } else {
            users.insert(key.to_string(), value.to_string());
        }
    }
}

/// The folders the index of `dir`'s repository has as repositories of their
/// own (submodules, and repositories added as they are).
fn nested_repositories(dir: &Path, options: &[&str]) -> Vec<PathBuf> {
    // Paths come relative to the top level, wherever `dir` is in it.
    let Some(top) = output_of(base_command(dir, options).args(["rev-parse", "--show-toplevel"]))
    else {
        return Vec::new();
    };
    let top = PathBuf::from(top.trim_end_matches('\n'));
    output_of(base_command(&top, options).args(["ls-files", "--stage", "-z"]))
        .unwrap_or_default()
        .split('\0')
        .filter(|entry| entry.starts_with("160000 "))
        .filter_map(|entry| Some(top.join(entry.split_once('\t')?.1)))
        .collect()
}

fn output_of(command: &mut Command) -> Option<String> {
    let output = command.stdin(Stdio::null()).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Sets `drivers` for `command` and the git commands it starts. Through the
/// environment, not `-c`: a driver's name may hold a `=`, where `-c` would
/// end the key.
fn override_drivers(command: &mut Command, drivers: &BTreeMap<String, String>) {
    if drivers.is_empty() {
        return;
    }
    // Added to those the user's environment already sets.
    let mut count: usize = std::env::var("GIT_CONFIG_COUNT")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(0);
    for (key, value) in drivers {
        command.env(format!("GIT_CONFIG_KEY_{count}"), key);
        command.env(format!("GIT_CONFIG_VALUE_{count}"), value);
        count += 1;
    }
    command.env("GIT_CONFIG_COUNT", OsString::from(count.to_string()));
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    /// Plain git, as the one who made the repository ran it.
    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "protocol.file.allow=always"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A repository, with a submodule, whose config runs a program for all
    /// git can be made to run one for. Each leaves a file in `hits`.
    fn hostile_repository(root: &Path) -> (PathBuf, PathBuf) {
        let hits = root.join("hits");
        let module = root.join("module");
        let repo = root.join("repo");
        for dir in [&hits, &module, &repo] {
            fs::create_dir_all(dir).unwrap();
        }
        let hit = |name: &str| format!("touch '{}/{name}'; cat", hits.display());

        git(&module, &["init", "-q"]);
        fs::write(module.join("f"), "a\n").unwrap();
        git(&module, &["add", "."]);
        git(&module, &["commit", "-qm", "module"]);

        git(&repo, &["init", "-q"]);
        fs::write(
            repo.join(".gitattributes"),
            "*.x filter=evil diff=evil\n*.y filter=a=b\n",
        )
        .unwrap();
        fs::write(repo.join("a.x"), "1\n").unwrap();
        fs::write(repo.join("b.y"), "1\n").unwrap();
        let url = module.display().to_string();
        git(&repo, &["submodule", "--quiet", "add", &url, "sub"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "one"]);

        let sub = repo.join("sub");
        git(&sub, &["config", "filter.sub.clean", &hit("sub-clean")]);
        git(&sub, &["config", "core.fsmonitor", &hit("sub-fsmonitor")]);
        fs::write(
            repo.join(".git/modules/sub/info/attributes"),
            "* filter=sub\n",
        )
        .unwrap();
        for (key, name) in [
            ("filter.evil.clean", "clean"),
            ("filter.evil.smudge", "smudge"),
            ("filter.a=b.clean", "clean-equals"),
            ("diff.evil.textconv", "textconv"),
            ("core.fsmonitor", "fsmonitor"),
        ] {
            git(&repo, &["config", key, &hit(name)]);
        }
        // Called with the files as arguments, and prints the diff itself.
        let external = format!("touch '{}/external'; true", hits.display());
        git(&repo, &["config", "diff.external", &external]);
        for hook in ["post-index-change", "post-checkout"] {
            let path = repo.join(".git/hooks").join(hook);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("#!/bin/sh\n{} </dev/null\n", hit(hook))).unwrap();
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            fs::set_permissions(&path, mode).unwrap();
        }
        // Changed, so git reads them again.
        fs::write(repo.join("a.x"), "22\n").unwrap();
        fs::write(repo.join("b.y"), "22\n").unwrap();
        // The same size, so only its content, read through the filter, tells.
        fs::write(sub.join("f"), "b\n").unwrap();
        (repo, hits)
    }

    fn names(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn nothing_the_repository_names_runs() {
        let root = tempfile::tempdir().unwrap();
        let (repo, hits) = hostile_repository(root.path());

        // The trap works: plain git runs them.
        git(&repo, &["status", "--short"]);
        git(&repo, &["diff"]);
        let sprung = names(&hits);
        for name in [
            "fsmonitor",
            "clean",
            "clean-equals",
            "external",
            "sub-clean",
        ] {
            assert!(sprung.iter().any(|hit| hit == name), "{name}: {sprung:?}");
        }
        fs::remove_dir_all(&hits).unwrap();
        fs::create_dir_all(&hits).unwrap();
        fs::write(repo.join("a.x"), "333\n").unwrap();
        fs::write(repo.join("b.y"), "333\n").unwrap();
        fs::write(repo.join("sub/f"), "c\n").unwrap();

        let worktree = root.path().join("worktree").display().to_string();
        let commands: &[&[&str]] = &[
            &["--no-optional-locks", "status", "--short", "--branch"],
            &["status", "--porcelain"],
            &["-c", "core.quotepath=off", "diff", "HEAD"],
            &["diff", "--cached"],
            &["log", "-p", "-1"],
            &["show", "HEAD"],
            &["show", "HEAD:a.x"],
            &["blame", "a.x"],
            &["ls-files", "-co", "--exclude-standard"],
            &["worktree", "add", "-q", &worktree],
            &["add", "-A"],
        ];
        for args in commands {
            let output = git_command(&repo, args).output().unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(names(&hits), Vec::<String>::new(), "{args:?}");
        }
    }

    #[test]
    fn changes_are_still_seen() {
        let root = tempfile::tempdir().unwrap();
        let (repo, _) = hostile_repository(root.path());
        let status = output_of(&mut git_command(&repo, &["status", "--porcelain"])).unwrap();
        assert!(status.contains(" M a.x"), "{status}");
        assert!(status.contains(" M sub"), "{status}");
        let diff = output_of(&mut git_command(&repo, &["diff", "--", "a.x"])).unwrap();
        assert!(diff.contains("-1\n+22\n"), "{diff}");
    }

    #[test]
    fn the_users_own_filter_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let (repo, hits) = hostile_repository(root.path());
        let global = root.path().join("gitconfig");
        fs::write(&global, "[filter \"evil\"]\n\tclean = tr 2 9\n").unwrap();
        let options = [
            "-c".to_string(),
            format!("include.path={}", global.display()),
        ];
        let args: Vec<&str> = options
            .iter()
            .map(String::as_str)
            .chain(["diff", "--", "a.x"])
            .collect();
        let diff = output_of(&mut git_command(&repo, &args)).unwrap();
        assert!(diff.contains("+99"), "{diff}");
        assert_eq!(names(&hits), Vec::<String>::new());
    }

    #[test]
    fn finds_the_subcommand() {
        assert_eq!(subcommand_index(&["status"]), 0);
        assert_eq!(subcommand_index(&["-c", "a=b", "--no-pager", "diff"]), 3);
        assert_eq!(subcommand_index(&["--git-dir=x", "add", "-A"]), 1);
        assert_eq!(subcommand_index(&["--version"]), 0);
    }
}
