use std::collections::{BTreeMap, HashSet};
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Process-lifetime set of already-emitted config deprecation warning strings.
/// Prevents duplicate warnings when `ConfigLoader::load()` is called multiple
/// times within a single CLI invocation. (ROADMAP #698)
static EMITTED_CONFIG_WARNINGS: std::sync::OnceLock<Mutex<HashSet<String>>> =
    std::sync::OnceLock::new();

/// When set to `true`, `emit_config_warning_once` silently drops all prose
/// deprecation warnings instead of writing them to stderr.  Set this flag
/// before any settings load when `--output-format json` is active so that
/// JSON-mode machine consumers see empty stderr on success.  (#824)
static SUPPRESS_CONFIG_WARNINGS_STDERR: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Call this once at startup when `--output-format json` is active.
pub fn suppress_config_warnings_for_json_mode() {
    SUPPRESS_CONFIG_WARNINGS_STDERR.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn emit_config_warning_once(warning: &str) {
    if SUPPRESS_CONFIG_WARNINGS_STDERR.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let set = EMITTED_CONFIG_WARNINGS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = set.lock().unwrap_or_else(|e| e.into_inner());
    if guard.insert(warning.to_string()) {
        eprintln!("warning: {warning}");
    }
}

/// Warnings about untrusted project files, while [`hold_untrusted_warnings`]
/// keeps them back.
static HELD_UNTRUSTED_WARNINGS: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// Keeps back the warnings about untrusted project files until
/// [`release_untrusted_warnings`]: an interactive start asks about the files
/// instead.
pub fn hold_untrusted_warnings() {
    *HELD_UNTRUSTED_WARNINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Vec::new());
}

/// Ends [`hold_untrusted_warnings`]. What was held is printed, or with `print`
/// off counts as said: the user is asked about those files instead.
pub fn release_untrusted_warnings(print: bool) {
    let held = HELD_UNTRUSTED_WARNINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    for warning in held.into_iter().flatten() {
        if print {
            emit_config_warning_once(&warning);
        } else {
            EMITTED_CONFIG_WARNINGS
                .get_or_init(|| Mutex::new(HashSet::new()))
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(warning);
        }
    }
}

fn emit_untrusted_warning(warning: String) {
    let mut held = HELD_UNTRUSTED_WARNINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(held) = held.as_mut() {
        held.push(warning);
    } else {
        emit_config_warning_once(&warning);
    }
}

use crate::json::JsonValue;
use crate::sandbox::{FilesystemIsolationMode, SandboxConfig};

mod parse;
#[allow(unused_imports)]
pub use parse::*;

mod user_settings;
#[allow(unused_imports)]
pub use user_settings::*;

/// Schema name advertised by generated settings files.
pub const ENE_SETTINGS_SCHEMA_NAME: &str = "SettingsSchema";

/// Origin of a loaded settings file in the configuration precedence chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfigSource {
    User,
    Project,
    Local,
}

/// Effective permission mode after decoding config values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedPermissionMode {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

/// A discovered config file and the scope it contributes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigEntry {
    pub source: ConfigSource,
    pub path: PathBuf,
}

/// Fully merged runtime configuration plus parsed feature-specific views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    merged: BTreeMap<String, JsonValue>,
    loaded_entries: Vec<ConfigEntry>,
    feature_config: RuntimeFeatureConfig,
}

/// Machine-readable load state for a discovered config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFileStatus {
    Loaded,
    NotFound,
    Skipped,
    LoadError,
}

impl ConfigFileStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Loaded => "loaded",
            Self::NotFound => "not_found",
            Self::Skipped => "skipped",
            Self::LoadError => "load_error",
        }
    }
}

/// Structured status for one discovered config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFileReport {
    pub entry: ConfigEntry,
    pub loaded: bool,
    pub status: ConfigFileStatus,
    pub reason: Option<String>,
    pub detail: Option<String>,
    pub precedence_rank: usize,
    pub wins_for_keys: Vec<String>,
    pub shadowed_keys: Vec<String>,
    key_paths: Vec<String>,
}

/// Best-effort inspection of the config discovery and load pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigInspection {
    pub files: Vec<ConfigFileReport>,
    pub runtime_config: Option<RuntimeConfig>,
    pub warnings: Vec<String>,
    pub load_error: Option<String>,
}

/// Parsed plugin-related settings extracted from runtime config.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimePluginConfig {
    enabled_plugins: BTreeMap<String, bool>,
    external_directories: Vec<String>,
    install_root: Option<String>,
    registry_path: Option<String>,
    bundled_root: Option<String>,
    max_output_tokens: Option<u32>,
    /// `plugins.allow`: when set, only these installed plugins load.
    allow: Option<Vec<String>>,
    /// `plugins.installPolicy`: a command asked about each install.
    install_policy: Option<String>,
}

/// API timeout and retry configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiTimeoutConfig {
    /// Connect timeout in seconds. Defaults to 30.
    pub connect_timeout_secs: u64,
    /// Request timeout in seconds. Defaults to 300 (5 minutes).
    pub request_timeout_secs: u64,
    /// Maximum retry attempts on transient failures. Defaults to 8.
    pub max_retries: u32,
}

impl Default for ApiTimeoutConfig {
    fn default() -> Self {
        Self {
            connect_timeout_secs: 30,
            request_timeout_secs: 300,
            max_retries: 8,
        }
    }
}

/// Structured feature configuration consumed by runtime subsystems.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimeFeatureConfig {
    hooks: RuntimeHookConfig,
    plugins: RuntimePluginConfig,
    mcp: McpConfigCollection,
    oauth: Option<OAuthConfig>,
    model: Option<String>,
    aliases: BTreeMap<String, String>,
    permission_mode: Option<ResolvedPermissionMode>,
    permission_rules: RuntimePermissionRuleConfig,
    sandbox: SandboxConfig,
    provider_fallbacks: ProviderFallbackConfig,
    trusted_roots: Vec<String>,
    api_timeout: ApiTimeoutConfig,
    rules_import: RulesImportConfig,
    provider: RuntimeProviderConfig,
    /// `disableSkillShellExecution`: skills' inline `` !`command` `` lines
    /// are left as text instead of being run.
    skill_shell_disabled: bool,
    /// `agents.maxParallel`: how many sub-agents run at once (1..=64,
    /// default 6). A project or local file may lower the user's value, never
    /// raise it, so a cloned repo cannot spend more of the user's quota.
    agents_max_parallel: usize,
}

/// Settings that a user's own `~/.ene/settings.json` turns on for every
/// project: a project's `.ene/settings.json` cannot turn them back off.
const USER_WINS_FLAGS: &[&str] = &["disableAllHooks", "disableSkillShellExecution"];

/// Reads a valid `agents.maxParallel` (an integer in 1..=64) from a settings
/// object, if present and in range.
fn read_agents_max_parallel(object: &BTreeMap<String, JsonValue>) -> Option<usize> {
    let value = object
        .get("agents")?
        .as_object()?
        .get("maxParallel")?
        .as_i64()?;
    let (lo, hi) = (
        crate::agent_limiter::MIN_MAX_PARALLEL as i64,
        crate::agent_limiter::MAX_MAX_PARALLEL as i64,
    );
    (lo..=hi).contains(&value).then_some(value as usize)
}

