//! What `ene` can be asked to do. The binary's `cli_args.rs` makes a
//! [`CliAction`] of the command line; [`crate::cli_main`] carries it out.

#[allow(clippy::wildcard_imports)]
use crate::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    /// `ene desktop-agent`: one session for the desktop app over JSON lines.
    DesktopAgent {
        model: String,
        allowed_tools: Option<AllowedToolSet>,
        permission_mode: PermissionMode,
        resume: Option<String>,
        /// Keep nothing on disk: the session file is removed and never saved.
        incognito: bool,
        allow_broad_cwd: bool,
    },
    /// `ene desktop`: the same as `ene --web` (the desktop window is retired).
    Desktop,
    /// `ene --web` / `ene web`: the chat app in a browser.
    Web {
        options: ene_web::WebOptions,
    },
    /// `ene --run-due-tasks`: the systemd timer's run of due scheduled tasks.
    RunDueTasks,
    DumpManifests {
        output_format: CliOutputFormat,
        manifests_dir: Option<PathBuf>,
    },
    BootstrapPlan {
        output_format: CliOutputFormat,
    },
    Agents {
        args: Option<String>,
        output_format: CliOutputFormat,
    },
    Mcp {
        args: Option<String>,
        output_format: CliOutputFormat,
    },
    Skills {
        args: Option<String>,
        output_format: CliOutputFormat,
    },
    Plugins {
        action: Option<String>,
        target: Option<String>,
        output_format: CliOutputFormat,
    },
    PrintSystemPrompt {
        cwd: PathBuf,
        date: String,
        model: String,
        output_format: CliOutputFormat,
    },
    Version {
        output_format: CliOutputFormat,
    },
    SessionList {
        output_format: CliOutputFormat,
    },
    ResumeSession {
        session_path: PathBuf,
        commands: Vec<String>,
        output_format: CliOutputFormat,
        allow_broad_cwd: bool,
    },
    Status {
        model: String,
        // #148: raw `--model` flag input (pre-alias-resolution), if any.
        // None means no flag was supplied; env/config/default fallback is
        // resolved inside `print_status_snapshot`.
        model_flag_raw: Option<String>,
        permission_mode: PermissionModeProvenance,
        output_format: CliOutputFormat,
        allowed_tools: Option<AllowedToolSet>,
    },
    Sandbox {
        output_format: CliOutputFormat,
    },
    Prompt {
        prompt: String,
        model: String,
        output_format: CliOutputFormat,
        allowed_tools: Option<AllowedToolSet>,
        permission_mode: PermissionMode,
        compact: bool,
        base_commit: Option<String>,
        reasoning_effort: Option<String>,
        allow_broad_cwd: bool,
        /// `-p … --resume [session]`: the saved session it continues.
        resume: Option<String>,
    },
    /// A [`Self::Prompt`] held to limits (`--max-turns`, …).
    Limited {
        limits: ene_session::limits::PromptLimits,
        action: Box<CliAction>,
    },
    Doctor {
        output_format: CliOutputFormat,
        permission_mode: PermissionModeProvenance,
    },
    /// `ene security [audit]`: see `security_audit`.
    Security {
        output_format: CliOutputFormat,
        permission_mode: PermissionModeProvenance,
    },
    Acp {
        output_format: CliOutputFormat,
    },
    /// `ene acp serve`: ene as an Agent Client Protocol agent on stdio.
    AcpServe {
        model: String,
        allowed_tools: Option<AllowedToolSet>,
        permission_mode: PermissionMode,
    },
    State {
        output_format: CliOutputFormat,
    },
    Init {
        output_format: CliOutputFormat,
    },
    /// `ene trust`: review and approve the project config files in the
    /// current directory, whose settings are ignored until then.
    Trust,
    Setup {
        output_format: CliOutputFormat,
    },
    // #146: `ene config` and `ene diff` are pure-local read-only
    // introspection commands; wire them as standalone CLI subcommands.
    Config {
        section: Option<String>,
        output_format: CliOutputFormat,
    },
    Models {
        action: Option<String>,
        output_format: CliOutputFormat,
    },
    Diff {
        output_format: CliOutputFormat,
    },
    Export {
        session_reference: String,
        output_path: Option<PathBuf>,
        output_format: CliOutputFormat,
    },
    Repl {
        model: String,
        allowed_tools: Option<AllowedToolSet>,
        permission_mode: PermissionMode,
        base_commit: Option<String>,
        reasoning_effort: Option<String>,
        allow_broad_cwd: bool,
        /// `ene --resume [session]`: continue this session.
        resume: Option<String>,
    },
    HelpTopic {
        topic: LocalHelpTopic,
        output_format: CliOutputFormat,
    },
    // prompt-mode formatting is only supported for non-interactive runs
    Help {
        output_format: CliOutputFormat,
    },
}
