//! Splits a shell line into the simple commands it runs, so that an allow
//! rule or a sandbox exception is judged against each of them. Unlike
//! [`crate::permissions::shell_command_segments`], which splits generously to
//! find anything dangerous, this keeps quotes, assignments and variables as
//! written, and gives up (`None`) on what it cannot follow: whoever asks must
//! then not grant anything.

/// One simple command, as written, without its redirections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SimpleCommand {
    pub text: String,
    /// Its output goes to a file other than `/dev/null`.
    pub writes_file: bool,
}

/// Deeper nesting is not followed.
const MAX_DEPTH: usize = 40;

/// The simple commands in `command`, also those inside `$(…)`, backquotes,
/// subshells and double quotes. `None` for an unclosed quote or bracket, a
/// here-document, `$'…'` or a `case`.
pub(crate) fn simple_commands(command: &str) -> Option<Vec<SimpleCommand>> {
    let mut parser = Parser {
        chars: command.chars().collect(),
        at: 0,
        depth: 0,
        found: Vec::new(),
    };
    parser.commands(None)?;
    Some(parser.found)
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    depth: usize,
    found: Vec<SimpleCommand>,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += 1;
        Some(c)
    }

    fn next_if(&mut self, wanted: char) -> bool {
        let found = self.peek() == Some(wanted);
        self.at += usize::from(found);
        found
    }

    /// Reads commands up to `end`, or to the end of the text without one.
    fn commands(&mut self, end: Option<char>) -> Option<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let mut text = String::new();
        let mut writes = false;
        loop {
            let Some(c) = self.next() else {
                if end.is_some() {
                    return None;
                }
                break;
            };
            if Some(c) == end {
                break;
            }
            match c {
                '\\' => {
                    let escaped = self.next()?;
                    if escaped != '\n' {
                        text.extend(['\\', escaped]);
                    }
                }
                '\'' => {
                    text.push(c);
                    loop {
                        let c = self.next()?;
                        text.push(c);
                        if c == '\'' {
                            break;
                        }
                    }
                }
                '"' => self.double_quoted(&mut text)?,
                '`' => {
                    self.commands(Some('`'))?;
                    text.push_str("``");
                }
                '$' => self.dollar(&mut text, false)?,
                '#' if text.is_empty() || text.ends_with(char::is_whitespace) => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                '(' => {
                    self.commands(Some(')'))?;
                    if !text.trim().is_empty() {
                        text.push_str("()");
                    }
                }
                // Not opened here, as in `case x in a) …`.
                ')' => return None,
                '&' if self.peek() == Some('>') => {}
                ';' | '\n' | '|' | '&' => self.finish(&mut text, &mut writes),
                '>' => {
                    writes |= self.redirects_to_a_file();
                    text.push(' ');
                }
                '<' => {
                    if self.next_if('<') {
                        if !self.next_if('<') {
                            return None;
                        }
                    } else {
                        self.next_if('&');
                    }
                    text.push('<');
                }
                _ => text.push(c),
            }
        }
        self.finish(&mut text, &mut writes);
        self.depth -= 1;
        Some(())
    }

    fn finish(&mut self, text: &mut String, writes_file: &mut bool) {
        let text = std::mem::take(text);
        let writes_file = std::mem::take(writes_file);
        let text = text.trim();
        if !text.is_empty() || writes_file {
            self.found.push(SimpleCommand {
                text: text.to_string(),
                writes_file,
            });
        }
    }

    /// After a `>`: whether it writes to a file. A copied descriptor
    /// (`2>&1`) and `/dev/null` do not, and are skipped.
    fn redirects_to_a_file(&mut self) -> bool {
        let mut start = self.at;
        while matches!(self.chars.get(start), Some('>' | '|')) {
            start += 1;
        }
        let copies = self.chars.get(start) == Some(&'&');
        start += usize::from(copies);
        while matches!(self.chars.get(start), Some(' ' | '\t')) {
            start += 1;
        }
        let end = (start..self.chars.len())
            .find(|&at| {
                self.chars[at].is_whitespace() || matches!(self.chars[at], ';' | '&' | '|' | ')')
            })
            .unwrap_or(self.chars.len());
        let target = self.chars[start..end].iter().collect::<String>();
        let descriptor = copies
            && !target.is_empty()
            && (target == "-" || target.chars().all(|c| c.is_ascii_digit()));
        if descriptor || target == "/dev/null" {
            self.at = end;
            return false;
        }
        self.at = start;
        true
    }

    /// After the opening `"`.
    fn double_quoted(&mut self, text: &mut String) -> Option<()> {
        text.push('"');
        loop {
            match self.next()? {
                '"' => {
                    text.push('"');
                    return Some(());
                }
                '\\' => {
                    text.push('\\');
                    text.push(self.next()?);
                }
                '`' => {
                    self.commands(Some('`'))?;
                    text.push_str("``");
                }
                '$' => self.dollar(text, true)?,
                c => text.push(c),
            }
        }
    }

    /// After a `$`.
    fn dollar(&mut self, text: &mut String, quoted: bool) -> Option<()> {
        text.push('$');
        match self.peek() {
            Some('(') => {
                self.at += 1;
                self.commands(Some(')'))?;
                text.push_str("()");
            }
            Some('{') => {
                self.at += 1;
                text.push('{');
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return None;
                }
                loop {
                    match self.next()? {
                        '}' => break,
                        '$' => self.dollar(text, quoted)?,
                        '`' => self.commands(Some('`'))?,
                        '\'' | '"' | '\\' => return None,
                        c => text.push(c),
                    }
                }
                self.depth -= 1;
                text.push('}');
            }
            Some('\'') if !quoted => return None,
            _ => {}
        }
        Some(())
    }
}

