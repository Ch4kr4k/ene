//! Lets commands ene runs ask the user for an SSH key passphrase (or a git
//! password). Tool commands run with stdin closed, so `ssh` cannot prompt on
//! the terminal: it falls back to `SSH_ASKPASS`, and without one it gives up
//! with "Permission denied (publickey)". ene points `SSH_ASKPASS` at a tiny
//! script that runs `ene __askpass PROMPT`; that process hands the prompt to
//! this ene over a private Unix socket and prints what the user typed. Each
//! distinct prompt is put to the user at most once a session ([`resolve_cached`]):
//! a password the user does not have — a remote box's `user@host's password:`
//! during an attack — is asked once, then every repeat fails fast instead of
//! blocking the turn. A non-interactive run authenticates through
//! [`PASSWORD_ENV`] and never reaches the socket.

use std::path::PathBuf;
use std::sync::OnceLock;

/// First argument that makes `ene` act as the askpass helper.
pub const ASKPASS_ARG: &str = "__askpass";
/// Where the helper finds the socket of the ene that started it.
const SOCKET_ENV: &str = "ENE_ASKPASS_SOCKET";
/// A password the agent sets on a command so ene answers an `ssh`/`scp`/
/// git-over-ssh password prompt straight from the environment, with no socket
/// and no human: this is how a non-interactive run authenticates. The helper
/// prints it as the answer, exactly as `sshpass -e` would.
pub const PASSWORD_ENV: &str = "ENE_SSH_PASSWORD";
/// The same, for a `sudo -A` password prompt (privilege escalation on a box).
/// Kept apart from [`PASSWORD_ENV`] because a sudo password is rarely the ssh
/// one; the helper picks this when the prompt looks like sudo's.
pub const SUDO_PASSWORD_ENV: &str = "ENE_SUDO_PASSWORD";

/// Asks the user `prompt`; `None` when they cancel or nobody can be asked.
pub type SecretPrompter = fn(&str) -> Option<String>;

static PROMPTER: OnceLock<SecretPrompter> = OnceLock::new();
/// The helper's environment once the bridge is up (`None`: it failed).
static BRIDGE: OnceLock<Option<Bridge>> = OnceLock::new();

struct Bridge {
    dir: PathBuf,
    env: Vec<(String, String)>,
}

/// Registers how to ask the user. Only the interactive REPL does this; until
/// then commands get no askpass and behave as before.
pub fn set_prompter(prompter: SecretPrompter) {
    let _ = PROMPTER.set(prompter);
}

/// Environment for a command ene runs, so `ssh` (and git over ssh) gets its
/// password or passphrase through ene: from [`PASSWORD_ENV`] when the agent
/// set it (no human), otherwise from the user at the prompt. Empty when the
/// user set their own `SSH_ASKPASS`, or off Unix. The bridge is set up even
/// before a prompter is registered, so the environment path works in a
/// non-interactive run where no one can be asked.
#[must_use]
pub fn child_env() -> Vec<(String, String)> {
    if std::env::var_os("SSH_ASKPASS").is_some() {
        return Vec::new();
    }
    BRIDGE
        .get_or_init(start_bridge)
        .as_ref()
        .map(|bridge| bridge.env.clone())
        .unwrap_or_default()
}

/// Removes the socket and helper script; call on the way out.
pub fn cleanup() {
    if let Some(Some(bridge)) = BRIDGE.get() {
        let _ = std::fs::remove_dir_all(&bridge.dir);
    }
}

#[cfg(not(unix))]
fn start_bridge() -> Option<Bridge> {
    None
}

