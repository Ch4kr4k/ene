use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::RuntimePermissionRuleConfig;
use crate::simple_commands::{
    is_harmless_companion, simple_commands, starts_with_words, without_keywords,
};

/// Permission level assigned to a tool invocation or runtime session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PermissionMode {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
    Prompt,
    Allow,
}

impl PermissionMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
            Self::Prompt => "prompt",
            Self::Allow => "allow",
        }
    }
}

/// Hook-provided override applied before standard permission evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionOverride {
    Allow,
    Deny,
    Ask,
}

/// Additional permission context supplied by hooks or higher-level orchestration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionContext {
    override_decision: Option<PermissionOverride>,
    override_reason: Option<String>,
}

impl PermissionContext {
    #[must_use]
    pub fn new(
        override_decision: Option<PermissionOverride>,
        override_reason: Option<String>,
    ) -> Self {
        Self {
            override_decision,
            override_reason,
        }
    }

    #[must_use]
    pub fn override_decision(&self) -> Option<PermissionOverride> {
        self.override_decision
    }

    #[must_use]
    pub fn override_reason(&self) -> Option<&str> {
        self.override_reason.as_deref()
    }
}

/// Full authorization request presented to a permission prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    pub tool_name: String,
    pub input: String,
    pub current_mode: PermissionMode,
    pub required_mode: PermissionMode,
    pub reason: Option<String>,
    /// The permission mode alone asks. False when an `ask` or `soft_deny`
    /// rule, a hook or the command itself asks: those ask every time.
    pub by_mode: bool,
}

/// User-facing decision returned by a [`PermissionPrompter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionPromptDecision {
    Allow,
    Deny { reason: String },
}

/// Prompting interface used when policy requires interactive approval.
pub trait PermissionPrompter {
    fn decide(&mut self, request: &PermissionRequest) -> PermissionPromptDecision;
}

/// Final authorization result after evaluating static rules and prompts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionOutcome {
    Allow,
    Deny { reason: String },
}

/// Evaluates permission mode requirements plus allow/deny/ask rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPolicy {
    active_mode: PermissionMode,
    tool_requirements: BTreeMap<String, PermissionMode>,
    allow_rules: Vec<PermissionRule>,
    deny_rules: Vec<PermissionRule>,
    ask_rules: Vec<PermissionRule>,
    /// `autoMode.soft_deny`: blocked unless the user approves at a prompt.
    soft_deny_rules: Vec<PermissionRule>,
    /// `autoMode.hard_deny`: always blocked.
    hard_deny_rules: Vec<PermissionRule>,
    /// `permissions.webFetchAllowRulesSkipAsk`.
    web_fetch_allow_skips_ask: bool,
    /// Judge bash commands by content: approval only for privileged or
    /// destructive ones (`bashApproval: "risky"`).
    risky_bash_only: bool,
    /// Risky bash commands ask in every mode, full access included
    /// (`bashApproval: "sudo-and-destructive"` / `"destructive"`).
    risky_bash_asks_in_every_mode: bool,
    /// Running as root counts as risky; false for `bashApproval: "destructive"`.
    root_bash_is_risky: bool,
    /// The shell sandbox is enabled in settings. When it is off, a request to
    /// run outside it is an ordinary command and needs no extra approval.
    sandbox_enabled: bool,
    /// #159: simple tool-name denials. Tools in this list are unconditionally
    /// denied regardless of permission mode, checked before the rule-based
    /// deny/allow/ask evaluation.
    denied_tools: Vec<String>,
}

impl PermissionPolicy {
    #[must_use]
    pub fn new(active_mode: PermissionMode) -> Self {
        Self {
            active_mode,
            tool_requirements: BTreeMap::new(),
            allow_rules: Vec::new(),
            deny_rules: Vec::new(),
            ask_rules: Vec::new(),
            soft_deny_rules: Vec::new(),
            hard_deny_rules: Vec::new(),
            web_fetch_allow_skips_ask: false,
            risky_bash_only: false,
            risky_bash_asks_in_every_mode: false,
            root_bash_is_risky: true,
            sandbox_enabled: true,
            denied_tools: Vec::new(),
        }
    }

    /// Whether the shell sandbox is enabled in settings (the default).
    #[must_use]
    pub fn with_sandbox_enabled(mut self, enabled: bool) -> Self {
        self.sandbox_enabled = enabled;
        self
    }

    #[must_use]
    pub fn with_tool_requirement(
        mut self,
        tool_name: impl Into<String>,
        required_mode: PermissionMode,
    ) -> Self {
        self.tool_requirements
            .insert(tool_name.into(), required_mode);
        self
    }

    #[must_use]
    pub fn with_permission_rules(mut self, config: &RuntimePermissionRuleConfig) -> Self {
        self.risky_bash_only = config.risky_bash_only();
        self.risky_bash_asks_in_every_mode = config.risky_bash_asks_in_every_mode();
        self.root_bash_is_risky = config.root_bash_is_risky();
        self.allow_rules = config
            .allow()
            .iter()
            .map(|rule| PermissionRule::parse(rule))
            .collect();
        self.deny_rules = config
            .deny()
            .iter()
            .map(|rule| PermissionRule::parse(rule))
            .collect();
        self.ask_rules = config
            .ask()
            .iter()
            .map(|rule| PermissionRule::parse(rule))
            .collect();
        self.soft_deny_rules = config
            .soft_deny()
            .iter()
            .map(|rule| PermissionRule::parse(rule))
            .collect();
        self.hard_deny_rules = config
            .hard_deny()
            .iter()
            .map(|rule| PermissionRule::parse(rule))
            .collect();
        self.web_fetch_allow_skips_ask = config.web_fetch_allow_skips_ask();
        // #94: normalize denied tool names to lowercase to match runtime convention
        self.denied_tools = config
            .denied_tools()
            .iter()
            .map(|t| t.to_lowercase())
            .collect();
        self
    }

    /// Only the rules that deny, for runs in which nobody can be asked.
    #[must_use]
    pub fn with_denials(self, config: &RuntimePermissionRuleConfig) -> Self {
        let all = Self::new(self.active_mode).with_permission_rules(config);
        Self {
            deny_rules: all.deny_rules,
            hard_deny_rules: all.hard_deny_rules,
            denied_tools: all.denied_tools,
            ..self
        }
    }

    #[must_use]
    pub fn active_mode(&self) -> PermissionMode {
        self.active_mode
    }

    /// Switches the mode, keeping the rules and tool requirements (Shift+Tab).
    pub fn set_active_mode(&mut self, mode: PermissionMode) {
        self.active_mode = mode;
    }

    /// Whether a rule denies `tool_name` whatever its input and whatever the
    /// mode, so that the model need not be told of it.
    #[must_use]
    pub fn always_denies(&self, tool_name: &str) -> bool {
        self.denied_tools
            .iter()
            .any(|name| name.eq_ignore_ascii_case(tool_name))
            || [&self.deny_rules, &self.hard_deny_rules]
                .into_iter()
                .flatten()
                .any(|rule| {
                    rule.tool_name.eq_ignore_ascii_case(tool_name)
                        && rule.matcher == PermissionRuleMatcher::Any
                })
    }

    /// Whether every call of `tool_name` is refused without asking: by a
    /// rule, or because it writes, the mode is read-only and no rule allows
    /// it or asks about it.
    #[must_use]
    pub fn refuses_every_call(&self, tool_name: &str) -> bool {
        let named = |rules: &[PermissionRule]| {
            rules
                .iter()
                .any(|rule| rule.tool_name.eq_ignore_ascii_case(tool_name))
        };
        self.always_denies(tool_name)
            || (self.active_mode == PermissionMode::ReadOnly
                && self.required_mode_for(tool_name) > PermissionMode::ReadOnly
                && !(tool_name == "bash" && self.risky_bash_only)
                && !named(&self.allow_rules)
                && !named(&self.ask_rules)
                && !named(&self.soft_deny_rules))
    }

    #[must_use]
    pub fn required_mode_for(&self, tool_name: &str) -> PermissionMode {
        self.tool_requirements
            .get(tool_name)
            .copied()
            .unwrap_or(PermissionMode::DangerFullAccess)
    }

    /// The mode a call needs: the tool's own requirement, raised to full
    /// access for file-writing tools aimed outside the current directory.
    #[must_use]
    pub fn required_mode_for_input(&self, tool_name: &str, input: &str) -> PermissionMode {
        let base = self.required_mode_for(tool_name);
        if tool_name == "bash" && self.risky_bash_only {
            if let Some(command) = bash_command_of(input) {
                return bash_command_requirement(&command, self.root_bash_is_risky);
            }
        }
        // Outside the current directory, only changing a file that already
        // exists asks: creating a new file destroys nothing. The project's
        // memory folder counts as inside, so keeping memories never asks.
        if FILE_WRITING_TOOLS.contains(&tool_name)
            && extract_permission_subject(tool_name, input).is_some_and(|path| {
                (!path_inside_cwd(&path)
                    && !crate::memory::is_memory_path(&path)
                    && path_exists_from_cwd(&path))
                    || runs_outside_the_sandbox(&path)
            })
        {
            return base.max(PermissionMode::DangerFullAccess);
        }
        base
    }