/// `text` without the shell keywords in front of the command; empty when
/// nothing is left that runs (`done`, `for x in a b`).
pub(crate) fn without_keywords(text: &str) -> &str {
    let mut text = text.trim();
    loop {
        let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        match word {
            "then" | "do" | "else" | "elif" | "if" | "while" | "until" | "!" | "{" | "time" => {
                text = rest.trim_start();
            }
            "done" | "fi" | "}" | "for" => return "",
            _ => return text,
        }
    }
}

/// Whether `text` is `prefix`, or starts with it as whole words.
pub(crate) fn starts_with_words(text: &str, prefix: &str) -> bool {
    text.strip_prefix(prefix).is_some_and(|rest| {
        rest.is_empty()
            || rest.starts_with(char::is_whitespace)
            || prefix.ends_with(|c: char| !c.is_alphanumeric() && c != '_')
    })
}

/// Variables that make a program load or run something else.
const LOADING_VARIABLES: &[&str] = &[
    "PATH",
    "ENV",
    "IFS",
    "HOME",
    "SHELL",
    "SHELLOPTS",
    "PS4",
    "PROMPT_COMMAND",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "XDG_CONFIG_HOME",
    "DOCKER_CONFIG",
];
const LOADING_VARIABLE_PREFIXES: &[&str] = &[
    "LD_", "DYLD_", "GIT_", "BASH", "PYTHON", "PERL", "RUBY", "NODE_",
];

/// `text` without the plain `NAME=value` words in front of it. An assignment
/// that could change what runs (`LD_PRELOAD=…`, `PATH=…`), or one with a
/// quoted value, stays.
pub(crate) fn without_assignments(mut text: &str) -> &str {
    while let Some((word, rest)) = text.split_once(char::is_whitespace) {
        let plain = word.split_once('=').is_some_and(|(name, value)| {
            name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !value.contains(['\'', '"', '\\'])
                && !LOADING_VARIABLES.contains(&name)
                && !LOADING_VARIABLE_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
        });
        if !plain {
            break;
        }
        text = rest.trim_start();
    }
    text
}

/// Whether `text` only shows or passes on text, so that it may stand next to
/// an allowed command: `git log | head`, `cd src && cargo test`.
pub(crate) fn is_harmless_companion(text: &str) -> bool {
    let mut words = text.split_whitespace();
    match words.next().unwrap_or_default() {
        "cd" | "pwd" | "echo" | "printf" | "true" | "false" | "head" | "tail" | "cat" | "wc"
        | "cut" | "tr" | "grep" | "ls" | "sleep" | "test" | "[" | "basename" | "dirname" => true,
        // Both can write a file, named with `-o` or as an argument.
        "sort" | "uniq" => words.all(|word| word.starts_with('-') && !word.contains('o')),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(command: &str) -> Option<Vec<String>> {
        simple_commands(command)
            .map(|found| found.into_iter().map(|command| command.text).collect())
    }

    #[test]
    fn lines_split_into_what_they_run() {
        for (line, wanted) in [
            ("git status", vec!["git status"]),
            (
                "git commit -m 'a; b' && ls",
                vec!["git commit -m 'a; b'", "ls"],
            ),
            (
                "git commit -m \"a $(evil x)\"",
                vec!["evil x", "git commit -m \"a $()\""],
            ),
            ("git log `evil`", vec!["evil", "git log ``"]),
            ("(git a; evil) | b", vec!["git a", "evil", "b"]),
            ("diff <(evil) x", vec!["evil", "diff <() x"]),
            ("X=rm; $X docker ps", vec!["X=rm", "$X docker ps"]),
            ("a 2>&1 | b # c; d", vec!["a 2", "b"]),
            ("echo ${A:-$(evil)}", vec!["evil", "echo ${A:-$()}"]),
            ("a\nb & c", vec!["a", "b", "c"]),
        ] {
            assert_eq!(
                texts(line),
                Some(wanted.into_iter().map(str::to_string).collect()),
                "{line}"
            );
        }
    }

    #[test]
    fn what_cannot_be_followed_is_refused() {
        for line in [
            "git 'x",
            "git \"x",
            "git $(x",
            "cat <<E\nx\nE",
            "git $'x'",
            "case a in a) b;; esac",
            "git `x",
        ] {
            assert_eq!(texts(line), None, "{line}");
        }
        assert_eq!(texts(&"$(".repeat(5_000)), None);
    }

    #[test]
    fn writing_a_file_is_noticed() {
        let writes = |line: &str| {
            simple_commands(line)
                .unwrap()
                .iter()
                .any(|command| command.writes_file)
        };
        for line in [
            "a > b", "a >> b", "a >| b", "a &> b", "a 2>b", "> b", "a >&b",
        ] {
            assert!(writes(line), "{line}");
        }
        for line in [
            "a",
            "a >/dev/null 2>&1",
            "a &>/dev/null",
            "a < b",
            "a '>' b",
        ] {
            assert!(!writes(line), "{line}");
        }
    }
}
