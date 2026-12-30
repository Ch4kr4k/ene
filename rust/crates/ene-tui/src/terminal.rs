//! The terminal as the chat's front end (see [`ene_session::front_end`]).

use std::io::{self, IsTerminal};

use ene_session::front_end::{Activity, FrontEnd, ToolOutput};
use runtime::{PermissionMode, PermissionPrompter};
use serde_json::Value;

use crate::{
    ask, diff_panel, panes, render, session_hooks, term_image, tool_display, CliPermissionPrompter,
    STYLE_RESET, TOOL_DIM_STYLE,
};

pub(crate) struct Terminal;

impl FrontEnd for Terminal {
    fn is_app(&self) -> bool {
        false
    }

    fn someone_is_here(&self) -> bool {
        io::stdin().is_terminal() && crate::turn_keys::stdout_is_terminal()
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
        crate::turn_keys::begin_tool("Waiting for your answer");
        let answer = ask::ask_user(input);
        crate::turn_keys::end_tool();
        answer
    }

    /// The turn's own view draws results.
    fn tool_result(&self, _name: &str, _output: &str, _is_error: bool) {}

    /// The activity row and the spinner are told directly.
    fn prompt_progress(&self, _done: u64, _total: u64) {}

    fn log(&self, text: &str) {
        eprintln!("{text}");
    }

    fn model_switched(&self, text: &str, retrying: bool) {
        let sgr = if retrying { "\x1b[2m" } else { "\x1b[33m" };
        eprintln!("{sgr}  {text}\x1b[0m");
    }

    fn working(&self, what: &str) {
        render::start_thinking(what);
    }

    fn working_done(&self) {
        render::stop_thinking();
    }

    fn activity(&self, activity: Activity<'_>) {
        match activity {
            Activity::Tool { name, input } => {
                crate::turn_keys::begin_tool(&tool_display::tool_activity_label(name, input));
            }
            Activity::Named(what) => crate::turn_keys::begin_tool(what),
        }
    }

    fn activity_done(&self) {
        crate::turn_keys::end_tool();
    }

    fn show_tool_output(&self, output: ToolOutput<'_>) {
        use tool_display::{
            focus_tool_summary, format_read_text_result, format_tool_result,
            mark_first_result_line, print_foldable, tool_result_images,
        };
        match output {
            ToolOutput::Summary { name, input, ok } => {
                crate::turn_keys::screen::focus_write(
                    format!("{}\r\n", focus_tool_summary(name, input, ok)).as_bytes(),
                );
            }
            ToolOutput::Raw {
                name,
                output,
                is_error,
            } => print_foldable(|| format_tool_result(name, output, is_error)),
            ToolOutput::Read(text) => {
                print_foldable(|| mark_first_result_line(&format_read_text_result(text)));
            }
            ToolOutput::Images(output) => {
                if let Some(images) = tool_result_images(output) {
                    render::print_with_margins(&images);
                }
            }
        }
    }

    fn files_changed(&self) {
        diff_panel::refresh();
    }

    fn learned(&self) {
        if crate::turn_keys::screen::active() {
            print_learning_notices();
        }
    }

    fn draws_images(&self) -> bool {
        term_image::enabled()
    }

    fn plugins_loaded(&self, plugins: &plugins::PluginRegistry) {
        panes::load(plugins);
    }

    fn sign_in(&self, server: &str) -> bool {
        !runtime::is_autonomous() && crate::browser_sign_in(server)
    }

    fn side_exchanges(&self) -> Vec<(String, String)> {
        crate::turn_keys::side::exchanges()
            .into_iter()
            .map(|exchange| (exchange.question, exchange.answer.unwrap_or_default()))
            .collect()
    }

    fn ask_secret(&self, prompt: &str) -> Option<String> {
        ask::ask_secret(prompt)
    }
}

/// Prints what the learning loop saved since the last call.
pub(crate) fn print_learning_notices() {
    for notice in runtime::learning::take_notices() {
        println!("\x1b[2m✎ {notice}\x1b[0m");
    }
}
