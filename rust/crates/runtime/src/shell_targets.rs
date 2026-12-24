//! What a deleting shell command would delete, as full paths, so that the
//! approval prompt shows `rm -rf build` and `rm -rf /` apart.
//!
//! Only for showing: whether a command needs approval is decided in
//! `permissions`, from the command itself.

use std::path::{Component, Path, PathBuf};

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
                word.get_or_insert_default().quoted = true;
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
}
