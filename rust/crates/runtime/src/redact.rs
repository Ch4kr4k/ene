//! Masks secrets in a shell command before ene shows it in the tool line or
//! writes it to the session transcript. It is a safety net, not the first line
//! of defence: the right way to keep a secret out of argv and the transcript
//! entirely is a credential handle (`ENE_SSH_PASSWORD=@cred:NAME`, see
//! [`crate::askpass`]). When a plaintext secret does slip onto a command —
//! `ENE_SSH_PASSWORD=hunter2`, `sshpass -p hunter2`, `--password hunter2` —
//! this replaces the value so it does not land on screen or on disk. The
//! command ene actually runs is untouched; only what is displayed and stored
//! passes through here.

use std::sync::OnceLock;

use regex::Regex;

/// What a masked secret is replaced with.
const MASK: &str = "••••••";

/// Returns `text` with the values of secret-looking assignments and flags
/// masked. Credential handles (`@cred:…`, `@file:…`) are left visible: they
/// are not secrets, and seeing which credential was used is useful.
#[must_use]
pub fn redact_secrets(text: &str) -> String {
    let out = assignment_re().replace_all(text, |caps: &regex::Captures| {
        let value = &caps[2];
        if value.starts_with('@') || value.starts_with("'@") || value.starts_with("\"@") {
            caps[0].to_string()
        } else {
            format!("{}={MASK}", &caps[1])
        }
    });
    let out = flag_re().replace_all(&out, |caps: &regex::Captures| format!("{}{MASK}", &caps[1]));
    out.into_owned()
}

/// `NAME=value` where `NAME` ends in a secret-ish word. Group 1 is the name,
/// group 2 the value (a single- or double-quoted string, or a run of
/// non-space characters).
fn assignment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b([A-Za-z_][A-Za-z0-9_]*(?:password|passwd|secret|token|passphrase|api[_-]?key))=('[^']*'|"[^"]*"|\S+)"#,
        )
        .expect("assignment regex")
    })
}

/// A flag that carries a secret: `sshpass -p …`, `--password …`/`=…`, and
/// similar. Group 1 is the flag and its separator, group 2 the value.
fn flag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(sshpass\s+-p\s*|--(?:password|passwd|pass|passphrase|token|secret)[=\s]+)('[^']*'|"[^"]*"|\S+)"#,
        )
        .expect("flag regex")
    })
}

#[cfg(test)]
mod tests {
    use super::{redact_secrets, MASK};

    #[test]
    fn masks_plaintext_password_assignment() {
        let got = redact_secrets("ENE_SSH_PASSWORD=hunter2 ssh lily@host exit");
        assert_eq!(got, format!("ENE_SSH_PASSWORD={MASK} ssh lily@host exit"));
        assert!(!got.contains("hunter2"));
    }

    #[test]
    fn keeps_credential_handles_visible() {
        // A handle is not a secret; leave it so the user sees which cred ran.
        let input = "ENE_SSH_PASSWORD=@cred:lily ssh lily@host exit";
        assert_eq!(redact_secrets(input), input);
        let input = "ENE_SSH_PASSWORD=@file:/loot/creds.txt scp a host:b";
        assert_eq!(redact_secrets(input), input);
    }

    #[test]
    fn masks_sshpass_and_long_flags() {
        assert_eq!(
            redact_secrets("sshpass -p s3cr3t ssh u@h"),
            format!("sshpass -p {MASK} ssh u@h")
        );
        assert_eq!(
            redact_secrets("mysql --password=topsecret -h db"),
            format!("mysql --password={MASK} -h db")
        );
        assert_eq!(
            redact_secrets("tool --token 'ab cd' --user bob"),
            format!("tool --token {MASK} --user bob")
        );
    }

    #[test]
    fn leaves_ordinary_commands_untouched() {
        let input = "ssh -p 2222 lily@host 'uname -a'";
        assert_eq!(redact_secrets(input), input);
    }
}