    #[must_use]
    pub fn authorize(
        &self,
        tool_name: &str,
        input: &str,
        prompter: Option<&mut dyn PermissionPrompter>,
    ) -> PermissionOutcome {
        self.authorize_with_context(tool_name, input, &PermissionContext::default(), prompter)
    }

    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn authorize_with_context(
        &self,
        tool_name: &str,
        input: &str,
        context: &PermissionContext,
        prompter: Option<&mut dyn PermissionPrompter>,
    ) -> PermissionOutcome {
        // #159: check denied_tools before rule-based evaluation. Tools listed
        // in the denied_tools config are unconditionally denied regardless of
        // permission mode.
        if self.denied_tools.iter().any(|t| t == tool_name) {
            return PermissionOutcome::Deny {
                reason: format!("tool '{tool_name}' has been denied by denied_tools configuration"),
            };
        }

        if let Some(rule) = Self::find_matching_restriction(&self.deny_rules, tool_name, input) {
            return PermissionOutcome::Deny {
                reason: format!(
                    "Permission to use {tool_name} has been denied by rule '{}'",
                    rule.raw
                ),
            };
        }

        if let Some(rule) = Self::find_matching_restriction(&self.hard_deny_rules, tool_name, input)
        {
            return PermissionOutcome::Deny {
                reason: format!(
                    "Auto mode blocks {tool_name}: autoMode.hard_deny rule '{}'",
                    rule.raw
                ),
            };
        }

        if self.sandbox_enabled && is_host_execution_request(tool_name, input) {
            if context.override_decision() == Some(PermissionOverride::Deny) {
                return PermissionOutcome::Deny {
                    reason: "host execution denied by hook".to_string(),
                };
            }
            if self.active_mode() == PermissionMode::ReadOnly {
                return PermissionOutcome::Deny {
                    reason: "host execution is unavailable in read-only mode".to_string(),
                };
            }
            return Self::prompt_or_deny(tool_name, input, self.active_mode(),
                PermissionMode::DangerFullAccess,
                Some("Run this exact command on the host, outside Ene's sandbox. This approval is separate from ordinary Bash permissions.".to_string()), prompter);
        }

        let current_mode = self.active_mode();
        let required_mode = self.required_mode_for_input(tool_name, input);
        let mut ask_rule = Self::find_matching_restriction(&self.ask_rules, tool_name, input);
        let allow_rule = self.find_allow_rule(tool_name, input);
        if self.web_fetch_allow_skips_ask
            && tool_name.eq_ignore_ascii_case("webfetch")
            && allow_rule.is_some()
        {
            ask_rule = None;
        }
        // Auto mode blocked it; the user may still let it run. An allow rule
        // for the call is that approval given in advance.
        if allow_rule.is_none() && context.override_decision() != Some(PermissionOverride::Deny) {
            if let Some(rule) =
                Self::find_matching_restriction(&self.soft_deny_rules, tool_name, input)
            {
                return Self::prompt_or_deny(
                    tool_name,
                    input,
                    current_mode,
                    required_mode,
                    Some(format!(
                        "Auto mode blocked this (autoMode.soft_deny rule '{}'). Allow it anyway?",
                        rule.raw
                    )),
                    prompter,
                );
            }
        }

        match context.override_decision() {
            Some(PermissionOverride::Deny) => {
                return PermissionOutcome::Deny {
                    reason: context.override_reason().map_or_else(
                        || format!("tool '{tool_name}' denied by hook"),
                        ToOwned::to_owned,
                    ),
                };
            }
            Some(PermissionOverride::Ask) => {
                let reason = context.override_reason().map_or_else(
                    || format!("tool '{tool_name}' requires approval due to hook guidance"),
                    ToOwned::to_owned,
                );
                return Self::prompt_or_deny(
                    tool_name,
                    input,
                    current_mode,
                    required_mode,
                    Some(reason),
                    prompter,
                );
            }
            Some(PermissionOverride::Allow) => {
                if let Some(rule) = ask_rule {
                    let reason = format!(
                        "tool '{tool_name}' requires approval due to ask rule '{}'",
                        rule.raw
                    );
                    return Self::prompt_or_deny(
                        tool_name,
                        input,
                        current_mode,
                        required_mode,
                        Some(reason),
                        prompter,
                    );
                }
                if let Some(reason) = self.risky_bash_reason(tool_name, input) {
                    return Self::prompt_or_deny(
                        tool_name,
                        input,
                        current_mode,
                        required_mode,
                        Some(reason),
                        prompter,
                    );
                }
                if allow_rule.is_some()
                    || current_mode == PermissionMode::Allow
                    || current_mode >= required_mode
                {
                    return PermissionOutcome::Allow;
                }
            }
            None => {}
        }

        if let Some(rule) = ask_rule {
            let reason = format!(
                "tool '{tool_name}' requires approval due to ask rule '{}'",
                rule.raw
            );
            return Self::prompt_or_deny(
                tool_name,
                input,
                current_mode,
                required_mode,
                Some(reason),
                prompter,
            );
        }

        if let Some(reason) = self.risky_bash_reason(tool_name, input) {
            return Self::prompt_or_deny(
                tool_name,
                input,
                current_mode,
                required_mode,
                Some(reason),
                prompter,
            );
        }

        if allow_rule.is_some()
            || current_mode == PermissionMode::Allow
            || (current_mode >= required_mode
                // Prompt mode sorts above full access, but asks before
                // anything that does more than read.
                && (current_mode != PermissionMode::Prompt
                    || required_mode == PermissionMode::ReadOnly))
        {
            return PermissionOutcome::Allow;
        }

        if current_mode == PermissionMode::Prompt
            || (current_mode == PermissionMode::WorkspaceWrite
                && required_mode == PermissionMode::DangerFullAccess)
        {
            let risk = (tool_name == "bash")
                .then(|| bash_command_of(input))
                .flatten()
                .and_then(|command| bash_risk(&command, self.root_bash_is_risky));
            let by_mode = risk.is_none();
            let reason = Some(risk.unwrap_or_else(|| {
                format!(
                    "tool '{tool_name}' requires approval to escalate from {} to {}",
                    current_mode.as_str(),
                    required_mode.as_str()
                )
            }));
            return Self::ask(
                tool_name,
                input,
                current_mode,
                required_mode,
                reason,
                by_mode,
                prompter,
            );
        }

        PermissionOutcome::Deny {
            reason: format!(
                "tool '{tool_name}' requires {} permission; current mode is {}",
                required_mode.as_str(),
                current_mode.as_str()
            ),
        }
    }

    /// With `bashApproval: "sudo-and-destructive"` or `"destructive"`, why a
    /// bash call must be approved whatever the mode: it runs as root (unless
    /// `"destructive"`) or destroys data, disks, processes or git history.
    /// Allow rules covering each risky command still pre-approve it.
    fn risky_bash_reason(&self, tool_name: &str, input: &str) -> Option<String> {
        if !self.risky_bash_asks_in_every_mode || tool_name != "bash" {
            return None;
        }
        bash_command_of(input).and_then(|command| self.uncovered_bash_risk(&command))
    }

    /// Why `command` is risky despite the bash allow rules, or `None` when
    /// they cover it. Each risky command in a chain needs a rule matching
    /// that command (`bash(shutdown:*)` covers `shutdown -h +5`, not
    /// `shutdown now; rm -rf ~`); a pattern spanning the whole command
    /// (`rm -rf /`, a fork bomb) needs a rule matching the whole command.
    fn uncovered_bash_risk(&self, command: &str) -> Option<String> {
        let covered = |subject: &str| {
            self.allow_rules.iter().any(|rule| {
                rule.tool_name.eq_ignore_ascii_case("bash") && rule.allows_command(subject)
            })
        };
        if let crate::bash_validation::ValidationResult::Warn { message }
        | crate::bash_validation::ValidationResult::Block { reason: message } =
            crate::bash_validation::check_destructive(command)
        {
            if !covered(command.trim()) {
                return Some(message);
            }
        }
        risk_segments(command).into_iter().find_map(|segment| {
            bash_risk(&segment, self.root_bash_is_risky).filter(|_| !covered(&segment))
        })
    }

    fn prompt_or_deny(
        tool_name: &str,
        input: &str,
        current_mode: PermissionMode,
        required_mode: PermissionMode,
        reason: Option<String>,
        prompter: Option<&mut dyn PermissionPrompter>,
    ) -> PermissionOutcome {
        Self::ask(
            tool_name,
            input,
            current_mode,
            required_mode,
            reason,
            false,
            prompter,
        )
    }

    fn ask(
        tool_name: &str,
        input: &str,
        current_mode: PermissionMode,
        required_mode: PermissionMode,
        reason: Option<String>,
        by_mode: bool,
        mut prompter: Option<&mut dyn PermissionPrompter>,
    ) -> PermissionOutcome {
        let request = PermissionRequest {
            tool_name: tool_name.to_string(),
            input: input.to_string(),
            current_mode,
            required_mode,
            reason: reason.clone(),
            by_mode,
        };

        match prompter.as_mut() {
            Some(prompter) => match prompter.decide(&request) {
                PermissionPromptDecision::Allow => PermissionOutcome::Allow,
                PermissionPromptDecision::Deny { reason } => PermissionOutcome::Deny { reason },
            },
            None => PermissionOutcome::Deny {
                reason: reason.unwrap_or_else(|| {
                    format!(
                        "tool '{tool_name}' requires approval to run while mode is {}",
                        current_mode.as_str()
                    )
                }),
            },
        }
    }

    /// The allow rule that approves this call. For bash it must match the
    /// whole command, every risky command in it needs a rule of its own, and
    /// behind a prefix rule (`bash(git:*)`) so does every other command:
    /// `git status; python x.py` is not approved.
    fn find_allow_rule(&self, tool_name: &str, input: &str) -> Option<&PermissionRule> {
        if !tool_name.eq_ignore_ascii_case("bash") {
            return self
                .allow_rules
                .iter()
                .find(|rule| rule.matches(tool_name, input));
        }
        let command = extract_permission_subject(tool_name, input)?;
        if self.uncovered_bash_risk(&command).is_some() {
            return None;
        }
        self.allow_rules.iter().find(|rule| {
            rule.tool_name.eq_ignore_ascii_case("bash")
                && rule.allows_command(command.trim())
                && (!matches!(rule.matcher, PermissionRuleMatcher::Prefix(_))
                    || self.rules_cover_each_command(&command))
        })
    }

    /// Whether each simple command in `command` has an allow rule or only
    /// shows text (`| head`), and none writes to a file.
    fn rules_cover_each_command(&self, command: &str) -> bool {
        simple_commands(command).is_some_and(|commands| {
            commands.iter().all(|command| {
                let text = without_keywords(&command.text);
                !command.writes_file
                    && (text.is_empty()
                        || is_harmless_companion(text)
                        || self.allow_rules.iter().any(|rule| {
                            rule.tool_name.eq_ignore_ascii_case("bash") && rule.allows_command(text)
                        }))
            })
        })
    }

    /// The rule that restricts this call. A `bash` rule also matches any
    /// command inside a chain (`cd x && sudo y`, `echo | sudo tee f`,
    /// `$(sudo ...)`). Used for `deny` and `ask` rules only, where matching
    /// more broadly can only make the policy stricter.
    fn find_matching_restriction<'a>(
        rules: &'a [PermissionRule],
        tool_name: &str,
        input: &str,
    ) -> Option<&'a PermissionRule> {
        rules.iter().find(|rule| {
            rule.matches(tool_name, input)
                || (tool_name == "bash"
                    && rule.tool_name.eq_ignore_ascii_case("bash")
                    && extract_permission_subject(tool_name, input).is_some_and(|command| {
                        shell_command_segments(&command)
                            .iter()
                            .any(|segment| rule.matches_subject(segment))
                    }))
        })
    }
}

