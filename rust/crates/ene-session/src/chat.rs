//! One chat: its session, runtime and settings.

#[allow(clippy::wildcard_imports)]
use crate::*;
use runtime::{global_background_jobs, CheckpointStack, GitSnapshots};

/// A chat: the saved session, the runtime that holds its conversation and
/// tools, and the settings its turns run with.
pub struct Chat {
    pub model: String,
    pub allowed_tools: Option<AllowedToolSet>,
    pub permission_mode: PermissionMode,
    pub system_prompt: Vec<String>,
    pub runtime: BuiltRuntime,
    pub session: SessionHandle,
    /// Reasoning effort applied to every turn's runtime (`/effort`).
    pub reasoning_effort: Option<String>,
    /// Permission mode to restore when leaving plan mode; `Some` while in it.
    pub plan_mode_previous: Option<PermissionMode>,
    /// Shadow-git snapshots for `/undo` and `/rewind` (opened lazily).
    pub snapshots: Option<GitSnapshots>,
    /// Whether requests are checkpointed (the REPL and the app, not `-p`).
    pub checkpoints_enabled: bool,
    /// Images sent with the next successful request.
    pub pending_attachments: Vec<ContentBlock>,
    /// The `/output-style` in use (none for the default).
    pub output_style: Option<OutputStyle>,
    /// The model `/advisor` set for the model to consult.
    pub advisor: Option<String>,
    /// How often the harness's `pre_stop` held the current turn.
    pub harness_holds: usize,
    /// The next run goes on with the turn that a hook did not let end.
    pub goes_on: bool,
}

impl Chat {
    /// A new chat in the current directory, saved as an empty session.
    pub fn new(
        model: String,
        allowed_tools: Option<AllowedToolSet>,
        permission_mode: PermissionMode,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        // Start the model's local server first: the prompt asks it for its
        // context size.
        runtime::model_server::ensure_for_model(&model);
        // A session in this project, for memory activity ranking.
        runtime::record_session(&env::current_dir().unwrap_or_default());
        let system_prompt = build_system_prompt(&model)?;
        let session_state = new_cli_session()?;
        let session = create_managed_session_handle(&session_state.session_id)?;
        let runtime = build_runtime(
            session_state.with_persistence_path(session.path.clone()),
            &session.id,
            model.clone(),
            true,
            allowed_tools.clone(),
            permission_mode,
        )?;
        Ok(Self {
            model,
            allowed_tools,
            permission_mode,
            system_prompt,
            runtime,
            session,
            reasoning_effort: None,
            plan_mode_previous: None,
            snapshots: None,
            checkpoints_enabled: false,
            pending_attachments: Vec::new(),
            output_style: saved_output_style(),
            advisor: None,
            harness_holds: 0,
            goes_on: false,
        })
    }

    pub fn persist_session(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.runtime.session().save_to_path(&self.session.path)?;
        Ok(())
    }

    /// For [`ene_engine::TurnControl::checkpoint`]: each step of a running
    /// turn is written next to the session file, so killing ene (or a
    /// crash) mid-turn loses at most the step that was running.
    pub fn inflight_checkpoint(&self) -> Box<dyn FnMut(Vec<ConversationMessage>)> {
        let path = self.session.path.clone();
        let mut warned = false;
        Box::new(move |messages| {
            if let Err(error) = runtime::write_inflight(&path, &messages) {
                if !std::mem::replace(&mut warned, true) {
                    front().log(&format!(
                        "warning: could not save the running turn's steps: {error}"
                    ));
                }
            }
        })
    }

    /// The run's messages are in the session: its checkpoint is not needed.
    pub fn clear_inflight(&self) {
        let _ = fs::remove_file(runtime::inflight_path(&self.session.path));
    }