/// The effective `agents.maxParallel`. The ceiling is the user's own setting
/// (or the default): a project or local file may lower it, never raise it.
fn parse_agents_max_parallel(
    merged: &BTreeMap<String, JsonValue>,
    entries: &[ConfigEntry],
) -> usize {
    let ceiling = entries
        .iter()
        .filter(|entry| entry.source == ConfigSource::User)
        .filter_map(|entry| match read_optional_json_object(&entry.path) {
            Ok(OptionalConfigFile::Loaded(parsed)) => read_agents_max_parallel(&parsed.object),
            _ => None,
        })
        .next_back()
        .unwrap_or(crate::agent_limiter::DEFAULT_MAX_PARALLEL);
    let requested =
        read_agents_max_parallel(merged).unwrap_or(crate::agent_limiter::DEFAULT_MAX_PARALLEL);
    requested.min(ceiling)
}

/// Applies [`USER_WINS_FLAGS`]: a flag set to `true` in a user-level file
/// stays `true` in the merged settings whatever later files say.
fn apply_user_wins_flags(merged: &mut BTreeMap<String, JsonValue>, entries: &[ConfigEntry]) {
    for entry in entries
        .iter()
        .filter(|entry| entry.source == ConfigSource::User)
    {
        let Ok(OptionalConfigFile::Loaded(parsed)) = read_optional_json_object(&entry.path) else {
            continue;
        };
        for flag in USER_WINS_FLAGS {
            if parsed.object.get(*flag).and_then(JsonValue::as_bool) == Some(true) {
                merged.insert((*flag).to_string(), JsonValue::Bool(true));
            }
        }
    }
}

/// Controls which external AI coding framework rules are imported into the system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RulesImportConfig {
    /// Import from all supported frameworks when files are detected.
    #[default]
    Auto,
    /// Do not import external framework rules; keep Ene instruction files only.
    None,
    /// Import only the named frameworks.
    List(Vec<String>),
}

impl RulesImportConfig {
    #[must_use]
    pub fn should_import(&self, framework: &str) -> bool {
        match self {
            Self::Auto => true,
            Self::None => false,
            Self::List(frameworks) => frameworks
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(framework)),
        }
    }
}

/// Stored provider configuration from the setup wizard.
///
/// Represents the `provider` section in `~/.ene/settings.json`, used as a
/// fallback when environment variables are absent (3-tier resolution:
/// env var > .env file > stored config).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimeProviderConfig {
    kind: Option<String>,
    api_key: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
}

impl RuntimeProviderConfig {
    #[must_use]
    pub fn kind(&self) -> Option<&str> {
        self.kind.as_deref()
    }

    #[must_use]
    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
    }

    #[must_use]
    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }
}

/// Ordered chain of fallback model identifiers used when the primary
/// provider returns a retryable failure (429/500/503/etc.). The chain is
/// strict: each entry is tried in order until one succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderFallbackConfig {
    primary: Option<String>,
    fallbacks: Vec<String>,
    from_local: bool,
}

/// Hook command lists grouped by lifecycle stage.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimeHookConfig {
    pre_tool_use: Vec<RuntimeHookCommand>,
    post_tool_use: Vec<RuntimeHookCommand>,
    post_tool_use_failure: Vec<RuntimeHookCommand>,
    /// Run before a prompt is sent; may block it or add context.
    user_prompt_submit: Vec<RuntimeHookCommand>,
    /// Run when the user interrupts a turn (Esc, Ctrl+C).
    interrupt: Vec<RuntimeHookCommand>,
    /// Run before a skill's inline `` !`command` `` runs; may deny it.
    pre_skill_shell_command: Vec<RuntimeHookCommand>,
    /// The session events ([`SESSION_HOOK_EVENTS`]), by event name.
    session_events: BTreeMap<&'static str, Vec<RuntimeHookCommand>>,
    invalid_hooks: Vec<RuntimeInvalidHookConfig>,
}

/// Hook events about a session as a whole rather than one tool or prompt.
pub const SESSION_HOOK_EVENTS: [&str; 7] = [
    "SessionStart",
    "SessionEnd",
    "Stop",
    "SubagentStop",
    "PreCompact",
    "Notification",
    "PermissionRequest",
];

/// What a failing hook (non-zero exit other than 2, or a crash) does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HookOnFailure {
    /// Stop the remaining hooks and report the failure (the default).
    #[default]
    Stop,
    /// Report the failure and run the remaining hooks as if it had passed.
    Continue,
    /// Treat the failure as a denial: block the tool call or prompt.
    Block,
}

/// What a hook does with its event.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HookKind {
    /// Runs a shell command and waits for it.
    #[default]
    Command,
    /// Starts a shell command and goes on (`"async": true`).
    Background,
    /// Sends it to a URL, with these headers.
    Http(BTreeMap<String, String>),
    /// Asks a model about it (`None`: the default one).
    Prompt(Option<String>),
}

/// A hook plus optional tool matcher from object-style hook config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeHookCommand {
    /// The command, or for other kinds the URL or the prompt.
    command: String,
    kind: HookKind,
    timeout: Option<std::time::Duration>,
    matcher: Option<String>,
    on_failure: HookOnFailure,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeInvalidHookConfig {
    pub event: String,
    pub index: Option<usize>,
    pub hook_index: Option<usize>,
    pub kind: String,
    pub error_field: String,
    pub reason: String,
}

/// Raw permission rule lists grouped by allow, deny, and ask behavior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePermissionRuleConfig {
    allow: Vec<String>,
    deny: Vec<String>,
    ask: Vec<String>,
    /// #159: simple tool-name denials parsed from the `deniedTools` config field.
    /// Unlike the `deny` rules (pattern-based), `denied_tools` is a flat list of
    /// tool names that are unconditionally denied regardless of permission mode.
    denied_tools: Vec<String>,
    /// `bashApproval: "risky"` (the default, Claude Code's auto mode): bash
    /// commands only need approval when they run as root or are destructive.
    /// `"always"`: every command asks.
    risky_bash_only: bool,
    /// `bashApproval: "destructive"` or `"sudo-and-destructive"`: those bash
    /// commands ask in every permission mode, full access included.
    risky_bash_asks_in_every_mode: bool,
    /// Running as root (`sudo`, `doas`, ...) counts as risky. False only for
    /// `bashApproval: "destructive"`.
    root_bash_is_risky: bool,
    /// `autoMode.soft_deny`: calls these rules match are blocked unless the
    /// user approves them at a prompt (allow rules still pre-approve them).
    soft_deny: Vec<String>,
    /// `autoMode.hard_deny`: calls these rules match are always blocked.
    hard_deny: Vec<String>,
    /// `permissions.webFetchAllowRulesSkipAsk`: a WebFetch call an allow
    /// rule matches runs without asking, even when an ask rule matches too.
    web_fetch_allow_skips_ask: bool,
}

impl Default for RuntimePermissionRuleConfig {
    fn default() -> Self {
        Self {
            allow: Vec::new(),
            deny: Vec::new(),
            ask: Vec::new(),
            denied_tools: Vec::new(),
            risky_bash_only: true,
            risky_bash_asks_in_every_mode: false,
            root_bash_is_risky: true,
            soft_deny: Vec::new(),
            hard_deny: Vec::new(),
            web_fetch_allow_skips_ask: false,
        }
    }
}