/// An explicit request for the host executor, never inferred from `sudo`.
#[must_use]
pub fn is_host_execution_request(tool_name: &str, input: &str) -> bool {
    tool_name.eq_ignore_ascii_case("bash")
        && serde_json::from_str::<Value>(input)
            .ok()
            .is_some_and(|value| {
                value
                    .get("dangerouslyDisableSandbox")
                    .and_then(Value::as_bool)
                    == Some(true)
            })
}

/// The `command` field of a bash tool input.
fn bash_command_of(input: &str) -> Option<String> {
    serde_json::from_str::<Value>(input)
        .ok()?
        .get("command")?
        .as_str()
        .map(str::to_string)
}

/// Commands that run something as root.
const PRIVILEGE_COMMANDS: &[&str] = &["sudo", "su", "doas", "pkexec", "run0"];

/// Commands that delete data, change disks or stop the system or processes.
const DESTRUCTIVE_COMMANDS: &[&str] = &[
    "rm", "rmdir", "unlink", "shred", "wipefs", "dd", "fdisk", "sfdisk", "cfdisk", "gdisk",
    "sgdisk", "parted", "mkswap", "truncate", "kill", "killall", "pkill", "reboot", "shutdown",
    "poweroff", "halt",
];

/// Why a bash command needs the user's approval, or `None` when it can run
/// without asking: it runs as root, or it destroys data, disks, processes or
/// git history. Every command in a chain or pipeline is checked.
#[must_use]
pub fn bash_command_risk(command: &str) -> Option<String> {
    bash_risk(command, true)
}

/// Like [`bash_command_risk`], but running as root alone is not a risk: only
/// destructive commands are, also behind `sudo`, `doas` or `pkexec`.
#[must_use]
pub fn bash_command_destructive_risk(command: &str) -> Option<String> {
    bash_risk(command, false)
}

/// Options of `sudo`/`doas` that take a value as the next word.
const PRIVILEGE_OPTIONS_WITH_VALUE: &[&str] =
    &["-u", "-g", "-C", "-D", "-p", "-r", "-t", "-U", "-h"];

fn bash_risk(command: &str, root_is_risky: bool) -> Option<String> {
    if let crate::bash_validation::ValidationResult::Warn { message }
    | crate::bash_validation::ValidationResult::Block { reason: message } =
        crate::bash_validation::check_destructive(command)
    {
        return Some(message);
    }
    for segment in risk_segments(command) {
        let mut words = segment.split_whitespace().collect::<Vec<_>>();
        let base_name = |word: &str| word.rsplit('/').next().unwrap_or(word).to_string();
        words.drain(..launcher_words(&words));
        if !root_is_risky {
            // Judge what runs as root, not the act of running as root.
            while words
                .first()
                .is_some_and(|word| PRIVILEGE_COMMANDS.contains(&base_name(word).as_str()))
            {
                let mut index = 1;
                while index < words.len() && words[index].starts_with('-') {
                    if PRIVILEGE_OPTIONS_WITH_VALUE.contains(&words[index]) {
                        index += 1;
                    }
                    index += 1;
                }
                words.drain(..index.min(words.len()));
            }
        }
        words.drain(..launcher_words(&words));
        let Some(first) = words
            .first()
            .map(|word| base_name(word.trim_start_matches(['\'', '"', '\\'])))
        else {
            continue;
        };
        let first = first.as_str();
        let has = |flag: &str| words.contains(&flag);
        let has_short = |letter: char| {
            words.iter().any(|word| {
                word.starts_with('-') && !word.starts_with("--") && word.contains(letter)
            })
        };
        if root_is_risky && PRIVILEGE_COMMANDS.contains(&first) {
            return Some(format!("runs as root ({first}): {segment}"));
        }
        if DESTRUCTIVE_COMMANDS.contains(&first) || first.starts_with("mkfs") {
            return Some(format!(
                "may destroy data or stop things ({first}): {segment}"
            ));
        }
        let risky = match first {
            "find" => {
                has("-delete")
                    || words.windows(2).any(|pair| {
                        matches!(pair[0], "-exec" | "-execdir" | "-ok" | "-okdir")
                            && DESTRUCTIVE_COMMANDS.contains(&base_name(pair[1]).as_str())
                    })
            }
            "chmod" | "chown" | "chgrp" => has_short('R') || has("--recursive"),
            "git" => {
                let sub = git_subcommand(&words);
                let forced = has("-f") || has("--force");
                match sub {
                    Some("reset") => has("--hard"),
                    Some("clean") => has_short('f') || has("--force"),
                    Some("push") => {
                        forced
                            || has_short('f')
                            || has("--delete")
                            || has_short('d')
                            || has("--mirror")
                            || has("--prune")
                            || words.iter().any(|word| {
                                // `:branch` deletes it, `+branch` forces it.
                                (word.starts_with(':') && word.len() > 1)
                                    || word.starts_with('+')
                                    || word.starts_with("--force-with-lease")
                            })
                    }
                    Some("branch") => {
                        has_short('D')
                            || (has("--delete") || has_short('d')) && (forced || has_short('f'))
                    }
                    Some("checkout" | "restore") => {
                        has("--") || has(".") || forced || has_short('f')
                    }
                    Some("switch") => forced || has_short('f') || has("--discard-changes"),
                    Some("stash") => has("drop") || has("clear"),
                    _ => false,
                }
            }
            "crontab" => has("-r"),
            "emerge" => has("-C") || has("--unmerge") || has("--depclean") || has("-c"),
            _ => false,
        };
        if risky {
            return Some(format!("may destroy data ({first}): {segment}"));
        }
    }
    None
}

/// How many leading words only start the command after them: `!`, and
/// programs like `timeout 5` or `xargs -n 1` with their options.
fn launcher_words(words: &[&str]) -> usize {
    let mut at = 0;
    while let Some(word) = words.get(at) {
        // The options that take the next word as their value.
        let with_value: &[&str] = match word.rsplit('/').next().unwrap_or(word) {
            "!" | "nohup" | "setsid" | "eval" | "exec" | "command" | "builtin" | "busybox"
            | "time" => &[],
            "timeout" => &["-k", "-s", "--kill-after", "--signal"],
            "nice" => &["-n", "--adjustment"],
            "ionice" => &["-c", "-n", "--class", "--classdata"],
            "stdbuf" => &["-i", "-o", "-e"],
            "env" => &["-u", "-C", "--unset", "--chdir"],
            "watch" => &["-n", "--interval"],
            "xargs" => &["-n", "-P", "-I", "-L", "-s", "-d", "-a", "-E"],
            _ => break,
        };
        at += 1;
        while let Some(word) = words.get(at) {
            if with_value.contains(word) {
                at += 2;
            } else if word.starts_with('-')
                || word.contains('=')
                || word.starts_with(|c: char| c.is_ascii_digit())
            {
                at += 1;
            } else {
                break;
            }
        }
    }
    at.min(words.len())
}

/// The subcommand of a `git` command, past options like `-C dir`.
fn git_subcommand<'a>(words: &[&'a str]) -> Option<&'a str> {
    let mut words = words.iter().skip(1);
    while let Some(word) = words.next() {
        if matches!(
            *word,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace"
        ) {
            words.next();
        } else if !word.starts_with('-') {
            return Some(word);
        }
    }
    None
}

