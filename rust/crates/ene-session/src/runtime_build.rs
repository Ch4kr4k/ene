//! System prompt, plugins and building a chat's runtime.

#[allow(clippy::wildcard_imports)]
use crate::*;

pub type RuntimePluginStateBuildOutput = (
    Option<Arc<Mutex<RuntimeMcpState>>>,
    Vec<RuntimeToolDefinition>,
);

pub struct RuntimePluginState {
    pub feature_config: runtime::RuntimeFeatureConfig,
    pub tool_registry: GlobalToolRegistry,
    pub plugin_registry: PluginRegistry,
    pub mcp_state: Option<Arc<Mutex<RuntimeMcpState>>>,
}

/// The date system prompts give, see [`set_prompt_date`].
static PROMPT_DATE: OnceLock<&'static str> = OnceLock::new();

/// Sets the date system prompts give: the program's build date, which this
/// library cannot know. The first call counts.
pub fn set_prompt_date(date: &'static str) {
    let _ = PROMPT_DATE.set(date);
}

pub fn build_system_prompt(model: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut prompt = load_system_prompt(
        env::current_dir()?,
        PROMPT_DATE.get().copied().unwrap_or("unknown"),
        env::consts::OS,
        "unknown",
        model_family_identity_for(model),
    )?;
    prompt.push(capabilities_prompt(front().draws_images()));
    if let Some(section) = custom_agents_section(&env::current_dir()?) {
        prompt.push(section);
    }
    Ok(prompt)
}

/// The custom agent definitions the Agent tool can run, for the system
/// prompt (the model cannot use what it is not told about).
pub fn custom_agents_section(cwd: &Path) -> Option<String> {
    const MAX_LISTED: usize = 40;
    let agents = commands::custom_agents(cwd);
    if agents.is_empty() {
        return None;
    }
    let mut lines = vec![
        "# Custom agents".to_string(),
        "Besides Explore, Plan, Verification and fork, the Agent tool runs these specialists; pass the name as subagent_type when a task matches one:".to_string(),
    ];
    for agent in agents.iter().take(MAX_LISTED) {
        let description = agent
            .description
            .as_deref()
            .unwrap_or("")
            .replace('\n', " ");
        let description: String = description.chars().take(160).collect();
        lines.push(format!("- {}: {description}", agent.name));
    }
    if agents.len() > MAX_LISTED {
        lines.push(format!(
            "- … and {} more (`/agents` lists them)",
            agents.len() - MAX_LISTED
        ));
    }
    Some(lines.join("\n"))
}

/// What ene can do beyond reading and editing code, in the system prompt
/// of the terminal and the desktop app alike (the app adds a few lines about
/// itself). Built into ene rather than left to AGENTS.md, so it always
/// matches the tools this build has. Models that were not told claimed they
/// could not show pictures, opened a browser or `chafa` to show them, or
/// guessed image addresses. `shows_images`: the reply's Markdown images are
/// drawn (the app, kitty, Ghostty).
pub fn capabilities_prompt(shows_images: bool) -> String {
    let pictures = if shows_images {
        "- Show a picture by putting it in the reply as Markdown: `![description](https://…)` for a web image, `![description](/absolute/path.png)` for a local file (PNG, JPEG, GIF, WebP, SVG). It is drawn in place; no browser, `chafa` or other viewer is needed. Images that do not load are reported back to you after the reply."
    } else {
        "- Pictures in replies as Markdown (`![description](https://…)` or a local path) reach the user as links here; this terminal does not draw them."
    };
    format!(
        "# What you can do\n{pictures}\n\
         - Draw a diagram (flowchart, sequence, class, state, ER, gantt, pie, …) by putting a ```mermaid code block in the reply; it is drawn as a picture. Do not write it to a file or run a renderer to show it.\n\
         - Instagram, Facebook or Pinterest post, reel or pin link: the SocialMedia tool saves its images and videos and returns `show` lines to put in your reply.\n\
         - Other pictures on the web: WebSearch, then WebFetch on a result page (it lists the page's images) and show those addresses. Never guess an image address.\n\
         - Pages that need clicks, scrolling or a login: Browser (a real Chrome window); its screenshots come back as images you can see.\n\
         - Save a file the user wants kept: Download (into ~/Downloads unless told otherwise).\n\
         - You can see images: ones the user attaches, tool screenshots, and any image file through vision_analyze.\n\
         - Long-running commands: bash with run_in_background, then BashOutput; Monitor watches a command's output. Commands have no terminal, so use non-interactive flags (no `emerge --ask`; add `-y`/`--noconfirm`).\n\
         - More tools are listed by name in ToolSearch's description; load one with `select:<Name>`.\n\
         - The user can type /undo to revert the files your last request changed, and /rewind to go further back."
    )
}

pub fn build_runtime_plugin_state() -> Result<RuntimePluginState, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let loader = ConfigLoader::default_for(&cwd);
    let runtime_config = loader.load()?;
    build_runtime_plugin_state_with_loader(&cwd, &loader, &runtime_config)
}

pub fn build_runtime_plugin_state_with_loader(
    cwd: &Path,
    loader: &ConfigLoader,
    runtime_config: &runtime::RuntimeConfig,
) -> Result<RuntimePluginState, Box<dyn std::error::Error>> {
    let plugin_manager = build_plugin_manager(cwd, loader, runtime_config);
    let plugin_registry = plugin_manager.plugin_registry()?;
    let plugin_hook_config =
        runtime_hook_config_from_plugin_hooks(plugin_registry.aggregated_hooks()?);
    let feature_config = runtime_config
        .feature_config()
        .clone()
        .with_hooks(runtime_config.hooks().merged(&plugin_hook_config));
    let (mcp_state, runtime_tools) = build_runtime_mcp_state(runtime_config)?;
    front().plugins_loaded(&plugin_registry);
    let tool_registry = GlobalToolRegistry::with_plugin_tools(plugin_registry.aggregated_tools()?)?
        .with_runtime_tools(runtime_tools)?;
    Ok(RuntimePluginState {
        feature_config,
        tool_registry,
        plugin_registry,
        mcp_state,
    })
}

