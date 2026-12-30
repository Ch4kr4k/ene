//! Rules-of-Engagement scope guardrail. When an engagement file is present,
//! ene refuses a command that reaches a target outside the authorised scope —
//! so an autonomous run cannot stray off the hosts you are allowed to touch.
//!
//! Config: `$ENE_CONFIG_HOME/engagement.json` (else `~/.ene/engagement.json`)
//! and/or a project `./.ene/engagement.json`; their `allow`/`deny` lists are
//! merged. With no file, there is no engagement and nothing is enforced.
//!
//! ```json
//! { "allow": ["10.49.128.0/24", "*.lab.internal"], "deny": ["10.49.128.1"] }
//! ```
//!
//! Two rules, so the guard constrains attacks without blocking the agent's own
//! tooling (fetching from GitHub, pip, apt):
//! - **deny** applies to *every* command: one that names a denied host is
//!   refused, also when the name stands alone (`curl forbidden.example`).
//! - **allow** applies only to commands that invoke a recognised offensive or
//!   scanning tool (nmap, hydra, sqlmap, ssh, …); their targets must be in
//!   scope. `git`/`curl`/`pip` to an out-of-scope host are not blocked.
//!
//! In an attack command every word that looks like a hostname counts as a
//! target, and names are not resolved: with a scope written only as addresses,
//! `nmap box.example` is refused even if its address is in scope. Add the
//! hostname or `*.domain` to `allow`. A file name with a dot (`-oN scan.txt`)
//! looks the same and is refused too; written as a path (`./scan.txt`) it is
//! not taken for a host.
//!
//! This is best-effort, over the targets visible as literals in the command;
//! it is not a kernel boundary. It does not see:
//! - targets in shell variables or command output (`nmap $HOST`);
//! - targets read from a file (`nmap -iL targets.txt`) or by a script;
//! - bare names inside a flag (`--url=host.example`) or a comma list, and in
//!   attack commands names without a dot (`nmap fileserver`), unless denied;
//! - IPv6: literals and CIDRs are not matched (known follow-up).
//!
//! The hard boundary is the sandbox's `isolate_network`, which cuts a command
//! off from the network altogether (only while the sandbox is on).

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;

/// A loaded engagement. Absent (`Engagement::load` returns `None`) means no
/// engagement file, so nothing is enforced.
pub struct Engagement {
    allow: Vec<Rule>,
    deny: Vec<Rule>,
}

/// One scope entry.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Rule {
    /// A single IPv4 address.
    Ip(Ipv4Addr),
    /// An IPv4 network: base address and prefix length (0–32).
    Cidr(Ipv4Addr, u8),
    /// An exact hostname (lowercased).
    Host(String),
    /// A domain and its subdomains: `example.com` and `*.example.com`.
    Domain(String),
}

impl Engagement {
    /// Loads the merged engagement for `cwd`, or `None` when no file exists.
    #[must_use]
    pub fn load(cwd: &Path) -> Option<Engagement> {
        let mut allow = Vec::new();
        let mut deny = Vec::new();
        let mut found = false;
        for path in config_paths(cwd) {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            found = true;
            if let Ok(file) = serde_json::from_str::<serde_json::Value>(&text) {
                read_rules(file.get("allow"), &mut allow);
                read_rules(file.get("deny"), &mut deny);
            }
        }
        found.then_some(Engagement { allow, deny })
    }

