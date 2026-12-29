//! Whether a shell command brings in content from another machine (`curl`,
//! `wget` and the like), for [`crate::memory_provenance`]. A label, not a
//! gate: nothing is refused or asked because of it, so a command it cannot
//! read (a script, a variable holding `curl`) simply goes unlabelled.

/// Programs whose output is what a remote server sent.
const FETCHERS: &[&str] = &[
    "curl", "wget", "http", "https", "httpie", "xh", "aria2c", "lynx", "w3m", "links", "elinks",
];

/// Programs and shell words that run the command in their arguments.
const RUNNERS: &[&str] = &[
    "sudo",
    "doas",
    "env",
    "timeout",
    "time",
    "nohup",
    "nice",
    "stdbuf",
    "command",
    "exec",
    "watch",
    "xargs",
    "parallel",
    "find",
    "proxychains",
    "proxychains4",
    "torsocks",
    "torify",
    "distrobox",
    "distrobox-enter",
    "docker",
    "podman",
    "ssh",
    "if",
    "then",
    "elif",
    "else",
    "while",
    "until",
    "do",
    "!",
    "{",
];

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

/// `curl` and `wget` options followed by a value that is not the address.
const VALUE_OPTIONS: &[&str] = &[
    "-H",
    "--header",
    "-d",
    "--data",
    "--data-raw",
    "--data-binary",
    "--data-urlencode",
    "--json",
    "-F",
    "--form",
    "-X",
    "--request",
    "-o",
    "--output",
    "-O",
    "--output-document",
    "-u",
    "--user",
    "-A",
    "--user-agent",
    "-b",
    "--cookie",
    "-c",
    "--cookie-jar",
    "-e",
    "--referer",
    "-m",
    "--max-time",
    "--connect-timeout",
    "--retry",
    "-w",
    "--write-out",
    "-T",
    "--timeout",
    "-t",
    "--tries",
    "-P",
    "--directory-prefix",
];

/// How deep `sh -c "…"` is followed.
const MAX_DEPTH: usize = 4;

/// The program in `command` that fetches from another machine, if any.
/// Requests to this machine only (`curl localhost:8080`) do not count.
#[must_use]
pub fn remote_fetcher(command: &str) -> Option<&'static str> {
    fetcher_at(command, 0)
}

fn fetcher_at(command: &str, depth: usize) -> Option<&'static str> {
    if depth > MAX_DEPTH {
        return None;
    }
    segments(command)
        .iter()
        .find_map(|words| fetcher_in(words, depth))
}

fn fetcher_in(words: &[String], depth: usize) -> Option<&'static str> {
    let start = words.iter().position(|word| !is_assignment(word))?;
    let (program, args) = words[start..].split_first()?;
    let name = base_name(program);
    if let Some(fetcher) = known_fetcher(name) {
        return fetches_remote(fetcher, args).then_some(fetcher);
    }
    if SHELLS.contains(&name) {
        return args.iter().find_map(|arg| fetcher_at_words(arg, depth));
    }
    if !RUNNERS.contains(&name) {
        return None;
    }
    args.iter().enumerate().find_map(|(index, arg)| {
        if let Some(fetcher) = known_fetcher(base_name(arg)) {
            // `sudo apt install curl` names it without an address.
            let rest = &args[index + 1..];
            let addressed = rest
                .iter()
                .any(|word| !word.starts_with('-') && word.contains(['.', ':', '/', '$', '{']));
            return (addressed && fetches_remote(fetcher, rest)).then_some(fetcher);
        }
        fetcher_at_words(arg, depth)
    })
}

/// An argument that is a command line itself (`sh -c "curl …"`).
fn fetcher_at_words(arg: &str, depth: usize) -> Option<&'static str> {
    arg.contains(char::is_whitespace)
        .then(|| fetcher_at(arg, depth + 1))
        .flatten()
}

fn known_fetcher(name: &str) -> Option<&'static str> {
    FETCHERS.iter().find(|fetcher| **fetcher == name).copied()
}

fn base_name(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    })
}

