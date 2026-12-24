//! The terminal as the chat's front end (see [`ene_session::front_end`]).

use std::io::{self, IsTerminal};
use std::sync::Arc;

use ene_session::front_end::{self, FrontEnd};
use runtime::{PermissionMode, PermissionPrompter};
use serde_json::Value;

use crate::{ask, session_hooks, CliPermissionPrompter, STYLE_RESET, TOOL_DIM_STYLE};

pub(crate) struct Terminal;

/// The front end in use: the terminal unless the desktop agent took over.
pub(crate) fn front() -> Arc<dyn FrontEnd> {
    front_end::current().unwrap_or_else(|| Arc::new(Terminal))
}

impl FrontEnd for Terminal {
    fn is_app(&self) -> bool {
        false
    }

    fn someone_is_here(&self) -> bool {
        io::stdin().is_terminal() && runtime::turn_keys::stdout_is_terminal()
    }

    /// Dim on stderr: stdout may be the JSON a script reads.
    fn notice(&self, text: &str) {
        eprintln!("  {TOOL_DIM_STYLE}⎿ {text}{STYLE_RESET}");
    }

    /// Kept until the REPL can print it.
    fn message(&self, message: runtime::live_sessions::Received) {
        session_hooks::keep_message(message);
    }

    fn prompter(&self, mode: PermissionMode) -> Box<dyn PermissionPrompter + Send> {
        Box::new(CliPermissionPrompter::new(mode))
    }

    /// The picker shows the question and the answer itself.
    fn ask_user(&self, input: &Value) -> Result<String, String> {
        runtime::turn_keys::begin_tool("Waiting for your answer");
        let answer = ask::ask_user(input);
        runtime::turn_keys::end_tool();
        answer
    }

    /// The turn's own view draws results.
    fn tool_result(&self, _name: &str, _output: &str, _is_error: bool) {}

    /// The activity row and the spinner are told directly.
    fn prompt_progress(&self, _done: u64, _total: u64) {}
}
