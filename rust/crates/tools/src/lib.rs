use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use api::{model_family_identity_for, ToolDefinition};
use plugins::PluginTool;
use reqwest::blocking::Client;
use runtime::{
    check_freshness, dedupe_superseded_commit_events, edit_file_in_workspace, execute_bash,
    glob_search_in_workspace, grep_search_in_workspace, load_system_prompt,
    mcp_tool_bridge::McpToolRegistry,
    permission_enforcer::{EnforcementResult, PermissionEnforcer},
    read_file_in_workspace,
    summary_compression::compress_summary_text,
    task_registry::TaskRegistry,
    team_cron_registry::{CronRegistry, TeamRegistry},
    worker_boot::{WorkerReadySnapshot, WorkerRegistry, WorkerTaskReceipt},
    write_file_in_workspace, BashCommandInput, BashCommandOutput, BranchFreshness, ConfigLoader,
    GrepSearchInput, LaneCommitProvenance, LaneEvent, LaneEventBlocker, LaneEventName,
    LaneEventStatus, LaneFailureClass, McpDegradedReport, PermissionMode, PermissionPolicy,
    Session, TaskPacket,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

mod agent;
mod apply_patch;
mod arg_coercion;
mod ask_user;
mod browser;
#[cfg(unix)]
mod code_exec;
mod code_search;
mod dev_tools;
mod download;
mod embedded;
mod external_agent;
mod files;
mod findings_tools;
mod git_tools;
mod github;
mod hawkscan;
mod huggingface;
pub mod leangate;
pub mod local_tools;
mod lsp_tool;
mod mcp_tools;
mod media;
pub mod pdf_extract;
mod pty_tool;
mod rename_symbol;
mod search_fallback;
mod session_search;
mod session_tools;
mod shell;
mod signals;
mod skill_shell;
mod skill_trust;
mod source_adapters;
mod tasks;
mod todo_events;
mod todo_skill;
mod tool_search;
mod web;
#[cfg(unix)]
pub mod workflow;
mod workspace;

// The modules of the built-in families see each other's items through here.
pub use agent::*;
#[allow(unused_imports)]
pub use ask_user::*;
#[allow(unused_imports)]
pub use files::*;
#[allow(unused_imports)]
pub use git_tools::*;
#[allow(unused_imports)]
pub use mcp_tools::*;
pub use media::{speech_backend, transcribe};
pub use session_search::session_files;
#[allow(unused_imports)]
pub use session_tools::*;
#[allow(unused_imports)]
pub use shell::*;
#[allow(unused_imports)]
pub use skill_trust::{untrusted_project_skills, UntrustedSkill};
#[allow(unused_imports)]
pub use tasks::*;
#[allow(unused_imports)]
pub use todo_skill::*;
#[allow(unused_imports)]
pub use tool_search::*;
#[allow(unused_imports)]
pub use web::*;
#[allow(unused_imports)]
pub use workspace::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
    pub required_permission: PermissionMode,
}

#[derive(Debug, Clone)]
pub struct GlobalToolRegistry {
    plugin_tools: Vec<PluginTool>,
    runtime_tools: Vec<RuntimeToolDefinition>,
    enforcer: Option<PermissionEnforcer>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeToolDefinition {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
    pub required_permission: PermissionMode,
}

impl GlobalToolRegistry {
    #[must_use]
    pub fn builtin() -> Self {
        Self {
            plugin_tools: Vec::new(),
            runtime_tools: Vec::new(),
            enforcer: None,
        }
    }

    pub fn with_plugin_tools(plugin_tools: Vec<PluginTool>) -> Result<Self, String> {
        let builtin_names = mvp_tool_specs()
            .into_iter()
            .map(|spec| spec.name.to_string())
            .collect::<BTreeSet<_>>();
        let mut seen_plugin_names = BTreeSet::new();

        for tool in &plugin_tools {
            let name = tool.definition().name.clone();
            if builtin_names.contains(&name) {
                return Err(format!(
                    "plugin tool `{name}` conflicts with a built-in tool name"
                ));
            }
            if !seen_plugin_names.insert(name.clone()) {
                return Err(format!("duplicate plugin tool name `{name}`"));
            }
        }

        Ok(Self {
            plugin_tools,
            runtime_tools: Vec::new(),
            enforcer: None,
        })
    }