/// MCP servers this process was given outside the config files: the ones an
/// editor names in ACP's `session/new` (see [`set_session_mcp_servers`]).
static SESSION_MCP_SERVERS: std::sync::Mutex<BTreeMap<String, McpServerConfig>> =
    std::sync::Mutex::new(BTreeMap::new());

/// MCP servers to add to every config this process loads from now on. A
/// server of the same name in ene's own config files wins.
pub fn set_session_mcp_servers(servers: BTreeMap<String, McpServerConfig>) {
    *SESSION_MCP_SERVERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = servers;
}

fn add_session_mcp_servers(mcp: &mut McpConfigCollection) {
    let servers = SESSION_MCP_SERVERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    for (name, config) in servers {
        if mcp.servers.contains_key(&name) {
            continue;
        }
        mcp.total_configured += 1;
        mcp.servers.insert(
            name,
            ScopedMcpServerConfig {
                required: false,
                scope: ConfigSource::Local,
                config,
            },
        );
    }
}

/// Collection of configured MCP servers after scope-aware merging.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McpConfigCollection {
    servers: BTreeMap<String, ScopedMcpServerConfig>,
    invalid_servers: Vec<McpInvalidServerConfig>,
    total_configured: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpInvalidServerConfig {
    pub name: String,
    pub scope: ConfigSource,
    pub path: PathBuf,
    pub error_field: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedMcpServerConfig {
    pub required: bool,
    pub scope: ConfigSource,
    pub config: McpServerConfig,
}

/// Transport families supported by configured MCP servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpTransport {
    Stdio,
    Sse,
    Http,
    Ws,
    Sdk,
    ManagedProxy,
}

/// Scope-normalized MCP server configuration variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerConfig {
    Stdio(McpStdioServerConfig),
    Sse(McpRemoteServerConfig),
    Http(McpRemoteServerConfig),
    Ws(McpWebSocketServerConfig),
    Sdk(McpSdkServerConfig),
    ManagedProxy(McpManagedProxyServerConfig),
}

/// Configuration for an MCP server launched as a local stdio process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpStdioServerConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub tool_call_timeout_ms: Option<u64>,
}

/// Configuration for an MCP server reached over HTTP or SSE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpRemoteServerConfig {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub headers_helper: Option<String>,
    pub oauth: Option<McpOAuthConfig>,
}

/// Configuration for an MCP server reached over WebSocket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpWebSocketServerConfig {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub headers_helper: Option<String>,
}

/// Configuration for an MCP server addressed through an SDK name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSdkServerConfig {
    pub name: String,
}

/// Configuration for an MCP managed-proxy endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpManagedProxyServerConfig {
    pub url: String,
    pub id: String,
}

/// OAuth overrides associated with a remote MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpOAuthConfig {
    pub client_id: Option<String>,
    pub callback_port: Option<u16>,
    pub auth_server_metadata_url: Option<String>,
    pub xaa: Option<bool>,
}

/// OAuth client configuration used by the main Ene runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthConfig {
    pub client_id: String,
    pub authorize_url: String,
    pub token_url: String,
    pub callback_port: Option<u16>,
    pub manual_redirect_url: Option<String>,
    pub scopes: Vec<String>,
}

/// Errors raised while reading or parsing runtime configuration files.
#[derive(Debug)]
pub enum ConfigError {
    Io(std::io::Error),
    Parse(String),
}

impl Display for ConfigError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Parse(error) => write!(
                f,
                "{error}\nFix: open the file shown above and correct the JSON syntax, then retry."
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<std::io::Error> for ConfigError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// A project or local config file whose settings are ignored until the user
/// trusts it (see [`ConfigLoader::untrusted_files`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedConfigFile {
    /// The user saw this content before and chose to keep ignoring it.
    pub ignored: bool,
    pub path: PathBuf,
    /// The file as read, for the user to review before trusting it.
    pub contents: String,
    /// Top-level keys that are ignored until the file is trusted.
    pub ignored_keys: Vec<String>,
    /// The content the approval is pinned to.
    digest: String,
}

/// Discovers config files and merges them into a [`RuntimeConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLoader {
    cwd: PathBuf,
    config_home: PathBuf,
}