#[cfg(unix)]
fn start_bridge() -> Option<Bridge> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::net::UnixListener;

    // Not /tmp: the sandbox mounts a private one, hiding the socket there.
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache").join("ene"))
        })?;
    let dir = base.join(format!("ene-askpass-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .ok()?;
    // The directory being the user's alone is what keeps others off the socket.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok()?;
    let socket = dir.join("sock");
    let listener = UnixListener::bind(&socket).ok()?;

    let exe = std::env::current_exe().ok()?;
    let script = dir.join("askpass");
    let quoted = exe.to_string_lossy().replace('\'', r"'\''");
    std::fs::write(
        &script,
        format!("#!/bin/sh\nexec '{quoted}' {ASKPASS_ARG} \"$@\"\n"),
    )
    .ok()?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).ok()?;

    std::thread::Builder::new()
        .name("ene-askpass".to_string())
        .spawn(move || serve(&listener))
        .ok()?;
    let script = script.to_string_lossy().into_owned();
    Some(Bridge {
        dir,
        env: vec![
            ("SSH_ASKPASS".to_string(), script.clone()),
            // Use it even without $DISPLAY, instead of a GUI askpass.
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            // Same helper for `sudo -A` (sudo only consults it with `-A`;
            // there is no "force" as for ssh). Lets the agent escalate on a
            // box non-interactively with ENE_SUDO_PASSWORD.
            ("SUDO_ASKPASS".to_string(), script),
            (
                SOCKET_ENV.to_string(),
                socket.to_string_lossy().into_owned(),
            ),
        ],
    })
}

/// One prompt per connection: the helper sends the prompt and shuts its
/// side; the reply is the answer, or nothing when the user cancelled.
#[cfg(unix)]
fn serve(listener: &std::os::unix::net::UnixListener) {
    use std::collections::HashMap;
    use std::io::{Read, Write};

    // Session memory of what each prompt resolved to, so the user is asked a
    // given thing at most once. This matters for an agent attacking a box:
    // `ssh` with `NumberOfPasswordPrompts=3` (and every retry after it) asks
    // again and again for the same `user@host's password:`, a password the
    // user does not have. Asked once and declined, the rest fail fast instead
    // of blocking the turn on a human who cannot answer.
    let mut seen: HashMap<String, Option<String>> = HashMap::new();
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut prompt = String::new();
        if (&mut stream)
            .take(16 * 1024)
            .read_to_string(&mut prompt)
            .is_err()
        {
            continue;
        }
        let ask = |p: &str| PROMPTER.get().and_then(|ask| ask(p));
        if let Some(answer) = resolve_cached(prompt.trim_end(), &mut seen, ask) {
            let _ = stream.write_all(format!("ok\n{answer}").as_bytes());
        }
    }
}

/// Resolves one prompt, remembering the outcome in `seen` so an identical
/// later prompt is not put to the user again. A host-key confirmation
/// (yes/no, a fingerprint) is never remembered: each one is always asked, so
/// a cached password is never returned as the answer to one. An empty answer
/// is returned once (it lets `ssh` try an empty password) but remembered as a
/// decline, so a repeat of that prompt fails fast rather than asking anew.
fn resolve_cached(
    prompt: &str,
    seen: &mut std::collections::HashMap<String, Option<String>>,
    ask: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    if is_confirmation(prompt) {
        return ask(prompt);
    }
    if let Some(cached) = seen.get(prompt) {
        return cached.clone();
    }
    let answer = ask(prompt);
    seen.insert(prompt.to_string(), answer.clone().filter(|a| !a.is_empty()));
    answer
}

