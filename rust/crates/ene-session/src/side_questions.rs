//! Side questions answered from the last request, and the reminders that go
//! with a prompt (edited instruction files, the time, directory hints).

#[allow(clippy::wildcard_imports)]
use crate::*;

/// The last request a REPL turn sent to the model, and the client that sent
/// it: what a `/btw` asked during the turn is answered from.
pub static SIDE_CONTEXT: Mutex<Option<(ApiProviderClient, MessageRequest)>> = Mutex::new(None);

pub fn remember_for_side_questions(client: &ApiProviderClient, request: &MessageRequest) {
    *SIDE_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some((client.clone(), request.clone()));
}

pub fn side_answer_from_last_request(question: &str) -> Result<String, String> {
    let (client, mut request) = SIDE_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .ok_or("nothing has been sent to the model yet")?;
    request.tools = None;
    request.tool_choice = None;
    request.stream = false;
    request.max_tokens = request.max_tokens.min(8_192);
    // The question goes in a message of its own, after a note that the task
    // is under way: appended to the task's last message, local models
    // carried on with the task (writing its tool call out as text).
    if request
        .messages
        .last()
        .is_some_and(|last| last.role == "user")
    {
        request.messages.push(InputMessage {
            role: "assistant".to_string(),
            content: vec![InputContentBlock::Text {
                text: "(Working on the task above; it is still running.)".to_string(),
            }],
        });
    }
    // A follow-up knows the side questions before it.
    for (asked, answer) in front().side_exchanges() {
        for (role, text) in [("user", asked), ("assistant", answer)] {
            request.messages.push(InputMessage {
                role: role.to_string(),
                content: vec![InputContentBlock::Text { text }],
            });
        }
    }
    request.messages.push(InputMessage {
        role: "user".to_string(),
        content: vec![InputContentBlock::Text {
            text: btw_prompt(question),
        }],
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let model = request.model.clone();
    let answer = side_task_text(&runtime, request, Some((&model, &client)))?;
    let answer = without_tool_call_markup(&answer);
    if answer.is_empty() {
        return Err("the model did not answer it (it went on with the task instead)".to_string());
    }
    Ok(answer)
}

/// The instruction files as the system prompt has them, to report edits.
pub static INSTRUCTION_WATCH: Mutex<Option<runtime::InstructionWatch>> = Mutex::new(None);

/// Starts watching the instruction files (at REPL start, when the system
/// prompt is built).
pub fn watch_instruction_files() {
    if let Ok(cwd) = env::current_dir() {
        *INSTRUCTION_WATCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(runtime::InstructionWatch::new(&cwd));
    }
}

/// A reminder about instruction files edited since the last turn.
pub fn instruction_changes() -> Option<String> {
    let cwd = env::current_dir().ok()?;
    INSTRUCTION_WATCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()?
        .changes(&cwd)
}

/// When the last user message was sent, and when the time was last told.
pub static TIME_TOLD: Mutex<(Option<SystemTime>, Option<SystemTime>)> = Mutex::new((None, None));

/// The time reminder for this user message, when the time was not told in
/// the last [`runtime::TIME_REMINDER_EVERY`].
pub fn time_notice() -> Option<String> {
    let mut told = TIME_TOLD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = SystemTime::now();
    let (last_message, last_told) = *told;
    told.0 = Some(now);
    let due = last_told
        .and_then(|at| at.elapsed().ok())
        .is_none_or(|since| since >= runtime::TIME_REMINDER_EVERY);
    if !due {
        return None;
    }
    told.1 = Some(now);
    Some(runtime::time_reminder(last_message))
}

/// Which subdirectories' instruction files this session has loaded (see
/// [`runtime::context_hints`]); kept across turns, which each get a new
/// runtime.
pub fn session_context_hints() -> Arc<Mutex<runtime::context_hints::ContextHints>> {
    static HINTS: OnceLock<Arc<Mutex<runtime::context_hints::ContextHints>>> = OnceLock::new();
    HINTS
        .get_or_init(|| {
            let cwd = env::current_dir().unwrap_or_default();
            Arc::new(Mutex::new(runtime::context_hints::ContextHints::new(&cwd)))
        })
        .clone()
}

/// The tests, builds and lints this process ran, with their results.
pub fn session_checks() -> Arc<Mutex<runtime::checks::CheckLog>> {
    static CHECKS: OnceLock<Arc<Mutex<runtime::checks::CheckLog>>> = OnceLock::new();
    CHECKS.get_or_init(Arc::default).clone()
}

/// Setting `verifyOnStop` (default on; `ENE_VERIFY_ON_STOP=0` turns it
/// off): a turn that edited code is reminded once to check it before it
/// ends.
pub fn verify_on_stop_enabled() -> bool {
    if let Ok(value) = env::var("ENE_VERIFY_ON_STOP") {
        return !matches!(value.trim(), "0" | "false" | "off" | "no");
    }
    runtime::read_user_setting_value("verifyOnStop")
        .and_then(|value| value.as_bool())
        .unwrap_or(true)
}

/// `text` without the tool calls a local model writes out as text
/// (`<tool_call>…</tool_call>`, `<function=…>…</function>`), trimmed.
pub fn without_tool_call_markup(text: &str) -> String {
    let mut out = text.to_string();
    for (open, close) in [
        ("<tool_call>", "</tool_call>"),
        ("<function=", "</function>"),
    ] {
        while let Some(start) = out.find(open) {
            let end = out[start..]
                .find(close)
                .map_or(out.len(), |end| start + end + close.len());
            out.replace_range(start..end, "");
        }
    }
    out.trim().to_string()
}

/// The message for `/btw`: a quick answer from what is already known.
pub fn btw_prompt(question: &str) -> String {
    format!(
        "<system-reminder>The user is asking a quick side question (/btw). Answer only this question, briefly, from what this conversation already contains or what you know. Do not continue the task above and do not call or write out any tool call: you have no tools for this answer. If you cannot answer it, say so in one sentence. This exchange is not kept in the conversation.</system-reminder>\n\n{question}"
    )
}