    /// `Ok(())` when `command` is in scope, `Err(reason)` when it is refused.
    ///
    /// # Errors
    /// Returns the human-readable reason a command is out of scope.
    pub fn check(&self, command: &str) -> Result<(), String> {
        let targets = extract_targets(command);
        // Deny wins, for any command.
        for target in &targets {
            if self.deny.iter().any(|rule| rule.matches(target)) {
                return Err(format!("`{target}` is on the engagement deny list"));
            }
        }
        // A denied name may also stand alone. Looking for the names the user
        // wrote does not mistake other words for hosts.
        for host in argument_hosts(command) {
            if self.deny.iter().any(|rule| rule.matches_name(&host)) {
                return Err(format!("`{host}` is on the engagement deny list"));
            }
        }
        // Allow-scope applies only to offensive/scanning tools.
        if !self.allow.is_empty() && is_attack_command(command) {
            for target in &targets {
                if !self.allow.iter().any(|rule| rule.matches(target)) {
                    return Err(format!(
                        "`{target}` is not in the engagement allow scope (engagement.json)"
                    ));
                }
            }
            for host in argument_hosts(command).filter(|host| looks_like_hostname(host)) {
                if !self.allow.iter().any(|rule| rule.matches_name(&host)) {
                    return Err(format!(
                        "`{host}` is not in the engagement allow scope (engagement.json). Names are not resolved: if this host is in scope, add it or `*.domain` to `allow`; if it is a file, write it as a path (`./{host}`)"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Config file locations, most general first: the config home, then a project
/// `./.ene/engagement.json`.
fn config_paths(cwd: &Path) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = std::env::var_os("ENE_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| std::path::PathBuf::from(home).join(".ene"))
        })
    {
        paths.push(home.join("engagement.json"));
    }
    paths.push(cwd.join(".ene").join("engagement.json"));
    paths
}

/// Appends the parsed rules from a JSON array of strings.
fn read_rules(value: Option<&serde_json::Value>, out: &mut Vec<Rule>) {
    let Some(array) = value.and_then(serde_json::Value::as_array) else {
        return;
    };
    for entry in array {
        if let Some(rule) = entry.as_str().and_then(parse_rule) {
            out.push(rule);
        }
    }
}

/// Parses one scope entry into a [`Rule`].
fn parse_rule(entry: &str) -> Option<Rule> {
    let entry = entry.trim();
    if entry.is_empty() {
        return None;
    }
    if let Some((addr, prefix)) = entry.split_once('/') {
        let addr = addr.parse::<Ipv4Addr>().ok()?;
        let prefix = prefix.parse::<u8>().ok()?;
        return (prefix <= 32).then_some(Rule::Cidr(addr, prefix));
    }
    if let Ok(ip) = entry.parse::<Ipv4Addr>() {
        return Some(Rule::Ip(ip));
    }
    if let Some(domain) = entry.strip_prefix("*.").or_else(|| entry.strip_prefix('.')) {
        return (!domain.is_empty()).then(|| Rule::Domain(domain.to_lowercase()));
    }
    Some(Rule::Host(entry.to_lowercase()))
}

impl Rule {
    /// Whether `target` (an IPv4 literal or a hostname) is covered by this rule.
    fn matches(&self, target: &str) -> bool {
        match self {
            Rule::Ip(ip) => target.parse::<Ipv4Addr>().is_ok_and(|t| &t == ip),
            Rule::Cidr(base, prefix) => target
                .parse::<Ipv4Addr>()
                .is_ok_and(|t| in_cidr(t, *base, *prefix)),
            Rule::Host(host) => target.to_lowercase() == *host,
            Rule::Domain(domain) => {
                let target = target.to_lowercase();
                target == *domain || target.ends_with(&format!(".{domain}"))
            }
        }
    }

    /// Whether this is a hostname or domain rule that covers `host`.
    fn matches_name(&self, host: &str) -> bool {
        matches!(self, Rule::Host(_) | Rule::Domain(_)) && self.matches(host)
    }
}

/// Whether `addr` is inside the IPv4 network `base`/`prefix`.
fn in_cidr(addr: Ipv4Addr, base: Ipv4Addr, prefix: u8) -> bool {
    if prefix == 0 {
        return true;
    }
    let mask: u32 = u32::MAX << (32 - u32::from(prefix));
    (u32::from(addr) & mask) == (u32::from(base) & mask)
}

/// Pulls the high-confidence network targets out of a command: IPv4 addresses
/// (the host part of a `/CIDR`), `user@host`, and `scheme://host`. Bare
/// hostnames are deliberately not extracted — too easily confused with file
/// names; `check` looks at those itself, where that is safe.
fn extract_targets(command: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut push = |value: String| {
        let value = value.to_lowercase();
        if !value.is_empty() && !targets.contains(&value) {
            targets.push(value);
        }
    };
    for caps in url_re().captures_iter(command) {
        push(caps[1].to_string());
    }
    for caps in user_at_host_re().captures_iter(command) {
        push(caps[1].to_string());
    }
    for m in ipv4_re().find_iter(command) {
        // Keep the address, drop any `/prefix`.
        push(m.as_str().split('/').next().unwrap_or("").to_string());
    }
    targets
}

/// Splits a command into words, at blanks and shell operators.
fn tokens(command: &str) -> impl Iterator<Item = &str> {
    command.split(|c: char| c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | ')'))
}

/// The host each argument would name if it were a target. Flags and the names
/// of the tools are left out.
fn argument_hosts(command: &str) -> impl Iterator<Item = String> + '_ {
    tokens(command)
        .map(|token| token.trim_matches(['"', '\'', '`']))
        .filter(|token| !token.starts_with('-') && !ATTACK_TOOLS.contains(token))
        .map(host_of)
        .filter(|host| !host.is_empty())
}

/// The host part of `scheme://user@host:port/path`, all but the host optional,
/// lowercased and without the dot that may end a full name.
fn host_of(token: &str) -> String {
    let rest = token.split_once("://").map_or(token, |(_, rest)| rest);
    let rest = rest.split(['/', '?', '#', '<', '>']).next().unwrap_or("");
    let rest = rest.rsplit('@').next().unwrap_or("");
    let host = rest.split(':').next().unwrap_or("");
    host.trim_end_matches('.').to_lowercase()
}

/// Whether `host` has the form of a hostname with a domain. An IPv4 address
/// has not: `extract_targets` finds those.
fn looks_like_hostname(host: &str) -> bool {
    host.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && host
            .rsplit_once('.')
            .is_some_and(|(_, last)| !last.chars().all(|c| c.is_ascii_digit()))
}

/// Recognised offensive and scanning tools.
const ATTACK_TOOLS: &[&str] = &[
    "nmap",
    "masscan",
    "hydra",
    "medusa",
    "ncrack",
    "patator",
    "nikto",
    "gobuster",
    "dirb",
    "dirbuster",
    "feroxbuster",
    "ffuf",
    "wpscan",
    "sqlmap",
    "msfconsole",
    "msfvenom",
    "metasploit",
    "enum4linux",
    "crackmapexec",
    "cme",
    "netexec",
    "nxc",
    "responder",
    "hping3",
    "sslscan",
    "testssl.sh",
    "onesixtyone",
    "snmpwalk",
    "smbclient",
    "smbmap",
    "evil-winrm",
    "nc",
    "ncat",
    "netcat",
    "telnet",
    "ssh",
    "scp",
    "sftp",
    "rdesktop",
    "xfreerdp",
    "wfuzz",
    "amass",
    "nuclei",
];

/// Whether the command's program is a recognised offensive or scanning tool,
/// so allow-scope should constrain its targets.
fn is_attack_command(command: &str) -> bool {
    tokens(command).any(|token| {
        let name = token.rsplit('/').next().unwrap_or(token);
        ATTACK_TOOLS.contains(&name)
    })
}

fn ipv4_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}(?:/\d{1,2})?\b").expect("ipv4 regex")
    })
}