/// `ene __askpass PROMPT...`: asks the ene named by `ENE_ASKPASS_SOCKET`
/// and prints the answer, as `SSH_ASKPASS` programs do. Returns the exit
/// code: 1 when cancelled or there is no ene to ask.
#[must_use]
pub fn run_helper(args: &[String]) -> i32 {
    let prompt = args.join(" ");
    // A password the agent set on the command answers a password prompt
    // straight away, with no socket and no human: ENE_SUDO_PASSWORD when the
    // prompt is sudo's, else ENE_SSH_PASSWORD. Host-key confirmations
    // ("yes/no", a fingerprint) are declined so the password is never sent as
    // the answer to one; those fall through to the user (or fail closed).
    if !is_confirmation(&prompt) {
        if let Some(spec) = std::env::var_os(password_env_for(&prompt)) {
            if let Some(password) = resolve_password(&spec) {
                println!("{password}");
                return 0;
            }
        }
    }
    #[cfg(unix)]
    {
        use std::io::{Read, Write};
        use std::net::Shutdown;
        use std::os::unix::net::UnixStream;

        let Some(socket) = std::env::var_os(SOCKET_ENV) else {
            return 1;
        };
        let Ok(mut stream) = UnixStream::connect(socket) else {
            return 1;
        };
        if stream.write_all(prompt.as_bytes()).is_err() || stream.shutdown(Shutdown::Write).is_err()
        {
            return 1;
        }
        let mut reply = String::new();
        if stream.read_to_string(&mut reply).is_err() {
            return 1;
        }
        match reply.strip_prefix("ok\n") {
            Some(answer) => {
                println!("{answer}");
                0
            }
            None => 1,
        }
    }
    #[cfg(not(unix))]
    {
        1
    }
}

/// Whether `prompt` is a host-key confirmation (a yes/no question or a
/// fingerprint check) rather than a request for a password: [`PASSWORD_ENV`]
/// must not be sent as the answer to one.
fn is_confirmation(prompt: &str) -> bool {
    let lower = prompt.to_lowercase();
    lower.contains("yes/no") || lower.contains("fingerprint")
}

/// Which environment variable holds the answer for `prompt`:
/// [`SUDO_PASSWORD_ENV`] for a sudo prompt (`[sudo] password for …`), else
/// [`PASSWORD_ENV`]. The two are not crossed: a run that set only the ssh
/// password never has it sent to a sudo prompt, and vice versa.
fn password_env_for(prompt: &str) -> &'static str {
    if prompt.to_lowercase().contains("sudo") {
        SUDO_PASSWORD_ENV
    } else {
        PASSWORD_ENV
    }
}

/// Resolves a [`PASSWORD_ENV`] value to the actual secret. The value is either
/// a literal password, or a handle that keeps the secret out of the command
/// line, the process environment and the transcript:
/// - `@cred:NAME` reads `$ENE_CONFIG_HOME/creds/NAME` (else `~/.ene/creds/NAME`),
///   the credential store ene keeps `0600`; this is also where the agent drops
///   a password it discovered (brute force, a dump) to reuse it.
/// - `@file:PATH` reads the secret from a file (a dumped-credentials file, say).
///
/// A trailing newline is stripped so `echo secret > file` works. `None` when a
/// handle cannot be read, so a missing credential fails closed rather than
/// authenticating with the literal handle text.
fn resolve_password(spec: &std::ffi::OsStr) -> Option<String> {
    let spec = spec.to_str()?;
    let trim = |text: String| text.strip_suffix('\n').map(str::to_string).unwrap_or(text);
    if let Some(name) = spec.strip_prefix("@cred:") {
        // No path separators: a handle names one file in the creds directory.
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            return None;
        }
        return std::fs::read_to_string(creds_dir()?.join(name))
            .ok()
            .map(trim);
    }
    if let Some(path) = spec.strip_prefix("@file:") {
        return std::fs::read_to_string(crate::expand_home(path))
            .ok()
            .map(trim);
    }
    Some(spec.to_string())
}

