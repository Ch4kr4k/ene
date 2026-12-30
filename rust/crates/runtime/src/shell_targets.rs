//! What a deleting shell command would delete, as full paths, so that the
//! approval prompt shows `rm -rf build` and `rm -rf /` apart.
//!
//! Whether a command needs approval is decided in `permissions`, from the
//! command itself. [`deletes_only_inside`] tells whether an approval of
//! deletions in the project covers a command.

use std::path::{Component, Path, PathBuf};

use crate::simple_commands::{is_harmless_companion, simple_commands};

/// Programs whose arguments are the files they delete or empty.
const DELETING: &[&str] = &["rm", "rmdir", "unlink", "shred", "truncate", "wipefs"];

/// Options of those programs that take the next word as their value.
const WITH_VALUE: &[&str] = &["-n", "-s", "-r", "--size", "--reference", "--iterations"];

/// One word of a command line.
#[derive(Debug, Default, Clone)]
struct Word {
    text: String,
    /// It has a `$variable` or `$(command)` in it: its value is not known.
    unknown: bool,
    /// Part of it was quoted, so a leading `~` may be literal.
    quoted: bool,
}

/// The commands of a shell line, as words with their quotes removed.
fn commands(line: &str) -> Vec<Vec<Word>> {
    let mut commands = vec![Vec::new()];
    let mut word: Option<Word> = None;
    let mut chars = line.chars().peekable();
    let mut quote = None;
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (None, '\'' | '"') => {
                quote = Some(ch);
                let word = word.get_or_insert_default();
                // `~/"a b"` still means the home folder.
                word.quoted |= word.text.is_empty();
            }
            (None | Some('"'), '\\') => {
                if let Some(next) = chars.next().filter(|next| *next != '\n') {
                    word.get_or_insert_default().text.push(next);
                }
            }
            (None, ';' | '&' | '|' | '\n' | '(' | ')') => {
                commands
                    .last_mut()
                    .expect("never empty")
                    .extend(word.take());
                commands.push(Vec::new());
            }
            (None, _) if ch.is_whitespace() => {
                commands
                    .last_mut()
                    .expect("never empty")
                    .extend(word.take());
            }
            _ => {
                let word = word.get_or_insert_default();
                word.unknown |= quote != Some('\'') && matches!(ch, '$' | '`');
                word.text.push(ch);
            }
        }
    }
    commands.last_mut().expect("never empty").extend(word);
    commands.retain(|command| !command.is_empty());
    commands
}

/// `path` with `.` and `..` taken out, links in its folder followed (not a
/// link at its end: `rm` deletes the link itself).
fn full_path(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                // `a/link/..` is the folder above what the link names.
                if let Ok(real) = clean.canonicalize() {
                    clean = real;
                }
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    match (clean.parent().map(Path::canonicalize), clean.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => clean,
    }
}

/// The full paths `command`, run in `cwd`, would delete or empty, one line
/// each. A path that depends on a variable is given as written, saying so.
/// Empty when the command deletes no files by name.
#[must_use]
pub fn deleted_paths(command: &str, cwd: &Path) -> Vec<String> {
    let mut folder = Some(cwd.to_path_buf());
    let mut found = Vec::new();
    for words in commands(command) {
        let name = |word: &Word| word.text.rsplit('/').next().unwrap_or_default().to_string();
        if words[0].text == "cd" {
            folder = match (words.get(1), &folder) {
                (Some(to), Some(from)) if !to.unknown && to.text != "-" => {
                    Some(from.join(crate::expand_home(&to.text)))
                }
                _ => None,
            };
            continue;
        }
        // Behind `sudo -u x`, `env`, `xargs`, …: the first deleting program.
        // `git rm` and `echo rm` are shown too; that only says more.
        let Some(at) = words
            .iter()
            .position(|word| DELETING.contains(&name(word).as_str()))
        else {
            continue;
        };
        let takes_values = name(&words[at]) != "rm";
        let mut options = true;
        let mut words = words[at + 1..].iter();
        while let Some(word) = words.next() {
            if options && word.text == "--" {
                options = false;
            } else if options && word.text.starts_with('-') && word.text.len() > 1 {
                // `rm -r` takes no value; `truncate -r file` does.
                if takes_values && WITH_VALUE.contains(&word.text.as_str()) {
                    words.next();
                }
            } else if word.text.contains(['<', '>']) {
                // A redirection, not a target.
                if word.text.ends_with(['<', '>']) {
                    words.next();
                }
            } else {
                found.push(describe(word, folder.as_deref()));
            }
        }
    }
    found.dedup();
    found
}

