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
//! - **deny** applies to *every* command — those hosts are never touched.
//! - **allow** applies only to commands that invoke a recognised offensive or
//!   scanning tool (nmap, hydra, sqlmap, ssh, …); their targets must be in
//!   scope. `git`/`curl`/`pip` to an out-of-scope host are not blocked.
//!
//! This is a best-effort policy layer, not a kernel boundary: it checks the
//! targets it can see in the command (IP/CIDR, `user@host`, `scheme://host`).
//! A target hidden behind a file or a variable is not seen — pair it with
//! network isolation (the sandbox's `isolate_network`) for a hard boundary.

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
        if targets.is_empty() {
            return Ok(());
        }
        // Deny wins, for any command.
        for target in &targets {
            if self.deny.iter().any(|rule| rule.matches(target)) {
                return Err(format!("`{target}` is on the engagement deny list"));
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
/// names — so a hostname target is best given as a URL or `user@host`.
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

/// Whether the command's program is a recognised offensive or scanning tool,
/// so allow-scope should constrain its targets.
fn is_attack_command(command: &str) -> bool {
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
    command
        .split(|c: char| c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | ')'))
        .any(|token| {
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
}