    pub fn with_runtime_tools(
        mut self,
        runtime_tools: Vec<RuntimeToolDefinition>,
    ) -> Result<Self, String> {
        let mut seen_names = mvp_tool_specs()
            .into_iter()
            .map(|spec| spec.name.to_string())
            .chain(
                self.plugin_tools
                    .iter()
                    .map(|tool| tool.definition().name.clone()),
            )
            .collect::<BTreeSet<_>>();

        for tool in &runtime_tools {
            if !seen_names.insert(tool.name.clone()) {
                return Err(format!(
                    "runtime tool `{}` conflicts with an existing tool name",
                    tool.name
                ));
            }
        }

        self.runtime_tools = runtime_tools;
        Ok(self)
    }

    #[must_use]
    pub fn with_enforcer(mut self, enforcer: PermissionEnforcer) -> Self {
        self.set_enforcer(enforcer);
        self
    }

    pub fn normalize_allowed_tools(
        &self,
        values: &[String],
    ) -> Result<Option<BTreeSet<String>>, String> {
        if values.is_empty() {
            return Ok(None);
        }

        let actual_names = self.actual_tool_names();
        let canonical_names = self.canonical_allowed_tool_names();
        let canonical_name_set = canonical_names.iter().cloned().collect::<BTreeSet<_>>();
        let mut name_map = BTreeMap::new();
        for actual in &actual_names {
            let canonical = canonical_allowed_tool_name(actual);
            name_map.insert(allowed_tool_lookup_key(actual), canonical.clone());
            name_map.insert(allowed_tool_lookup_key(&canonical), canonical);
        }

        for (alias, canonical) in self.allowed_tool_aliases() {
            if canonical_name_set.contains(&canonical) {
                name_map.insert(allowed_tool_lookup_key(&alias), canonical);
            }
        }

        let mut allowed = BTreeSet::new();
        let mut saw_wildcard = false;
        let mut saw_retired = false;
        for value in values {
            for token in value
                .split(|ch: char| ch == ',' || ch.is_whitespace())
                .filter(|token| !token.is_empty())
            {
                // `mcp__*` allows every MCP tool, `mcp__<server>__*` one
                // server's. A server that is down matches nothing; no error.
                if let Some(prefix) = token.strip_suffix("__*") {
                    // Canonicalizing trims the trailing `__`; put it back.
                    let prefix = format!("{}__", canonical_allowed_tool_name(prefix));
                    if prefix.starts_with("mcp__") {
                        saw_wildcard = true;
                        allowed.extend(
                            canonical_names
                                .iter()
                                .filter(|name| name.starts_with(&prefix))
                                .cloned(),
                        );
                        continue;
                    }
                }
                // A launcher or script written for an older ene still starts.
                if RETIRED_TOOLS.contains(&canonical_allowed_tool_name(token).as_str()) {
                    saw_retired = true;
                    continue;
                }
                let canonical = name_map.get(&allowed_tool_lookup_key(token)).ok_or_else(|| {
                    format!(
                        "invalid_tool_name: unsupported tool in --allowedTools: {token}\nAvailable: {}\nAliases: {}\nHint: Use canonical snake_case tool names from Available or aliases from Aliases.",
                        canonical_names.join(", "),
                        format_allowed_tool_aliases(&self.allowed_tool_aliases())
                    )
                })?;
                allowed.insert(canonical.clone());
            }
        }

        // A list of only retired tools allows none, not all.
        if allowed.is_empty() && !saw_wildcard && !saw_retired {
            return Err(format!(
                "--allowedTools was provided with no usable tool names (got `{}`). Omit the flag to allow all tools.",
                values.join(" ")
            ));
        }

        Ok(Some(allowed))
    }

