//! Runs the learning review ([`runtime::learning`]) in the background after
//! a turn that taught something, and reports what was saved.
//!
//! The review is the conversation plus one instruction, sent to the
//! auxiliary model when one is set, else to the main model with the turn's
//! own request settings (tools included), so a local server reuses the
//! prompt it already processed and only reads the instruction. A new
//! prompt cancels a review still running: on a one-slot local server it
//! would otherwise make the user's next turn wait.
//!
//! A reply that is no JSON is asked for once more, with what was wrong. A
//! review that still fails (the model is down, say) or was cut off with ene
//! waits on disk ([`runtime::learning_queue`]) and is tried again after a
//! later turn that the model answered.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use api::{InputContentBlock, InputMessage, MessageRequest, OutputContentBlock};
use runtime::learning::{self, TurnSignals};
use runtime::learning_queue::{self, Claim, ReviewJob};
use runtime::memory_provenance::turn_sources;
use runtime::{ConversationMessage, MessageRole};

static RUNNING: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);
/// A review is owed: one was cancelled by a new prompt, or a cut-off turn
/// was recovered. It runs after the next turn, whatever that turn did.
/// Cancelled reviews used to be dropped, so a session driven by quick
/// follow-up prompts was never reviewed at all.
static PENDING: AtomicBool = AtomicBool::new(false);
/// Tool calls of a running turn since its last review, counted at the
/// pauses where its context is compacted.
static PAUSED_TOOL_CALLS: AtomicUsize = AtomicUsize::new(0);
/// Tool calls a running turn makes before a compaction pause reviews it.
const PAUSE_REVIEW_MIN_TOOL_CALLS: usize = 30;
/// Turns since the last review; a review needs at least two between, so
/// a long task is not reviewed after every step of the conversation.
static TURNS_SINCE: AtomicUsize = AtomicUsize::new(usize::MAX / 2);
const MIN_TURNS_BETWEEN: usize = 2;
const REVIEW_TIMEOUT: Duration = Duration::from_secs(600);

/// Stops a review that is still running (a new prompt was sent).
pub fn cancel() {
    if RUNNING.load(Ordering::SeqCst) {
        CANCEL.store(true, Ordering::SeqCst);
    }
}

/// After a turn made of `turn` (its messages): starts a review in the
/// background when the turn is worth one. `conversation` is the whole
/// session, which the review reads.
pub fn after_turn(conversation: &[ConversationMessage], turn: &[ConversationMessage]) {
    let turns = TURNS_SINCE.fetch_add(1, Ordering::SeqCst) + 1;
    if !learning::learning_enabled() {
        let _ = learning::take_skills_used();
        return;
    }
    let signals = TurnSignals::from_messages(turn, learning::take_skills_used());
    learning::record_turn(&signals);
    let owed = PENDING.load(Ordering::SeqCst);
    let due = owed
        || (learning::should_review(&signals)
            && (turns >= MIN_TURNS_BETWEEN || signals.correction));
    if due {
        if start(conversation.to_vec(), signals, turn_sources(), false) {
            PENDING.store(false, Ordering::SeqCst);
        }
    } else if turn
        .last()
        .is_some_and(|message| message.role == MessageRole::Assistant)
    {
        // The model just answered, so a review it was down for can run.
        retry_queued();
    }
}

/// At a pause of a running turn, before its context is compacted:
/// `conversation` is the whole session, `run` the messages of the run that
/// just paused. Reviews what the turn did so far once it has made enough
/// tool calls: a long task otherwise reached a review only when its turn
/// ended, and a turn of hours that was stopped never did, while each
/// compaction summarized its details away.
pub fn at_pause(conversation: &[ConversationMessage], run: &[ConversationMessage]) {
    if !learning::learning_enabled() {
        return;
    }
    // Skills used are taken only for a review that starts: after_turn
    // reports them otherwise.
    let mut signals = TurnSignals::from_messages(run, Vec::new());
    let calls =
        PAUSED_TOOL_CALLS.fetch_add(signals.tool_calls, Ordering::SeqCst) + signals.tool_calls;
    if calls < PAUSE_REVIEW_MIN_TOOL_CALLS || RUNNING.load(Ordering::SeqCst) {
        return;
    }
    signals.skills_used = learning::take_skills_used();
    signals.tool_calls = calls;
    signals.in_progress = true;
    start(conversation.to_vec(), signals, turn_sources(), false);
}