    /// Adds the steps of a turn that never finished (ene was killed or
    /// crashed in it) to the session, and says so.
    pub fn recover_inflight(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if !runtime::inflight_path(&self.session.path).exists() {
            return Ok(());
        }
        let path = self.session.path.clone();
        let recovered = self.runtime.session_mut().recover_inflight(&path)?;
        if recovered > 0 {
            // The cut-off turn never reached its end-of-turn review.
            crate::learning::mark_pending();
            self.persist_session()?;
            front().log(&format!(
                "recovered {recovered} message(s) of a turn that was cut off (ene stopped while it ran)"
            ));
        }
        Ok(())
    }

    /// Rebuilds the runtime so `mode` applies to the next tool calls.
    pub fn apply_permission_mode(
        &mut self,
        mode: PermissionMode,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Only `/autonomous` turns it on, after this.
        runtime::set_autonomous(false);
        self.permission_mode = mode;
        self.rebuild_runtime()
    }

    /// Rebuilds the runtime from the current session, system prompt and
    /// permission mode.
    pub fn rebuild_runtime(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let session = self.runtime.session().clone();
        let runtime = build_runtime(
            session,
            &self.session.id,
            self.model.clone(),
            true,
            self.allowed_tools.clone(),
            self.permission_mode,
        )?;
        self.replace_runtime(runtime)
    }

    /// Like `start_fresh_session`, for a fresh `/goal` round: the screen
    /// keeps the earlier rounds. Returns the previous session's id.
    pub fn start_goal_round_session(&mut self) -> Result<String, Box<dyn std::error::Error>> {
        let previous = self.session.id.clone();
        self.persist_session()?;
        let session_state = new_cli_session()?;
        self.session = create_managed_session_handle(&session_state.session_id)?;
        let runtime = build_runtime(
            session_state.with_persistence_path(self.session.path.clone()),
            &self.session.id,
            self.model.clone(),
            true,
            self.allowed_tools.clone(),
            self.permission_mode,
        )?;
        self.replace_runtime(runtime)?;
        Ok(previous)
    }

    pub fn reload_runtime_features(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let runtime = build_runtime(
            self.runtime.session().clone(),
            &self.session.id,
            self.model.clone(),
            true,
            self.allowed_tools.clone(),
            self.permission_mode,
        )?;
        self.replace_runtime(runtime)?;
        self.persist_session()
    }

    pub fn replace_runtime(
        &mut self,
        runtime: BuiltRuntime,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.runtime.shutdown_plugins()?;
        self.runtime = runtime;
        Ok(())
    }

    /// By the user, or by a limit of the run (`--max-turns`): either way
    /// ene adds no rounds of its own to it.
    pub fn last_turn_was_stopped(&self) -> bool {
        if crate::limits::reached().is_some() {
            return true;
        }
        self.runtime
            .session()
            .messages
            .last()
            .is_some_and(|message| {
                message.blocks.iter().any(|block| {
                    matches!(block, runtime::ContentBlock::Text { text } if text == "[Request interrupted by user]")
                })
            })
    }