impl ConfigLoader {
    #[must_use]
    pub fn new(cwd: impl Into<PathBuf>, config_home: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            config_home: config_home.into(),
        }
    }

    #[must_use]
    pub fn default_for(cwd: impl Into<PathBuf>) -> Self {
        let cwd = cwd.into();
        let config_home = default_config_home();
        Self { cwd, config_home }
    }

    #[must_use]
    pub fn config_home(&self) -> &Path {
        &self.config_home
    }

    #[must_use]
    pub fn discover(&self) -> Vec<ConfigEntry> {
        let user_legacy_path = self.config_home.parent().map_or_else(
            || PathBuf::from(".ene.json"),
            |parent| parent.join(".ene.json"),
        );
        // `~/.config/ene/settings.json`, for those who keep their settings
        // there; `~/.ene/settings.json`, which ene itself writes, wins.
        let xdg_entry = self
            .config_home
            .parent()
            .map(|parent| parent.join(".config").join("ene").join("settings.json"))
            .filter(|path| path.is_file())
            .map(|path| ConfigEntry {
                source: ConfigSource::User,
                path,
            });
        let mut entries = vec![
            ConfigEntry {
                source: ConfigSource::User,
                path: user_legacy_path,
            },
            ConfigEntry {
                source: ConfigSource::User,
                path: self.config_home.join("settings.json"),
            },
            ConfigEntry {
                source: ConfigSource::Project,
                path: self.cwd.join(".ene.json"),
            },
            ConfigEntry {
                source: ConfigSource::Project,
                path: self.cwd.join(".ene").join("settings.json"),
            },
            ConfigEntry {
                source: ConfigSource::Local,
                path: self.cwd.join(".ene").join("settings.local.json"),
            },
        ];
        if let Some(entry) = xdg_entry {
            entries.insert(1, entry);
        }
        entries
    }

    /// Whether `entry` names the same file as one of the user's own config
    /// files, as `.ene.json` and `.ene/settings.json` do when ene runs in
    /// the home folder.
    fn is_user_file(&self, entry: &ConfigEntry) -> bool {
        entry.source == ConfigSource::User
            || entry.path.canonicalize().is_ok_and(|path| {
                self.discover()
                    .iter()
                    .filter(|user| user.source == ConfigSource::User)
                    .any(|user| user.path.canonicalize().is_ok_and(|user| user == path))
            })
    }

    /// Project and local files are untrusted until the user approves their
    /// exact content (see [`crate::project_trust`]); until then only
    /// presentation keys are used. Returns the warning for a gated file.
    fn gate_untrusted(
        &self,
        entry: &ConfigEntry,
        object: &mut BTreeMap<String, JsonValue>,
    ) -> Option<String> {
        if self.is_user_file(entry)
            || crate::project_trust::is_trusted(&self.config_home, &entry.path, object)
        {
            return None;
        }
        let dropped = crate::project_trust::restrict_untrusted(object);
        (!dropped.is_empty())
            .then(|| crate::project_trust::untrusted_warning(&entry.path, &dropped))
    }

    /// Project and local config files whose settings are being ignored until
    /// the user trusts them, with what the user needs to review them.
    #[must_use]
    pub fn untrusted_files(&self) -> Vec<UntrustedConfigFile> {
        self.discover()
            .into_iter()
            .filter(|entry| !self.is_user_file(entry))
            .filter_map(|entry| {
                let OptionalConfigFile::Loaded(parsed) =
                    read_optional_json_object(&entry.path).ok()?
                else {
                    return None;
                };
                if crate::project_trust::is_trusted(&self.config_home, &entry.path, &parsed.object)
                {
                    return None;
                }
                let ignored_keys = crate::project_trust::restricted_keys(&parsed.object);
                let ignored = crate::project_trust::is_ignored(
                    &self.config_home,
                    &entry.path,
                    &parsed.object,
                );
                (!ignored_keys.is_empty()).then(|| UntrustedConfigFile {
                    ignored,
                    digest: crate::project_trust::config_digest(&parsed.object),
                    path: entry.path,
                    contents: parsed.source,
                    ignored_keys,
                })
            })
            .collect()
    }

    /// Records the user's approval of `file` as it was shown to them. If the
    /// file has changed since, the new content stays untrusted. Only for an
    /// explicit user action (`ene trust`), never a tool the model can call.
    pub fn trust(&self, file: &UntrustedConfigFile) -> Result<(), ConfigError> {
        crate::project_trust::trust(&self.config_home, &file.path, &file.digest)
            .map_err(ConfigError::Io)
    }

    /// Records that the user looked at `file` and keeps ignoring it: ene
    /// stops warning about it until its content changes.
    pub fn keep_ignoring(&self, file: &UntrustedConfigFile) -> Result<(), ConfigError> {
        crate::project_trust::ignore(&self.config_home, &file.path, &file.digest)
            .map_err(ConfigError::Io)
    }

    /// Whether every setting in `path` applies now: it is missing, trusted,
    /// or sets only presentation keys. A settings edit the user makes through
    /// ene re-approves the file only when this held before the edit, so the
    /// edit never approves settings someone else slipped into the file.
    #[must_use]
    pub fn applies_fully(&self, path: &Path) -> bool {
        match read_optional_json_object(path) {
            Ok(OptionalConfigFile::Loaded(parsed)) => {
                crate::project_trust::is_trusted(&self.config_home, path, &parsed.object)
                    || crate::project_trust::restricted_keys(&parsed.object).is_empty()
            }
            Ok(OptionalConfigFile::NotFound) => true,
            _ => false,
        }
    }

    /// Re-approves `path` after the user changed it through ene (see
    /// [`Self::applies_fully`]).
    pub fn trust_user_edit(&self, path: &Path) -> Result<(), ConfigError> {
        let OptionalConfigFile::Loaded(parsed) = read_optional_json_object(path)? else {
            return Ok(());
        };
        crate::project_trust::trust(
            &self.config_home,
            path,
            &crate::project_trust::config_digest(&parsed.object),
        )
        .map_err(ConfigError::Io)
    }

    pub fn load(&self) -> Result<RuntimeConfig, ConfigError> {
        let mut merged = BTreeMap::new();
        let mut loaded_entries = Vec::new();
        let mut mcp = McpConfigCollection::default();
        let mut all_warnings = Vec::new();

        for entry in self.discover() {
            crate::config_validate::check_unsupported_format(&entry.path)?;
            let OptionalConfigFile::Loaded(mut parsed) = read_optional_json_object(&entry.path)?
            else {
                continue;
            };
            let validation = crate::config_validate::validate_config_file(
                &parsed.object,
                &parsed.source,
                &entry.path,
            );
            if !validation.is_ok() {
                let first_error = &validation.errors[0];
                return Err(ConfigError::Parse(first_error.to_string()));
            }
            // Gated after validation, so mistakes in a file are still reported.
            let ignored =
                crate::project_trust::is_ignored(&self.config_home, &entry.path, &parsed.object);
            let untrusted = self.gate_untrusted(&entry, &mut parsed.object);
            if let Some(warning) = untrusted.filter(|_| !ignored) {
                emit_untrusted_warning(warning);
            }
            all_warnings.extend(validation.warnings);
            validate_optional_hooks_config(&parsed.object, &entry.path)?;
            merge_mcp_servers(&mut mcp, entry.source, &parsed.object, &entry.path)?;
            deep_merge_objects(&mut merged, &parsed.object);
            loaded_entries.push(entry);
        }

        for warning in &all_warnings {
            emit_config_warning_once(&warning.to_string());
        }
        add_session_mcp_servers(&mut mcp);

        build_runtime_config(merged, loaded_entries, mcp)
    }

    /// Like [`load`] but also returns the list of validation warnings collected during
    /// loading, without emitting them to stderr. Callers that want to surface warnings
    /// through a structured channel (e.g. the JSON config envelope) should use this.
    /// #773: enables JSON-mode callers to include `warnings` in their output envelope
    /// instead of receiving unstructured text on stderr.
    pub fn load_collecting_warnings(&self) -> Result<(RuntimeConfig, Vec<String>), ConfigError> {
        let mut merged = BTreeMap::new();
        let mut loaded_entries = Vec::new();
        let mut mcp = McpConfigCollection::default();
        let mut all_warnings: Vec<String> = Vec::new();

        for entry in self.discover() {
            crate::config_validate::check_unsupported_format(&entry.path)?;
            let OptionalConfigFile::Loaded(mut parsed) = read_optional_json_object(&entry.path)?
            else {
                continue;
            };
            let validation = crate::config_validate::validate_config_file(
                &parsed.object,
                &parsed.source,
                &entry.path,
            );
            if !validation.is_ok() {
                let first_error = &validation.errors[0];
                return Err(ConfigError::Parse(first_error.to_string()));
            }
            all_warnings.extend(self.gate_untrusted(&entry, &mut parsed.object));
            all_warnings.extend(validation.warnings.iter().map(|w| w.to_string()));
            validate_optional_hooks_config(&parsed.object, &entry.path)?;
            merge_mcp_servers(&mut mcp, entry.source, &parsed.object, &entry.path)?;
            deep_merge_objects(&mut merged, &parsed.object);
            loaded_entries.push(entry);
        }

        add_session_mcp_servers(&mut mcp);
        let config = build_runtime_config(merged, loaded_entries, mcp)?;
        Ok((config, all_warnings))
    }

    /// Inspect every discovered config path and return per-file status details.
    /// Unlike [`Self::load`], this is best-effort: invalid files are reported in
    /// `files[]` and skipped from the merged runtime view so JSON config callers can
    /// show the whole discovery picture without collapsing every unloaded path to
    /// `loaded:false`.
    #[must_use]
    pub fn inspect_collecting_warnings(&self) -> ConfigInspection {
        let mut merged = BTreeMap::new();
        let mut loaded_entries = Vec::new();
        let mut mcp = McpConfigCollection::default();
        let mut warnings = Vec::new();
        let mut files = Vec::new();
        let mut load_error = None;

        for (index, entry) in self.discover().into_iter().enumerate() {
            let precedence_rank = index + 1;
            if let Err(error) = crate::config_validate::check_unsupported_format(&entry.path) {
                let detail = error.to_string();
                load_error.get_or_insert_with(|| detail.clone());
                files.push(ConfigFileReport::load_error(
                    entry,
                    precedence_rank,
                    "unsupported_format",
                    detail,
                ));
                continue;
            }

            let mut parsed = match read_optional_json_object(&entry.path) {
                Ok(OptionalConfigFile::Loaded(parsed)) => parsed,
                Ok(OptionalConfigFile::NotFound) => {
                    files.push(ConfigFileReport::not_found(entry, precedence_rank));
                    continue;
                }
                Ok(OptionalConfigFile::Skipped { reason, detail }) => {
                    files.push(ConfigFileReport::skipped(
                        entry,
                        precedence_rank,
                        reason,
                        detail,
                    ));
                    continue;
                }
                Err(error) => {
                    let reason = config_error_reason(&error).to_string();
                    let detail = error.to_string();
                    load_error.get_or_insert_with(|| detail.clone());
                    files.push(ConfigFileReport::load_error(
                        entry,
                        precedence_rank,
                        reason,
                        detail,
                    ));
                    continue;
                }
            };

            let validation = crate::config_validate::validate_config_file(
                &parsed.object,
                &parsed.source,
                &entry.path,
            );
            if !validation.is_ok() {
                let detail = validation.errors[0].to_string();
                load_error.get_or_insert_with(|| detail.clone());
                files.push(ConfigFileReport::load_error(
                    entry,
                    precedence_rank,
                    "validation_error",
                    detail,
                ));
                continue;
            }
            warnings.extend(
                validation
                    .warnings
                    .iter()
                    .map(|warning| warning.to_string()),
            );
            // `/config` shows what applies: gated keys are reported, not listed.
            warnings.extend(self.gate_untrusted(&entry, &mut parsed.object));

            if let Err(error) = validate_optional_hooks_config(&parsed.object, &entry.path) {
                let detail = error.to_string();
                load_error.get_or_insert_with(|| detail.clone());
                files.push(ConfigFileReport::load_error(
                    entry,
                    precedence_rank,
                    "validation_error",
                    detail,
                ));
                continue;
            }

            if let Err(error) =
                merge_mcp_servers(&mut mcp, entry.source, &parsed.object, &entry.path)
            {
                let detail = error.to_string();
                load_error.get_or_insert_with(|| detail.clone());
                files.push(ConfigFileReport::load_error(
                    entry,
                    precedence_rank,
                    "parse_error",
                    detail,
                ));
                continue;
            }

            let key_paths = collect_config_key_paths(&parsed.object);
            deep_merge_objects(&mut merged, &parsed.object);
            loaded_entries.push(entry.clone());
            files.push(ConfigFileReport::loaded(entry, precedence_rank, key_paths));
        }

        annotate_config_file_precedence(&mut files);

        let runtime_config = match build_runtime_config(merged, loaded_entries, mcp) {
            Ok(config) => Some(config),
            Err(error) => {
                load_error.get_or_insert_with(|| error.to_string());
                None
            }
        };

        ConfigInspection {
            files,
            runtime_config,
            warnings,
            load_error,
        }
    }
}

