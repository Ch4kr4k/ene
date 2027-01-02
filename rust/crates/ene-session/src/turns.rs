//! A chat's turns on the engine (`ene-engine`): what a turn is given, how it
//! goes on when the context fills up, and turns nothing is drawn of.

use std::sync::atomic::{AtomicBool, Ordering};

#[allow(clippy::wildcard_imports)]
use crate::*;
use ene_engine::{Engine, EngineConfig, TurnControl};
use runtime::turn_guards::COMPACTED_CONTINUE_PROMPT;

/// Raw outputs of the calls a turn ran, by (tool, input JSON), so the turn
/// view can show a call the way the tool reported it: what the model gets
/// is condensed (bash's stdout as text, an edit as a one-line summary), and
/// the display formatter reads the tool's JSON.
pub static RAW_RESULTS: Mutex<BTreeMap<(String, String), String>> = Mutex::new(BTreeMap::new());

/// More are dropped (turns that draw nothing, such as `-p` JSON, keep none
/// for long).
const MAX_RAW_RESULTS: usize = 64;

/// Notes the raw output of `tool` called with `input` (see [`RAW_RESULTS`]).
pub fn keep_raw_result(tool: &str, input: &str, output: &str) {
    let mut results = RAW_RESULTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if results.len() < MAX_RAW_RESULTS {
        results.insert(
            (tool.to_string(), normalized_input(input)),
            output.to_string(),
        );
    }
}

pub fn take_raw_result(tool: &str, input: &str) -> Option<String> {
    RAW_RESULTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&(tool.to_string(), normalized_input(input)))
}

fn normalized_input(input: &str) -> String {
    serde_json::from_str::<serde_json::Value>(input)
        .map_or_else(|_| input.to_string(), |value| value.to_string())
}

/// Given all the messages a run has added so far, each time there are more.
pub type RunWatcher = Box<dyn FnMut(&[ConversationMessage])>;

/// How a turn is being run on after its context filled up midway.
#[derive(Default)]
pub struct TurnRecovery {
    /// The turn overflowed the window once already: compacting harder is
    /// tried once.
    overflowed: bool,
    /// Runs in a row that were full again within [`SHORT_RUN`] replies.
    short_runs: usize,
    /// Compacting no longer frees enough room: the turn goes on without
    /// pausing for it (until it ends or overflows).
    no_pause: bool,
}

/// A run that filled the context with this many model replies or fewer.
const SHORT_RUN: usize = 2;

/// How many short runs in a row turn pausing off.
const MAX_SHORT_RUNS: usize = 2;

/// What [`LiveCli::run_on`] sends next, and what it did to make room.
pub struct RunOn {
    pub input: String,
    /// What was cleared, if the session could be compacted.
    pub compaction: Option<runtime::AutoCompactionEvent>,
}

/// The engine's thread tools: they have no ene tool activity, so their
/// calls are shown when the model makes them.
pub const ENGINE_TOOLS: &[&str] = &[
    "spawn_thread",
    "report_to_parent",
    "close_thread",
    "sleep",
    "sleep_until",
    "cancel_subscription",
];

