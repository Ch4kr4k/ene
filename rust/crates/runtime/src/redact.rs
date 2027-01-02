//! Masks secrets in a shell command before ene shows it in the tool line or
//! writes it to the session transcript. It is a safety net, not the first line
//! of defence: the right way to keep a secret out of argv and the transcript
//! entirely is a credential handle (`ENE_SSH_PASSWORD=@cred:NAME`, see
//! [`crate::askpass`]). When a plaintext secret does slip onto a command —
//! `ENE_SSH_PASSWORD=hunter2`, `sshpass -p hunter2`, `--password hunter2` —
//! this replaces the value so it does not land on screen or on disk. The
//! command ene actually runs is untouched; only what is displayed and stored
//! passes through here.

use std::borrow::Cow;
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

/// Returns `text` with credentials masked, for what is kept: memories and
/// event logs. They are known by their shape (keys of the usual services,
/// private keys, a password in an address), or by a name before a value that
/// has letters and digits (`password: hunter22`).
#[must_use]
pub fn mask_credentials(text: &str) -> Cow<'_, str> {
    static SHAPES: OnceLock<Regex> = OnceLock::new();
    static NAMED: OnceLock<Regex> = OnceLock::new();
    // ASCII classes: `\w` repeated is every letter of Unicode each time, which
    // takes long to compile.
    let shapes = SHAPES.get_or_init(|| {
        Regex::new(concat!(
            r"\b(?:sk-[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|glpat-[A-Za-z0-9_-]{20,}",
            r"|AKIA[0-9A-Z]{16}|xox[abeprs]-[A-Za-z0-9_-]{10,}|AIza[A-Za-z0-9_-]{35}|hf_[A-Za-z0-9]{30,}",
            r"|eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]+)",
            r"|-----BEGIN [A-Z ]*PRIVATE KEY-----(?s:.*?)(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
        ))
        .expect("credential shapes regex")
    });
    let named = NAMED.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)((?:password|passwd|passphrase|secret|token|api[ _-]?key)[`*'\x22]*\s*(?:=|:|\bis\b)\s*[`*'\x22]*",
            r"|\bbearer\s+|://[^\s/:@]+:)([^\s`'\x22,;@/$<(]{6,})",
        ))
        .expect("named credentials regex")
    });
    let masked = shapes.replace_all(text, MASK);
    let replaced = named.replace_all(&masked, |caps: &regex::Captures| {
        let (before, value) = (&caps[1], &caps[2]);
        let has = |kind: fn(&char) -> bool| value.chars().any(|c| kind(&c));
        // The name of a variable is no secret.
        let variable = value.contains('_')
            && value
                .chars()
                .all(|c| c == '_' || c.is_ascii_uppercase() || c.is_ascii_digit());
        let secret = has(char::is_ascii_digit) && has(char::is_ascii_alphabetic) && !variable;
        if secret || (before.starts_with("://") && !value.contains('•')) {
            format!("{before}{MASK}")
        } else {
            caps[0].to_string()
        }
    });
    if replaced == text {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(replaced.into_owned())
    }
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
    use super::{mask_credentials, redact_secrets, MASK};

    #[test]
    fn credentials_are_masked_and_talk_about_them_is_not() {
        for secret in [
            "sk-proj-abcdefghijklmnop1234567890",
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "AKIAIOSFODNN7EXAMPLE",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nb3Blbn\n-----END OPENSSH PRIVATE KEY-----",
        ] {
            assert_eq!(
                mask_credentials(&format!("use {secret} there")),
                format!("use {MASK} there")
            );
        }
        for (text, masked) in [
            ("password: hunter22", format!("password: {MASK}")),
            (
                "The API key is `abc123def`.",
                format!("The API key is `{MASK}`."),
            ),
            (
                "Authorization: Bearer abc123def",
                format!("Authorization: Bearer {MASK}"),
            ),
            (
                "postgres://me:topsecret@db/x",
                format!("postgres://me:{MASK}@db/x"),
            ),
        ] {
            assert_eq!(mask_credentials(text), masked);
            assert_eq!(mask_credentials(&masked), masked);
        }
        for text in [
            "The token is in ~/.netrc; password: ask the user",
            "api_key: OPENAI_API_KEY_2, ENE_SSH_PASSWORD=@cred:lily1",
            "max_token: 65536, http://localhost:8080/x",
        ] {
            assert_eq!(mask_credentials(text), text);
        }
    }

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