impl ConfigFileReport {
    fn loaded(entry: ConfigEntry, precedence_rank: usize, key_paths: Vec<String>) -> Self {
        Self {
            entry,
            loaded: true,
            status: ConfigFileStatus::Loaded,
            reason: None,
            detail: None,
            precedence_rank,
            wins_for_keys: Vec::new(),
            shadowed_keys: Vec::new(),
            key_paths,
        }
    }

    fn not_found(entry: ConfigEntry, precedence_rank: usize) -> Self {
        Self {
            entry,
            loaded: false,
            status: ConfigFileStatus::NotFound,
            reason: Some("not_found".to_string()),
            detail: None,
            precedence_rank,
            wins_for_keys: Vec::new(),
            shadowed_keys: Vec::new(),
            key_paths: Vec::new(),
        }
    }

    fn skipped(
        entry: ConfigEntry,
        precedence_rank: usize,
        reason: String,
        detail: Option<String>,
    ) -> Self {
        Self {
            entry,
            loaded: false,
            status: ConfigFileStatus::Skipped,
            reason: Some(reason),
            detail,
            precedence_rank,
            wins_for_keys: Vec::new(),
            shadowed_keys: Vec::new(),
            key_paths: Vec::new(),
        }
    }

    fn load_error(
        entry: ConfigEntry,
        precedence_rank: usize,
        reason: impl Into<String>,
        detail: String,
    ) -> Self {
        Self {
            entry,
            loaded: false,
            status: ConfigFileStatus::LoadError,
            reason: Some(reason.into()),
            detail: Some(detail),
            precedence_rank,
            wins_for_keys: Vec::new(),
            shadowed_keys: Vec::new(),
            key_paths: Vec::new(),
        }
    }
}

fn annotate_config_file_precedence(files: &mut [ConfigFileReport]) {
    let mut winning_file_by_key = BTreeMap::new();
    for (index, file) in files.iter().enumerate() {
        if !file.loaded {
            continue;
        }
        for key in &file.key_paths {
            winning_file_by_key.insert(key.clone(), index);
        }
    }

    for (index, file) in files.iter_mut().enumerate() {
        if !file.loaded {
            continue;
        }
        let mut wins_for_keys = Vec::new();
        let mut shadowed_keys = Vec::new();
        for key in &file.key_paths {
            if winning_file_by_key.get(key).copied() == Some(index) {
                wins_for_keys.push(key.clone());
            } else {
                shadowed_keys.push(key.clone());
            }
        }
        file.wins_for_keys = wins_for_keys;
        file.shadowed_keys = shadowed_keys;
    }
}

fn collect_config_key_paths(object: &BTreeMap<String, JsonValue>) -> Vec<String> {
    let mut keys = Vec::new();
    for (key, value) in object {
        collect_config_key_paths_for_value(key, value, &mut keys);
    }
    keys
}

fn collect_config_key_paths_for_value(prefix: &str, value: &JsonValue, keys: &mut Vec<String>) {
    match value {
        JsonValue::Object(object) if !object.is_empty() => {
            for (key, nested) in object {
                collect_config_key_paths_for_value(&format!("{prefix}.{key}"), nested, keys);
            }
        }
        _ => keys.push(prefix.to_string()),
    }
}

fn build_runtime_config(
    mut merged: BTreeMap<String, JsonValue>,
    loaded_entries: Vec<ConfigEntry>,
    mcp: McpConfigCollection,
) -> Result<RuntimeConfig, ConfigError> {
    apply_user_wins_flags(&mut merged, &loaded_entries);
    let merged_value = JsonValue::Object(merged.clone());
    let flag = |key: &str| merged.get(key).and_then(JsonValue::as_bool) == Some(true);
    let hooks = parse_optional_hooks_config(&merged_value)?;
    let hooks = if flag("disableAllHooks") {
        hooks.without_hooks()
    } else {
        hooks
    };

    let feature_config = RuntimeFeatureConfig {
        hooks,
        skill_shell_disabled: flag("disableSkillShellExecution"),
        plugins: parse_optional_plugin_config(&merged_value)?,
        mcp,
        oauth: parse_optional_oauth_config(&merged_value, "merged settings.oauth")?,
        model: parse_optional_model(&merged_value),
        aliases: parse_optional_aliases(&merged_value)?,
        permission_mode: parse_optional_permission_mode(&merged_value)?,
        permission_rules: parse_optional_permission_rules(&merged_value)?,
        sandbox: parse_optional_sandbox_config(&merged_value)?,
        provider_fallbacks: parse_optional_provider_fallbacks(&merged_value)?,
        trusted_roots: parse_optional_trusted_roots(&merged_value)?,
        api_timeout: parse_optional_api_timeout_config(&merged_value)?,
        rules_import: parse_optional_rules_import(&merged_value)?,
        provider: parse_optional_provider_config(&merged_value)?,
        agents_max_parallel: parse_agents_max_parallel(&merged, &loaded_entries),
    };

    // Keep the process-wide sub-agent limiter in step with the loaded setting.
    crate::agent_limiter::configure_global(feature_config.agents_max_parallel());

    Ok(RuntimeConfig {
        merged,
        loaded_entries,
        feature_config,
    })
}