    /// System prompt plus the sections contributed by plan mode and `/add-dir`.
    pub fn effective_system_prompt(&self) -> Vec<String> {
        let mut prompt = self.system_prompt.clone();
        let added = tools::additional_workspace_roots();
        if !added.is_empty() {
            prompt.push(format!(
                "# Additional working directories\nBesides the current directory, the user \
                 added these directories to the workspace; you may read and edit files in them:\n{}",
                added
                    .iter()
                    .map(|dir| format!("- {}", dir.display()))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        if self.plan_mode_previous.is_some() {
            prompt.push(PLAN_MODE_PROMPT.to_string());
        }
        // `--permission-mode read-only`: say up front that writes are denied.
        let mut prompt = crate::with_plan_mode_section(prompt, self.permission_mode);
        if let Some(style) = &self.output_style {
            prompt.push(output_style_section(style));
        }
        if let Some(model) = &self.advisor {
            prompt.push(advisor_section(model));
        }
        prompt.extend(runtime::execution::prompt_section());
        prompt
    }

    pub fn snapshots(&mut self) -> Option<&GitSnapshots> {
        let cwd = env::current_dir().ok()?;
        let cwd = cwd.canonicalize().unwrap_or(cwd);
        if self
            .snapshots
            .as_ref()
            .is_none_or(|snapshots| snapshots.work_tree() != cwd)
        {
            self.snapshots = Some(GitSnapshots::open(&cwd));
        }
        self.snapshots.as_ref().filter(|s| s.is_available())
    }

    /// Takes the "before" snapshot for a REPL request.
    pub fn begin_checkpoint(&mut self, label: &str) {
        if !self.checkpoints_enabled {
            return;
        }
        let message_index = self.runtime.session().messages.len();
        let generation = compaction_generation(self.runtime.session());
        let Some(before) = self.snapshots().map(|s| s.snapshot(label)) else {
            return;
        };
        let before = before.unwrap_or_else(|error| {
            front().notice(&format!(
                "No checkpoint for this request, /undo cannot revert it: {error}"
            ));
            String::new()
        });
        let mut stack = CheckpointStack::load(&self.session.path);
        stack.begin(label, before, message_index, generation);
        self.save_checkpoints(&stack);
    }

    fn save_checkpoints(&self, stack: &CheckpointStack) {
        if let Err(error) = stack.save(&self.session.path) {
            front().notice(&format!("The checkpoint list could not be saved: {error}"));
        }
    }

    /// Takes the "after" snapshot for the request started by `begin_checkpoint`.
    pub fn finish_checkpoint(&mut self) {
        if !self.checkpoints_enabled {
            return;
        }
        let mut stack = CheckpointStack::load(&self.session.path);
        let Some(before) = stack
            .last()
            .filter(|cp| cp.after.is_none() && !cp.before.is_empty())
            .map(|cp| cp.before.clone())
        else {
            return;
        };
        let Some(snapshots) = self.snapshots() else {
            return;
        };
        let after = match snapshots.snapshot("after request") {
            Ok(after) => after,
            Err(error) => {
                front().notice(&format!(
                    "No checkpoint after this request, /undo cannot revert it: {error}"
                ));
                return;
            }
        };
        let changed = snapshots
            .changed_files(&before, &after)
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        // Not waited for: the next snapshot waits for it if it is still busy.
        let trimmed = snapshots.clone();
        std::thread::spawn(move || trimmed.trim());
        stack.finish(after, changed);
        self.save_checkpoints(&stack);
    }

    /// Prefixes the prompt with notices about background jobs that exited.
    pub fn with_job_notices(input: &str) -> String {
        let mut notices = global_background_jobs().drain_notices();
        // Instruction files edited since the system prompt was built, and
        // the time (every 10 minutes at most): both ride on the user
        // message, so the cached system prompt stays as it was.
        notices.extend(crate::instruction_changes());
        notices.extend(crate::time_notice());
        notices.extend(crate::session_hooks::take_context());
        if notices.is_empty() {
            input.to_string()
        } else {
            let notices = notices
                .iter()
                .map(|notice| {
                    if notice.starts_with("<system-reminder>") {
                        notice.clone()
                    } else {
                        format!("<system-reminder>\n{notice}\n</system-reminder>")
                    }
                })
                .collect::<Vec<_>>();
            format!("{}\n\n{input}", notices.join("\n"))
        }
    }
}

const PLAN_MODE_PROMPT: &str = "# Plan mode\n\
You are in plan mode: tools are limited to read-only access. Investigate the \
codebase, then reply with a concise, numbered implementation plan and the files \
you would change. Do not attempt to modify anything. The user will leave plan \
mode with /plan off when they want the plan executed.";

pub fn compaction_generation(session: &runtime::Session) -> u32 {
    session.compaction.as_ref().map_or(0, |c| c.count)
}