/// A review is owed after the next turn (see [`PENDING`]).
pub fn mark_pending() {
    PENDING.store(true, Ordering::SeqCst);
}

/// `/learn now`: reviews the conversation whatever the turn did.
pub fn review_now(session: &runtime::Session) -> String {
    if RUNNING.load(Ordering::SeqCst) {
        return "A learning review is already running.".to_string();
    }
    let signals = TurnSignals::from_messages(&session.messages, learning::take_skills_used());
    let untrusted = runtime::memory_provenance::session_sources(session)
        .into_iter()
        .collect();
    if start(session.messages.clone(), signals, untrusted, true) {
        "Reviewing the conversation in the background; what is saved is shown when it is done."
            .to_string()
    } else {
        "Nothing has been sent to the model yet, so there is nothing to review.".to_string()
    }
}

/// Starts the review thread; false when there is no request to build on.
/// `untrusted`: the sources of untrusted content in the conversation, also
/// of what was compacted away.
fn start(
    conversation: Vec<ConversationMessage>,
    signals: TurnSignals,
    untrusted: Vec<String>,
    asked: bool,
) -> bool {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let job = ReviewJob {
        cwd,
        signals,
        untrusted,
        attempts: 0,
        queued_at: 0,
    };
    let started = launch(move || {
        // On disk while it runs: a review that fails, or is cut off when ene
        // is closed, is tried again later.
        let claim = learning_queue::start(job.clone(), &conversation);
        (claim, job, conversation, asked)
    });
    if started {
        TURNS_SINCE.store(0, Ordering::SeqCst);
        PAUSED_TOOL_CALLS.store(0, Ordering::SeqCst);
    }
    started
}

/// Starts the oldest review that failed before, if one waits.
fn retry_queued() {
    if learning_queue::waiting() == 0 || RUNNING.load(Ordering::SeqCst) {
        return;
    }
    let Some((claim, conversation)) = learning_queue::take_next() else {
        return;
    };
    let job = claim.job.clone();
    launch(move || (Some(claim), job, conversation, false));
}

/// What a review thread works on: its place in the queue (if it could be
/// written), the job, the conversation, and whether the user asked for it.
type Work = (Option<Claim>, ReviewJob, Vec<ConversationMessage>, bool);

/// Runs a review on a thread of its own; false when one is running or
/// nothing was sent to a model yet. `work` is made on the thread.
fn launch(work: impl FnOnce() -> Work + Send + 'static) -> bool {
    if crate::limits::reached().is_some() {
        return false;
    }
    let Some((client, request)) = crate::SIDE_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    else {
        return false;
    };
    if RUNNING.swap(true, Ordering::SeqCst) {
        return false;
    }
    CANCEL.store(false, Ordering::SeqCst);
    std::thread::spawn(move || {
        let work = work();
        let notice = review(&client, request, work);
        RUNNING.store(false, Ordering::SeqCst);
        if let Some(notice) = notice {
            learning::push_notice(notice);
            crate::front().learned();
        }
    });
    true
}