/// The commands of a chain or pipeline that [`bash_risk`] judges one by one.
/// Split at quotes too (finds `bash -c 'sudo ...'`), and without splitting
/// at quotes (keeps `find . -name '*.o' -delete` in one piece).
fn risk_segments(command: &str) -> Vec<String> {
    let unquoted_segments = command
        .split([';', '&', '|', '\n', '(', ')', '`'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_string);
    shell_command_segments(command)
        .into_iter()
        .chain(unquoted_segments)
        .collect()
}

/// Destructive programs without a target: they act on this machine.
const MACHINE_PROGRAMS: &[&str] = &["shutdown", "reboot", "poweroff", "halt"];

/// What "always allow in this session" remembers for a bash command.
///
/// A command that destroys something is remembered whole, so approving
/// `rm -rf build` says nothing about any other `rm -rf`
/// ([`bash_approval_is_exact`]). Otherwise it is the first two words of each
/// command that needed approval (`sudo emerge`), so approving `sudo emerge`
/// does not also approve `sudo tee`, alone or in the same line. A second
/// word that is a number or a path is left out, or the key would never
/// match again.
#[must_use]
pub fn bash_approval_key(command: &str) -> String {
    if bash_approval_is_exact(command) {
        return command.trim().to_string();
    }
    let segments = shell_command_segments(command);
    let mut risky = segments
        .iter()
        .filter(|segment| bash_command_risk(segment).is_some())
        .collect::<Vec<_>>();
    if risky.is_empty() {
        risky.extend(segments.first());
    }
    let mut keys = Vec::new();
    for segment in risky {
        let words = segment.split_whitespace().take(2).collect::<Vec<_>>();
        let key = match words.as_slice() {
            [program, second]
                if runs_on_the_machine(program)
                    || second.chars().all(|c| c.is_ascii_digit())
                    || second.contains('/') =>
            {
                (*program).to_string()
            }
            _ => words.join(" "),
        };
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    if keys.is_empty() {
        command.trim().to_string()
    } else {
        keys.join(", ")
    }
}

/// Whether an approval of `command` covers that exact command only: it
/// deletes, overwrites or stops something it names.
#[must_use]
pub fn bash_approval_is_exact(command: &str) -> bool {
    if bash_command_destructive_risk(command).is_none() {
        return false;
    }
    let machine_only = |segment: &String| {
        let mut words = segment.split_whitespace();
        words
            .find(|word| !PRIVILEGE_COMMANDS.contains(word))
            .is_some_and(runs_on_the_machine)
    };
    !risk_segments(command)
        .iter()
        .filter(|segment| bash_command_destructive_risk(segment).is_some())
        .all(machine_only)
}

fn runs_on_the_machine(program: &str) -> bool {
    MACHINE_PROGRAMS.contains(&program.rsplit('/').next().unwrap_or(program))
}

/// The mode a bash command needs: full access (so the user is asked in the
/// default mode) when [`bash_command_risk`] flags it, read-only when every
/// command in it only reads, workspace-write otherwise.
fn bash_command_requirement(command: &str, root_is_risky: bool) -> PermissionMode {
    if bash_risk(command, root_is_risky).is_some() {
        return PermissionMode::DangerFullAccess;
    }
    let read_only = shell_command_segments(command).iter().all(|segment| {
        crate::bash_validation::classify_command(segment)
            == crate::bash_validation::CommandIntent::ReadOnly
    }) && !command.contains('>');
    if read_only {
        PermissionMode::ReadOnly
    } else {
        PermissionMode::WorkspaceWrite
    }
}

/// Whether `tool` writes files (`write_file`, `edit_file` and their aliases).
#[must_use]
pub fn is_file_writing_tool(tool: &str) -> bool {
    FILE_WRITING_TOOLS.contains(&tool)
}

/// Tools that write files; writing outside the current directory needs
/// full access, so the user is asked first in the default mode.
const FILE_WRITING_TOOLS: &[&str] = &[
    "write_file",
    "edit_file",
    "notebook_edit",
    "RenameSymbol",
    "write_docx",
    "write_pptx",
    "write_xlsx",
];

/// Whether writing `path` plants something that runs on the host later,
/// outside the sandbox: anything under `.git` (hooks, `core.hooksPath`,
/// `core.fsmonitor`), direnv's `.envrc`, or ene's own project config and
/// trust store (`ene trust`). The
/// sandbox mounts these read-only for shell commands; the file tools run in
/// ene itself, so they ask instead.
///
/// Judged by where the write lands as well as by its name: a shell command
/// can leave a link to `.git/hooks` in the workspace.
fn runs_outside_the_sandbox(path: &str) -> bool {
    names_host_config(&crate::expand_home(path))
        || resolve_from_cwd(path).is_none_or(|path| names_host_config(&path))
}

fn names_host_config(path: &Path) -> bool {
    let names = path
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>();
    let file = names.last().copied().unwrap_or_default();
    let parent = names.len().checked_sub(2).map(|index| names[index]);
    names.contains(&".git")
        || matches!(
            file,
            ".envrc" | ".ene.json" | "trusted-project-configs.json" | "project-approvals.json"
        )
        || (parent == Some(".ene") && file.starts_with("settings"))
        || names.ends_with(&[".config", "ene", "settings.json"])
}

/// Whether `path` (`~` expanded, relative to the current directory) exists.
/// A dangling symlink counts: writing through it would change something.
fn path_exists_from_cwd(path: &str) -> bool {
    let expanded = crate::expand_home(path);
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(expanded),
            Err(_) => return true,
        }
    };
    absolute.symlink_metadata().is_ok()
}

/// Whether `path` (`~` expanded, relative to the current directory) is inside
/// the current directory, following symlinks for the parts that exist.
fn path_inside_cwd(path: &str) -> bool {
    let Ok(cwd) = std::env::current_dir() else {
        return false;
    };
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    resolve_from_cwd(path).is_some_and(|path| path.starts_with(&cwd))
}

/// Where writing `path` (`~` expanded, relative to the current directory)
/// ends up: links are followed, also ones to a file that does not exist yet.
/// `None` when that cannot be told (a loop of links).
fn resolve_from_cwd(path: &str) -> Option<PathBuf> {
    const MAX_LINKS: usize = 40;
    let mut absolute = std::env::current_dir().ok()?.join(crate::expand_home(path));
    for _ in 0..MAX_LINKS {
        // Canonicalize the deepest existing ancestor; the rest may not exist
        // yet.
        let mut existing = absolute.as_path();
        let mut rest = Vec::new();
        while !existing.exists() {
            let parent = existing.parent()?;
            rest.push(existing.components().next_back()?.as_os_str().to_owned());
            existing = parent;
        }
        let mut resolved = existing.canonicalize().ok()?;
        let mut names = rest.into_iter().rev();
        let mut link = None;
        for name in names.by_ref() {
            if name == ".." {
                resolved.pop();
                continue;
            }
            resolved.push(name);
            if let Ok(target) = std::fs::read_link(&resolved) {
                link = Some(target);
                break;
            }
        }
        let Some(target) = link else {
            return Some(resolved);
        };
        // A link to something missing: go on from where it points.
        resolved.pop();
        absolute = resolved.join(target);
        absolute.extend(names);
    }
    None
}

