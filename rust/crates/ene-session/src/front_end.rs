//! Who the chat is talking to: a terminal, the web app or an editor.

use std::sync::{Arc, RwLock};

use runtime::live_sessions::Received;
use runtime::{PermissionMode, PermissionPrompter};
use serde_json::Value;

/// How a chat reaches its user.
pub trait FrontEnd: Send + Sync {
    /// An app or editor, not a terminal: it is told every tool call's
    /// result, and questions to the user are ordinary tool calls there.
    fn is_app(&self) -> bool;

    /// Whether there is a user to answer.
    fn someone_is_here(&self) -> bool;

    /// Shows a line that is not part of the reply (what a hook said).
    fn notice(&self, text: &str);

    /// A message from another ene session arrived; the agent is told of it
    /// separately.
    fn message(&self, message: Received);

    /// Asks the user to approve tool calls.
    fn prompter(&self, mode: PermissionMode) -> Box<dyn PermissionPrompter + Send>;

    /// Asks an `AskUserQuestion` (`input`, as the model wrote it) and
    /// returns the tool's result.
    fn ask_user(&self, input: &Value) -> Result<String, String>;

    /// A tool call finished.
    fn tool_result(&self, name: &str, output: &str, is_error: bool);

    /// How much of the prompt a local model server has read, in tokens.
    fn prompt_progress(&self, done: u64, total: u64);

    /// A line about the session for its log: a warning, a compaction.
    fn log(&self, text: &str);

    /// Another model answers now (`retrying`: the primary one, again).
    fn model_switched(&self, text: &str, retrying: bool);

    /// Something slow outside a tool runs (`what`), until
    /// [`Self::working_done`].
    fn working(&self, what: &str);

    fn working_done(&self);

    /// A tool call, or something like one, runs until
    /// [`Self::activity_done`].
    fn activity(&self, activity: Activity<'_>);

    fn activity_done(&self);

    /// What a tool call came to, for executors that show their calls (in
    /// a turn, the turn's view shows them).
    fn show_tool_output(&self, output: ToolOutput<'_>);

    /// Files may have changed.
    fn files_changed(&self);

    /// The learning review has something to tell.
    fn learned(&self);

    /// Whether pictures in a reply are drawn.
    fn draws_images(&self) -> bool;

    /// The chat's plugins were loaded; they may have panes to show.
    fn plugins_loaded(&self, plugins: &plugins::PluginRegistry);

    /// Signs in to an MCP server with the user's help. Whether that worked.
    fn sign_in(&self, server: &str) -> bool;

    /// The side questions (`/btw`) answered so far and their answers, oldest
    /// first.
    fn side_exchanges(&self) -> Vec<(String, String)>;

    /// Asks the user for a secret; `None` when nobody answers.
    fn ask_secret(&self, prompt: &str) -> Option<String>;
}

/// What the chat is busy with.
#[derive(Debug, Clone, Copy)]
pub enum Activity<'a> {
    Tool { name: &'a str, input: &'a str },
    Named(&'a str),
}

/// A finished call, for [`FrontEnd::show_tool_output`].
#[derive(Debug, Clone, Copy)]
pub enum ToolOutput<'a> {
    /// One line on the call: what it was and whether it worked.
    Summary {
        name: &'a str,
        input: &'a str,
        ok: bool,
    },
    /// The tool's own output (JSON for most tools), or its error.
    Raw {
        name: &'a str,
        output: &'a str,
        is_error: bool,
    },
    /// The page or outline of a file the model was given.
    Read(&'a str),
    /// Output that may hold pictures.
    Images(&'a str),
}

/// Nobody: what a chat gets when no front end was [`set`]. Warnings go to
/// stderr, and whatever needs a user is declined.
struct Nobody;

impl FrontEnd for Nobody {
    fn is_app(&self) -> bool {
        false
    }

    fn someone_is_here(&self) -> bool {
        false
    }

    fn notice(&self, text: &str) {
        eprintln!("{text}");
    }

    fn message(&self, _message: Received) {}

    fn prompter(&self, _mode: PermissionMode) -> Box<dyn PermissionPrompter + Send> {
        struct Decline;
        impl PermissionPrompter for Decline {
            fn decide(
                &mut self,
                request: &runtime::PermissionRequest,
            ) -> runtime::PermissionPromptDecision {
                runtime::PermissionPromptDecision::Deny {
                    reason: format!(
                        "tool '{}' needs approval, and nobody is here to give it",
                        request.tool_name
                    ),
                }
            }
        }
        Box::new(Decline)
    }

    fn ask_user(&self, _input: &Value) -> Result<String, String> {
        Err("nobody is here to answer".to_string())
    }

    fn tool_result(&self, _name: &str, _output: &str, _is_error: bool) {}

    fn prompt_progress(&self, _done: u64, _total: u64) {}

    fn log(&self, text: &str) {
        eprintln!("{text}");
    }

    fn model_switched(&self, text: &str, _retrying: bool) {
        eprintln!("{text}");
    }

    fn working(&self, _what: &str) {}

    fn working_done(&self) {}

    fn activity(&self, _activity: Activity<'_>) {}

    fn activity_done(&self) {}

    fn show_tool_output(&self, _output: ToolOutput<'_>) {}

    fn files_changed(&self) {}

    fn learned(&self) {}

    fn draws_images(&self) -> bool {
        false
    }

    fn plugins_loaded(&self, _plugins: &plugins::PluginRegistry) {}

    fn sign_in(&self, _server: &str) -> bool {
        false
    }

    fn side_exchanges(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    fn ask_secret(&self, _prompt: &str) -> Option<String> {
        None
    }
}

static CURRENT: RwLock<Option<Arc<dyn FrontEnd>>> = RwLock::new(None);

/// Makes `front_end` the one this process talks through, in place of any
/// earlier one.
pub fn set(front_end: Arc<dyn FrontEnd>) {
    *CURRENT
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(front_end);
}

/// The front end last [`set`], or one that stands for nobody.
#[must_use]
pub fn front() -> Arc<dyn FrontEnd> {
    CURRENT
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| Arc::new(Nobody))
}