    #[must_use]
    pub fn definitions(&self, allowed_tools: Option<&BTreeSet<String>>) -> Vec<ToolDefinition> {
        let builtin = mvp_tool_specs()
            .into_iter()
            .filter(|spec| {
                allowed_tools
                    .is_none_or(|allowed| allowed.contains(&canonical_allowed_tool_name(spec.name)))
            })
            .map(|spec| ToolDefinition {
                name: spec.name.to_string(),
                description: Some(spec.description.to_string()),
                input_schema: spec.input_schema,
            });
        let runtime = self
            .runtime_tools
            .iter()
            .filter(|tool| {
                allowed_tools.is_none_or(|allowed| {
                    allowed.contains(&canonical_allowed_tool_name(&tool.name))
                })
            })
            .map(|tool| ToolDefinition {
                name: tool.name.clone(),
                description: tool.description.clone(),
                input_schema: tool.input_schema.clone(),
            });
        let plugin = self
            .plugin_tools
            .iter()
            .filter(|tool| {
                allowed_tools.is_none_or(|allowed| {
                    allowed.contains(&canonical_allowed_tool_name(
                        tool.definition().name.as_str(),
                    ))
                })
            })
            .map(|tool| ToolDefinition {
                name: tool.definition().name.clone(),
                description: tool.definition().description.clone(),
                input_schema: tool.definition().input_schema.clone(),
            });
        builtin.chain(runtime).chain(plugin).collect()
    }