pub fn build_plugin_manager(
    cwd: &Path,
    loader: &ConfigLoader,
    runtime_config: &runtime::RuntimeConfig,
) -> PluginManager {
    let plugin_settings = runtime_config.plugins();
    let mut plugin_config = PluginManagerConfig::new(loader.config_home().to_path_buf());
    plugin_config.enabled_plugins = plugin_settings.enabled_plugins().clone();
    plugin_config.external_dirs = plugin_settings
        .external_directories()
        .iter()
        .map(|path| resolve_plugin_path(cwd, loader.config_home(), path))
        .collect();
    plugin_config.install_root = plugin_settings
        .install_root()
        .map(|path| resolve_plugin_path(cwd, loader.config_home(), path));
    plugin_config.registry_path = plugin_settings
        .registry_path()
        .map(|path| resolve_plugin_path(cwd, loader.config_home(), path));
    plugin_config.bundled_root = plugin_settings
        .bundled_root()
        .map(|path| resolve_plugin_path(cwd, loader.config_home(), path));
    plugin_config.allow = plugin_settings.allow().map(<[String]>::to_vec);
    plugin_config.install_policy = plugin_settings.install_policy().map(str::to_string);
    PluginManager::new(plugin_config)
}

pub fn resolve_plugin_path(cwd: &Path, config_home: &Path, value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else if value.starts_with('.') {
        cwd.join(path)
    } else {
        config_home.join(path)
    }
}

pub fn runtime_hook_config_from_plugin_hooks(hooks: PluginHooks) -> runtime::RuntimeHookConfig {
    runtime::RuntimeHookConfig::new(
        hooks.pre_tool_use,
        hooks.post_tool_use,
        hooks.post_tool_use_failure,
    )
}

/// Read-only (plan) mode, from `/plan`, `--plan`, `--dry-run` or
/// `--permission-mode plan`: without being told, a model ran into denied
/// writes one by one instead of saying what it meant to do.
pub const PLAN_MODE_SECTION: &str = "# Plan mode (dry run)\n\
Permissions are read-only: tools that change files, run state-changing commands or touch the network for writes will be denied. Investigate with read-only tools (read, search, list, `git status`/`git diff`, `--help`) as much as needed, then reply with the plan instead of doing it:\n\
1. A numbered list of every step, in order. For each command, the exact command line in a code block and what it changes. For each file edit, the path and the exact change (a short unified diff or the old and new text).\n\
2. Risks: anything destructive or hard to undo, and what you assumed without checking.\n\
3. How to verify the result afterwards.\n\
Do not attempt the changes and do not retry denied tools; the user reviews the plan and runs it (or leaves plan mode) themselves.";

pub fn with_plan_mode_section(mut prompt: Vec<String>, mode: PermissionMode) -> Vec<String> {
    if mode == PermissionMode::ReadOnly && !prompt.iter().any(|part| part == PLAN_MODE_SECTION) {
        prompt.push(PLAN_MODE_SECTION.to_string());
    }
    prompt
}

#[allow(clippy::needless_pass_by_value)]
#[allow(clippy::too_many_arguments)]
pub fn build_runtime(
    session: Session,
    session_id: &str,
    model: String,
    emit_output: bool,
    allowed_tools: Option<AllowedToolSet>,
    permission_mode: PermissionMode,
) -> Result<BuiltRuntime, Box<dyn std::error::Error>> {
    let runtime_plugin_state = build_runtime_plugin_state()?;
    build_runtime_with_plugin_state(
        session,
        session_id,
        model,
        emit_output,
        allowed_tools,
        permission_mode,
        runtime_plugin_state,
    )
}

/// The session's runtime: its client (compaction summaries), its tool
/// executor and registry (with MCP), and its permission policy.
#[allow(clippy::needless_pass_by_value)]
pub fn build_runtime_with_plugin_state(
    mut session: Session,
    session_id: &str,
    model: String,
    emit_output: bool,
    allowed_tools: Option<AllowedToolSet>,
    permission_mode: PermissionMode,
    runtime_plugin_state: RuntimePluginState,
) -> Result<BuiltRuntime, Box<dyn std::error::Error>> {
    // Persist the model in session metadata so resumed sessions can report it.
    if session.model.is_none() {
        session.model = Some(model.clone());
    }
    let RuntimePluginState {
        feature_config,
        tool_registry,
        plugin_registry,
        mcp_state,
    } = runtime_plugin_state;
    plugin_registry.initialize()?;
    let policy = permission_policy(permission_mode, &feature_config, &tool_registry)
        .map_err(std::io::Error::other)?;
    let executor =
        CliToolExecutor::new(allowed_tools, emit_output, tool_registry, mcp_state.clone())
            .with_model(&model);
    let threshold = window_auto_compaction_threshold(&model);
    let mut runtime = ConversationRuntime::new(
        session,
        AnthropicRuntimeClient::new(session_id, model, emit_output)?,
        executor,
        policy,
    );
    if let Some(threshold) = threshold {
        runtime = runtime.with_auto_compaction_input_tokens_threshold(threshold);
    }
    Ok(BuiltRuntime::new(runtime, plugin_registry, mcp_state))
}