/// Does one review and files what it learned: the line to show the user.
fn review(
    client: &api::ProviderClient,
    mut request: MessageRequest,
    (claim, job, conversation, asked): Work,
) -> Option<String> {
    let prompt = learning::review_prompt(&job.cwd, &job.signals);
    let mut messages = crate::convert_messages(&conversation);
    push_user_text(&mut messages, prompt);
    let reply_budget = request.max_tokens;
    request.messages = messages;
    request.stream = false;
    request.max_tokens = reply_budget.min(8_192);
    let mut why = if asked {
        "asked".to_string()
    } else {
        signals_summary(&job.signals)
    };
    if job.attempts > 0 {
        why.push_str(&format!(", try {}", job.attempts + 1));
    }
    let mut outcome = run_review(client, request.clone(), true);
    if let Ok(Some(reply)) = &outcome {
        if let Err(error) = readable(reply) {
            // Told what was wrong with it, most models get it right. The
            // main model is asked: the auxiliary one may be too small.
            learning::record_review(&format!("({why}) unreadable reply: {error}; asked again"));
            if !reply.trim().is_empty() {
                request.messages.push(InputMessage {
                    role: "assistant".to_string(),
                    content: vec![InputContentBlock::Text {
                        text: reply.clone(),
                    }],
                });
            }
            push_user_text(
                &mut request.messages,
                format!(
                    "<system-reminder>\nThat could not be read ({error}). Call no tools and \
                     explain nothing: reply with only the JSON object \
                     {{\"skills\": [...], \"memories\": [...]}}, or \
                     {{\"skills\": [], \"memories\": []}} if nothing is worth saving.\n</system-reminder>"
                ),
            );
            // An empty reply is often one that ran out while thinking.
            request.max_tokens = reply_budget.min(16_384);
            outcome = run_review(client, request, false);
        }
    }
    let failure = match outcome {
        Ok(Some(reply)) => match readable(&reply) {
            Ok(review) => {
                let (notice, logged) = report(&job.cwd, &review, asked, &job.untrusted);
                learning::record_verdicts(&review, &job.signals, &job.untrusted);
                learning::record_review(&format!("({why}) {logged}"));
                if let Some(claim) = claim {
                    claim.done();
                }
                return notice;
            }
            Err(error) => format!("unreadable reply: {error}"),
        },
        Ok(None) => {
            learning::record_review(&format!(
                "({why}) cancelled: a new prompt came first; runs again after the next turn"
            ));
            match claim {
                // An older conversation: only the queue still has it.
                Some(claim) if job.attempts > 0 => {
                    let _ = claim.release();
                }
                // This one: the next review reads it, with what came after.
                claim => {
                    PENDING.store(true, Ordering::SeqCst);
                    if let Some(claim) = claim {
                        claim.done();
                    }
                }
            }
            return None;
        }
        Err(error) => format!("failed: {error}"),
    };
    let next = if claim.is_some_and(Claim::failed) {
        "tried again after a later turn"
    } else {
        "given up"
    };
    learning::record_review(&format!("({why}) {failure}; {next}"));
    asked.then(|| format!("learning review {failure}; {next}"))
}

/// Adds `text` as the user's last words in `messages`.
fn push_user_text(messages: &mut Vec<InputMessage>, text: String) {
    let block = InputContentBlock::Text { text };
    match messages.last_mut() {
        Some(last) if last.role == "user" => last.content.push(block),
        _ => messages.push(InputMessage {
            role: "user".to_string(),
            content: vec![block],
        }),
    }
}

/// The review in a model's reply, or what is wrong with it.
fn readable(reply: &str) -> Result<learning::Review, String> {
    learning::parse_review(&crate::without_tool_call_markup(reply))
}