impl Chat {
    pub fn engine_config(&self) -> Result<EngineConfig, Box<dyn std::error::Error>> {
        crate::spending::ask_if_needed(&api::resolve_model_alias(&self.model));
        let cwd = env::current_dir()?;
        let runtime_config = ConfigLoader::default_for(&cwd).load()?;
        let plugin_registry = &self.runtime.plugin_registry;
        let plugin_hooks =
            runtime_hook_config_from_plugin_hooks(plugin_registry.aggregated_hooks()?);
        let feature_config = runtime_config
            .feature_config()
            .clone()
            .with_hooks(runtime_config.hooks().merged(&plugin_hooks));
        // The session's registry: built-ins, plugin tools and the MCP
        // servers' tools, as the classic loop has them.
        let registry = match self.runtime.runtime.as_ref() {
            Some(rt) => rt.tool_executor().tool_registry.clone(),
            None => GlobalToolRegistry::with_plugin_tools(plugin_registry.aggregated_tools()?)?,
        };
        let policy = permission_policy(self.permission_mode, &feature_config, &registry)?;
        runtime::event_log::begin(&self.session.id);
        runtime::event_log::record(
            "run",
            serde_json::json!({ "model": self.model, "route": route_reason(&self.model) }),
        );
        let provider = engine_provider(&self.model, &self.session.id)?
            .with_reasoning_effort(locked_effort_level().or_else(|| self.reasoning_effort.clone()))
            // `/btw` side questions are answered from the last request.
            .with_request_observer(Arc::new(
                |client: &api::ProviderClient, request: &api::MessageRequest| {
                    remember_for_side_questions(client, request);
                },
            ));
        // One CLI executor for the turn, output off (the turn view draws):
        // it repairs tool names, enforces --allowedTools, pages and outlines
        // reads to the model's window, flags repeated calls, runs ToolSearch
        // (loading what it finds) and MCP tools, as in the classic loop.
        let cli_executor = Arc::new(
            CliToolExecutor::new(
                self.allowed_tools.clone(),
                false,
                registry.clone(),
                self.runtime.mcp_state.clone(),
            )
            .with_model(&self.model)
            .with_policy(policy.clone()),
        );
        let tool_list = engine_tool_list(&registry, &self.model, self.allowed_tools.clone());
        let mcp_configured = self.runtime.mcp_state.is_some();
        let mut config = EngineConfig::for_provider(
            provider,
            self.effective_system_prompt().join("\n\n"),
            registry,
            policy,
        );
        config.allowed_tools.clone_from(&self.allowed_tools);
        // As the classic loop had them: a turn that edited code is reminded
        // to check it, a directory's AGENTS.md comes as the model first works
        // there, and finished background jobs reach the model between steps.
        config.guards = ene_engine::GuardConfig {
            verify_on_stop: verify_on_stop_enabled(),
            context_hints: Some(session_context_hints()),
            job_notices: true,
            checks: Some(session_checks()),
            loop_limits: runtime::turn_guards::LoopLimits::from_setting(
                runtime::read_user_setting_value("loopLimits").as_ref(),
            ),
        };
        runtime::execution::set_window(u64::from(effective_auto_compaction_threshold(&self.model)));
        // Sub-agents without an explicit model use this session's model.
        tools::set_default_agent_model(&self.model);
        let hooks = self.hook_runner(&feature_config);
        config.hooks = Some(hooks.clone());
        config.runtime_tools = mcp_configured;
        config.tool_list = Some(tool_list);
        config.gate = crate::limits::turn_gate();
        let resolver = Arc::clone(&cli_executor);
        config.resolve_tool_name =
            Some(Arc::new(move |name: &str| resolver.resolve_tool_name(name)));
        let prompter = session_hooks::HookedPrompter::new(
            front().prompter(self.permission_mode),
            hooks.clone(),
        );
        config.prompter = Some(Arc::new(Mutex::new(Box::new(prompter))));
        config.executor = Some(Arc::new(move |name: &str, input: &serde_json::Value| {
            if name == "AskUserQuestion" && runtime::is_autonomous() {
                return Ok(runtime::NOBODY_ANSWERS.to_string());
            }
            if name == "AskUserQuestion" && session_hooks::someone_is_here() {
                let question = input.get("question").and_then(serde_json::Value::as_str);
                session_hooks::notify(&hooks, "question", question.unwrap_or("ene has a question"));
            }
            // For an app the CLI executor asks, as for any other call.
            if name == "AskUserQuestion" && !front().is_app() {
                return front().ask_user(input);
            }
            let input = input.to_string();
            front().activity(front_end::Activity::Tool {
                name,
                input: &input,
            });
            let result = cli_executor
                .run_call(name, &input)
                .map_err(|error| error.to_string());
            front().activity_done();
            result
        }));
        Ok(config)
    }

    /// When a run of a turn pauses for compaction: at the threshold turns
    /// are compacted at, unless that stopped helping.
    pub fn compact_at(&self, recovery: &TurnRecovery) -> Option<u64> {
        (!recovery.no_pause).then(|| u64::from(effective_auto_compaction_threshold(&self.model)))
    }

    /// Leaves out the attachments the session already holds, before a turn
    /// goes on after compaction.
    pub fn drop_kept_attachments(&mut self) {
        let messages = &self.runtime.session().messages;
        self.pending_attachments.retain(|block| {
            !messages
                .iter()
                .any(|message| message.blocks.contains(block))
        });
    }