fn config_error_reason(error: &ConfigError) -> &'static str {
    match error {
        ConfigError::Io(io_error) if io_error.kind() == std::io::ErrorKind::PermissionDenied => {
            "permission_denied"
        }
        ConfigError::Io(_) => "io_error",
        ConfigError::Parse(_) => "parse_error",
    }
}

impl RuntimeConfig {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            merged: BTreeMap::new(),
            loaded_entries: Vec::new(),
            feature_config: RuntimeFeatureConfig::default(),
        }
    }

    #[must_use]
    pub fn merged(&self) -> &BTreeMap<String, JsonValue> {
        &self.merged
    }

    #[must_use]
    pub fn loaded_entries(&self) -> &[ConfigEntry] {
        &self.loaded_entries
    }

    /// `disableAllHooks` is on (a user-level `true` wins over projects).
    #[must_use]
    pub fn all_hooks_disabled(&self) -> bool {
        self.get("disableAllHooks").and_then(JsonValue::as_bool) == Some(true)
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.merged.get(key)
    }

    #[must_use]
    pub fn as_json(&self) -> JsonValue {
        JsonValue::Object(self.merged.clone())
    }

    #[must_use]
    pub fn feature_config(&self) -> &RuntimeFeatureConfig {
        &self.feature_config
    }

    #[must_use]
    pub fn mcp(&self) -> &McpConfigCollection {
        &self.feature_config.mcp
    }

    #[must_use]
    pub fn hooks(&self) -> &RuntimeHookConfig {
        &self.feature_config.hooks
    }

    #[must_use]
    pub fn plugins(&self) -> &RuntimePluginConfig {
        &self.feature_config.plugins
    }

    #[must_use]
    pub fn oauth(&self) -> Option<&OAuthConfig> {
        self.feature_config.oauth.as_ref()
    }

    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.feature_config.model.as_deref()
    }

    #[must_use]
    pub fn aliases(&self) -> &BTreeMap<String, String> {
        &self.feature_config.aliases
    }

    #[must_use]
    pub fn permission_mode(&self) -> Option<ResolvedPermissionMode> {
        self.feature_config.permission_mode
    }

    #[must_use]
    pub fn permission_rules(&self) -> &RuntimePermissionRuleConfig {
        &self.feature_config.permission_rules
    }

    #[must_use]
    pub fn sandbox(&self) -> &SandboxConfig {
        &self.feature_config.sandbox
    }

    #[must_use]
    pub fn provider_fallbacks(&self) -> &ProviderFallbackConfig {
        &self.feature_config.provider_fallbacks
    }

    #[must_use]
    pub fn trusted_roots(&self) -> &[String] {
        &self.feature_config.trusted_roots
    }

    #[must_use]
    pub fn rules_import(&self) -> &RulesImportConfig {
        &self.feature_config.rules_import
    }

    #[must_use]
    pub fn provider(&self) -> &RuntimeProviderConfig {
        &self.feature_config.provider
    }

    /// Merge config-level default trusted roots with per-call roots.
    ///
    /// Config roots are defaults and are kept first; per-call roots extend the
    /// allowlist for a specific worker/session creation request. Duplicates are
    /// removed without reordering the first occurrence so evidence remains
    /// deterministic while avoiding repeated trust checks.
    #[must_use]
    pub fn trusted_roots_with_overrides(&self, per_call_roots: &[String]) -> Vec<String> {
        merge_trusted_roots(self.trusted_roots(), per_call_roots)
    }
}

impl RuntimeFeatureConfig {
    /// Parsed provider configuration (kind, apiKey, baseUrl, model) from
    /// merged settings.
    #[must_use]
    pub fn provider(&self) -> &RuntimeProviderConfig {
        &self.provider
    }

    /// `disableSkillShellExecution` is on.
    #[must_use]
    pub fn skill_shell_disabled(&self) -> bool {
        self.skill_shell_disabled
    }

    /// `agents.maxParallel`: the process-wide sub-agent limit (1..=64,
    /// default 6). A project or local file cannot raise the user's value.
    #[must_use]
    pub fn agents_max_parallel(&self) -> usize {
        if self.agents_max_parallel == 0 {
            crate::agent_limiter::DEFAULT_MAX_PARALLEL
        } else {
            self.agents_max_parallel
        }
    }

    #[must_use]
    pub fn with_hooks(mut self, hooks: RuntimeHookConfig) -> Self {
        self.hooks = hooks;
        self
    }

    #[must_use]
    pub fn with_plugins(mut self, plugins: RuntimePluginConfig) -> Self {
        self.plugins = plugins;
        self
    }

    #[must_use]
    pub fn hooks(&self) -> &RuntimeHookConfig {
        &self.hooks
    }

    #[must_use]
    pub fn plugins(&self) -> &RuntimePluginConfig {
        &self.plugins
    }

    #[must_use]
    pub fn mcp(&self) -> &McpConfigCollection {
        &self.mcp
    }

    #[must_use]
    pub fn oauth(&self) -> Option<&OAuthConfig> {
        self.oauth.as_ref()
    }

    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    #[must_use]
    pub fn aliases(&self) -> &BTreeMap<String, String> {
        &self.aliases
    }

    #[must_use]
    pub fn permission_mode(&self) -> Option<ResolvedPermissionMode> {
        self.permission_mode
    }

    #[must_use]
    pub fn permission_rules(&self) -> &RuntimePermissionRuleConfig {
        &self.permission_rules
    }

    #[must_use]
    pub fn sandbox(&self) -> &SandboxConfig {
        &self.sandbox
    }

    #[must_use]
    pub fn provider_fallbacks(&self) -> &ProviderFallbackConfig {
        &self.provider_fallbacks
    }

    #[must_use]
    pub fn trusted_roots(&self) -> &[String] {
        &self.trusted_roots
    }

    #[must_use]
    pub fn rules_import(&self) -> &RulesImportConfig {
        &self.rules_import
    }

    /// Merge this config's default trusted roots with per-call roots.
    #[must_use]
    pub fn trusted_roots_with_overrides(&self, per_call_roots: &[String]) -> Vec<String> {
        merge_trusted_roots(self.trusted_roots(), per_call_roots)
    }
}

fn merge_trusted_roots(config_roots: &[String], per_call_roots: &[String]) -> Vec<String> {
    let mut merged = Vec::with_capacity(config_roots.len() + per_call_roots.len());
    for root in config_roots.iter().chain(per_call_roots.iter()) {
        if !merged.contains(root) {
            merged.push(root.clone());
        }
    }
    merged
}

impl ProviderFallbackConfig {
    #[must_use]
    pub fn new(primary: Option<String>, fallbacks: Vec<String>) -> Self {
        Self {
            primary,
            fallbacks,
            from_local: false,
        }
    }

    #[must_use]
    pub fn primary(&self) -> Option<&str> {
        self.primary.as_deref()
    }