    pub fn permission_specs(
        &self,
        allowed_tools: Option<&BTreeSet<String>>,
    ) -> Result<Vec<(String, PermissionMode)>, String> {
        let builtin = mvp_tool_specs()
            .into_iter()
            .filter(|spec| {
                allowed_tools
                    .is_none_or(|allowed| allowed.contains(&canonical_allowed_tool_name(spec.name)))
            })
            .map(|spec| (spec.name.to_string(), spec.required_permission));
        let runtime = self
            .runtime_tools
            .iter()
            .filter(|tool| {
                allowed_tools.is_none_or(|allowed| {
                    allowed.contains(&canonical_allowed_tool_name(&tool.name))
                })
            })
            .map(|tool| (tool.name.clone(), tool.required_permission));
        let plugin = self
            .plugin_tools
            .iter()
            .filter(|tool| {
                allowed_tools.is_none_or(|allowed| {
                    allowed.contains(&canonical_allowed_tool_name(
                        tool.definition().name.as_str(),
                    ))
                })
            })
            .map(|tool| {
                permission_mode_from_plugin(tool.required_permission())
                    .map(|permission| (tool.definition().name.clone(), permission))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(builtin.chain(runtime).chain(plugin).collect())
    }

    #[must_use]
    pub fn actual_tool_names(&self) -> Vec<String> {
        mvp_tool_specs()
            .iter()
            .map(|spec| spec.name.to_string())
            .chain(
                self.plugin_tools
                    .iter()
                    .map(|tool| tool.definition().name.clone()),
            )
            .chain(self.runtime_tools.iter().map(|tool| tool.name.clone()))
            .collect()
    }

    #[must_use]
    pub fn canonical_allowed_tool_names(&self) -> Vec<String> {
        self.actual_tool_names()
            .into_iter()
            .map(|name| canonical_allowed_tool_name(&name))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    #[must_use]
    pub fn allowed_tool_aliases(&self) -> BTreeMap<String, String> {
        let mut aliases = BTreeMap::from([
            ("read".to_string(), "read_file".to_string()),
            ("Read".to_string(), "read_file".to_string()),
            ("write".to_string(), "write_file".to_string()),
            ("Write".to_string(), "write_file".to_string()),
            ("edit".to_string(), "edit_file".to_string()),
            ("Edit".to_string(), "edit_file".to_string()),
            ("glob".to_string(), "glob_search".to_string()),
            ("Glob".to_string(), "glob_search".to_string()),
            ("grep".to_string(), "grep_search".to_string()),
            ("Grep".to_string(), "grep_search".to_string()),
        ]);
        for actual in self.actual_tool_names() {
            let canonical = canonical_allowed_tool_name(&actual);
            if actual != canonical {
                aliases.insert(actual, canonical);
            }
        }
        aliases
    }
    #[must_use]
    pub fn has_runtime_tool(&self, name: &str) -> bool {
        self.runtime_tools.iter().any(|tool| tool.name == name)
    }

    #[must_use]
    /// Finds tools for `query`, only those in `enabled` (canonical names)
    /// when it is given: the others cannot be loaded. When nothing else
    /// matches, the answer names them as not enabled.
    pub fn search(
        &self,
        query: &str,
        max_results: usize,
        enabled: Option<&BTreeSet<String>>,
        pending_mcp_servers: Option<Vec<String>>,
        mcp_degraded: Option<McpDegradedReport>,
    ) -> ToolSearchOutput {
        let query = query.trim().to_string();
        let normalized_query = normalize_tool_search_query(&query);
        let (usable, disabled): (Vec<_>, Vec<_>) =
            self.searchable_tool_specs().into_iter().partition(|spec| {
                enabled.is_none_or(|enabled| {
                    enabled.contains(&canonical_allowed_tool_name(&spec.name))
                })
            });
        let matches = search_tool_specs(&query, max_results.max(1), &usable);
        let not_enabled = if matches.is_empty() {
            search_tool_specs(&query, max_results.max(1), &disabled)
        } else {
            Vec::new()
        };

        ToolSearchOutput {
            matches,
            query,
            normalized_query,
            total_deferred_tools: usable.len(),
            note: (!not_enabled.is_empty()).then(|| {
                "Installed, but not enabled in this session and cannot be loaded: do the job with another tool (bash, …)."
                    .to_string()
            }),
            not_enabled,
            pending_mcp_servers,
            mcp_degraded,
        }
    }

    pub fn set_enforcer(&mut self, enforcer: PermissionEnforcer) {
        self.enforcer = Some(enforcer);
    }

    pub fn execute(&self, name: &str, input: &Value) -> Result<String, String> {
        if mvp_tool_specs().iter().any(|spec| spec.name == name) {
            return execute_tool_with_enforcer(self.enforcer.as_ref(), name, input);
        }
        self.plugin_tools
            .iter()
            .find(|tool| tool.definition().name == name)
            .ok_or_else(|| format!("unsupported tool: {name}"))?
            .execute(input)
            .map_err(|error| error.to_string())
    }

    fn searchable_tool_specs(&self) -> Vec<SearchableToolSpec> {
        let builtin = deferred_tool_specs()
            .into_iter()
            .map(|spec| SearchableToolSpec {
                name: spec.name.to_string(),
                description: spec.description.to_string(),
            });
        let runtime = self.runtime_tools.iter().map(|tool| SearchableToolSpec {
            name: tool.name.clone(),
            description: tool.description.clone().unwrap_or_default(),
        });
        let plugin = self.plugin_tools.iter().map(|tool| SearchableToolSpec {
            name: tool.definition().name.clone(),
            description: tool.definition().description.clone().unwrap_or_default(),
        });
        builtin.chain(runtime).chain(plugin).collect()
    }
}

pub fn canonical_allowed_tool_name(value: &str) -> String {
    let trimmed = value.trim().replace('-', "_");
    let mut output = String::new();
    let chars = trimmed.chars().collect::<Vec<_>>();
    for (index, ch) in chars.iter().copied().enumerate() {
        if ch == '_' || ch.is_whitespace() {
            output.push('_');
            continue;
        }
        let previous = index.checked_sub(1).and_then(|i| chars.get(i)).copied();
        let next = chars.get(index + 1).copied();
        if ch.is_ascii_uppercase()
            && index > 0
            && !output.ends_with('_')
            && (previous.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
                || next.is_some_and(|n| n.is_ascii_lowercase()))
        {
            output.push('_');
        }
        output.push(ch.to_ascii_lowercase());
    }
    output.trim_matches('_').to_string()
}

fn allowed_tool_lookup_key(value: &str) -> String {
    canonical_allowed_tool_name(value).replace('_', "")
}

fn format_allowed_tool_aliases(aliases: &BTreeMap<String, String>) -> String {
    aliases
        .iter()
        .map(|(alias, canonical)| format!("{alias}={canonical}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn permission_mode_from_plugin(value: &str) -> Result<PermissionMode, String> {
    match value {
        "read-only" => Ok(PermissionMode::ReadOnly),
        "workspace-write" => Ok(PermissionMode::WorkspaceWrite),
        "danger-full-access" => Ok(PermissionMode::DangerFullAccess),
        other => Err(format!("unsupported plugin permission: {other}")),
    }
}

/// Check permission before executing a tool. Returns Err with denial reason if blocked.
pub fn enforce_permission_check(
    enforcer: &PermissionEnforcer,
    tool_name: &str,
    input: &Value,
) -> Result<(), String> {
    let input_str = serde_json::to_string(input).unwrap_or_default();
    let result = enforcer.check(tool_name, &input_str);

    match result {
        EnforcementResult::Allowed => Ok(()),
        EnforcementResult::Denied { reason, .. } => Err(reason),
    }
}

/// `input` with its values coerced to the types the built-in tool `name`
/// declares (see [`arg_coercion`]); other tools' input is returned as it is.
#[must_use]
pub fn coerce_tool_input(name: &str, input: &Value) -> Value {
    static SCHEMAS: std::sync::OnceLock<BTreeMap<&'static str, Value>> = std::sync::OnceLock::new();
    let schemas = SCHEMAS.get_or_init(|| {
        mvp_tool_specs()
            .into_iter()
            .map(|spec| (spec.name, spec.input_schema))
            .collect()
    });
    schemas.get(name).map_or_else(
        || input.clone(),
        |schema| arg_coercion::coerce_to_schema(input, schema),
    )
}

/// The built-in tools: name, description, input schema and permission, in
/// the order the model sees them (moving one empties prompt caches).
/// Tools ene no longer has that an allowed list may still name.
const RETIRED_TOOLS: &[&str] = &["social_media", "x11", "com"];

#[must_use]
pub fn mvp_tool_specs() -> Vec<ToolSpec> {
    [
        shell::specs(),
        files::specs(),
        web::fetch_specs(),
        browser::specs(),
        download::specs(),
        web::search_specs(),
        todo_skill::specs(),
        agent::specs(),
        tool_search::specs(),
        session_tools::specs(),
        shell::powershell_specs(),
        ask_user::specs(),
        tasks::specs(),
        lsp_tool::specs(),
        rename_symbol::specs(),
        embedded::specs(),
        mcp_tools::specs(),
        git_tools::specs(),
        local_tools::specs(),
        pty_tool::specs(),
        code_search::specs(),
        dev_tools::specs(),
        hawkscan::specs(),
        github::specs(),
        huggingface::specs(),
        code_exec_specs(),
        external_agent::specs(),
        apply_patch::specs(),
        media::specs(),
        signals::specs(),
        session_search::specs(),
        findings_tools::specs(),
    ]
    .concat()
}

#[cfg(unix)]
fn code_exec_specs() -> Vec<ToolSpec> {
    let mut specs = code_exec::specs();
    specs.extend(workflow::specs());
    specs
}

#[cfg(not(unix))]
fn code_exec_specs() -> Vec<ToolSpec> {
    Vec::new()
}

#[cfg(unix)]
fn code_exec_execute(name: &str, input: &Value) -> Option<Result<String, String>> {
    code_exec::execute(name, input).or_else(|| workflow::execute(name, input))
}

#[cfg(not(unix))]
fn code_exec_execute(_name: &str, _input: &Value) -> Option<Result<String, String>> {
    None
}

pub fn execute_tool(name: &str, input: &Value) -> Result<String, String> {
    execute_tool_with_enforcer(None, name, input)
}

fn execute_tool_with_enforcer(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    let input = &expand_home_in_paths(&coerce_tool_input(name, input));
    shell::execute(enforcer, name, input)
        .or_else(|| files::execute(enforcer, name, input))
        .or_else(|| apply_patch::execute(enforcer, name, input))
        .or_else(|| web::execute(enforcer, name, input))
        .or_else(|| browser::execute(enforcer, name, input))
        .or_else(|| download::execute(enforcer, name, input))
        .or_else(|| todo_skill::execute(name, input))
        .or_else(|| agent::execute(name, input))
        .or_else(|| tool_search::execute(name, input))
        .or_else(|| session_tools::execute(name, input))
        .or_else(|| ask_user::execute(name, input))
        .or_else(|| tasks::execute(name, input))
        .or_else(|| lsp_tool::execute(name, input))
        .or_else(|| rename_symbol::execute(enforcer, name, input))
        .or_else(|| embedded::execute(name, input))
        .or_else(|| mcp_tools::execute(name, input))
        .or_else(|| git_tools::execute(name, input))
        .or_else(|| local_tools::execute(enforcer, name, input))
        .or_else(|| pty_tool::execute(name, input))
        .or_else(|| code_search::execute(name, input))
        .or_else(|| dev_tools::execute(name, input))
        .or_else(|| hawkscan::execute(name, input))
        .or_else(|| github::execute(name, input))
        .or_else(|| huggingface::execute(name, input))
        .or_else(|| code_exec_execute(name, input))
        .or_else(|| external_agent::execute(name, input))
        .or_else(|| media::execute(name, input))
        .or_else(|| signals::execute(name, input))
        .or_else(|| session_search::execute(name, input))
        .or_else(|| findings_tools::execute(name, input))
        .unwrap_or_else(|| Err(format!("unsupported tool: {name}")))
}

/// Enforce permission check with a dynamically classified permission mode.
/// Used for tools like bash and `PowerShell` where the required permission
/// depends on the actual command being executed.
fn maybe_enforce_permission_check_with_mode(
    enforcer: Option<&PermissionEnforcer>,
    tool_name: &str,
    input: &Value,
    required_mode: PermissionMode,
) -> Result<(), String> {
    if let Some(enforcer) = enforcer {
        let input_str = serde_json::to_string(input).unwrap_or_default();
        let result = enforcer.check_with_required_mode(tool_name, &input_str, required_mode);

        match result {
            EnforcementResult::Allowed => Ok(()),
            EnforcementResult::Denied { reason, .. } => Err(reason),
        }
    } else {
        Ok(())
    }
}

fn from_value<T: for<'de> Deserialize<'de>>(input: &Value) -> Result<T, String> {
    serde_json::from_value(input.clone()).map_err(|error| error.to_string())
}

fn to_pretty_json<T: serde::Serialize>(value: T) -> Result<String, String> {
    serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
}

#[allow(clippy::needless_pass_by_value)]
fn io_to_string(error: std::io::Error) -> String {
    error.to_string()
}

/// Fingerprints a memory anchor's code, for `runtime::set_anchor_hasher`.
#[must_use]
pub fn memory_anchor_hash(
    root: &std::path::Path,
    path: &str,
    symbol: Option<&str>,
) -> Option<String> {
    code_search::anchor_hash(root, path, symbol)
}

/// One lock for every test in this crate that changes the environment
/// (`ENE_CONFIG_HOME`, `HOME`, …), so they cannot interleave.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn test_env_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