/// ene's credential store directory (`$ENE_CONFIG_HOME/creds`, else
/// `~/.ene/creds`). Not created here; `None` when there is no home.
fn creds_dir() -> Option<PathBuf> {
    let base = std::env::var_os("ENE_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| PathBuf::from(home).join(".ene"))
        })?;
    Some(base.join("creds"))
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::HashMap;

    #[test]
    fn a_prompt_is_put_to_the_user_once_then_reused() {
        let mut asks = 0;
        let mut seen: HashMap<String, Option<String>> = HashMap::new();
        let mut ask_once = |want: Option<&str>| {
            asks += 1;
            super::resolve_cached("alpine@10.129.248.123's password:", &mut seen, |_| {
                want.map(str::to_string)
            })
        };
        // Answered once; the same prompt afterwards reuses it without asking.
        assert_eq!(ask_once(Some("hunter2")).as_deref(), Some("hunter2"));
        assert_eq!(ask_once(None).as_deref(), Some("hunter2"));
        assert_eq!(asks, 2, "the closure still ran, but the cache answered");
    }

    #[test]
    fn a_declined_password_prompt_fails_fast_on_repeat() {
        let mut seen: HashMap<String, Option<String>> = HashMap::new();
        let prompt = "alpine@10.129.248.123's password:";
        // The user cancels (None) or accepts an empty line: both count as "no
        // usable password", so the next identical prompt is not asked again.
        assert_eq!(super::resolve_cached(prompt, &mut seen, |_| None), None);
        let mut asked_again = false;
        let answer = super::resolve_cached(prompt, &mut seen, |_| {
            asked_again = true;
            Some("late".to_string())
        });
        assert_eq!(answer, None);
        assert!(
            !asked_again,
            "a declined prompt must not be asked a second time"
        );

        // An empty answer is handed back once (ssh may try an empty password)
        // but remembered as a decline.
        let mut fresh: HashMap<String, Option<String>> = HashMap::new();
        assert_eq!(
            super::resolve_cached(prompt, &mut fresh, |_| Some(String::new())).as_deref(),
            Some("")
        );
        assert_eq!(
            super::resolve_cached(prompt, &mut fresh, |_| Some("x".into())),
            None
        );
    }

    #[test]
    fn host_key_confirmations_are_always_asked() {
        let mut seen: HashMap<String, Option<String>> = HashMap::new();
        let confirm = "The authenticity of host ... can't be established.\n\
             ED25519 key fingerprint is SHA256:abc.\n\
             Are you sure you want to continue connecting (yes/no/[fingerprint])?";
        let mut asks = 0;
        for _ in 0..2 {
            let _ = super::resolve_cached(confirm, &mut seen, |_| {
                asks += 1;
                Some("yes".to_string())
            });
        }
        assert_eq!(asks, 2, "a confirmation is never served from the cache");
        assert!(seen.is_empty(), "a confirmation is never remembered");
    }

    #[test]
    fn helper_relays_prompt_and_answer() {
        fn prompter(prompt: &str) -> Option<String> {
            (prompt == "Enter passphrase for key 'k':").then(|| "s3cret".to_string())
        }
        super::set_prompter(prompter);
        let _lock = crate::test_env_lock();
        let previous = std::env::var_os("SSH_ASKPASS");
        std::env::remove_var("SSH_ASKPASS");
        let env = super::child_env();
        if let Some(previous) = previous {
            std::env::set_var("SSH_ASKPASS", previous);
        }
        let socket = &env
            .iter()
            .find(|(key, _)| key == super::SOCKET_ENV)
            .expect("bridge started")
            .1;
        std::env::set_var(super::SOCKET_ENV, socket);
        let asked = super::run_helper(&["Enter passphrase for key 'k':".to_string()]);
        let cancelled = super::run_helper(&["Enter PIN:".to_string()]);
        std::env::remove_var(super::SOCKET_ENV);
        assert_eq!(asked, 0);
        assert_eq!(cancelled, 1);
        assert!(env
            .iter()
            .any(|(key, value)| key == "SSH_ASKPASS_REQUIRE" && value == "force"));
        // The same helper script answers sudo's `-A` prompt.
        let script = &env
            .iter()
            .find(|(key, _)| key == "SSH_ASKPASS")
            .expect("ssh askpass")
            .1;
        assert!(env
            .iter()
            .any(|(key, value)| key == "SUDO_ASKPASS" && value == script));
    }

    #[test]
    fn sudo_prompt_is_answered_from_the_sudo_password_not_the_ssh_one() {
        let _lock = crate::test_env_lock();
        std::env::remove_var(super::SOCKET_ENV);
        std::env::remove_var(super::PASSWORD_ENV);
        std::env::set_var(super::SUDO_PASSWORD_ENV, "r00t");
        // A sudo prompt is answered from ENE_SUDO_PASSWORD.
        let sudo = super::run_helper(&[
            "[sudo]".to_string(),
            "password".to_string(),
            "for".to_string(),
            "lily:".to_string(),
        ]);
        // An ssh prompt is NOT answered from the sudo password (no ssh var,
        // no socket -> fails closed rather than crossing credentials).
        let ssh = super::run_helper(&["lily@host's".to_string(), "password:".to_string()]);
        std::env::remove_var(super::SUDO_PASSWORD_ENV);
        assert_eq!(sudo, 0);
        assert_eq!(ssh, 1);
        assert_eq!(
            super::password_env_for("[sudo] password for lily:"),
            super::SUDO_PASSWORD_ENV
        );
        assert_eq!(
            super::password_env_for("lily@host's password:"),
            super::PASSWORD_ENV
        );
    }

    #[test]
    fn environment_password_answers_without_a_socket() {
        let _lock = crate::test_env_lock();
        // With no socket set, only the environment path can produce an answer.
        std::env::remove_var(super::SOCKET_ENV);
        std::env::set_var(super::PASSWORD_ENV, "hunter2");
        // A password prompt is answered straight from the environment.
        let answered = super::run_helper(&["user@host's".to_string(), "password:".to_string()]);
        // A host-key confirmation is declined, so the password is never sent
        // as the answer to one; with no socket it fails closed.
        let confirmation = super::run_helper(&[
            "Are".to_string(),
            "you".to_string(),
            "sure".to_string(),
            "(yes/no)?".to_string(),
        ]);
        std::env::remove_var(super::PASSWORD_ENV);
        assert_eq!(answered, 0);
        assert_eq!(confirmation, 1);
        assert!(super::is_confirmation(
            "The authenticity of host ... key fingerprint is ... (yes/no)?"
        ));
        assert!(!super::is_confirmation("user@host's password:"));
    }

    #[test]
    fn credential_handles_resolve_from_store_and_file_and_fail_closed() {
        use std::ffi::OsStr;
        let _lock = crate::test_env_lock();
        let home = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(home.path().join("creds")).unwrap();
        // A trailing newline (from `echo secret > file`) is stripped.
        std::fs::write(home.path().join("creds").join("lily"), "hunter2\n").unwrap();
        let dump = home.path().join("dump.txt");
        std::fs::write(&dump, "fromfile").unwrap();
        let previous = std::env::var_os("ENE_CONFIG_HOME");
        std::env::set_var("ENE_CONFIG_HOME", home.path());

        assert_eq!(
            super::resolve_password(OsStr::new("@cred:lily")).as_deref(),
            Some("hunter2")
        );
        assert_eq!(
            super::resolve_password(OsStr::new(&format!("@file:{}", dump.display()))).as_deref(),
            Some("fromfile")
        );
        // A literal value passes straight through.
        assert_eq!(
            super::resolve_password(OsStr::new("plain")).as_deref(),
            Some("plain")
        );
        // A missing credential and a traversal attempt both fail closed, so a
        // bad handle never authenticates with its own literal text.
        assert_eq!(super::resolve_password(OsStr::new("@cred:nope")), None);
        assert_eq!(
            super::resolve_password(OsStr::new("@cred:../secrets")),
            None
        );

        match previous {
            Some(value) => std::env::set_var("ENE_CONFIG_HOME", value),
            None => std::env::remove_var("ENE_CONFIG_HOME"),
        }
    }
}