    /// `fromLocal`: a model on the user's machine may fall back to a hosted
    /// one.
    #[must_use]
    pub fn from_local(&self) -> bool {
        self.from_local
    }

    #[must_use]
    pub fn fallbacks(&self) -> &[String] {
        &self.fallbacks
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fallbacks.is_empty()
    }
}

impl RuntimePluginConfig {
    #[must_use]
    pub fn enabled_plugins(&self) -> &BTreeMap<String, bool> {
        &self.enabled_plugins
    }

    #[must_use]
    pub fn external_directories(&self) -> &[String] {
        &self.external_directories
    }

    #[must_use]
    pub fn install_root(&self) -> Option<&str> {
        self.install_root.as_deref()
    }

    #[must_use]
    pub fn registry_path(&self) -> Option<&str> {
        self.registry_path.as_deref()
    }

    #[must_use]
    pub fn bundled_root(&self) -> Option<&str> {
        self.bundled_root.as_deref()
    }

    #[must_use]
    pub fn allow(&self) -> Option<&[String]> {
        self.allow.as_deref()
    }

    #[must_use]
    pub fn install_policy(&self) -> Option<&str> {
        self.install_policy.as_deref()
    }

    #[must_use]
    pub fn max_output_tokens(&self) -> Option<u32> {
        self.max_output_tokens
    }

    pub fn set_max_output_tokens(&mut self, max_output_tokens: Option<u32>) {
        self.max_output_tokens = max_output_tokens;
    }

    pub fn set_plugin_state(&mut self, plugin_id: String, enabled: bool) {
        self.enabled_plugins.insert(plugin_id, enabled);
    }

    #[must_use]
    pub fn state_for(&self, plugin_id: &str, default_enabled: bool) -> bool {
        self.enabled_plugins
            .get(plugin_id)
            .copied()
            .unwrap_or(default_enabled)
    }
}

impl RuntimeHookCommand {
    #[must_use]
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            kind: HookKind::Command,
            timeout: None,
            matcher: None,
            on_failure: HookOnFailure::Stop,
        }
    }

    #[must_use]
    pub fn with_kind(mut self, kind: HookKind) -> Self {
        self.kind = kind;
        self
    }

    #[must_use]
    pub fn kind(&self) -> &HookKind {
        &self.kind
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<std::time::Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// How long the hook may run, when it says so.
    #[must_use]
    pub fn timeout(&self) -> Option<std::time::Duration> {
        self.timeout
    }

    #[must_use]
    pub fn with_on_failure(mut self, on_failure: HookOnFailure) -> Self {
        self.on_failure = on_failure;
        self
    }

    #[must_use]
    pub fn on_failure(&self) -> HookOnFailure {
        self.on_failure
    }

    #[must_use]
    pub fn with_matcher(command: impl Into<String>, matcher: Option<String>) -> Self {
        Self {
            command: command.into(),
            kind: HookKind::Command,
            timeout: None,
            matcher: matcher.and_then(|value| {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }),
            on_failure: HookOnFailure::Stop,
        }
    }

    #[must_use]
    pub fn command(&self) -> &str {
        &self.command
    }

    #[must_use]
    pub fn matcher(&self) -> Option<&str> {
        self.matcher.as_deref()
    }

    #[must_use]
    pub fn matches_tool(&self, tool_name: &str) -> bool {
        self.matcher
            .as_deref()
            .is_none_or(|matcher| hook_matcher_matches(matcher, tool_name))
    }
}

impl RuntimeHookConfig {
    #[must_use]
    pub fn new(
        pre_tool_use: Vec<String>,
        post_tool_use: Vec<String>,
        post_tool_use_failure: Vec<String>,
    ) -> Self {
        Self::from_hook_commands(
            pre_tool_use
                .into_iter()
                .map(RuntimeHookCommand::new)
                .collect(),
            post_tool_use
                .into_iter()
                .map(RuntimeHookCommand::new)
                .collect(),
            post_tool_use_failure
                .into_iter()
                .map(RuntimeHookCommand::new)
                .collect(),
        )
    }

    #[must_use]
    pub fn from_hook_commands(
        pre_tool_use: Vec<RuntimeHookCommand>,
        post_tool_use: Vec<RuntimeHookCommand>,
        post_tool_use_failure: Vec<RuntimeHookCommand>,
    ) -> Self {
        Self {
            pre_tool_use,
            post_tool_use,
            post_tool_use_failure,
            user_prompt_submit: Vec::new(),
            interrupt: Vec::new(),
            pre_skill_shell_command: Vec::new(),
            session_events: BTreeMap::new(),
            invalid_hooks: Vec::new(),
        }
    }

    /// Adds hooks for the events beyond the three tool events.
    #[must_use]
    pub fn with_lifecycle_hooks(
        mut self,
        user_prompt_submit: Vec<RuntimeHookCommand>,
        interrupt: Vec<RuntimeHookCommand>,
        pre_skill_shell_command: Vec<RuntimeHookCommand>,
    ) -> Self {
        self.user_prompt_submit = user_prompt_submit;
        self.interrupt = interrupt;
        self.pre_skill_shell_command = pre_skill_shell_command;
        self
    }

    #[must_use]
    pub fn user_prompt_submit_entries(&self) -> &[RuntimeHookCommand] {
        &self.user_prompt_submit
    }

    #[must_use]
    pub fn interrupt_entries(&self) -> &[RuntimeHookCommand] {
        &self.interrupt
    }

    #[must_use]
    pub fn pre_skill_shell_command_entries(&self) -> &[RuntimeHookCommand] {
        &self.pre_skill_shell_command
    }

    /// The hooks of a session event ([`SESSION_HOOK_EVENTS`]).
    #[must_use]
    pub fn session_event_entries(&self, event: &str) -> &[RuntimeHookCommand] {
        self.session_events.get(event).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn push_session_event(&mut self, event: &'static str, command: RuntimeHookCommand) {
        self.session_events.entry(event).or_default().push(command);
    }

    /// Whether any hook of any event is configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pre_tool_use.is_empty()
            && self.post_tool_use.is_empty()
            && self.post_tool_use_failure.is_empty()
            && self.user_prompt_submit.is_empty()
            && self.interrupt.is_empty()
            && self.pre_skill_shell_command.is_empty()
            && self.session_events.values().all(Vec::is_empty)
    }