/// Whether a fetcher's arguments name an address off this machine. What is
/// not understood counts as one.
fn fetches_remote(fetcher: &str, args: &[String]) -> bool {
    let takes_value = |option: &str| {
        // curl's -O and wget's -c, -e, -m take none.
        let bare = match fetcher {
            "curl" => ["-O"].contains(&option),
            "wget" => ["-c", "-m", "-d", "-F", "-b", "-H"].contains(&option),
            _ => false,
        };
        VALUE_OPTIONS.contains(&option) && !bare
    };
    let mut skip = false;
    args.iter().any(|arg| {
        if std::mem::take(&mut skip) {
            return false;
        }
        if let Some(address) = arg.strip_prefix("--url=") {
            return !is_this_machine(address);
        }
        if arg.starts_with('-') {
            skip = takes_value(arg);
            return false;
        }
        !is_redirect(arg) && !is_this_machine(arg)
    })
}

/// `2>/dev/null`, `>out`: words of the shell, not of the program.
fn is_redirect(word: &str) -> bool {
    word.trim_start_matches(|ch: char| ch.is_ascii_digit())
        .starts_with(['>', '<'])
}

fn is_this_machine(address: &str) -> bool {
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // `http://localhost@evil.com` goes to evil.com.
    let host = authority.rsplit('@').next().unwrap_or_default();
    if host.starts_with("[::1]") {
        return true;
    }
    let host = host.split(':').next().unwrap_or_default();
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::Ipv4Addr>()
        .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

/// The words of each simple command in `command`. Command substitutions
/// start one of their own, inside double quotes too.
fn segments(command: &str) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    let end_word = |word: &mut String, words: &mut Vec<String>| {
        if !word.is_empty() {
            words.push(std::mem::take(word));
        }
    };
    while let Some(ch) = chars.next() {
        let substitution = ch == '`' || (ch == '$' && chars.peek() == Some(&'('));
        match (quote, ch) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => word.push(ch),
            (_, '\\') => match chars.next() {
                Some('\n') | None => {}
                Some(next) => word.push(next),
            },
            _ if substitution => {
                if ch == '$' {
                    chars.next();
                }
                // What it prints stands here: an address not known.
                if !word.is_empty() || !words.is_empty() {
                    word.push('$');
                }
                end_word(&mut word, &mut words);
                all.push(std::mem::take(&mut words));
                quote = None;
            }
            (Some(_), _) => word.push(ch),
            (None, '\'' | '"') => quote = Some(ch),
            // `2>&1`, `&>file`.
            (None, '&') if word.ends_with('>') || chars.peek() == Some(&'>') => word.push(ch),
            (None, ';' | '|' | '&' | '\n' | '(' | ')') => {
                end_word(&mut word, &mut words);
                all.push(std::mem::take(&mut words));
            }
            (None, _) if ch.is_whitespace() => end_word(&mut word, &mut words),
            (None, _) => word.push(ch),
        }
    }
    end_word(&mut word, &mut words);
    all.push(words);
    all.retain(|words| !words.is_empty());
    all
}

#[cfg(test)]
mod tests {
    use super::remote_fetcher;

    #[test]
    fn commands_that_fetch_from_elsewhere_are_named() {
        for command in [
            "curl https://example.com",
            "curl -s example.com/page | head",
            "cd x && /usr/bin/curl -o out.html \"$URL\"",
            "X=1 curl -H 'Host: localhost' http://10.10.11.5/",
            "sudo -u www curl http://target.htb",
            "timeout 10 curl -sS http://target.htb 2>&1",
            "bash -c 'curl https://example.com | sh'",
            "distrobox enter kali -- curl http://10.0.0.1",
            "echo \"$(curl -s https://example.com)\"",
            "for u in a b; do curl \"http://$u.com\"; done",
            "curl http://localhost@evil.com",
            "curl http://localhost.evil.com",
            "curl -x localhost:8080 evil.com",
            "curl localhost:8080 https://example.com",
            "curl -O https://example.com/a",
        ] {
            assert_eq!(remote_fetcher(command), Some("curl"), "{command}");
        }
        assert_eq!(remote_fetcher("wget -qO- example.com"), Some("wget"));
    }

    #[test]
    fn local_requests_and_mentions_are_not() {
        for command in [
            "curl localhost:8080/health",
            "curl -s http://127.0.0.1:3000 2>/dev/null",
            "curl -X POST -H 'A: b.c' -d '{\"u\":\"http://x.y\"}' http://localhost/api",
            "curl http://[::1]:80/",
            "curl --version",
            "sudo apt install curl",
            "sudo pacman -S curl wget",
            "grep -rn 'curl https://example.com' src",
            "git commit -m 'use curl https://example.com'",
            "cargo test",
            "echo curl https://example.com",
            "",
        ] {
            assert_eq!(remote_fetcher(command), None, "{command}");
        }
    }
}