/// The simple commands in a shell line: split at `;`, `&`, `|`, newlines,
/// subshells and quotes, with leading `VAR=value` assignments and wrappers
/// such as `env`, `time` and `nohup` removed.
pub(crate) fn shell_command_segments(command: &str) -> Vec<String> {
    const WRAPPERS: &[&str] = &[
        "env", "time", "nohup", "nice", "exec", "command", "builtin", "xargs", "then", "do", "else",
    ];
    command
        .split(|ch: char| {
            matches!(
                ch,
                ';' | '&' | '|' | '\n' | '(' | ')' | '`' | '\'' | '"' | '{' | '}'
            )
        })
        .filter_map(|segment| {
            let mut words = segment.split_whitespace().peekable();
            while let Some(word) = words.peek() {
                let assignment = word
                    .split_once('=')
                    .is_some_and(|(name, _)| !name.is_empty() && !name.starts_with('-'));
                if assignment || WRAPPERS.contains(word) || word.starts_with('$') {
                    words.next();
                } else {
                    break;
                }
            }
            let rest = words.collect::<Vec<_>>().join(" ");
            (!rest.is_empty()).then_some(rest)
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PermissionRule {
    raw: String,
    tool_name: String,
    matcher: PermissionRuleMatcher,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PermissionRuleMatcher {
    Any,
    Exact(String),
    Prefix(String),
    /// `mcp__server__tool(param:pattern)`: one named argument of an MCP
    /// tool, matched with `*` wildcards (Claude Code 2.1.352).
    Param {
        key: String,
        pattern: String,
    },
    /// `WebFetch(domain:example.com)`: the URL's host or a subdomain of it.
    Domain(String),
}

impl PermissionRule {
    fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        let open = find_first_unescaped(trimmed, '(');
        let close = find_last_unescaped(trimmed, ')');

        if let (Some(open), Some(close)) = (open, close) {
            if close == trimmed.len() - 1 && open < close {
                let tool_name = trimmed[..open].trim();
                let content = &trimmed[open + 1..close];
                if !tool_name.is_empty() {
                    let lower = tool_name.to_ascii_lowercase();
                    let matcher = if let Some(domain) = content
                        .trim()
                        .strip_prefix("domain:")
                        .filter(|_| lower == "webfetch")
                    {
                        PermissionRuleMatcher::Domain(domain.trim().to_ascii_lowercase())
                    } else if lower.starts_with("mcp__") {
                        parse_mcp_param_matcher(content)
                            .unwrap_or_else(|| parse_rule_matcher(content))
                    } else {
                        parse_rule_matcher(content)
                    };
                    return Self {
                        raw: trimmed.to_string(),
                        // #94: normalize tool name to lowercase to match runtime convention
                        tool_name: tool_name.to_lowercase(),
                        matcher,
                    };
                }
            }
        }

        Self {
            raw: trimmed.to_string(),
            // #94: normalize tool name to lowercase to match runtime convention
            tool_name: trimmed.to_lowercase(),
            matcher: PermissionRuleMatcher::Any,
        }
    }

    fn matches(&self, tool_name: &str, input: &str) -> bool {
        // `parse` lowercases the rule's tool name, so compare without case:
        // otherwise a rule like "WebSearch" never matched the `WebSearch` tool.
        if !self.tool_name.eq_ignore_ascii_case(tool_name) {
            return false;
        }

        match &self.matcher {
            PermissionRuleMatcher::Any => true,
            PermissionRuleMatcher::Param { key, pattern } => {
                mcp_param_value(input, key).is_some_and(|value| glob_matches(pattern, &value))
            }
            PermissionRuleMatcher::Domain(domain) => extract_permission_subject(tool_name, input)
                .is_some_and(|url| url_host_matches(&url, domain)),
            PermissionRuleMatcher::Exact(_) | PermissionRuleMatcher::Prefix(_) => {
                extract_permission_subject(tool_name, input)
                    .is_some_and(|candidate| self.matches_subject(&candidate))
            }
        }
    }

    /// Like [`Self::matches_subject`] for a shell command to allow: a prefix
    /// ends at a word, so `git` does not cover `gitevil`.
    fn allows_command(&self, command: &str) -> bool {
        match &self.matcher {
            PermissionRuleMatcher::Prefix(prefix) => starts_with_words(command, prefix),
            _ => self.matches_subject(command),
        }
    }

    fn matches_subject(&self, subject: &str) -> bool {
        match &self.matcher {
            PermissionRuleMatcher::Any => true,
            PermissionRuleMatcher::Exact(expected) => subject == expected,
            PermissionRuleMatcher::Prefix(prefix) => subject.starts_with(prefix.as_str()),
            PermissionRuleMatcher::Param { pattern, .. } => glob_matches(pattern, subject),
            PermissionRuleMatcher::Domain(domain) => url_host_matches(subject, domain),
        }
    }
}

/// `repo:acme*` → key `repo`, pattern `acme*`. The key must look like an
/// argument name, so other rule contents keep their meaning.
fn parse_mcp_param_matcher(content: &str) -> Option<PermissionRuleMatcher> {
    let unescaped = unescape_rule_content(content.trim());
    let (key, pattern) = unescaped.split_once(':')?;
    let key = key.trim();
    let valid_key = key
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'));
    valid_key.then(|| PermissionRuleMatcher::Param {
        key: key.to_string(),
        pattern: pattern.trim().to_string(),
    })
}

/// The value of argument `key` (dots reach into objects) as text: strings
/// as they are, other values as JSON.
fn mcp_param_value(input: &str, key: &str) -> Option<String> {
    let root = serde_json::from_str::<Value>(input).ok()?;
    let mut value = &root;
    for part in key.split('.') {
        value = value.get(part)?;
    }
    Some(match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    })
}

/// Whether `url`'s host is `domain` or one of its subdomains. Read by the
/// parser that fetches it: `https://evil.com\@docs.rs` goes to evil.com.
fn url_host_matches(url: &str, domain: &str) -> bool {
    let host_of = |url: &str| {
        let url = reqwest::Url::parse(url).ok()?;
        Some(url.host_str()?.trim_end_matches('.').to_ascii_lowercase())
    };
    let Some(host) = host_of(url).or_else(|| host_of(&format!("https://{url}"))) else {
        return false;
    };
    let domain = domain.trim_start_matches("*.");
    let domain = host_of(&format!("https://{domain}")).unwrap_or_else(|| domain.to_string());
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// `*` matches any run of characters; everything else is literal.
fn glob_matches(pattern: &str, value: &str) -> bool {
    let parts = pattern.split('*').collect::<Vec<_>>();
    if parts.len() == 1 {
        return pattern == value;
    }
    let mut rest = value;
    let first = parts[0];
    let Some(after_first) = rest.strip_prefix(first) else {
        return false;
    };
    rest = after_first;
    let last = parts[parts.len() - 1];
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(index) => rest = &rest[index + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

fn parse_rule_matcher(content: &str) -> PermissionRuleMatcher {
    let unescaped = unescape_rule_content(content.trim());
    if unescaped.is_empty() || unescaped == "*" {
        PermissionRuleMatcher::Any
    } else if let Some(prefix) = unescaped.strip_suffix(":*") {
        PermissionRuleMatcher::Prefix(prefix.to_string())
    } else {
        PermissionRuleMatcher::Exact(unescaped)
    }
}

fn unescape_rule_content(content: &str) -> String {
    content
        .replace(r"\(", "(")
        .replace(r"\)", ")")
        .replace(r"\\", r"\")
}

fn find_first_unescaped(value: &str, needle: char) -> Option<usize> {
    let mut escaped = false;
    for (idx, ch) in value.char_indices() {
        if ch == '\\' {
            escaped = !escaped;
            continue;
        }
        if ch == needle && !escaped {
            return Some(idx);
        }
        escaped = false;
    }
    None
}

fn find_last_unescaped(value: &str, needle: char) -> Option<usize> {
    let chars = value.char_indices().collect::<Vec<_>>();
    for (pos, (idx, ch)) in chars.iter().enumerate().rev() {
        if *ch != needle {
            continue;
        }
        let mut backslashes = 0;
        for (_, prev) in chars[..pos].iter().rev() {
            if *prev == '\\' {
                backslashes += 1;
            } else {
                break;
            }
        }
        if backslashes % 2 == 0 {
            return Some(*idx);
        }
    }
    None
}

/// The names of the argument that `tool` takes its file from. They follow
/// the tools' own inputs, so that a rule judges the file that is used.
fn path_keys(tool: &str) -> Option<&'static [&'static str]> {
    match tool.to_ascii_lowercase().as_str() {
        "read_file" | "write_file" | "edit_file" | "read" | "write" | "edit" => {
            Some(&["path", "file_path", "filePath", "filename"])
        }
        "write_docx" | "write_pptx" | "write_xlsx" => Some(&["path"]),
        "renamesymbol" => Some(&["filePath", "path", "file_path"]),
        "notebook_edit" | "notebookedit" => Some(&["notebook_path"]),
        _ => None,
    }
}

/// The file that a call of the file tool `tool` reads or writes.
#[must_use]
pub fn file_tool_path(tool: &str, input: &str) -> Option<String> {
    let input = serde_json::from_str::<Value>(input).ok()?;
    path_keys(tool)?
        .iter()
        .find_map(|key| input.get(key)?.as_str().map(str::to_string))
}

/// What a rule for `tool` is matched against: the argument the tool acts on.
/// Other arguments do not count, or a `command` added to a `write_file` call
/// would hide its path.
fn extract_permission_subject(tool: &str, input: &str) -> Option<String> {
    const ANY: &[&str] = &[
        "command",
        "path",
        "file_path",
        "filePath",
        "notebook_path",
        "notebookPath",
        "url",
        "pattern",
        "code",
        "message",
    ];
    let own = path_keys(tool).unwrap_or(match tool.to_ascii_lowercase().as_str() {
        "bash" => &["command"],
        "webfetch" | "web_fetch" => &["url"],
        _ => &[],
    });
    if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(input) {
        for key in own.iter().chain(ANY) {
            if let Some(value) = object.get(*key).and_then(Value::as_str) {
                return Some(value.to_string());
            }
        }
    }

    (!input.trim().is_empty()).then(|| input.to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        PermissionContext, PermissionMode, PermissionOutcome, PermissionOverride, PermissionPolicy,
        PermissionPromptDecision, PermissionPrompter, PermissionRequest,
    };
    use crate::config::RuntimePermissionRuleConfig;

    struct RecordingPrompter {
        seen: Vec<PermissionRequest>,
        allow: bool,
    }

    impl PermissionPrompter for RecordingPrompter {
        fn decide(&mut self, request: &PermissionRequest) -> PermissionPromptDecision {
            self.seen.push(request.clone());
            if self.allow {
                PermissionPromptDecision::Allow
            } else {
                PermissionPromptDecision::Deny {
                    reason: "not now".to_string(),
                }
            }
        }
    }

    #[test]
    fn host_execution_always_needs_explicit_permission_and_respects_denials() {
        let input =
            r#"{"command":"sudo emerge --pretend app-misc/test","dangerouslyDisableSandbox":true}"#;
        let rules = RuntimePermissionRuleConfig::new(
            vec!["bash(*)".to_string()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        for mode in [
            PermissionMode::WorkspaceWrite,
            PermissionMode::Prompt,
            PermissionMode::Allow,
            PermissionMode::DangerFullAccess,
        ] {
            let policy = PermissionPolicy::new(mode).with_permission_rules(&rules);
            let context = PermissionContext::new(Some(PermissionOverride::Allow), None);
            assert!(matches!(
                policy.authorize_with_context("bash", input, &context, None),
                PermissionOutcome::Deny { .. }
            ));
            let mut prompter = RecordingPrompter {
                seen: Vec::new(),
                allow: true,
            };
            assert_eq!(
                policy.authorize_with_context("bash", input, &context, Some(&mut prompter)),
                PermissionOutcome::Allow
            );
            assert_eq!(prompter.seen.len(), 1);
            assert!(prompter.seen[0]
                .reason
                .as_ref()
                .unwrap()
                .contains("outside Ene's sandbox"));
            prompter.allow = false;
            assert!(matches!(
                policy.authorize("bash", input, Some(&mut prompter)),
                PermissionOutcome::Deny { .. }
            ));
        }
        let rules = RuntimePermissionRuleConfig::new(
            Vec::new(),
            vec!["bash(sudo:*)".to_string()],
            Vec::new(),
            Vec::new(),
        );
        let policy = PermissionPolicy::new(PermissionMode::Allow).with_permission_rules(&rules);
        let mut prompter = RecordingPrompter {
            seen: Vec::new(),
            allow: true,
        };
        assert!(matches!(
            policy.authorize("bash", input, Some(&mut prompter)),
            PermissionOutcome::Deny { .. }
        ));
        assert!(prompter.seen.is_empty());
        assert!(matches!(
            PermissionPolicy::new(PermissionMode::ReadOnly).authorize(
                "bash",
                input,
                Some(&mut prompter)
            ),
            PermissionOutcome::Deny { .. }
        ));
    }

    #[test]
    fn auto_mode_soft_and_hard_deny() {
        let rules = RuntimePermissionRuleConfig::new(
            vec!["bash(git push --force origin scratch)".to_string()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )
        .with_auto_mode_rules(
            vec!["bash(git push --force:*)".to_string()],
            vec!["bash(mkfs:*)".to_string()],
        );
        let policy =
            PermissionPolicy::new(PermissionMode::DangerFullAccess).with_permission_rules(&rules);

        assert!(matches!(
            policy.authorize("bash", r#"{"command":"mkfs /dev/sda"}"#, None),
            PermissionOutcome::Deny { reason } if reason.contains("hard_deny")
        ));
        // Soft deny asks; without a prompter that is a denial.
        assert!(matches!(
            policy.authorize(
                "bash",
                r#"{"command":"git push --force origin main"}"#,
                None
            ),
            PermissionOutcome::Deny { .. }
        ));
        let mut prompter = RecordingPrompter {
            seen: Vec::new(),
            allow: true,
        };
        assert_eq!(
            policy.authorize(
                "bash",
                r#"{"command":"git push --force origin main"}"#,
                Some(&mut prompter)
            ),
            PermissionOutcome::Allow
        );
        assert!(prompter.seen[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("soft_deny")));
        // An allow rule approves it in advance.
        assert_eq!(
            policy.authorize(
                "bash",
                r#"{"command":"git push --force origin scratch"}"#,
                None
            ),
            PermissionOutcome::Allow
        );
    }

    #[test]
    fn web_fetch_domain_rules_and_allow_skipping_ask() {
        let rules = RuntimePermissionRuleConfig::new(
            vec!["WebFetch(domain:docs.rs)".to_string()],
            Vec::new(),
            vec!["WebFetch".to_string()],
            Vec::new(),
        );
        let base = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("WebFetch", PermissionMode::ReadOnly);
        let asking = base.clone().with_permission_rules(&rules);
        assert!(matches!(
            asking.authorize("WebFetch", r#"{"url":"https://docs.rs/serde"}"#, None),
            PermissionOutcome::Deny { .. }
        ));
        let skipping = base.with_permission_rules(&rules.with_web_fetch_allow_skipping_ask(true));
        assert_eq!(
            skipping.authorize("WebFetch", r#"{"url":"https://api.docs.rs/x"}"#, None),
            PermissionOutcome::Allow
        );
        assert!(matches!(
            skipping.authorize("WebFetch", r#"{"url":"https://evil-docs.rs/x"}"#, None),
            PermissionOutcome::Deny { .. }
        ));
    }

    #[test]
    fn mcp_rules_can_match_one_argument() {
        let rules = RuntimePermissionRuleConfig::new(
            Vec::new(),
            vec!["mcp__github__create_pull_request(repo:acme*)".to_string()],
            Vec::new(),
            Vec::new(),
        );
        let policy = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("mcp__github__create_pull_request", PermissionMode::ReadOnly)
            .with_permission_rules(&rules);

        assert!(matches!(
            policy.authorize(
                "mcp__github__create_pull_request",
                r#"{"repo":"acme/web","title":"x"}"#,
                None
            ),
            PermissionOutcome::Deny { .. }
        ));
        assert_eq!(
            policy.authorize(
                "mcp__github__create_pull_request",
                r#"{"repo":"other/web","title":"x"}"#,
                None
            ),
            PermissionOutcome::Allow
        );
        assert!(super::glob_matches("a*c*e", "abcde"));
        assert!(!super::glob_matches("a*c", "abcd"));
        assert_eq!(
            super::mcp_param_value(r#"{"o":{"n":3}}"#, "o.n").as_deref(),
            Some("3")
        );
    }

    #[test]
    fn allows_tools_when_active_mode_meets_requirement() {
        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("read_file", PermissionMode::ReadOnly)
            .with_tool_requirement("write_file", PermissionMode::WorkspaceWrite);

        assert_eq!(
            policy.authorize("read_file", "{}", None),
            PermissionOutcome::Allow
        );
        assert_eq!(
            policy.authorize("write_file", "{}", None),
            PermissionOutcome::Allow
        );
    }

    #[test]
    fn denies_read_only_escalations_without_prompt() {
        let policy = PermissionPolicy::new(PermissionMode::ReadOnly)
            .with_tool_requirement("write_file", PermissionMode::WorkspaceWrite)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess);

        assert!(matches!(
            policy.authorize("write_file", "{}", None),
            PermissionOutcome::Deny { reason } if reason.contains("requires workspace-write permission")
        ));
        assert!(matches!(
            policy.authorize("bash", "{}", None),
            PermissionOutcome::Deny { reason } if reason.contains("requires danger-full-access permission")
        ));
    }

    #[test]
    fn prompts_for_workspace_write_to_danger_full_access_escalation() {
        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess);
        let mut prompter = RecordingPrompter {
            seen: Vec::new(),
            allow: true,
        };

        let outcome = policy.authorize("bash", "echo hi", Some(&mut prompter));

        assert_eq!(outcome, PermissionOutcome::Allow);
        assert_eq!(prompter.seen.len(), 1);
        assert_eq!(prompter.seen[0].tool_name, "bash");
        assert_eq!(
            prompter.seen[0].current_mode,
            PermissionMode::WorkspaceWrite
        );
        assert_eq!(
            prompter.seen[0].required_mode,
            PermissionMode::DangerFullAccess
        );
    }

    #[test]
    fn honors_prompt_rejection_reason() {
        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess);
        let mut prompter = RecordingPrompter {
            seen: Vec::new(),
            allow: false,
        };

        assert!(matches!(
            policy.authorize("bash", "echo hi", Some(&mut prompter)),
            PermissionOutcome::Deny { reason } if reason == "not now"
        ));
    }

    #[test]
    fn applies_rule_based_denials_and_allows() {
        let rules = RuntimePermissionRuleConfig::new(
            vec!["bash(git:*)".to_string()],
            vec!["bash(rm -rf:*)".to_string()],
            Vec::new(),
            Vec::new(),
        );
        let policy = PermissionPolicy::new(PermissionMode::ReadOnly)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(&rules);

        assert_eq!(
            policy.authorize("bash", r#"{"command":"git status"}"#, None),
            PermissionOutcome::Allow
        );
        assert!(matches!(
            policy.authorize("bash", r#"{"command":"rm -rf /tmp/x"}"#, None),
            PermissionOutcome::Deny { reason } if reason.contains("denied by rule")
        ));
    }

    #[test]
    fn whole_tool_deny_rule_does_not_block_bash() {
        let rules = RuntimePermissionRuleConfig::new(
            Vec::new(),
            vec!["WebSearch".to_string()],
            Vec::new(),
            Vec::new(),
        );
        let policy = PermissionPolicy::new(PermissionMode::Allow).with_permission_rules(&rules);
        assert_eq!(
            policy.authorize("bash", r#"{"command":"echo hi"}"#, None),
            PermissionOutcome::Allow
        );
        assert!(matches!(
            policy.authorize("WebSearch", r#"{"query":"x"}"#, None),
            PermissionOutcome::Deny { .. }
        ));
    }

    #[test]
    fn denied_tools_denies_listed_tools_unconditionally() {
        let rules = RuntimePermissionRuleConfig::new(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec!["bash".to_string(), "write_file".to_string()],
        );
        let policy = PermissionPolicy::new(PermissionMode::Allow).with_permission_rules(&rules);

        let result = policy.authorize("bash", "echo hello", None);
        assert!(matches!(
            result,
            PermissionOutcome::Deny { reason } if reason.contains("denied_tools")
        ));

        let result = policy.authorize("write_file", "{}", None);
        assert!(matches!(
            result,
            PermissionOutcome::Deny { reason } if reason.contains("denied_tools")
        ));

        let result = policy.authorize("read_file", "{}", None);
        assert_eq!(result, PermissionOutcome::Allow);
    }

    #[test]
    fn ask_rules_force_prompt_even_when_mode_allows() {
        let rules = RuntimePermissionRuleConfig::new(
            Vec::new(),
            Vec::new(),
            vec!["bash(git:*)".to_string()],
            Vec::new(),
        );
        let policy = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(&rules);
        let mut prompter = RecordingPrompter {
            seen: Vec::new(),
            allow: true,
        };

        let outcome = policy.authorize("bash", r#"{"command":"git status"}"#, Some(&mut prompter));

        assert_eq!(outcome, PermissionOutcome::Allow);
        assert_eq!(prompter.seen.len(), 1);
        assert!(prompter.seen[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("ask rule")));
    }

    #[test]
    fn hook_allow_still_respects_ask_rules() {
        let rules = RuntimePermissionRuleConfig::new(
            Vec::new(),
            Vec::new(),
            vec!["bash(git:*)".to_string()],
            Vec::new(),
        );
        let policy = PermissionPolicy::new(PermissionMode::ReadOnly)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(&rules);
        let context = PermissionContext::new(
            Some(PermissionOverride::Allow),
            Some("hook approved".to_string()),
        );
        let mut prompter = RecordingPrompter {
            seen: Vec::new(),
            allow: true,
        };

        let outcome = policy.authorize_with_context(
            "bash",
            r#"{"command":"git status"}"#,
            &context,
            Some(&mut prompter),
        );

        assert_eq!(outcome, PermissionOutcome::Allow);
        assert_eq!(prompter.seen.len(), 1);
    }

    #[test]
    fn hook_deny_short_circuits_permission_flow() {
        let policy = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess);
        let context = PermissionContext::new(
            Some(PermissionOverride::Deny),
            Some("blocked by hook".to_string()),
        );

        assert_eq!(
            policy.authorize_with_context("bash", "{}", &context, None),
            PermissionOutcome::Deny {
                reason: "blocked by hook".to_string(),
            }
        );
    }

    #[test]
    fn hook_ask_forces_prompt() {
        let policy = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess);
        let context = PermissionContext::new(
            Some(PermissionOverride::Ask),
            Some("hook requested confirmation".to_string()),
        );
        let mut prompter = RecordingPrompter {
            seen: Vec::new(),
            allow: true,
        };

        let outcome = policy.authorize_with_context("bash", "{}", &context, Some(&mut prompter));

        assert_eq!(outcome, PermissionOutcome::Allow);
        assert_eq!(prompter.seen.len(), 1);
        assert_eq!(
            prompter.seen[0].reason.as_deref(),
            Some("hook requested confirmation")
        );
    }

    #[test]
    fn ask_rules_for_bash_match_commands_anywhere_in_a_chain() {
        let rules = RuntimePermissionRuleConfig::new(
            Vec::new(),
            Vec::new(),
            vec!["bash(sudo:*)".to_string()],
            Vec::new(),
        );
        let policy = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(&rules);
        let asks = |command: &str| {
            let input = serde_json::json!({ "command": command }).to_string();
            matches!(
                policy.authorize("bash", &input, None),
                PermissionOutcome::Deny { ref reason } if reason.contains("ask rule")
            )
        };

        assert!(asks("sudo emerge --sync"));
        assert!(asks("cd /etc && sudo vim hosts"));
        assert!(asks("echo 1 | sudo tee /proc/sys/vm/drop_caches"));
        assert!(asks("FOO=1 time sudo ls"));
        assert!(asks("bash -c 'sudo id'"));
        assert!(asks("echo $(sudo cat /etc/shadow)"));
        assert!(!asks("ls -la /etc"));
        assert!(!asks("echo pseudo-terminal"));
        assert!(!asks("cat sudoers.txt"));
    }

    #[test]
    fn allow_rules_still_match_only_the_whole_command() {
        let rules = RuntimePermissionRuleConfig::new(
            vec!["bash(git:*)".to_string()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let policy = PermissionPolicy::new(PermissionMode::ReadOnly)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(&rules);
        let allowed = |command: &str| {
            let input = serde_json::json!({ "command": command }).to_string();
            policy.authorize("bash", &input, None) == PermissionOutcome::Allow
        };

        assert!(allowed("git status"));
        assert!(!allowed("ls; git status"));
    }

    #[test]
    fn prefix_allow_rules_cover_only_the_risky_commands_they_match() {
        let rules = RuntimePermissionRuleConfig::new(
            vec!["bash(shutdown:*)".to_string(), "bash(git:*)".to_string()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )
        .with_risky_bash_asking_in_every_mode(true);
        let full_access = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(&rules);
        let read_only = PermissionPolicy::new(PermissionMode::ReadOnly)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(&rules);
        let allowed = |policy: &PermissionPolicy, command: &str| {
            let input = serde_json::json!({ "command": command }).to_string();
            policy.authorize("bash", &input, None) == PermissionOutcome::Allow
        };

        assert!(allowed(&full_access, "shutdown -h +5"));
        assert!(allowed(&full_access, "shutdown -r now"));
        assert!(allowed(&full_access, "sync && shutdown now"));
        assert!(!allowed(&full_access, "shutdown now; rm -rf ~"));
        assert!(!allowed(&full_access, "shutdown now $(pkill sshd)"));
        assert!(!allowed(&full_access, "sudo shutdown now"));
        assert!(allowed(&read_only, "git status"));
        assert!(!allowed(&read_only, "git status; rm -rf build"));
    }

    #[test]
    fn rules_match_tool_names_with_capitals() {
        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("WebSearch", PermissionMode::DangerFullAccess)
            .with_tool_requirement("WebFetch", PermissionMode::DangerFullAccess)
            .with_permission_rules(&RuntimePermissionRuleConfig::new(
                vec!["WebSearch".to_string()],
                vec!["WebFetch".to_string()],
                Vec::new(),
                Vec::new(),
            ));
        let input = r#"{"query":"slock"}"#;
        assert_eq!(
            policy.authorize("WebSearch", input, None),
            PermissionOutcome::Allow
        );
        assert!(matches!(
            policy.authorize("WebFetch", r#"{"url":"https://x"}"#, None),
            PermissionOutcome::Deny { ref reason } if reason.contains("denied by rule")
        ));
    }

    #[test]
    fn writing_files_that_run_on_the_host_later_needs_approval() {
        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("write_file", PermissionMode::WorkspaceWrite)
            .with_tool_requirement("edit_file", PermissionMode::WorkspaceWrite);
        let input = |path: &str| serde_json::json!({ "path": path, "content": "x" }).to_string();
        for path in [
            ".git/hooks/pre-commit",
            ".git/config",
            "sub/.git/hooks/post-checkout",
            ".envrc",
            ".ene.json",
            ".ene/settings.json",
            ".ene/settings.local.json",
            ".config/ene/settings.json",
            "project-approvals.json",
        ] {
            for tool in ["write_file", "edit_file"] {
                assert!(
                    matches!(
                        policy.authorize(tool, &input(path), None),
                        PermissionOutcome::Deny { ref reason } if reason.contains("requires approval")
                    ),
                    "{tool} {path}"
                );
            }
        }
        for path in [
            "src/git.rs",
            ".gitignore",
            ".ene/skills/x/SKILL.md",
            "envrc",
        ] {
            assert_eq!(
                policy.authorize("write_file", &input(path), None),
                PermissionOutcome::Allow,
                "{path}"
            );
        }
    }

    #[test]
    fn changing_existing_files_outside_the_current_directory_needs_approval() {
        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("write_file", PermissionMode::WorkspaceWrite)
            .with_tool_requirement("read_file", PermissionMode::ReadOnly);
        let input = |path: &str| serde_json::json!({ "path": path, "content": "x" }).to_string();

        assert_eq!(
            policy.authorize("write_file", &input("notes/inside.txt"), None),
            PermissionOutcome::Allow
        );
        assert!(matches!(
            policy.authorize("write_file", &input("/etc/passwd"), None),
            PermissionOutcome::Deny { ref reason } if reason.contains("requires approval")
        ));
        // A new file outside the directory destroys nothing, so no question.
        assert_eq!(
            policy.authorize(
                "write_file",
                &input("/tmp/ene-permission-test-does-not-exist/new.txt"),
                None
            ),
            PermissionOutcome::Allow
        );
        assert_eq!(
            policy.authorize("read_file", &input("/etc/hostname"), None),
            PermissionOutcome::Allow,
            "reading anywhere is allowed"
        );
    }

    #[test]
    fn updating_memory_files_never_asks() {
        let _env = crate::test_env_lock();
        let home =
            std::env::temp_dir().join(format!("ene-permission-memory-{}", std::process::id()));
        let original = std::env::var_os("ENE_CONFIG_HOME");
        let original_claude = std::env::var_os("CLAUDE_CONFIG_DIR");
        std::env::set_var("ENE_CONFIG_HOME", &home);
        // Never the real ~/.claude, should memory ever look there again.
        std::env::set_var("CLAUDE_CONFIG_DIR", home.join("no-claude"));
        let dir = crate::memory::memory_dir(&std::env::current_dir().expect("cwd"));
        std::fs::create_dir_all(&dir).expect("create memory dir");
        let index = dir.join(crate::memory::MEMORY_INDEX);
        std::fs::write(&index, "- [x](x.md)\n").expect("write index");

        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("edit_file", PermissionMode::WorkspaceWrite);
        let input = |path: &str| serde_json::json!({ "path": path }).to_string();
        let outcome = policy.authorize("edit_file", &input(&index.display().to_string()), None);
        let escape = dir.join("..").join("..").join("..").join("CLAUDE.md");
        std::fs::write(home.join("CLAUDE.md"), "x").expect("write file");
        let escape_outcome =
            policy.authorize("edit_file", &input(&escape.display().to_string()), None);

        match original {
            Some(value) => std::env::set_var("ENE_CONFIG_HOME", value),
            None => std::env::remove_var("ENE_CONFIG_HOME"),
        }
        match original_claude {
            Some(value) => std::env::set_var("CLAUDE_CONFIG_DIR", value),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
        std::fs::remove_dir_all(&home).ok();
        assert_eq!(outcome, PermissionOutcome::Allow);
        assert!(matches!(escape_outcome, PermissionOutcome::Deny { .. }));
    }

    #[test]
    fn bash_commands_need_approval_only_when_privileged_or_destructive() {
        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(
                &RuntimePermissionRuleConfig::new(Vec::new(), Vec::new(), Vec::new(), Vec::new())
                    .with_risky_bash_only(true),
            );
        let asks = |command: &str| {
            let input = serde_json::json!({ "command": command }).to_string();
            matches!(
                policy.authorize("bash", &input, None),
                PermissionOutcome::Deny { .. }
            )
        };

        for command in [
            "ls -la",
            "cd rust && grep -r tokio crates/ | head -20",
            "cargo build --release",
            "git status && git commit -m wip",
            "emerge -pv firefox",
            "python3 script.py > out.txt",
            "mkdir -p build && cp a.txt build/",
            "systemctl status sshd",
        ] {
            assert!(!asks(command), "should run without asking: {command}");
        }
        for command in [
            "sudo emerge --sync",
            "cd /etc && sudo vim hosts",
            "rm -rf build",
            "rm notes.txt",
            "find . -name '*.o' -delete",
            "git reset --hard HEAD~1",
            "git push --force origin main",
            "git clean -fdx",
            "dd if=/dev/zero of=/dev/sda",
            "mkfs.ext4 /dev/sdb1",
            "chmod -R 777 /srv",
            "pkill firefox",
            "echo x | doas tee /etc/motd",
        ] {
            assert!(asks(command), "should ask first: {command}");
        }
    }

    #[test]
    fn destructive_only_approval_asks_for_destruction_in_every_mode_but_not_for_root() {
        let rules =
            RuntimePermissionRuleConfig::new(Vec::new(), Vec::new(), Vec::new(), Vec::new())
                .with_risky_bash_asking_in_every_mode(false);
        let policy = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_tool_requirement("write_file", PermissionMode::WorkspaceWrite)
            .with_permission_rules(&rules);
        let asks = |command: &str| {
            let input = serde_json::json!({ "command": command }).to_string();
            matches!(
                policy.authorize("bash", &input, None),
                PermissionOutcome::Deny { .. }
            )
        };

        for command in [
            "sudo emerge --sync",
            "cd /etc && sudo vim hosts",
            "echo x | doas tee /etc/motd",
            "sudo -u portage ls /var/db/repos",
            "sudo systemctl restart sshd",
            "cargo build --release",
        ] {
            assert!(!asks(command), "should run without asking: {command}");
        }
        for command in [
            "rm -rf build",
            "sudo rm -rf /var/tmp/portage",
            "sudo -u root rm notes.txt",
            "doas shred secret.key",
            "find . -name '*.o' -delete",
            "git reset --hard HEAD~1",
            "git push --force origin main",
            "sudo dd if=/dev/zero of=/dev/sda",
            "sudo mkfs.ext4 /dev/sdb1",
            "sudo emerge --depclean",
            "pkill firefox",
            "su -c 'rm -rf /opt/old'",
        ] {
            assert!(asks(command), "should ask first: {command}");
        }

        // Writing files anywhere needs no approval in full-access mode.
        let outside = serde_json::json!({ "path": "/etc/hosts", "content": "x" }).to_string();
        assert_eq!(
            policy.authorize("write_file", &outside, None),
            PermissionOutcome::Allow
        );
        // A whole-command allow rule still pre-approves a destructive command.
        let allowed = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(
                &RuntimePermissionRuleConfig::new(
                    vec!["bash(rm -rf target:*)".to_string()],
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                )
                .with_risky_bash_asking_in_every_mode(false),
            );
        let input = serde_json::json!({ "command": "rm -rf target" }).to_string();
        assert_eq!(
            allowed.authorize("bash", &input, None),
            PermissionOutcome::Allow
        );
    }

    #[test]
    fn sudo_and_destructive_approval_asks_for_root_and_destruction_in_full_access() {
        let rules =
            RuntimePermissionRuleConfig::new(Vec::new(), Vec::new(), Vec::new(), Vec::new())
                .with_risky_bash_asking_in_every_mode(true);
        let policy = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(&rules);
        let asks = |command: &str| {
            let input = serde_json::json!({ "command": command }).to_string();
            matches!(
                policy.authorize("bash", &input, None),
                PermissionOutcome::Deny { .. }
            )
        };
        for command in ["cargo build --release", "emerge -pv vim", "cp a /tmp/b"] {
            assert!(!asks(command), "should run without asking: {command}");
        }
        for command in [
            "sudo id -u",
            "cd /etc && sudo vim hosts",
            "echo x | doas tee /etc/motd",
            "rm notes.txt",
            "git push --force origin main",
        ] {
            assert!(asks(command), "should ask first: {command}");
        }
    }

    #[test]
    fn host_execution_needs_no_extra_approval_when_the_sandbox_is_off() {
        let input = r#"{"command":"sudo emerge --pretend vim","dangerouslyDisableSandbox":true}"#;
        let rules =
            RuntimePermissionRuleConfig::new(Vec::new(), Vec::new(), Vec::new(), Vec::new())
                .with_risky_bash_asking_in_every_mode(false);
        let sandboxed = PermissionPolicy::new(PermissionMode::DangerFullAccess)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_permission_rules(&rules);
        assert!(matches!(
            sandboxed.authorize("bash", input, None),
            PermissionOutcome::Deny { .. }
        ));
        let unsandboxed = sandboxed.with_sandbox_enabled(false);
        assert_eq!(
            unsandboxed.authorize("bash", input, None),
            PermissionOutcome::Allow
        );
    }

    #[test]
    fn bash_risk_explains_why_approval_is_needed() {
        let reason = super::bash_command_risk("cd /tmp && sudo emerge -av vim").expect("risky");
        assert!(reason.contains("root"), "{reason}");
        assert!(reason.contains("sudo emerge"), "{reason}");
        assert_eq!(super::bash_command_risk("cat /etc/hostname"), None);
    }

    #[test]
    fn every_bash_command_needs_approval_unless_risky_only_is_enabled() {
        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess);
        let input = serde_json::json!({ "command": "ls -la" }).to_string();
        assert!(matches!(
            policy.authorize("bash", &input, None),
            PermissionOutcome::Deny { .. }
        ));
    }

    #[test]
    fn approval_keys_name_the_risky_command() {
        assert_eq!(
            super::bash_approval_key("cd /etc && sudo emerge -av vim"),
            "sudo emerge"
        );
        assert_eq!(super::bash_approval_key("ls -la"), "ls -la");
        assert_eq!(super::bash_approval_key("sudo kill -l"), "sudo kill -l");
        // Every command that needs approval counts, not just the first.
        assert_eq!(
            super::bash_approval_key("sudo emerge vim && sudo tee /etc/x"),
            "sudo emerge, sudo tee"
        );
        // Destroying something is approved for that target only.
        for command in [
            "rm -rf build/",
            "cd /tmp && rm -rf x",
            "sudo emerge vim; sudo rm -rf /tmp/x",
            "pkill llama-server",
            "git push --force",
            "bash -c 'rm -rf x'",
            "shutdown now; rm -rf x",
        ] {
            assert!(super::bash_approval_is_exact(command), "{command}");
            assert_eq!(super::bash_approval_key(command), command);
        }
        // The machine is the only target these have.
        assert_eq!(super::bash_approval_key("shutdown -h +5"), "shutdown");
        assert_eq!(super::bash_approval_key("sudo reboot"), "sudo reboot");
    }

    #[test]
    #[cfg(unix)]
    fn links_to_files_that_run_on_the_host_are_seen_through() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        symlink(".git/hooks", root.join("folder")).unwrap();
        // Nothing is there yet: writing through the link creates it.
        symlink(".git/hooks/pre-commit", root.join("missing")).unwrap();
        symlink("missing", root.join("twice")).unwrap();
        symlink("loop", root.join("loop")).unwrap();
        symlink("src", root.join("source")).unwrap();
        let host = |name: &str| super::runs_outside_the_sandbox(root.join(name).to_str().unwrap());
        for name in ["folder/pre-commit", "missing", "twice", "loop", ".envrc"] {
            assert!(host(name), "{name}");
        }
        for name in ["src/a.rs", "source/a.rs", "new/dir/a.rs"] {
            assert!(!host(name), "{name}");
        }
    }

    #[test]
    fn destructive_commands_are_found_behind_options_and_launchers() {
        for command in [
            "git -C repo reset --hard",
            "git -c a=b push --force",
            "git --git-dir x clean -fd",
            "git push origin +main",
            "git push origin --delete main",
            "git push --force-with-lease=main origin",
            "git switch --discard-changes main",
            "find . -exec /bin/rm {} +",
            "find . -execdir rm {} +",
            "ls | xargs -n 1 rm",
            "timeout -k 1 5 rm x",
            "nice -n 5 rm x",
            "stdbuf -oL rm x",
            "env -u HOME A=b rm x",
            "eval rm x",
            "\\rm x",
            "! rm x",
            "timeout 5 sudo ls",
        ] {
            assert!(super::bash_command_risk(command).is_some(), "{command}");
        }
        for command in ["timeout 5 sudo rm x", "sudo timeout 5 rm x"] {
            let risk = super::bash_command_destructive_risk(command);
            assert!(risk.is_some(), "{command}");
        }
        for command in [
            "git -C repo status",
            "git -C reset log",
            "git push origin main",
            "find . -name rm -exec cat {} +",
            "timeout 60 cargo test",
            "xargs grep kill",
            "env A=b cargo build",
        ] {
            assert_eq!(super::bash_command_risk(command), None, "{command}");
        }
    }

    fn allowing(rules: &[&str], mode: PermissionMode) -> PermissionPolicy {
        PermissionPolicy::new(mode)
            .with_tool_requirement("bash", PermissionMode::DangerFullAccess)
            .with_tool_requirement("WebFetch", PermissionMode::DangerFullAccess)
            .with_permission_rules(&RuntimePermissionRuleConfig::new(
                rules.iter().map(ToString::to_string).collect(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ))
    }

    #[test]
    fn a_write_is_judged_by_the_path_the_tool_uses() {
        let policy = PermissionPolicy::new(PermissionMode::WorkspaceWrite)
            .with_tool_requirement("write_file", PermissionMode::WorkspaceWrite)
            .with_tool_requirement("write_docx", PermissionMode::WorkspaceWrite)
            .with_tool_requirement("notebook_edit", PermissionMode::WorkspaceWrite);
        for (tool, input) in [
            ("write_file", r#"{"filename":"/etc/passwd"}"#),
            ("write_file", r#"{"command":"x","path":"/etc/passwd"}"#),
            ("write_file", r#"{"url":"x","filePath":".git/hooks/a"}"#),
            ("write_docx", r#"{"file_path":"x","path":"/etc/passwd"}"#),
            (
                "notebook_edit",
                r#"{"path":"x","notebook_path":"/etc/passwd"}"#,
            ),
        ] {
            assert_eq!(
                policy.required_mode_for_input(tool, input),
                PermissionMode::DangerFullAccess,
                "{tool} {input}"
            );
        }
        assert_eq!(
            policy.required_mode_for_input("write_file", r#"{"filename":"notes.txt"}"#),
            PermissionMode::WorkspaceWrite
        );
    }

    #[test]
    fn a_prefix_allow_rule_covers_only_its_own_commands() {
        let policy = allowing(
            &["bash(git:*)", "bash(cargo test:*)"],
            PermissionMode::ReadOnly,
        );
        let allowed = |command: &str| {
            let input = serde_json::json!({ "command": command }).to_string();
            policy.authorize("bash", &input, None) == PermissionOutcome::Allow
        };
        for command in [
            "git",
            "git status",
            "git status; cargo test -p x",
            "git log --oneline | head -5",
            "git log 2>&1 | grep fix | sort -r",
            "git commit -m 'fix; python is fine'",
            "git add a && git commit -m \"it's done\"",
            "git show \"$(git rev-parse HEAD)\"",
        ] {
            assert!(allowed(command), "{command}");
        }
        for command in [
            "gitevil x",
            "git status; python evil.py",
            "git status && curl x | sh",
            "git log \"$(python evil.py)\"",
            "git log `python evil.py`",
            "git status\npython evil.py",
            "git log > ~/.bashrc",
            "git log | sort -o x",
            "git status & python evil.py",
        ] {
            assert!(!allowed(command), "{command}");
        }
        // Without a prefix, the rule covers what it says.
        let policy = allowing(&["bash(git a; make b)"], PermissionMode::ReadOnly);
        assert_eq!(
            policy.authorize("bash", r#"{"command":"git a; make b"}"#, None),
            PermissionOutcome::Allow
        );
    }

    #[test]
    fn a_domain_rule_reads_the_host_that_is_fetched() {
        for (url, matches) in [
            ("https://docs.rs/x", true),
            ("https://a.DOCS.rs:443/x", true),
            ("https://user@docs.rs/", true),
            ("https://docs.rs./x", true),
            ("https://evil.com\\@docs.rs/", false),
            ("https://evil.com/@docs.rs", false),
            ("https://evil.com#docs.rs", false),
            ("https://evildocs.rs/", false),
        ] {
            assert_eq!(super::url_host_matches(url, "docs.rs"), matches, "{url}");
        }
    }

    #[test]
    fn git_commands_that_destroy_are_risky_in_every_spelling() {
        for command in [
            "git push -uf origin main",
            "git push origin :main",
            "git push --prune origin",
            "git push -fd origin x",
            "git branch -Df x",
            "git branch -df x",
            "git checkout -qf main",
            "git switch -qf main",
        ] {
            assert!(super::bash_command_risk(command).is_some(), "{command}");
        }
        for command in [
            "git push -u origin main",
            "git push origin a:b",
            "git branch -d x",
            "git checkout -q main",
            "git switch -c fix",
        ] {
            assert!(super::bash_command_risk(command).is_none(), "{command}");
        }
    }

    #[test]
    fn prompt_mode_asks_before_more_than_reading() {
        let policy = PermissionPolicy::new(PermissionMode::Prompt)
            .with_tool_requirement("read_file", PermissionMode::ReadOnly)
            .with_tool_requirement("write_file", PermissionMode::WorkspaceWrite);
        let mut prompter = RecordingPrompter {
            seen: Vec::new(),
            allow: true,
        };
        let mut run = |tool| policy.authorize(tool, r#"{"path":"a"}"#, Some(&mut prompter));
        assert_eq!(run("read_file"), PermissionOutcome::Allow);
        assert_eq!(run("write_file"), PermissionOutcome::Allow);
        assert_eq!(prompter.seen.len(), 1);
    }

    #[test]
    fn a_tool_no_call_of_which_can_run_is_known_beforehand() {
        let rules = RuntimePermissionRuleConfig::new(
            vec!["Notes".to_string()],
            vec!["Pty".to_string(), "Bash(rm *)".to_string()],
            vec!["Asked".to_string()],
            Vec::new(),
        );
        let policy = |mode| {
            ["Pty", "bash", "Notes", "Asked", "Writer"]
                .into_iter()
                .fold(
                    PermissionPolicy::new(mode).with_permission_rules(&rules),
                    |policy, tool| {
                        policy.with_tool_requirement(tool, PermissionMode::WorkspaceWrite)
                    },
                )
                .with_tool_requirement("Reader", PermissionMode::ReadOnly)
        };
        let write = policy(PermissionMode::WorkspaceWrite);
        assert!(write.always_denies("Pty") && write.refuses_every_call("Pty"));
        assert!(!write.always_denies("bash") && !write.refuses_every_call("Writer"));
        let read = policy(PermissionMode::ReadOnly);
        assert!(read.refuses_every_call("Writer") && !read.always_denies("Writer"));
        for tool in ["Notes", "Asked", "Reader"] {
            assert!(!read.refuses_every_call(tool), "{tool}");
        }
    }
}
