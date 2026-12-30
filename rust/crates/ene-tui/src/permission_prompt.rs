//! The terminal's approval prompt for tool calls that need more than the
//! current permission mode: allow once, for this session, always in this
//! project, everything from now on (an autonomous run), or deny.

#[allow(clippy::wildcard_imports)]
use crate::*;
use ene_session::approvals;

pub(crate) struct CliPermissionPrompter {
    pub(crate) current_mode: PermissionMode,
}

impl CliPermissionPrompter {
    pub(crate) fn new(current_mode: PermissionMode) -> Self {
        Self { current_mode }
    }
}

impl runtime::PermissionPrompter for CliPermissionPrompter {
    fn decide(
        &mut self,
        request: &runtime::PermissionRequest,
    ) -> runtime::PermissionPromptDecision {
        if approvals::is_approved(request) {
            return runtime::PermissionPromptDecision::Allow;
        }

        runtime::debug_log!(
            "prompt",
            "permission: waiting for the user on tool {}",
            request.tool_name
        );
        // Pause the keyboard watcher before showing the question, so an
        // answer typed right away is read here instead of being queued.
        let _keys_paused = crate::turn_keys::pause();
        let command = approvals::command_of(request);
        let always_label = approvals::approval_scope(request);
        let yes_lasts = approvals::yes_lasts(request);
        if io::stdin().is_terminal() && crate::turn_keys::stdout_is_terminal() {
            render::stop_thinking();
            let prompt = approval_request(request, command.as_deref(), &always_label);
            return match approval::ask(prompt) {
                Ok(
                    decision @ (approval::Decision::Allow | approval::Decision::AllowForSession),
                ) => {
                    approvals::approve(request, decision == approval::Decision::AllowForSession);
                    runtime::PermissionPromptDecision::Allow
                }
                Ok(approval::Decision::AllowForProject) => {
                    if let Err(error) = approvals::approve_for_project(request) {
                        ene_session::front().notice(&format!(
                            "The approval holds for this session only; it could not be saved for the project: {error}"
                        ));
                    }
                    runtime::PermissionPromptDecision::Allow
                }
                // The turn goes on in its mode, but nothing asks any more;
                // full access follows when it ends (`adopt_autonomous`).
                Ok(approval::Decision::Autonomous) => {
                    runtime::set_autonomous(true);
                    runtime::PermissionPromptDecision::Allow
                }
                Ok(approval::Decision::Deny(None)) => runtime::PermissionPromptDecision::Deny {
                    reason: format!(
                        "tool '{}' denied by user approval prompt",
                        request.tool_name
                    ),
                },
                // The user's words go to the model, so it can change course
                // instead of retrying the same call.
                Ok(approval::Decision::Deny(Some(feedback))) => {
                    runtime::PermissionPromptDecision::Deny {
                        reason: format!(
                            "tool '{}' denied by the user, who said: {feedback}",
                            request.tool_name
                        ),
                    }
                }
                Err(error) => runtime::PermissionPromptDecision::Deny {
                    reason: format!("permission approval failed: {error}"),
                },
            };
        }

        // Not a terminal (piped stdin, scripts, tests): the plain typed
        // prompt, on stderr so stdout stays the answer (`--output-format
        // json` is parsed by scripts).
        let subject = command
            .clone()
            .unwrap_or_else(|| truncate_for_summary(&request.input, 300));
        let yellow = "\x1b[33m";
        // The box has its own indent; wrap long lines inside the right margin
        // and keep the `|` gutter on wrapped lines.
        let cols = io::stderr()
            .is_terminal()
            .then(|| crossterm::terminal::size().ok())
            .flatten()
            .map(|(cols, _)| usize::from(cols));
        let mut boxed = render::MarginWriter::with_width(io::stderr(), cols, 0);
        let _ = writeln!(boxed);
        let _ = writeln!(
            boxed,
            "{yellow}  +-- Permission required: {}{STYLE_RESET}",
            request.tool_name
        );
        for line in subject.lines().take(20) {
            let _ = writeln!(boxed, "{yellow}  |{STYLE_RESET} {line}");
        }
        for path in approvals::deleted_paths(request) {
            let _ = writeln!(boxed, "{yellow}  |{STYLE_RESET} deletes {path}");
        }
        if let Some(reason) = &request.reason {
            let _ = writeln!(
                boxed,
                "{yellow}  |{STYLE_RESET} {TOOL_DIM_STYLE}{reason}{STYLE_RESET}"
            );
        }
        let _ = writeln!(boxed, "{yellow}  +--{STYLE_RESET}");
        let _ = boxed.flush();
        let choices = if yes_lasts {
            format!("[y]es, {always_label} for this session")
        } else {
            format!("[y]es / [a]lways for `{always_label}` this session")
        };
        eprint!("{yellow}  Allow? {choices} / [N]o: {STYLE_RESET}");
        let _ = io::stderr().flush();

        let mut response = String::new();
        match io::stdin().read_line(&mut response) {
            // End of input: nobody is there to answer (a script, a scheduled
            // run, stdin from /dev/null). Saying "the user declined" would
            // be false and invites asking again.
            Ok(0) => {
                eprintln!();
                runtime::PermissionPromptDecision::Deny {
                    reason: unattended_denial(&request.tool_name),
                }
            }
            Ok(_) => {
                let normalized = response.trim().to_ascii_lowercase();
                if matches!(normalized.as_str(), "a" | "always" | "y" | "yes") {
                    approvals::approve(request, normalized.starts_with('a'));
                    runtime::PermissionPromptDecision::Allow
                } else {
                    runtime::PermissionPromptDecision::Deny {
                        reason: format!(
                            "tool '{}' denied by user approval prompt",
                            request.tool_name
                        ),
                    }
                }
            }
            Err(error) => runtime::PermissionPromptDecision::Deny {
                reason: format!("permission approval failed: {error}"),
            },
        }
    }
}

/// Why a call that needs approval was refused when nobody can give it.
pub(crate) fn unattended_denial(tool_name: &str) -> String {
    format!(
        "tool '{tool_name}' needs the user's approval, and nobody can give it: ene is running unattended (no input to answer the prompt). Do not try to reach the same result another way (a different command, a script, moving files instead of deleting them). Finish what you can without it, then tell the user exactly which command needs approval, so they can run it themselves or rerun ene with a wider --permission-mode or an allow rule."
    )
}