    /// The same config with every hook removed (`disableAllHooks`); invalid
    /// entries are kept so `/doctor` still reports them.
    #[must_use]
    pub fn without_hooks(&self) -> Self {
        Self {
            invalid_hooks: self.invalid_hooks.clone(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn pre_tool_use(&self) -> Vec<String> {
        hook_commands(&self.pre_tool_use)
    }

    #[must_use]
    pub fn pre_tool_use_entries(&self) -> &[RuntimeHookCommand] {
        &self.pre_tool_use
    }

    #[must_use]
    pub fn post_tool_use(&self) -> Vec<String> {
        hook_commands(&self.post_tool_use)
    }

    #[must_use]
    pub fn post_tool_use_entries(&self) -> &[RuntimeHookCommand] {
        &self.post_tool_use
    }

    #[must_use]
    pub fn merged(&self, other: &Self) -> Self {
        let mut merged = self.clone();
        merged.extend(other);
        merged
    }

    pub fn extend(&mut self, other: &Self) {
        extend_unique_hook_commands(&mut self.pre_tool_use, other.pre_tool_use_entries());
        extend_unique_hook_commands(&mut self.post_tool_use, other.post_tool_use_entries());
        extend_unique_hook_commands(
            &mut self.post_tool_use_failure,
            other.post_tool_use_failure_entries(),
        );
        extend_unique_hook_commands(&mut self.user_prompt_submit, &other.user_prompt_submit);
        extend_unique_hook_commands(&mut self.interrupt, &other.interrupt);
        extend_unique_hook_commands(
            &mut self.pre_skill_shell_command,
            &other.pre_skill_shell_command,
        );
        for (event, commands) in &other.session_events {
            extend_unique_hook_commands(self.session_events.entry(event).or_default(), commands);
        }
        self.invalid_hooks
            .extend(other.invalid_hooks.iter().cloned());
    }

    #[must_use]
    pub fn post_tool_use_failure(&self) -> Vec<String> {
        hook_commands(&self.post_tool_use_failure)
    }

    #[must_use]
    pub fn post_tool_use_failure_entries(&self) -> &[RuntimeHookCommand] {
        &self.post_tool_use_failure
    }

    #[must_use]
    pub fn invalid_hooks(&self) -> &[RuntimeInvalidHookConfig] {
        &self.invalid_hooks
    }

    #[must_use]
    pub fn invalid_count(&self) -> usize {
        self.invalid_hooks.len()
    }

    #[must_use]
    pub fn has_invalid_hooks(&self) -> bool {
        !self.invalid_hooks.is_empty()
    }

    pub fn push_invalid_hook(&mut self, invalid: RuntimeInvalidHookConfig) {
        self.invalid_hooks.push(invalid);
    }
}

fn hook_commands(commands: &[RuntimeHookCommand]) -> Vec<String> {
    commands.iter().map(|entry| entry.command.clone()).collect()
}

fn hook_matcher_matches(matcher: &str, tool_name: &str) -> bool {
    matcher
        .split([',', '|'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .any(|part| {
            part == "*" || part.eq_ignore_ascii_case(tool_name) || wildcard_match(part, tool_name)
        })
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    if !pattern.contains('*') {
        return false;
    }
    let pattern = pattern.to_ascii_lowercase();
    let value = value.to_ascii_lowercase();
    let parts = pattern.split('*').collect::<Vec<_>>();
    let mut remainder = value.as_str();
    let starts_with_wildcard = pattern.starts_with('*');
    let ends_with_wildcard = pattern.ends_with('*');

    if let Some(first) = parts.first().filter(|part| !part.is_empty()) {
        if !starts_with_wildcard && !remainder.starts_with(first) {
            return false;
        }
        if let Some(index) = remainder.find(first) {
            remainder = &remainder[index + first.len()..];
        }
    }

    for part in parts.iter().skip(1).filter(|part| !part.is_empty()) {
        let Some(index) = remainder.find(part) else {
            return false;
        };
        remainder = &remainder[index + part.len()..];
    }

    ends_with_wildcard
        || parts
            .last()
            .is_none_or(|last| last.is_empty() || remainder.is_empty())
}

impl RuntimePermissionRuleConfig {
    #[must_use]
    pub fn new(
        allow: Vec<String>,
        deny: Vec<String>,
        ask: Vec<String>,
        denied_tools: Vec<String>,
    ) -> Self {
        Self {
            allow,
            deny,
            ask,
            denied_tools,
            risky_bash_only: false,
            risky_bash_asks_in_every_mode: false,
            root_bash_is_risky: true,
            soft_deny: Vec::new(),
            hard_deny: Vec::new(),
            web_fetch_allow_skips_ask: false,
        }
    }

    /// Sets the `autoMode.soft_deny` and `autoMode.hard_deny` rules.
    #[must_use]
    pub fn with_auto_mode_rules(mut self, soft_deny: Vec<String>, hard_deny: Vec<String>) -> Self {
        self.soft_deny = soft_deny;
        self.hard_deny = hard_deny;
        self
    }

    #[must_use]
    pub fn with_web_fetch_allow_skipping_ask(mut self, enabled: bool) -> Self {
        self.web_fetch_allow_skips_ask = enabled;
        self
    }

    #[must_use]
    pub fn soft_deny(&self) -> &[String] {
        &self.soft_deny
    }

    #[must_use]
    pub fn hard_deny(&self) -> &[String] {
        &self.hard_deny
    }

    #[must_use]
    pub fn web_fetch_allow_skips_ask(&self) -> bool {
        self.web_fetch_allow_skips_ask
    }

    /// Only privileged or destructive bash commands need approval.
    #[must_use]
    pub fn with_risky_bash_only(mut self, enabled: bool) -> Self {
        self.risky_bash_only = enabled;
        self
    }

    #[must_use]
    pub fn risky_bash_only(&self) -> bool {
        self.risky_bash_only
    }

    /// Risky bash commands need approval in every mode, full access included
    /// (`bashApproval: "sudo-and-destructive"`, or `"destructive"` when
    /// `root_is_risky` is false).
    #[must_use]
    pub fn with_risky_bash_asking_in_every_mode(mut self, root_is_risky: bool) -> Self {
        self.risky_bash_only = true;
        self.risky_bash_asks_in_every_mode = true;
        self.root_bash_is_risky = root_is_risky;
        self
    }

    #[must_use]
    pub fn risky_bash_asks_in_every_mode(&self) -> bool {
        self.risky_bash_asks_in_every_mode
    }

    #[must_use]
    pub fn root_bash_is_risky(&self) -> bool {
        self.root_bash_is_risky
    }

    #[must_use]
    pub fn allow(&self) -> &[String] {
        &self.allow
    }

    #[must_use]
    pub fn deny(&self) -> &[String] {
        &self.deny
    }

    #[must_use]
    pub fn ask(&self) -> &[String] {
        &self.ask
    }

    #[must_use]
    pub fn denied_tools(&self) -> &[String] {
        &self.denied_tools
    }
}

impl McpConfigCollection {
    #[must_use]
    pub fn servers(&self) -> &BTreeMap<String, ScopedMcpServerConfig> {
        &self.servers
    }

    #[must_use]
    pub fn invalid_servers(&self) -> &[McpInvalidServerConfig] {
        &self.invalid_servers
    }

    #[must_use]
    pub fn total_configured(&self) -> usize {
        self.total_configured
    }

    #[must_use]
    pub fn valid_count(&self) -> usize {
        self.servers.len()
    }

    #[must_use]
    pub fn invalid_count(&self) -> usize {
        self.invalid_servers.len()
    }

    #[must_use]
    pub fn has_invalid_servers(&self) -> bool {
        !self.invalid_servers.is_empty()
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ScopedMcpServerConfig> {
        self.servers.get(name)
    }
}

impl ScopedMcpServerConfig {
    #[must_use]
    pub fn transport(&self) -> McpTransport {
        self.config.transport()
    }
}

impl McpServerConfig {
    #[must_use]
    pub fn transport(&self) -> McpTransport {
        match self {
            Self::Stdio(_) => McpTransport::Stdio,
            Self::Sse(_) => McpTransport::Sse,
            Self::Http(_) => McpTransport::Http,
            Self::Ws(_) => McpTransport::Ws,
            Self::Sdk(_) => McpTransport::Sdk,
            Self::ManagedProxy(_) => McpTransport::ManagedProxy,
        }
    }
}

#[cfg(test)]
mod tests;
