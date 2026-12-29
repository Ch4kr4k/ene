//! Unit tests of the command-line parser.

use crate::cli_args::*;
use ene_session::{with_plan_mode_section, PLAN_MODE_SECTION};
use ene_tui::args::*;
use runtime::PermissionMode;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Held by every test that changes or reads the environment or the current
/// directory, `parse_args` included: its defaults (model, permission mode)
/// come from both, and other tests change them.
fn env_lock() -> crate::test_lock::Guard {
    crate::test_lock::lock()
}

fn temp_dir() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time should be after epoch")
        .as_nanos();
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("rusty-claude-cli-{nanos}-{unique}"))
}

fn with_current_dir<T>(cwd: &Path, f: impl FnOnce() -> T) -> T {
    let _guard = env_lock();
    let previous = std::env::current_dir().expect("cwd should load");
    std::env::set_current_dir(cwd).expect("cwd should change");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::env::set_current_dir(previous).expect("cwd should restore");
    match result {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn cwd_guard() -> crate::test_lock::Guard {
    crate::test_lock::lock()
}

/// An empty home and config home and an empty project folder as the
/// current directory while it lives, so the developer's own settings
/// (`~/.ene`, `~/.ene.json`, `~/.config/ene`) and the repository's
/// cannot change what a test parses. Holds the test lock.
struct CleanConfig {
    _lock: crate::test_lock::Guard,
    root: PathBuf,
    previous_cwd: PathBuf,
    home: Option<std::ffi::OsString>,
    config_home: Option<std::ffi::OsString>,
}

impl CleanConfig {
    fn enter() -> Self {
        let lock = env_lock();
        let root = temp_dir();
        let home = root.join("home");
        let project = root.join("project");
        fs::create_dir_all(home.join(".ene")).expect("clean home");
        fs::create_dir_all(&project).expect("clean project");
        let guard = Self {
            _lock: lock,
            previous_cwd: std::env::current_dir().expect("cwd"),
            home: std::env::var_os("HOME"),
            config_home: std::env::var_os("ENE_CONFIG_HOME"),
            root,
        };
        std::env::set_var("HOME", &home);
        std::env::set_var("ENE_CONFIG_HOME", home.join(".ene"));
        std::env::set_current_dir(&project).expect("enter clean project");
        guard
    }
}

impl Drop for CleanConfig {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous_cwd);
        for (name, value) in [("HOME", &self.home), ("ENE_CONFIG_HOME", &self.config_home)] {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn defaults_to_repl_when_no_args() {
    let _clean = CleanConfig::enter();
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    assert_eq!(
        parse_args(&[]).expect("args should parse"),
        CliAction::Repl {
            model: DEFAULT_MODEL.to_string(),
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn parses_prompt_subcommand() {
    let _clean = CleanConfig::enter();
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    let args = vec![
        "prompt".to_string(),
        "hello".to_string(),
        "world".to_string(),
    ];
    assert_eq!(
        parse_args(&args).expect("args should parse"),
        CliAction::Prompt {
            prompt: "hello world".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn parses_bare_prompt_and_json_output_flag() {
    let _clean = CleanConfig::enter();
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    let args = vec![
        "--output-format=json".to_string(),
        "--model".to_string(),
        "opus".to_string(),
        "explain".to_string(),
        "this".to_string(),
    ];
    assert_eq!(
        parse_args(&args).expect("args should parse"),
        CliAction::Prompt {
            prompt: "explain this".to_string(),
            model: "anthropic/claude-opus-5-6".to_string(),
            output_format: CliOutputFormat::Json,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn parses_dash_prefixed_prompt_text_434() {
    let _clean = CleanConfig::enter();
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");

    assert_eq!(
        parse_args(&["--".to_string(), "-prompt-with-dash".to_string()])
            .expect("-- should terminate flag parsing"),
        CliAction::Prompt {
            prompt: "-prompt-with-dash".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );

    assert_eq!(
        parse_args(&["-not-a-flag".to_string()])
            .expect("unknown dash-prefixed shorthand prompt should parse as prompt text"),
        CliAction::Prompt {
            prompt: "-not-a-flag".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );

    assert_eq!(
        parse_args(&["--bogus-flag-like".to_string(), "literal".to_string()])
            .expect("unknown double-dash text should stay eligible for prompt shorthand"),
        CliAction::Prompt {
            prompt: "--bogus-flag-like literal".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );

    assert!(parse_args(&["--".to_string()]).is_ok());

    let error = parse_args(&["--resum".to_string()])
        .expect_err("nearby real flags should still be rejected as unknown options");
    assert!(error.contains("unknown option: --resum"));
    assert!(error.contains("Did you mean --resume?"));
}

#[test]
fn parses_compact_flag_for_prompt_mode() {
    let _clean = CleanConfig::enter();
    // given a bare prompt invocation that includes the --compact flag
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    let args = vec![
        "--compact".to_string(),
        "summarize".to_string(),
        "this".to_string(),
    ];

    // when parse_args interprets the flag
    let parsed = parse_args(&args).expect("args should parse");

    // then compact mode is propagated and other defaults stay unchanged
    assert_eq!(
        parsed,
        CliAction::Prompt {
            prompt: "summarize this".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: true,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
    assert_eq!(
        parse_args(&["--compact".to_string(), "hello".to_string()])
            .expect("compact single-word prompt should parse"),
        CliAction::Prompt {
            prompt: "hello".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: true,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn prompt_subcommand_defaults_compact_to_false() {
    // given a `prompt` subcommand invocation without --compact
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    let args = vec!["prompt".to_string(), "hello".to_string()];

    // when parse_args runs
    let parsed = parse_args(&args).expect("args should parse");

    // then compact stays false (opt-in flag)
    match parsed {
        CliAction::Prompt { compact, .. } => assert!(!compact),
        other => panic!("expected Prompt action, got {other:?}"),
    }
}

#[test]
fn resolves_model_aliases_in_args() {
    let _clean = CleanConfig::enter();
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    let args = vec![
        "--model".to_string(),
        "opus".to_string(),
        "explain".to_string(),
        "this".to_string(),
    ];
    assert_eq!(
        parse_args(&args).expect("args should parse"),
        CliAction::Prompt {
            prompt: "explain this".to_string(),
            model: "anthropic/claude-opus-5-6".to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn parses_version_flags_without_initializing_prompt_mode() {
    let _guard = env_lock();
    assert_eq!(
        parse_args(&["--version".to_string()]).expect("args should parse"),
        CliAction::Version {
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["-V".to_string()]).expect("args should parse"),
        CliAction::Version {
            output_format: CliOutputFormat::Text,
        }
    );
}

#[test]
fn parses_permission_mode_flag() {
    let _guard = env_lock();
    let args = vec!["--permission-mode=read-only".to_string()];
    assert_eq!(
        parse_args(&args).expect("args should parse"),
        CliAction::Repl {
            model: DEFAULT_MODEL.to_string(),
            allowed_tools: None,
            permission_mode: PermissionMode::ReadOnly,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn dangerously_skip_permissions_flag_forces_danger_full_access_in_repl() {
    let _guard = env_lock();
    std::env::set_var("RUSTY_CLAUDE_PERMISSION_MODE", "read-only");
    let args = vec!["--dangerously-skip-permissions".to_string()];
    let parsed = parse_args(&args).expect("args should parse");
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");

    assert_eq!(
        parsed,
        CliAction::Repl {
            model: DEFAULT_MODEL.to_string(),
            allowed_tools: None,
            permission_mode: PermissionMode::DangerFullAccess,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn plan_and_dry_run_flags_force_read_only_and_add_the_plan_prompt() {
    let _guard = env_lock();
    for flag in ["--plan", "--dry-run"] {
        let parsed = parse_args(&[flag.to_string()]).expect("args should parse");
        assert!(
            matches!(
                parsed,
                CliAction::Repl {
                    permission_mode: PermissionMode::ReadOnly,
                    ..
                }
            ),
            "{flag}: {parsed:?}"
        );
    }

    let base = vec!["base".to_string()];
    let planned = with_plan_mode_section(base.clone(), PermissionMode::ReadOnly);
    assert_eq!(planned.last().map(String::as_str), Some(PLAN_MODE_SECTION));
    // Rebuilding the runtime again does not add it twice.
    assert_eq!(
        with_plan_mode_section(planned.clone(), PermissionMode::ReadOnly),
        planned
    );
    assert_eq!(
        with_plan_mode_section(base.clone(), PermissionMode::WorkspaceWrite),
        base
    );
}

#[test]
fn dangerously_skip_permissions_flag_applies_to_prompt_subcommand() {
    let _guard = env_lock();
    std::env::set_var("RUSTY_CLAUDE_PERMISSION_MODE", "read-only");
    let args = vec![
        "--dangerously-skip-permissions".to_string(),
        "prompt".to_string(),
        "do".to_string(),
        "the".to_string(),
        "thing".to_string(),
    ];
    let parsed = parse_args(&args).expect("args should parse");
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");

    assert_eq!(
        parsed,
        CliAction::Prompt {
            prompt: "do the thing".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::DangerFullAccess,
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn parses_allowed_tools_flags_with_aliases_and_lists() {
    let _clean = CleanConfig::enter();
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    let args = vec![
        "--allowedTools".to_string(),
        "read,glob".to_string(),
        "--allowed-tools=write_file".to_string(),
    ];
    assert_eq!(
        parse_args(&args).expect("args should parse"),
        CliAction::Repl {
            model: DEFAULT_MODEL.to_string(),
            allowed_tools: Some(
                ["glob_search", "read_file", "write_file"]
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            ),
            permission_mode: PermissionMode::WorkspaceWrite,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn rejects_allowed_tools_followed_by_subcommand_or_flag_432() {
    let _env_guard = env_lock();
    let _cwd_guard = cwd_guard();
    for args in [
        vec!["--allowedTools".to_string(), "status".to_string()],
        vec![
            "--allowedTools".to_string(),
            "status".to_string(),
            "--output-format".to_string(),
            "json".to_string(),
        ],
        vec!["--allowedTools".to_string(), "--output-format".to_string()],
        vec!["--allowedTools=".to_string()],
    ] {
        let error = parse_args(&args).expect_err("allowedTools missing value should reject");
        assert!(
            error.starts_with("missing_argument: --allowedTools requires a tool list"),
            "unexpected error for {args:?}: {error}"
        );
    }
}

#[test]
fn rejects_unknown_allowed_tools() {
    let _env_guard = env_lock();
    let _cwd_guard = cwd_guard();
    let error = parse_args(&["--allowedTools".to_string(), "teleport".to_string()])
        .expect_err("tool should be rejected");
    assert!(error.starts_with("invalid_tool_name:"));
    assert!(error.contains("unsupported tool in --allowedTools: teleport"));
    assert!(error.contains("Available: "));
    assert!(error.contains("web_fetch"));
    assert!(error.contains("Aliases: "));
    assert!(error.contains("WebFetch=web_fetch"));
}

#[test]
fn rejects_empty_allowed_tools_flag() {
    let _env_guard = env_lock();
    let _cwd_guard = cwd_guard();
    for raw in ["", ",,"] {
        let error = parse_args(&["--allowedTools".to_string(), raw.to_string()])
            .expect_err("empty allowedTools should be rejected");
        assert!(
            error.contains("--allowedTools was provided with no usable tool names"),
            "unexpected error for {raw:?}: {error}"
        );
    }
}

#[test]
fn parses_system_prompt_options() {
    let _guard = env_lock();
    // given: system-prompt options for cwd and date
    let args = vec![
        "system-prompt".to_string(),
        "--cwd".to_string(),
        "/tmp".to_string(),
        "--date".to_string(),
        "2026-04-01".to_string(),
    ];

    // when: parsing the direct system-prompt command
    let action = parse_args(&args).expect("args should parse");

    // then: the action carries prompt options and default model
    assert_eq!(
        action,
        CliAction::PrintSystemPrompt {
            cwd: PathBuf::from("/tmp"),
            date: "2026-04-01".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
        }
    );
}

#[test]
fn parses_global_model_for_system_prompt() {
    let _guard = env_lock();
    // given: a global OpenAI-compatible model before system-prompt
    let args = vec![
        "--model".to_string(),
        "openai/gpt-4.1-mini".to_string(),
        "system-prompt".to_string(),
    ];

    // when: parsing the CLI arguments
    let action = parse_args(&args).expect("args should parse");

    // then: the system-prompt action carries the selected model
    match action {
        CliAction::PrintSystemPrompt { model, .. } => {
            assert_eq!(model, "openai/gpt-4.1-mini");
        }
        other => panic!("expected PrintSystemPrompt, got {other:?}"),
    }
}

#[test]
fn login_and_logout_subcommands_point_to_the_repl_commands() {
    let _clean = CleanConfig::enter();
    let login = parse_args(&["login".to_string()]).expect_err("login is a REPL command");
    assert!(login.contains("/login"), "{login}");
    let logout = parse_args(&["logout".to_string()]).expect_err("logout is a REPL command");
    assert!(logout.contains("/logout"), "{logout}");
    assert_eq!(
        parse_args(&["doctor".to_string()]).expect("doctor should parse"),
        CliAction::Doctor {
            output_format: CliOutputFormat::Text,
            permission_mode: PermissionModeProvenance::default_fallback(),
        }
    );
    assert_eq!(
        parse_args(&["state".to_string()]).expect("state should parse"),
        CliAction::State {
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&[
            "state".to_string(),
            "--output-format".to_string(),
            "json".to_string()
        ])
        .expect("state --output-format json should parse"),
        CliAction::State {
            output_format: CliOutputFormat::Json,
        }
    );
    assert_eq!(
        parse_args(&["init".to_string()]).expect("init should parse"),
        CliAction::Init {
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["agents".to_string()]).expect("agents should parse"),
        CliAction::Agents {
            args: None,
            output_format: CliOutputFormat::Text
        }
    );
    assert_eq!(
        parse_args(&["mcp".to_string()]).expect("mcp should parse"),
        CliAction::Mcp {
            args: None,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["skills".to_string()]).expect("skills should parse"),
        CliAction::Skills {
            args: None,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&[
            "skills".to_string(),
            "help".to_string(),
            "overview".to_string()
        ])
        .expect("skills help overview should invoke"),
        CliAction::Prompt {
            prompt: "$help overview".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: default_permission_mode(),
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
    assert_eq!(
        parse_args(&["agents".to_string(), "--help".to_string()])
            .expect("agents help should parse"),
        CliAction::Agents {
            args: Some("--help".to_string()),
            output_format: CliOutputFormat::Text,
        }
    );
    // #145: `plugins` must parse as CliAction::Plugins (not fall through
    // to the prompt path, which would hit the Anthropic API for a purely
    // local introspection command).
    assert_eq!(
        parse_args(&["plugins".to_string()]).expect("plugins should parse"),
        CliAction::Plugins {
            action: None,
            target: None,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["plugins".to_string(), "list".to_string()])
            .expect("plugins list should parse"),
        CliAction::Plugins {
            action: Some("list".to_string()),
            target: None,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&[
            "plugins".to_string(),
            "enable".to_string(),
            "example-bundled".to_string(),
        ])
        .expect("plugins enable <target> should parse"),
        CliAction::Plugins {
            action: Some("enable".to_string()),
            target: Some("example-bundled".to_string()),
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&[
            "plugins".to_string(),
            "--output-format".to_string(),
            "json".to_string(),
        ])
        .expect("plugins --output-format json should parse"),
        CliAction::Plugins {
            action: None,
            target: None,
            output_format: CliOutputFormat::Json,
        }
    );
    for alias in ["plugin", "marketplace"] {
        assert_eq!(
            parse_args(&[alias.to_string()]).expect("plugin alias should parse"),
            CliAction::Plugins {
                action: None,
                target: None,
                output_format: CliOutputFormat::Text,
            },
            "{alias} should route to local plugin handling, not Prompt"
        );
        assert_eq!(
            parse_args(&[alias.to_string(), "list".to_string()])
                .expect("plugin alias list should parse"),
            CliAction::Plugins {
                action: Some("list".to_string()),
                target: None,
                output_format: CliOutputFormat::Text,
            },
            "{alias} list should route to local plugin handling, not Prompt"
        );
        assert_eq!(
            parse_args(&[
                alias.to_string(),
                "install".to_string(),
                "./fixtures/plugin-demo".to_string(),
            ])
            .expect("plugin alias install should parse"),
            CliAction::Plugins {
                action: Some("install".to_string()),
                target: Some("./fixtures/plugin-demo".to_string()),
                output_format: CliOutputFormat::Text,
            },
            "{alias} install should route to local plugin handling, not Prompt"
        );
    }
    // #146: `config` and `diff` must parse as standalone CLI actions,
    // not fall through to the "is a slash command" error. Both are
    // pure-local read-only introspection.
    assert_eq!(
        parse_args(&["config".to_string()]).expect("config should parse"),
        CliAction::Config {
            section: None,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["config".to_string(), "env".to_string()]).expect("config env should parse"),
        CliAction::Config {
            section: Some("env".to_string()),
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&[
            "config".to_string(),
            "--output-format".to_string(),
            "json".to_string(),
        ])
        .expect("config --output-format json should parse"),
        CliAction::Config {
            section: None,
            output_format: CliOutputFormat::Json,
        }
    );
    assert_eq!(
        parse_args(&["diff".to_string()]).expect("diff should parse"),
        CliAction::Diff {
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&[
            "diff".to_string(),
            "--output-format".to_string(),
            "json".to_string(),
        ])
        .expect("diff --output-format json should parse"),
        CliAction::Diff {
            output_format: CliOutputFormat::Json,
        }
    );
    // #147: empty / whitespace-only positional args must be rejected
    // with a specific error instead of falling through to the prompt
    // path (where they surface a misleading "missing Anthropic
    // credentials" error or burn API tokens on an empty prompt).
    let empty_err =
        parse_args(&["".to_string()]).expect_err("empty positional arg should be rejected");
    assert!(
        empty_err.starts_with("empty prompt:"),
        "empty-arg error should be specific, got: {empty_err}"
    );
    let whitespace_err = parse_args(&["   ".to_string()])
        .expect_err("whitespace-only positional arg should be rejected");
    assert!(
        whitespace_err.starts_with("empty prompt:"),
        "whitespace-only error should be specific, got: {whitespace_err}"
    );
    let multi_empty_err = parse_args(&["".to_string(), "".to_string()])
        .expect_err("multiple empty positional args should be rejected");
    assert!(
        multi_empty_err.starts_with("empty prompt:"),
        "multi-empty error should be specific, got: {multi_empty_err}"
    );
    // Typo guard from #108 must still take precedence for non-empty
    // single-word non-prompt-looking inputs.
    let typo_err = parse_args(&["sttaus".to_string()])
        .expect_err("typo'd subcommand should be caught by #108 guard");
    assert!(
        typo_err.contains("unknown subcommand:"),
        "typo guard should fire for 'sttaus', got: {typo_err}"
    );
    // #148: `--model` flag must be captured as model_flag_raw so status
    // JSON can report provenance (source: flag, raw: <user-input>).
    match parse_args(&[
        "--model".to_string(),
        "sonnet".to_string(),
        "status".to_string(),
    ])
    .expect("--model sonnet status should parse")
    {
        CliAction::Status {
            model,
            model_flag_raw,
            ..
        } => {
            assert_eq!(
                model, "anthropic/claude-sonnet-5-6",
                "sonnet alias should resolve"
            );
            assert_eq!(
                model_flag_raw.as_deref(),
                Some("sonnet"),
                "raw flag input should be preserved"
            );
        }
        other => panic!("expected CliAction::Status, got: {other:?}"),
    }
    // --model= form should also capture raw.
    match parse_args(&[
        "--model=anthropic/claude-opus-4-6".to_string(),
        "status".to_string(),
    ])
    .expect("--model=... status should parse")
    {
        CliAction::Status {
            model,
            model_flag_raw,
            ..
        } => {
            assert_eq!(model, "anthropic/claude-opus-4-6");
            assert_eq!(
                model_flag_raw.as_deref(),
                Some("anthropic/claude-opus-4-6"),
                "--model= form should also preserve raw input"
            );
        }
        other => panic!("expected CliAction::Status, got: {other:?}"),
    }
    match parse_args(&["--model=claude-opus-4-6".to_string(), "status".to_string()])
        .expect("bare Anthropic model should parse")
    {
        CliAction::Status {
            model,
            model_flag_raw,
            ..
        } => {
            assert_eq!(model, "claude-opus-4-6");
            assert_eq!(model_flag_raw.as_deref(), Some("claude-opus-4-6"));
        }
        other => panic!("expected CliAction::Status, got: {other:?}"),
    }
}

#[test]
fn dump_manifests_subcommand_accepts_explicit_manifest_dir() {
    let _guard = env_lock();
    assert_eq!(
        parse_args(&[
            "dump-manifests".to_string(),
            "--manifests-dir".to_string(),
            "/tmp/upstream".to_string(),
        ])
        .expect("dump-manifests should parse"),
        CliAction::DumpManifests {
            output_format: CliOutputFormat::Text,
            manifests_dir: Some(PathBuf::from("/tmp/upstream")),
        }
    );
    assert_eq!(
        parse_args(&[
            "dump-manifests".to_string(),
            "--manifests-dir=/tmp/upstream".to_string()
        ])
        .expect("inline dump-manifests flag should parse"),
        CliAction::DumpManifests {
            output_format: CliOutputFormat::Text,
            manifests_dir: Some(PathBuf::from("/tmp/upstream")),
        }
    );
}

#[test]
fn parses_acp_command_surfaces() {
    let _guard = env_lock();
    assert_eq!(
        parse_args(&["acp".to_string()]).expect("acp should parse"),
        CliAction::Acp {
            output_format: CliOutputFormat::Text,
        }
    );
    // `serve` runs the agent.
    assert!(matches!(
        parse_args(&["acp".to_string(), "serve".to_string()]).expect("acp serve should parse"),
        CliAction::AcpServe { .. }
    ));
    assert_eq!(
        parse_args(&["--acp".to_string()]).expect("--acp should parse"),
        CliAction::Acp {
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["-acp".to_string()]).expect("-acp should parse"),
        CliAction::Acp {
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&[
            "acp".to_string(),
            "--output-format".to_string(),
            "json".to_string()
        ])
        .expect("acp json should parse"),
        CliAction::Acp {
            output_format: CliOutputFormat::Json,
        }
    );
    let unsupported = parse_args(&["acp".to_string(), "start".to_string()])
        .expect_err("unknown ACP subcommand should fail with a typed contract");
    assert!(unsupported.contains("unsupported ACP invocation"));
}

#[test]
fn local_command_help_flags_stay_on_the_local_parser_path() {
    let _guard = env_lock();
    assert_eq!(
        parse_args(&["status".to_string(), "--help".to_string()])
            .expect("status help should parse"),
        CliAction::HelpTopic {
            topic: LocalHelpTopic::Status,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["sandbox".to_string(), "-h".to_string()]).expect("sandbox help should parse"),
        CliAction::HelpTopic {
            topic: LocalHelpTopic::Sandbox,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["doctor".to_string(), "--help".to_string()])
            .expect("doctor help should parse"),
        CliAction::HelpTopic {
            topic: LocalHelpTopic::Doctor,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["acp".to_string(), "--help".to_string()]).expect("acp help should parse"),
        CliAction::HelpTopic {
            topic: LocalHelpTopic::Acp,
            output_format: CliOutputFormat::Text,
        }
    );
}

#[test]
fn subcommand_help_flag_has_one_contract_across_all_subcommands_141() {
    let _guard = env_lock();
    // #141: every documented subcommand must resolve `<subcommand> --help`
    // to a subcommand-specific help topic, never to global help, never to
    // an "unknown option" error, never to the subcommand's primary output.
    let cases: &[(&str, LocalHelpTopic)] = &[
        ("status", LocalHelpTopic::Status),
        ("sandbox", LocalHelpTopic::Sandbox),
        ("doctor", LocalHelpTopic::Doctor),
        ("acp", LocalHelpTopic::Acp),
        ("init", LocalHelpTopic::Init),
        ("state", LocalHelpTopic::State),
        ("export", LocalHelpTopic::Export),
        ("version", LocalHelpTopic::Version),
        ("system-prompt", LocalHelpTopic::SystemPrompt),
        ("dump-manifests", LocalHelpTopic::DumpManifests),
        ("bootstrap-plan", LocalHelpTopic::BootstrapPlan),
    ];
    for (subcommand, expected_topic) in cases {
        for flag in ["--help", "-h"] {
            let parsed =
                parse_args(&[subcommand.to_string(), flag.to_string()]).unwrap_or_else(|error| {
                    panic!("`{subcommand} {flag}` should parse as help but errored: {error}")
                });
            assert_eq!(
                parsed,
                CliAction::HelpTopic {
                    topic: *expected_topic,
                    output_format: CliOutputFormat::Text,
                },
                "`{subcommand} {flag}` should resolve to HelpTopic({expected_topic:?})"
            );
        }
        let json_parsed = parse_args(&[
            subcommand.to_string(),
            "--help".to_string(),
            "--output-format".to_string(),
            "json".to_string(),
        ])
        .unwrap_or_else(|error| {
            panic!("`{subcommand} --help --output-format json` should parse: {error}")
        });
        assert_eq!(
            json_parsed,
            CliAction::HelpTopic {
                topic: *expected_topic,
                output_format: CliOutputFormat::Json,
            },
            "`{subcommand} --help --output-format json` should preserve json output format"
        );
        // And the rendered help must actually mention the subcommand name
        // (or its canonical title) so users know they got the right help.
        let rendered = render_help_topic(*expected_topic);
        assert!(
            !rendered.is_empty(),
            "{subcommand} help text should not be empty"
        );
        assert!(
            rendered.contains("Usage"),
            "{subcommand} help text should contain a Usage line"
        );
    }
}

#[test]
fn parses_single_word_command_aliases_without_falling_back_to_prompt_mode() {
    let _clean = CleanConfig::enter();
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    assert_eq!(
        parse_args(&["help".to_string()]).expect("help should parse"),
        CliAction::Help {
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["version".to_string()]).expect("version should parse"),
        CliAction::Version {
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["status".to_string()]).expect("status should parse"),
        CliAction::Status {
            model: DEFAULT_MODEL.to_string(),
            model_flag_raw: None, // #148: no --model flag passed
            permission_mode: PermissionModeProvenance::default_fallback(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
        }
    );
    assert_eq!(
        parse_args(&["sandbox".to_string()]).expect("sandbox should parse"),
        CliAction::Sandbox {
            output_format: CliOutputFormat::Text,
        }
    );
    // #152: `--json` on diagnostic verbs should hint the correct flag.
    let err = parse_args(&["doctor".to_string(), "--json".to_string()])
        .expect_err("`doctor --json` should fail with hint");
    assert!(
        err.contains("unrecognized argument `--json` for subcommand `doctor`"),
        "error should name the verb: {err}"
    );
    assert!(
        err.contains("Did you mean `--output-format json`?"),
        "error should hint the correct flag: {err}"
    );
    // Other unrecognized args should NOT trigger the --json hint.
    let err_other = parse_args(&["doctor".to_string(), "garbage".to_string()])
        .expect_err("`doctor garbage` should fail without --json hint");
    assert!(
        !err_other.contains("--output-format json"),
        "unrelated args should not trigger --json hint: {err_other}"
    );
    // #424: bare canonical GPT model ids should parse and route via provider
    // detection instead of forcing the local-only `openai/` routing prefix.
    match parse_args(&[
        "prompt".to_string(),
        "test".to_string(),
        "--model".to_string(),
        "gpt-4".to_string(),
    ])
    .expect("`--model gpt-4` should parse as a bare OpenAI model")
    {
        CliAction::Prompt { model, .. } => assert_eq!(model, "gpt-4"),
        other => panic!("expected CliAction::Prompt, got: {other:?}"),
    }
    let err_qwen = parse_args(&[
        "prompt".to_string(),
        "test".to_string(),
        "--model".to_string(),
        "qwen-plus".to_string(),
    ])
    .expect_err("`--model qwen-plus` should fail with DashScope hint");
    assert!(
        err_qwen.contains("Did you mean `dashscope/qwen-plus`?"),
        "Qwen model error should hint the dashscope/ prefix: {err_qwen}"
    );
    assert!(
        err_qwen.contains("DASHSCOPE_API_KEY"),
        "Qwen model error should mention env var: {err_qwen}"
    );
    // Unrelated invalid model should NOT get a hint
    let err_garbage = parse_args(&[
        "prompt".to_string(),
        "test".to_string(),
        "--model".to_string(),
        "asdfgh".to_string(),
    ])
    .expect_err("`--model asdfgh` should fail");
    assert!(
        !err_garbage.contains("Did you mean"),
        "Unrelated model errors should not get a hint: {err_garbage}"
    );

    let original_openai_base_url = std::env::var_os("OPENAI_BASE_URL");
    std::env::set_var("OPENAI_BASE_URL", "http://127.0.0.1:11434/v1");
    match parse_args(&[
        "prompt".to_string(),
        "test".to_string(),
        "--model".to_string(),
        "qwen2.5-coder:7b".to_string(),
    ])
    .expect("Ollama-style tag should parse when OPENAI_BASE_URL is set")
    {
        CliAction::Prompt { model, .. } => assert_eq!(model, "qwen2.5-coder:7b"),
        other => panic!("expected CliAction::Prompt, got: {other:?}"),
    }
    match parse_args(&[
        "prompt".to_string(),
        "test".to_string(),
        "--model".to_string(),
        "local/Qwen/Qwen3.6-27B-FP8".to_string(),
    ])
    .expect("local/ slash-containing model should parse")
    {
        CliAction::Prompt { model, .. } => assert_eq!(model, "local/Qwen/Qwen3.6-27B-FP8"),
        other => panic!("expected CliAction::Prompt, got: {other:?}"),
    }
    match original_openai_base_url {
        Some(value) => std::env::set_var("OPENAI_BASE_URL", value),
        None => std::env::remove_var("OPENAI_BASE_URL"),
    }
}

#[test]
fn parses_bare_export_subcommand_targeting_latest_session() {
    // given
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    let args = vec!["export".to_string()];

    // when
    let parsed = parse_args(&args).expect("bare export should parse");

    // then
    assert_eq!(
        parsed,
        CliAction::Export {
            session_reference: LATEST_SESSION_REFERENCE.to_string(),
            output_path: None,
            output_format: CliOutputFormat::Text,
        }
    );
}

#[test]
fn parses_export_subcommand_with_positional_output_path() {
    let _guard = env_lock();
    // given
    let args = vec!["export".to_string(), "conversation.md".to_string()];

    // when
    let parsed = parse_args(&args).expect("export with path should parse");

    // then
    assert_eq!(
        parsed,
        CliAction::Export {
            session_reference: LATEST_SESSION_REFERENCE.to_string(),
            output_path: Some(PathBuf::from("conversation.md")),
            output_format: CliOutputFormat::Text,
        }
    );
}

#[test]
fn parses_export_subcommand_with_session_and_output_flags() {
    let _guard = env_lock();
    // given
    let args = vec![
        "export".to_string(),
        "--session".to_string(),
        "session-alpha".to_string(),
        "--output".to_string(),
        "/tmp/share.md".to_string(),
    ];

    // when
    let parsed = parse_args(&args).expect("export flags should parse");

    // then
    assert_eq!(
        parsed,
        CliAction::Export {
            session_reference: "session-alpha".to_string(),
            output_path: Some(PathBuf::from("/tmp/share.md")),
            output_format: CliOutputFormat::Text,
        }
    );
}

#[test]
fn parses_export_subcommand_with_inline_flag_values() {
    let _guard = env_lock();
    // given
    let args = vec![
        "export".to_string(),
        "--session=session-beta".to_string(),
        "--output=/tmp/beta.md".to_string(),
    ];

    // when
    let parsed = parse_args(&args).expect("export inline flags should parse");

    // then
    assert_eq!(
        parsed,
        CliAction::Export {
            session_reference: "session-beta".to_string(),
            output_path: Some(PathBuf::from("/tmp/beta.md")),
            output_format: CliOutputFormat::Text,
        }
    );
}

#[test]
fn parses_export_subcommand_with_json_output_format() {
    let _guard = env_lock();
    // given
    let args = vec![
        "--output-format=json".to_string(),
        "export".to_string(),
        "/tmp/notes.md".to_string(),
    ];

    // when
    let parsed = parse_args(&args).expect("json export should parse");

    // then
    assert_eq!(
        parsed,
        CliAction::Export {
            session_reference: LATEST_SESSION_REFERENCE.to_string(),
            output_path: Some(PathBuf::from("/tmp/notes.md")),
            output_format: CliOutputFormat::Json,
        }
    );
}

#[test]
fn rejects_unknown_export_options_with_helpful_message() {
    let _guard = env_lock();
    // given
    let args = vec!["export".to_string(), "--bogus".to_string()];

    // when
    let error = parse_args(&args).expect_err("unknown export option should fail");

    // then
    assert!(error.contains("unknown export option: --bogus"));
}

#[test]
fn rejects_export_with_extra_positional_after_path() {
    let _guard = env_lock();
    // given
    let args = vec![
        "export".to_string(),
        "first.md".to_string(),
        "second.md".to_string(),
    ];

    // when
    let error = parse_args(&args).expect_err("multiple positionals should fail");

    // then
    assert!(error.contains("unexpected export argument: second.md"));
}

#[test]
fn parse_export_args_helper_defaults_to_latest_reference_and_no_output() {
    // given
    let args: Vec<String> = vec![];

    // when
    let parsed =
        parse_export_args(&args, CliOutputFormat::Text).expect("empty export args should parse");

    // then
    assert_eq!(
        parsed,
        CliAction::Export {
            session_reference: LATEST_SESSION_REFERENCE.to_string(),
            output_path: None,
            output_format: CliOutputFormat::Text,
        }
    );
}

#[test]
fn parses_json_output_for_mcp_and_skills_commands() {
    let _guard = env_lock();
    assert_eq!(
        parse_args(&["--output-format=json".to_string(), "mcp".to_string()])
            .expect("json mcp should parse"),
        CliAction::Mcp {
            args: None,
            output_format: CliOutputFormat::Json,
        }
    );
    assert_eq!(
        parse_args(&[
            "--output-format=json".to_string(),
            "/skills".to_string(),
            "help".to_string(),
        ])
        .expect("json /skills help should parse"),
        CliAction::Skills {
            args: Some("help".to_string()),
            output_format: CliOutputFormat::Json,
        }
    );
}

#[test]
fn single_word_slash_command_names_return_guidance_instead_of_hitting_prompt_mode() {
    let _guard = env_lock();
    let error = parse_args(&["cost".to_string()]).expect_err("cost should return guidance");
    assert!(error.contains("slash command"));
    assert!(error.contains("/cost"));
}

#[test]
fn multi_word_prompt_still_uses_shorthand_prompt_mode() {
    let _guard = env_lock();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    // Input is ["--model", "opus", "please", "debug", "this"] so the joined
    // prompt shorthand must stay a normal multi-word prompt while still
    // honoring alias validation at parse time.
    assert_eq!(
        parse_args(&[
            "--model".to_string(),
            "opus".to_string(),
            "please".to_string(),
            "debug".to_string(),
            "this".to_string(),
        ])
        .expect("prompt shorthand should still work"),
        CliAction::Prompt {
            prompt: "please debug this".to_string(),
            model: "anthropic/claude-opus-5-6".to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: default_permission_mode(),
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn parses_direct_agents_mcp_and_skills_slash_commands() {
    let _clean = CleanConfig::enter();
    let _guard = env_lock();
    let _cwd_guard = cwd_guard();
    std::env::remove_var("RUSTY_CLAUDE_PERMISSION_MODE");
    assert_eq!(
        parse_args(&["/agents".to_string()]).expect("/agents should parse"),
        CliAction::Agents {
            args: None,
            output_format: CliOutputFormat::Text
        }
    );
    assert_eq!(
        parse_args(&["/mcp".to_string(), "show".to_string(), "demo".to_string()])
            .expect("/mcp show demo should parse"),
        CliAction::Mcp {
            args: Some("show demo".to_string()),
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["/skills".to_string()]).expect("/skills should parse"),
        CliAction::Skills {
            args: None,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["/skill".to_string()]).expect("/skill should parse"),
        CliAction::Skills {
            args: None,
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["/skills".to_string(), "help".to_string()])
            .expect("/skills help should parse"),
        CliAction::Skills {
            args: Some("help".to_string()),
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["/skill".to_string(), "list".to_string()]).expect("/skill list should parse"),
        CliAction::Skills {
            args: Some("list".to_string()),
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&[
            "/skills".to_string(),
            "help".to_string(),
            "overview".to_string()
        ])
        .expect("/skills help overview should invoke"),
        CliAction::Prompt {
            prompt: "$help overview".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: default_permission_mode(),
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
    assert_eq!(
        parse_args(&[
            "/skills".to_string(),
            "install".to_string(),
            "./fixtures/help-skill".to_string(),
        ])
        .expect("/skills install should parse"),
        CliAction::Skills {
            args: Some("install ./fixtures/help-skill".to_string()),
            output_format: CliOutputFormat::Text,
        }
    );
    assert_eq!(
        parse_args(&["/skills".to_string(), "/test".to_string()])
            .expect("/skills /test should normalize to a single skill prompt prefix"),
        CliAction::Prompt {
            prompt: "$test".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: default_permission_mode(),
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
    assert_eq!(
        parse_args(&["/status".to_string()]).expect("/status should parse as local status"),
        CliAction::Status {
            model: DEFAULT_MODEL.to_string(),
            model_flag_raw: None,
            permission_mode: PermissionModeProvenance::default_fallback(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
        }
    );
}

#[test]
fn direct_slash_commands_surface_shared_validation_errors() {
    let _guard = env_lock();
    let compact_error = parse_args(&["/compact".to_string(), "now".to_string()])
        .expect_err("invalid /compact shape should be rejected");
    assert!(compact_error.contains("Unexpected arguments for /compact."));
    assert!(compact_error.contains("Usage            /compact"));

    let plugins_error = parse_args(&[
        "/plugins".to_string(),
        "list".to_string(),
        "extra".to_string(),
    ])
    .expect_err("invalid /plugins list shape should be rejected");
    assert!(plugins_error.contains("Usage: /plugin list"));
    assert!(plugins_error.contains("Aliases          /plugins, /marketplace"));

    for alias in ["/plugin", "/plugins", "/marketplace"] {
        let error = parse_args(&[alias.to_string()])
            .expect_err("valid plugin slash aliases are local/interactive, never prompts");
        // #829: prefix changed from "interactive-only" to "interactive_only:"
        assert!(
            error.contains("interactive_only:") || error.contains("interactive-only"),
            "{alias} should reject as an interactive plugin command outside the REPL, got: {error}"
        );
    }
}

#[test]
fn typoed_doctor_subcommand_returns_did_you_mean_error() {
    let _guard = env_lock();
    let error = parse_args(&["doctorr".to_string()]).expect_err("doctorr should error");
    assert!(error.contains("unknown subcommand: doctorr."));
    assert!(error.contains("Did you mean"));
    assert!(error.contains("doctor"));
}

#[test]
fn typoed_skills_subcommand_returns_did_you_mean_error() {
    let _guard = env_lock();
    let error = parse_args(&["skilsl".to_string()]).expect_err("skilsl should error");
    assert!(error.contains("unknown subcommand: skilsl."));
    assert!(error.contains("skills"));
}

#[test]
fn unsupported_skills_actions_return_typed_error_683() {
    let _guard = env_lock();
    let error = parse_args(&["skills".to_string(), "add".to_string()])
        .expect_err("skills add should error");
    assert!(
        error.contains("unsupported skills action"),
        "skills add should contain 'unsupported skills action', got: {error}"
    );
    assert_eq!(
        classify_error_kind(&error),
        "unsupported_skills_action",
        "skills add should classify as unsupported_skills_action, got: {error}"
    );

    for action in ["remove", "uninstall", "delete"] {
        assert_eq!(
                parse_args(&["skills".to_string(), action.to_string()])
                    .unwrap_or_else(|_| panic!("skills {action} should parse")),
                CliAction::Skills {
                    args: Some(action.to_string()),
                    output_format: CliOutputFormat::Text,
                },
                "skills {action} should route locally so missing targets are handled without credentials"
            );
    }
}

#[test]
fn typoed_status_subcommand_returns_did_you_mean_error() {
    let _guard = env_lock();
    let error = parse_args(&["statuss".to_string()]).expect_err("statuss should error");
    assert!(error.contains("unknown subcommand: statuss."));
    assert!(error.contains("status"));
}

#[test]
fn typoed_export_subcommand_returns_did_you_mean_error() {
    let _guard = env_lock();
    let error = parse_args(&["exporrt".to_string()]).expect_err("exporrt should error");
    assert!(error.contains("unknown subcommand: exporrt."));
    assert!(error.contains("Did you mean"));
    assert!(error.contains("export"));
}

#[test]
fn typoed_mcp_subcommand_returns_did_you_mean_error() {
    let _guard = env_lock();
    let error = parse_args(&["mcpp".to_string()]).expect_err("mcpp should error");
    assert!(error.contains("unknown subcommand: mcpp."));
    assert!(error.contains("mcp"));
}

#[test]
fn multi_word_prompt_still_bypasses_subcommand_typo_guard() {
    let _guard = env_lock();
    assert_eq!(
        parse_args(&[
            "hello".to_string(),
            "world".to_string(),
            "this".to_string(),
            "is".to_string(),
            "a".to_string(),
            "prompt".to_string(),
        ])
        .expect("multi-word prompt should still parse"),
        CliAction::Prompt {
            prompt: "hello world this is a prompt".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: default_permission_mode(),
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn prompt_subcommand_allows_literal_typo_word() {
    let _clean = CleanConfig::enter();
    assert_eq!(
        parse_args(&["prompt".to_string(), "doctorr".to_string()])
            .expect("explicit prompt subcommand should allow literal typo word"),
        CliAction::Prompt {
            prompt: "doctorr".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn punctuation_bearing_single_token_still_dispatches_to_prompt() {
    let _clean = CleanConfig::enter();
    // #140: Guard against test pollution — isolate cwd + env so this test
    // doesn't pick up a stale .ene/settings.json from other tests that
    // may have set `permissionMode: acceptEdits` in a shared cwd.
    let _guard = env_lock();
    let root = temp_dir();
    let cwd = root.join("project");
    std::fs::create_dir_all(&cwd).expect("project dir should exist");
    let result = with_current_dir(&cwd, || {
        parse_args(&["PARITY_SCENARIO:bash_permission_prompt_approved".to_string()])
            .expect("scenario token should still dispatch to prompt")
    });
    assert_eq!(
        result,
        CliAction::Prompt {
            prompt: "PARITY_SCENARIO:bash_permission_prompt_approved".to_string(),
            model: DEFAULT_MODEL.to_string(),
            output_format: CliOutputFormat::Text,
            allowed_tools: None,
            permission_mode: PermissionMode::WorkspaceWrite,
            compact: false,
            base_commit: None,
            reasoning_effort: None,
            allow_broad_cwd: false,
            resume: None,
        }
    );
}

#[test]
fn parses_resume_flag_with_slash_command() {
    let _guard = env_lock();
    let args = vec![
        "--resume".to_string(),
        "session.jsonl".to_string(),
        "/compact".to_string(),
    ];
    assert_eq!(
        parse_args(&args).expect("args should parse"),
        CliAction::ResumeSession {
            session_path: PathBuf::from("session.jsonl"),
            commands: vec!["/compact".to_string()],
            output_format: CliOutputFormat::Text,
            allow_broad_cwd: false,
        }
    );
}

#[test]
fn parses_resume_flag_without_path_as_latest_session() {
    let _guard = env_lock();
    assert_eq!(
        parse_args(&["--resume".to_string()]).expect("args should parse"),
        CliAction::ResumeSession {
            session_path: PathBuf::from("latest"),
            commands: vec![],
            output_format: CliOutputFormat::Text,
            allow_broad_cwd: false,
        }
    );
    assert_eq!(
        parse_args(&["--resume".to_string(), "/status".to_string()])
            .expect("resume shortcut should parse"),
        CliAction::ResumeSession {
            session_path: PathBuf::from("latest"),
            commands: vec!["/status".to_string()],
            output_format: CliOutputFormat::Text,
            allow_broad_cwd: false,
        }
    );
}

#[test]
fn parses_resume_flag_with_multiple_slash_commands() {
    let _guard = env_lock();
    let args = vec![
        "--resume".to_string(),
        "session.jsonl".to_string(),
        "/status".to_string(),
        "/compact".to_string(),
        "/cost".to_string(),
    ];
    assert_eq!(
        parse_args(&args).expect("args should parse"),
        CliAction::ResumeSession {
            session_path: PathBuf::from("session.jsonl"),
            commands: vec![
                "/status".to_string(),
                "/compact".to_string(),
                "/cost".to_string(),
            ],
            output_format: CliOutputFormat::Text,
            allow_broad_cwd: false,
        }
    );
}

#[test]
fn rejects_unknown_options_with_helpful_guidance() {
    let _guard = env_lock();
    let error = parse_args(&["--resum".to_string()]).expect_err("unknown option should fail");
    assert!(error.contains("unknown option: --resum"));
    assert!(error.contains("Did you mean --resume?"));
    assert!(error.contains("ene --help"));
}

#[test]
fn parses_resume_flag_with_slash_command_arguments() {
    let _guard = env_lock();
    let args = vec![
        "--resume".to_string(),
        "session.jsonl".to_string(),
        "/export".to_string(),
        "notes.txt".to_string(),
        "/clear".to_string(),
        "--confirm".to_string(),
    ];
    assert_eq!(
        parse_args(&args).expect("args should parse"),
        CliAction::ResumeSession {
            session_path: PathBuf::from("session.jsonl"),
            commands: vec![
                "/export notes.txt".to_string(),
                "/clear --confirm".to_string(),
            ],
            output_format: CliOutputFormat::Text,
            allow_broad_cwd: false,
        }
    );
}

#[test]
fn parses_resume_flag_with_absolute_export_path() {
    let _guard = env_lock();
    let args = vec![
        "--resume".to_string(),
        "session.jsonl".to_string(),
        "/export".to_string(),
        "/tmp/notes.txt".to_string(),
        "/status".to_string(),
    ];
    assert_eq!(
        parse_args(&args).expect("args should parse"),
        CliAction::ResumeSession {
            session_path: PathBuf::from("session.jsonl"),
            commands: vec!["/export /tmp/notes.txt".to_string(), "/status".to_string()],
            output_format: CliOutputFormat::Text,
            allow_broad_cwd: false,
        }
    );
}

#[test]
fn rejects_invalid_reasoning_effort_value() {
    let _guard = env_lock();
    let err = parse_args(&[
        "--reasoning-effort".to_string(),
        "turbo".to_string(),
        "prompt".to_string(),
        "hello".to_string(),
    ])
    .unwrap_err();
    assert!(
        err.contains("invalid value for --reasoning-effort"),
        "unexpected error: {err}"
    );
    assert!(err.contains("turbo"), "unexpected error: {err}");
}

#[test]
fn accepts_valid_reasoning_effort_values() {
    let _guard = env_lock();
    for value in ["low", "medium", "high", "xhigh", "max"] {
        let result = parse_args(&[
            "--reasoning-effort".to_string(),
            value.to_string(),
            "prompt".to_string(),
            "hello".to_string(),
        ]);
        assert!(
            result.is_ok(),
            "--reasoning-effort {value} should be accepted, got: {result:?}"
        );
        if let Ok(CliAction::Prompt {
            reasoning_effort, ..
        }) = result
        {
            assert_eq!(reasoning_effort.as_deref(), Some(value));
        }
    }
}

#[test]
fn web_flag_and_subcommand_parse_their_options() {
    let args = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
    match parse_args(&args(&["--web"])).expect("--web parses") {
        CliAction::Web { options } => assert_eq!(options, ene_web::WebOptions::default()),
        other => panic!("expected web, got {other:?}"),
    }
    match parse_args(&args(&[
        "web",
        "--port",
        "9000",
        "--host",
        "0.0.0.0",
        "--no-open",
    ]))
    .expect("web options parse")
    {
        CliAction::Web { options } => {
            assert_eq!(options.port, Some(9000));
            assert!(options.host.is_unspecified());
            assert!(!options.open);
        }
        other => panic!("expected web, got {other:?}"),
    }
    match parse_args(&args(&["--web", "--port=8800"])).expect("inline value parses") {
        CliAction::Web { options } => assert_eq!(options.port, Some(8800)),
        other => panic!("expected web, got {other:?}"),
    }
    assert!(parse_args(&args(&["--web", "--port", "nope"])).is_err());
    assert!(parse_args(&args(&["--web", "--bogus"])).is_err());
    assert_eq!(
        parse_args(&args(&["--run-due-tasks"])).expect("timer flag parses"),
        CliAction::RunDueTasks
    );
}

#[test]
fn a_prompt_can_continue_a_saved_session() {
    let _clean = CleanConfig::enter();
    let _guard = env_lock();
    let resumed = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        match parse_args(&args) {
            Ok(CliAction::Prompt { prompt, resume, .. }) => {
                assert_eq!(prompt, "go on");
                Ok(resume)
            }
            Ok(other) => panic!("expected a prompt, got {other:?}"),
            Err(error) => Err(error),
        }
    };
    let named = Ok(Some("session-1".to_string()));
    let latest = Ok(Some("latest".to_string()));
    assert_eq!(resumed(&["-p", "go on"]), Ok(None));
    assert_eq!(resumed(&["-p", "go on", "--resume", "session-1"]), named);
    assert_eq!(resumed(&["--resume", "session-1", "-p", "go on"]), named);
    assert_eq!(resumed(&["--resume=session-1", "-p", "go on"]), named);
    assert_eq!(resumed(&["-p", "go on", "--resume"]), latest);
    assert_eq!(resumed(&["--continue", "-p", "go on"]), latest);
    assert_eq!(resumed(&["-p", "go on", "-c", "--model", "opus"]), latest);
    // A slash command runs on the session instead of a prompt: not both.
    assert!(resumed(&["-p", "go on", "--resume", "latest", "/status"]).is_err());
}