fn user_at_host_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:^|[\s=])[A-Za-z0-9._-]+@([A-Za-z0-9.-]+)").expect("user@host regex")
    })
}

fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[a-zA-Z][a-zA-Z0-9+.\-]*://(?:[^/@\s]+@)?([A-Za-z0-9.\-]+)")
            .expect("url regex")
    })
}

#[cfg(test)]
mod tests {
    use super::{Engagement, Rule};

    fn engagement(allow: &[&str], deny: &[&str]) -> Engagement {
        Engagement {
            allow: allow.iter().filter_map(|r| super::parse_rule(r)).collect(),
            deny: deny.iter().filter_map(|r| super::parse_rule(r)).collect(),
        }
    }

    #[test]
    fn parses_rule_kinds() {
        assert!(matches!(super::parse_rule("10.0.0.1"), Some(Rule::Ip(_))));
        assert!(matches!(
            super::parse_rule("10.0.0.0/24"),
            Some(Rule::Cidr(_, 24))
        ));
        assert!(matches!(
            super::parse_rule("*.ex.com"),
            Some(Rule::Domain(_))
        ));
        assert!(matches!(
            super::parse_rule("host.ex.com"),
            Some(Rule::Host(_))
        ));
    }

    #[test]
    fn extracts_only_high_confidence_targets() {
        let got = super::extract_targets("nmap -sV 10.49.128.0/24 && ssh lily@10.49.128.5");
        assert!(got.contains(&"10.49.128.0".to_string()));
        assert!(got.contains(&"10.49.128.5".to_string()));
        // A filename with dots is not mistaken for a host.
        assert!(super::extract_targets("cat notes.target.txt").is_empty());
    }

    #[test]
    fn allow_scope_only_binds_attack_tools() {
        let eng = engagement(&["10.49.128.0/24"], &[]);
        // An in-scope scan is allowed; an out-of-scope one is refused.
        assert!(eng.check("nmap -sV 10.49.128.5").is_ok());
        assert!(eng.check("nmap -sV 203.0.113.9").is_err());
        // The agent's own tooling to an out-of-scope host is NOT blocked by
        // the allow list (only an attack tool would be).
        assert!(eng.check("git clone https://github.com/x/y").is_ok());
        assert!(eng.check("curl https://pypi.org/simple/").is_ok());
    }