    /// After a run whose messages are in the session: when it stopped for a
    /// full context, not because it was done, the session is compacted and
    /// what to send to go on comes back. `sent` is what the run was sent,
    /// `request` the user's prompt.
    pub fn run_on(
        &mut self,
        sent: &str,
        request: &str,
        outcome: &ene_engine::TurnOutcome,
        recovery: &mut TurnRecovery,
    ) -> Option<RunOn> {
        let next = self.next_run(sent, request, outcome, recovery);
        runtime::event_log::record(
            "run_end",
            serde_json::json!({
                "continues": next.is_some(),
                "interrupted": outcome.interrupted,
                "failed": outcome.failed.as_deref().and_then(|error| error.lines().next()),
                "stopped_looping": outcome.stopped_looping,
            }),
        );
        next
    }

    fn next_run(
        &mut self,
        sent: &str,
        request: &str,
        outcome: &ene_engine::TurnOutcome,
        recovery: &mut TurnRecovery,
    ) -> Option<RunOn> {
        if outcome.context_overflow && !recovery.overflowed {
            let (event, input) = self.recover_from_overflow(sent, request, outcome)?;
            recovery.overflowed = true;
            return Some(RunOn {
                input,
                compaction: Some(event),
            });
        }
        outcome.context_full?;
        let event = self.after_engine_turn(request, outcome);
        if outcome.summary.completions <= SHORT_RUN {
            recovery.short_runs += 1;
        } else {
            recovery.short_runs = 0;
        }
        recovery.no_pause = event.is_none() || recovery.short_runs >= MAX_SHORT_RUNS;
        Some(RunOn {
            input: COMPACTED_CONTINUE_PROMPT.to_string(),
            compaction: event,
        })
    }

    /// After a turn that failed because the conversation no longer fit the
    /// model's window: the session is compacted harder than after a full
    /// turn, and the text to send next comes back: the prompt again when
    /// the engine dropped it, else a note to carry on. `None` when nothing
    /// could be compacted (trying again would fail the same way).
    fn recover_from_overflow(
        &mut self,
        input: &str,
        request: &str,
        outcome: &ene_engine::TurnOutcome,
    ) -> Option<(runtime::AutoCompactionEvent, String)> {
        // Told of it, but not asked: without it the turn cannot go on.
        self.announce_forced_compaction();
        let event = self
            .runtime
            .runtime
            .as_mut()?
            .compact_after_overflow(request)?;
        note_compaction(&event);
        let sent = outcome.messages.iter().any(|message| {
            message.role == MessageRole::User
                && message
                    .blocks
                    .iter()
                    .any(|block| matches!(block, ContentBlock::Text { text } if text == input))
        });
        let next = if sent {
            COMPACTED_CONTINUE_PROMPT.to_string()
        } else {
            input.to_string()
        };
        Some((event, next))
    }

    /// After an engine turn: its usage is recorded (`/cost`), and when its
    /// last request filled the context past the threshold the session is
    /// compacted, as the classic loop did between steps.
    pub fn after_engine_turn(
        &mut self,
        input: &str,
        outcome: &ene_engine::TurnOutcome,
    ) -> Option<runtime::AutoCompactionEvent> {
        let context = u32::try_from(outcome.summary.last_context_tokens).unwrap_or(u32::MAX);
        let compacts =
            context < effective_auto_compaction_threshold(&self.model) || self.may_compact("auto");
        let rt = self.runtime.runtime.as_mut()?;
        if let Some(usage) = outcome
            .messages
            .iter()
            .rev()
            .find_map(|message| message.usage)
        {
            rt.record_usage(usage);
        }
        rt.set_context_tokens((context > 0).then_some(context));
        if !compacts {
            return None;
        }
        let event = rt.auto_compact(input, context);
        if let Some(event) = &event {
            rt.set_context_tokens(None);
            note_compaction(event);
        }
        event
    }