/// Whether `command`, run in `root`, does nothing but delete files below
/// `root` (`rm`, `rmdir`, `unlink`, next to commands that only show text), as
/// far as can be told for certain. Not when it names `root` itself, a `.git`
/// or everything in `root` by a wildcard, nor when a variable, a link or
/// anything else leaves a target open.
#[must_use]
pub fn deletes_only_inside(command: &str, root: &Path) -> bool {
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    if root.parent().is_none()
        || crate::expand_home("~")
            .canonicalize()
            .is_ok_and(|h| h == root)
    {
        return false;
    }
    let Some((folder, command)) = after_cd(command.trim(), &root) else {
        return false;
    };
    let Some(parts) = simple_commands(command) else {
        return false;
    };
    let mut deletes = false;
    for part in &parts {
        if part.writes_file {
            return false;
        }
        let words = commands(&part.text);
        let [words] = words.as_slice() else {
            return false;
        };
        match words[0].text.as_str() {
            "rm" | "rmdir" | "unlink" => {
                if !targets_are_inside(&words[1..], &folder, &root) {
                    return false;
                }
                deletes = true;
            }
            // Only at the start, where it is known to take effect.
            "cd" => return false,
            _ if is_harmless_companion(&part.text) => {}
            _ => return false,
        }
    }
    deletes
}

/// Takes `cd FOLDER &&` off the front of `command`: the folder the rest runs
/// in and the rest. `None` when that folder is not known or not in `root`.
fn after_cd<'a>(command: &'a str, root: &Path) -> Option<(PathBuf, &'a str)> {
    let Some(rest) = command.strip_prefix("cd ") else {
        return Some((root.to_path_buf(), command));
    };
    let (to, rest) = rest.split_once("&&")?;
    let to = to.trim();
    let plain = !to.is_empty()
        && !to.starts_with('-')
        && to
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'));
    // `cd x` may go elsewhere with CDPATH.
    let elsewhere = !to.starts_with(['/', '.']) && std::env::var_os("CDPATH").is_some();
    if !plain || elsewhere {
        return None;
    }
    let folder = root.join(to).canonicalize().ok()?;
    (folder.is_dir() && folder.starts_with(root)).then_some((folder, rest))
}

fn targets_are_inside(words: &[Word], folder: &Path, root: &Path) -> bool {
    let mut options = true;
    let mut targets = 0;
    for word in words {
        let text = word.text.as_str();
        if options && text == "--" {
            options = false;
        } else if options && text.len() > 1 && text.starts_with('-') {
            let known = matches!(text, "--recursive" | "--force" | "--verbose" | "--dir")
                || text[1..].chars().all(|c| "rRfivdI".contains(c));
            if !known {
                return false;
            }
        } else if word.unknown || !target_is_inside(word, folder, root) {
            return false;
        } else {
            targets += 1;
        }
    }
    targets > 0
}

fn target_is_inside(word: &Word, folder: &Path, root: &Path) -> bool {
    let is_wild = |text: &str| text.contains(['*', '?', '[']);
    // `{a,/b}` is several paths, and `~x` another user's home.
    if word.text.is_empty()
        || word.text.contains(['{', '}'])
        || (word.text.starts_with('~') && (word.quoted || !word.text.starts_with("~/")))
    {
        return false;
    }
    let path = folder.join(crate::expand_home(&word.text));
    let full = full_path(&path);
    // Its folder must exist, or links in it were not followed.
    let Some(parent) = full.parent().and_then(|parent| parent.canonicalize().ok()) else {
        return false;
    };
    // `link/` can mean what the link points to.
    if word.text.ends_with(['/', '.']) && full.is_symlink() {
        return false;
    }
    let Ok(below) = full.strip_prefix(root) else {
        return false;
    };
    let names = below
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>();
    let Some(last) = names.last() else {
        return false;
    };
    parent.starts_with(root)
        && !names.iter().any(|name| name == ".git")
        && !names[..names.len() - 1].iter().any(|name| is_wild(name))
        // A wildcard right in the project could be all of it; `.g*` a `.git`.
        && !(is_wild(last) && (names.len() == 1 || last.starts_with('.')))
}