/// The review model's reply; `None` when cancelled. With `auxiliary` the
/// auxiliary model is asked first, when one is set.
fn run_review(
    main_client: &api::ProviderClient,
    request: MessageRequest,
    auxiliary: bool,
) -> Result<Option<String>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let send = |client: &api::ProviderClient, request: MessageRequest| {
        runtime.block_on(async {
            tokio::select! {
                response = tokio::time::timeout(REVIEW_TIMEOUT, client.send_message(&request)) => {
                    let response = response
                        .map_err(|_| "timed out".to_string())?
                        .map_err(|error| error.to_string())?;
                    Ok(Some(response.content.into_iter().filter_map(|block| match block {
                        OutputContentBlock::Text { text } => Some(text),
                        _ => None,
                    }).collect::<String>()))
                }
                () = cancelled() => Ok(None),
            }
        })
    };
    if let Some((model, client)) = auxiliary.then(crate::auxiliary_model).flatten() {
        let mut aux = request.clone();
        aux.model.clone_from(&model);
        aux.max_tokens = aux.max_tokens.min(crate::max_tokens_for_model(&model));
        aux.tools = None;
        aux.tool_choice = None;
        if let Ok(reply) = send(&client, aux) {
            return Ok(reply);
        }
    }
    send(main_client, request)
}

async fn cancelled() {
    while !CANCEL.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Why a turn was reviewed, for the review log.
fn signals_summary(signals: &TurnSignals) -> String {
    let mut parts = vec![format!("{} tool calls", signals.tool_calls)];
    if signals.correction {
        parts.push("correction".to_string());
    }
    if signals.in_progress {
        parts.push("turn still running".to_string());
    }
    if signals.recovered {
        parts.push("recovered from a failure".to_string());
    }
    if signals.stuck {
        parts.push("ended in failures".to_string());
    }
    if !signals.skills_used.is_empty() {
        parts.push(format!("used {}", signals.skills_used.join(", ")));
    }
    parts.join(", ")
}

/// Applies `review`: the line to show the user, if any, and
/// the line for the review log.
fn report(
    cwd: &std::path::Path,
    review: &learning::Review,
    asked: bool,
    untrusted: &[String],
) -> (Option<String>, String) {
    // Memories from a conversation with untrusted content wait for review.
    let applied = learning::apply_review_from(cwd, review, untrusted);
    let saved = applied
        .iter()
        .filter(|change| change.ok)
        .map(|change| change.summary.clone())
        .collect::<Vec<_>>();
    let refused = applied
        .iter()
        .filter(|change| !change.ok && !change.summary.ends_with(": no change"))
        .map(|change| change.summary.clone())
        .collect::<Vec<_>>();
    let mut parts = Vec::new();
    if !saved.is_empty() {
        parts.push(format!("learned: {}", saved.join(", ")));
    }
    if !refused.is_empty() {
        parts.push(refused.join("; "));
    }
    if parts.is_empty() {
        return (
            asked.then(|| "learning review: nothing worth saving".to_string()),
            "nothing worth saving".to_string(),
        );
    }
    let logged = parts.join(" · ");
    if !saved.is_empty() {
        parts.push("/learn to see, /learn undo to revert".to_string());
    }
    (Some(parts.join(" · ")), logged)
}

/// `/learn [now|undo|pin <skill>|unpin <skill>|on|off]`.
pub fn run_command(args: Option<&str>, session: &runtime::Session) -> String {
    let mut words = args.unwrap_or_default().split_whitespace();
    match (words.next(), words.next()) {
        (None | Some("status" | "list"), _) => learning::status_report(),
        (Some("now"), _) => review_now(session),
        (Some("undo"), _) => learning::undo_last().unwrap_or_else(|error| error),
        (Some("pin"), Some(name)) => learning::set_pinned(name, true).unwrap_or_else(|error| error),
        (Some("unpin"), Some(name)) => {
            learning::set_pinned(name, false).unwrap_or_else(|error| error)
        }
        (Some(state @ ("on" | "off")), _) => {
            let on = state == "on";
            match runtime::save_user_setting_value("learningLoop", serde_json::Value::Bool(on)) {
                Ok(()) => format!(
                    "Learning loop {}.",
                    if on {
                        "on"
                    } else {
                        "off: turns are no longer reviewed"
                    }
                ),
                Err(error) => format!("could not save the setting: {error}"),
            }
        }
        _ => "Usage: /learn [now|undo|pin <skill>|unpin <skill>|on|off]".to_string(),
    }
}