    /// One turn on the engine with nothing drawn (`-p --output-format
    /// json`): the session is updated and saved as for a REPL turn, and the
    /// turn comes back as the classic loop's summary, so the JSON output is
    /// built the same way whichever loop ran it.
    pub fn run_engine_turn_quiet(
        &mut self,
        input: &str,
        watch: Option<&dyn Fn() -> RunWatcher>,
    ) -> Result<runtime::TurnSummary, Box<dyn std::error::Error>> {
        let goes_on = std::mem::take(&mut self.goes_on);
        self.recover_inflight()?;
        crate::spending::begin_message(goes_on);
        runtime::memory_provenance::begin_turn(self.runtime.session_mut());
        let mut sent = input.to_string();
        let mut recovery = TurnRecovery::default();
        // What the runs before a compaction did, for the turn's totals.
        let mut earlier: Vec<ene_engine::TurnOutcome> = Vec::new();
        let mut compactions: Vec<runtime::AutoCompactionEvent> = Vec::new();
        let outcome = loop {
            let mut config = self.engine_config()?;
            config.compact_at = self.compact_at(&recovery);
            let history = self.runtime.session().messages.clone();
            let live = watch.map(|watch| Rc::new(RefCell::new(watch())));
            let mut checkpoint = self.inflight_checkpoint();
            let shown = live.clone();
            let control = TurnControl {
                attachments: self.pending_attachments.clone(),
                thread_id: Some(self.session.id.clone()),
                checkpoint: Some(Box::new(move |messages| {
                    if let Some(shown) = &shown {
                        (shown.borrow_mut())(&messages);
                    }
                    checkpoint(messages);
                })),
                goes_on,
                ..TurnControl::default()
            };
            let progress = crate::quiet_progress::QuietProgress::start();
            let outcome =
                Engine::new(config).run_turn_blocking(&history, &sent, control, |event| {
                    progress.note(event);
                })?;
            drop(progress);
            if let Some(live) = &live {
                (live.borrow_mut())(&outcome.messages);
            }
            for message in outcome.messages.iter().cloned() {
                self.runtime.session_mut().push_message(message)?;
            }
            runtime::memory_provenance::record_in(self.runtime.session_mut());
            self.clear_inflight();
            if let Some(reason) = outcome.blocked {
                self.pending_attachments.clear();
                return Err(format!("prompt blocked by a UserPromptSubmit hook: {reason}").into());
            }
            let Some(next) = self.run_on(&sent, input, &outcome, &mut recovery) else {
                break outcome;
            };
            self.drop_kept_attachments();
            // Not on stdout: that is the JSON the caller reads.
            if let Some(event) = next.compaction {
                front().log(&auto_compaction_notice(&event));
                compactions.push(event);
            }
            sent = next.input;
            earlier.push(outcome);
        };
        self.pending_attachments.clear();
        compactions.extend(self.after_engine_turn(input, &outcome));
        self.persist_session()?;
        // Nothing drawn means nothing said: the caller has to hear of it.
        if let Some(error) = outcome.failed {
            return Err(error.into());
        }
        let mut summary = turn_summary(&outcome);
        for run in earlier.iter().rev() {
            prepend_run(&mut summary, turn_summary(run));
        }
        summary.auto_compaction = compactions
            .into_iter()
            .reduce(runtime::AutoCompactionEvent::and);
        Ok(summary)
    }
}

fn note_compaction(event: &runtime::AutoCompactionEvent) {
    runtime::execution::compacted();
    runtime::event_log::record(
        "compaction",
        serde_json::json!({ "removed": event.removed_message_count }),
    );
}

/// Why a turn goes to `model`, for `/inspect`.
fn route_reason(model: &str) -> String {
    let switch = FALLBACK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match switch.as_ref() {
        Some(switch) if switch.primary == model && switch.until > std::time::Instant::now() => {
            format!("{} answers for it after a failure", switch.fallback)
        }
        _ => "the session's model".to_string(),
    }
}