fn describe(word: &Word, folder: Option<&Path>) -> String {
    if word.unknown {
        return format!("{} (depends on a variable or command)", word.text);
    }
    let path = if word.quoted {
        PathBuf::from(&word.text)
    } else {
        crate::expand_home(&word.text)
    };
    match folder {
        _ if path.is_absolute() => full_path(&path).display().to_string(),
        Some(folder) => full_path(&folder.join(path)).display().to_string(),
        None => format!("{} (in a folder that is not known)", word.text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletions_are_shown_as_full_paths() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let at = |rest: &str| cwd.join(rest).display().to_string();
        let paths = |command: &str| deleted_paths(command, &cwd);
        assert_eq!(paths("rm -rf ./build"), [at("build")]);
        assert_eq!(paths("rm -rf /"), ["/"]);
        assert_eq!(paths("rm -rf build /"), [at("build"), "/".to_string()]);
        assert_eq!(
            paths("cd sub && rm -f a 'b c'"),
            [at("sub/a"), at("sub/b c")]
        );
        assert_eq!(paths("sudo rm -r a/../b 2>/dev/null"), [at("b")]);
        assert_eq!(paths("make; rm -- -x"), [at("-x")]);
        assert_eq!(paths("truncate -s 0 log"), [at("log")]);
        assert_eq!(paths("rm build/*.o"), [at("build/*.o")]);
        assert!(paths("rm -rf \"$DIR\"/x")[0].contains("depends on a variable"));
        assert!(paths("cd $X && rm -rf y")[0].contains("not known"));
        assert!(paths("cargo build").is_empty());
        assert!(!paths("rm -rf ~")[0].contains('~'));
    }

    #[test]
    #[cfg(unix)]
    fn a_link_to_another_folder_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::os::unix::fs::symlink("real", root.join("link")).unwrap();
        assert_eq!(
            deleted_paths("rm -rf link/x link", &root),
            [
                root.join("real/x").display().to_string(),
                root.join("link").display().to_string()
            ]
        );
    }

    #[test]
    fn a_quoted_name_in_the_home_folder_is_shown_there() {
        let cwd = tempfile::tempdir().unwrap();
        let shown = &deleted_paths("rm ~/\"a b\"", cwd.path())[0];
        assert!(!shown.contains('~'), "{shown}");
        assert!(!shown.starts_with(cwd.path().to_str().unwrap()), "{shown}");
    }

    #[test]
    #[cfg(unix)]
    fn only_deletions_surely_inside_the_project_count() {
        let outside = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["old/sub", "build", ".git/hooks", "a b"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("old/a.txt"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        let inside = |command: &str| deletes_only_inside(command, &root);
        let full = root.display();
        for command in [
            "rm old/a.txt",
            "rm -rf old",
            "rm -r old build/ 'a b'",
            "rm -fr ./old/../build 2>/dev/null",
            "rm -rf build/*.o",
            "rm -- -x",
            "rm link",
            "rmdir old/sub && ls",
            "echo cleaning; rm -rf old",
            "cd old && rm a.txt",
            &format!("rm -rf {full}/old"),
            &format!("cd {full}/old && rm -rf sub && ls"),
        ] {
            assert!(inside(command), "{command}");
        }
        for command in [
            "ls",
            "rm",
            "rm -rf .",
            "rm -rf ..",
            "rm -rf ./",
            "rm -rf *",
            "rm -rf ./*",
            "rm -rf .g*",
            "rm -rf old/.*",
            "rm -rf */sub",
            "rm -rf /",
            "rm -rf ~",
            "rm -rf ~/x",
            "rm -rf ~/\"x\"",
            "rm -rf ~root/x",
            "rm -rf old ../x",
            "rm -rf old /etc",
            "rm -rf old/../..",
            "rm -rf .git",
            "rm .git/hooks/x",
            "rm -rf link/x",
            "rm -rf link/",
            "rm -rf $DIR",
            "rm -rf old/$X",
            "rm -rf \"$(pwd)\"",
            "rm -rf {old,/etc}",
            "rm -rf missing/x",
            "sudo rm -rf old",
            "rm -rf old; python x.py",
            "rm -rf old && git reset --hard",
            "find old -delete",
            "rm -rf old > ../log",
            "rmdir -p old/sub",
            "(cd old); rm -rf ../x",
            "cd old | rm -rf ../x",
            "cd old; rm a.txt",
            "cd .. && rm -rf x",
            "cd missing && rm -rf x",
            "cd $X && rm -rf x",
            "cd old && cd .. && rm -rf build",
            "xargs rm < list",
            "rm -rf 'old",
        ] {
            assert!(!inside(command), "{command}");
        }
        assert!(!deletes_only_inside("rm -rf etc", Path::new("/")));
    }
}