    #[test]
    fn deny_blocks_every_command() {
        let eng = engagement(&[], &["10.49.128.1"]);
        assert!(eng.check("curl http://10.49.128.1/").is_err());
        assert!(eng.check("ssh root@10.49.128.1").is_err());
        assert!(eng.check("ping 10.49.128.2").is_ok());
    }

    #[test]
    fn domain_rules_match_subdomains() {
        let eng = engagement(&["*.lab.internal"], &[]);
        assert!(eng.check("ssh admin@box.lab.internal").is_ok());
        assert!(eng.check("ssh admin@lab.internal").is_ok());
        assert!(eng.check("ssh admin@evil.com").is_err());
    }

    #[test]
    fn no_targets_means_no_restriction() {
        let eng = engagement(&["10.0.0.0/8"], &["1.1.1.1"]);
        assert!(eng.check("ls -la").is_ok());
        assert!(eng.check("cargo test --workspace").is_ok());
    }

    #[test]
    fn cidr_membership() {
        assert!(super::in_cidr(
            "10.49.128.200".parse().unwrap(),
            "10.49.128.0".parse().unwrap(),
            24
        ));
        assert!(!super::in_cidr(
            "10.49.129.1".parse().unwrap(),
            "10.49.128.0".parse().unwrap(),
            24
        ));
    }

    #[test]
    fn a_bare_hostname_given_to_an_attack_tool_must_be_in_scope() {
        let eng = engagement(&["10.49.128.0/24"], &[]);
        for command in [
            "nmap out.example",
            "sqlmap -u out.example/a?id=1",
            "sqlmap -u 'out.example/a?id=1'",
            "sudo /usr/bin/nmap -sV \"out.example\"",
            "nmap OUT.example.",
            "nc out.example:80",
            "scp notes out.example:/tmp/",
            "sqlmap -u out.example/nc",
            "nmap 10.49.128.5 out.example",
        ] {
            let refused = eng.check(command);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|why| why.contains("out.example") && why.contains("*.domain")),
                "{command}: {refused:?}"
            );
        }
        // Paths, the tools' own names and addresses are not hostnames.
        for command in [
            "nmap -sV 10.49.128.5 -oN ./scan.txt",
            "hydra -P /usr/share/wordlists/rockyou.txt 10.49.128.5",
            "testssl.sh 10.49.128.5",
            "nmap 10.49.128.5 2>/dev/null",
        ] {
            assert_eq!(eng.check(command), Ok(()), "{command}");
        }
        // Naming the host or its domain puts it in scope.
        let named = engagement(&["10.49.128.0/24", "out.example", "*.lab.internal"], &[]);
        assert!(named.check("nmap out.example box.lab.internal").is_ok());
        assert!(named.check("nmap www.out.example").is_err());
    }

    #[test]
    fn a_denied_hostname_is_refused_standing_alone_in_any_command() {
        let eng = engagement(&[], &["forbidden.example", "*.bad.example", "ex.com"]);
        for command in [
            "nmap forbidden.example",
            "curl forbidden.example",
            "curl -s 'Forbidden.Example:8080/x'",
            "ping forbidden.example.",
            "ls; wget forbidden.example/a.sh",
            "curl bad.example",
            "curl www.bad.example",
        ] {
            assert!(eng.check(command).is_err(), "{command}");
        }
        // A host rule covers that host only, never part of a longer word.
        for command in [
            "cat index.html",
            "curl www.forbidden.example",
            "curl notbad.example",
            "cat ex.com.txt",
        ] {
            assert_eq!(eng.check(command), Ok(()), "{command}");
        }
    }

    #[test]
    fn a_filename_is_no_host_outside_attack_commands() {
        for (allow, deny) in [
            (vec![], vec![]),
            (vec!["10.49.128.0/24"], vec!["forbidden.example"]),
            (vec!["*.lab.internal"], vec!["10.49.128.1", "*.bad.example"]),
        ] {
            let eng = engagement(&allow, &deny);
            assert_eq!(eng.check("cat notes.target.txt"), Ok(()));
            assert_eq!(eng.check("curl out.example"), Ok(()));
        }
    }

    #[test]
    fn host_of_takes_the_host_out_of_a_word() {
        for (word, host) in [
            ("https://me:pw@Host.Example:8443/a?b=c", "host.example"),
            ("me@host.example", "host.example"),
            ("host.example?id=1", "host.example"),
            ("host.example", "host.example"),
            ("./scan.txt", ""),
            ("../scan.txt", ""),
            ("/etc/hosts", ""),
        ] {
            assert_eq!(super::host_of(word), host, "{word}");
        }
    }
}