/// The engine's provider for `model`, set up as ene's turns use it: the
/// session's client (prompt cache, retry policy), the reply budget, image
/// support, a local server's thinking budget, and the fallback models.
pub fn engine_provider(
    model: &str,
    session_id: &str,
) -> Result<ene_engine::EneModelProvider, Box<dyn std::error::Error>> {
    let client = provider_client::turn_client(model, session_id)?;
    let words_for = session_id.to_string();
    let mut provider = ene_engine::EneModelProvider::new(client, model)
        .with_error_text(Arc::new(move |error: &api::ApiError| {
            format_user_visible_api_error(&words_for, error)
        }))
        .with_max_output_tokens(reply_budget(model))
        .with_image_input(sends_images(model))
        // A text-only model gets each image described by `visionModel`
        // (or a note), and a 402 naming an affordable reply size is sent
        // again with it.
        .with_image_text(provider_recovery::image_text())
        .with_affordable_budget(provider_recovery::affordable_budget())
        // Sub-agents spend from the same budget.
        .with_request_gate(crate::limits::budget_gate())
        .with_extra_body(Arc::new(|model: &str, follows_cut_off: bool| {
            local_thinking_extra_body(model, follows_cut_off)
        }));
    if !fallback_models_for(&api::resolve_model_alias(model)).is_empty() {
        let primary = model.to_string();
        let active_primary = primary.clone();
        // This provider serves one turn.
        let used = Arc::new(AtomicBool::new(false));
        let switched = Arc::clone(&used);
        provider = provider.with_fallbacks(ene_engine::Fallbacks {
            active: Arc::new(move || {
                let fallback = active_fallback(&active_primary, true, used.load(Ordering::Relaxed));
                used.store(fallback.is_some(), Ordering::Relaxed);
                fallback
            }),
            next: Arc::new(move |error: &str, failed: &[String]| {
                let fallback = switch_to_fallback(&primary, error, failed, true);
                switched.store(fallback.is_some(), Ordering::Relaxed);
                fallback
            }),
            worthy: Arc::new(is_fallback_worthy),
        });
    }
    Ok(provider)
}

/// An engine turn as the classic loop reports one: the replies, the tool
/// results, completions as iterations, and the usage of the turn.
pub fn turn_summary(outcome: &ene_engine::TurnOutcome) -> runtime::TurnSummary {
    let of_role = |role: MessageRole| {
        outcome
            .messages
            .iter()
            .filter(|message| message.role == role)
            .cloned()
            .collect::<Vec<_>>()
    };
    let usage = outcome
        .messages
        .iter()
        .rev()
        .find_map(|message| message.usage)
        .unwrap_or_default();
    runtime::TurnSummary {
        assistant_messages: of_role(MessageRole::Assistant),
        tool_results: of_role(MessageRole::Tool),
        prompt_cache_events: Vec::new(),
        iterations: outcome.summary.completions,
        usage,
        auto_compaction: None,
    }
}

/// Puts an earlier run of the same turn in front of `summary`.
pub fn prepend_run(summary: &mut runtime::TurnSummary, mut run: runtime::TurnSummary) {
    run.assistant_messages
        .append(&mut summary.assistant_messages);
    summary.assistant_messages = run.assistant_messages;
    run.tool_results.append(&mut summary.tool_results);
    summary.tool_results = run.tool_results;
    summary.auto_compaction = run
        .auto_compaction
        .into_iter()
        .chain(summary.auto_compaction)
        .reduce(runtime::AutoCompactionEvent::and);
    summary.iterations += run.iterations;
    summary.usage.input_tokens += run.usage.input_tokens;
    summary.usage.output_tokens += run.usage.output_tokens;
    summary.usage.cache_creation_input_tokens += run.usage.cache_creation_input_tokens;
    summary.usage.cache_read_input_tokens += run.usage.cache_read_input_tokens;
}

/// The tools a request offers, as the classic loop sends them
/// ([`sent_tool_definitions`]: a local model's core set, rarely used tools
/// behind `ToolSearch` until it loads them), worked out per request.
pub fn engine_tool_list(
    registry: &GlobalToolRegistry,
    model: &str,
    allowed_tools: Option<AllowedToolSet>,
) -> ene_engine::ToolList {
    let registry = registry.clone();
    let model = model.to_string();
    Arc::new(move || {
        sent_tool_definitions(&registry, &model, allowed_tools.as_ref())
            .into_iter()
            .map(|tool| ene_engine::ToolDefinition {
                name: tool.name,
                description: tool.description.unwrap_or_default(),
                parameters: tool.input_schema,
            })
            .collect()
    })
}
