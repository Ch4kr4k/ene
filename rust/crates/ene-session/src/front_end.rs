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
}

static CURRENT: RwLock<Option<Arc<dyn FrontEnd>>> = RwLock::new(None);

/// Makes `front_end` the one this process talks through, in place of any
/// earlier one.
pub fn set(front_end: Arc<dyn FrontEnd>) {
    *CURRENT
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(front_end);
}

/// The front end last [`set`]; `None` before that.
#[must_use]
pub fn current() -> Option<Arc<dyn FrontEnd>> {
    CURRENT
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}
