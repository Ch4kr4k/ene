//! Requests an MCP server sends ene while ene waits for its response:
//! `elicitation/create` asks the user for input in the middle of a tool
//! call, `ping` checks the connection. Anything else is refused, so that
//! the server does not wait for an answer that never comes.
//!
//! The CLI shows the questions ([`set_handler`]); without a handler (no
//! terminal) the ability is not announced and a question is cancelled.

use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::time::Instant;

/// What a server asks.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub server: String,
    pub message: String,
    pub kind: QuestionKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QuestionKind {
    /// Values to fill in: a JSON schema of an object with plain fields.
    Form(Value),
    /// A page to open, for what the server must not see in the answer
    /// (signing in, a payment).
    Url(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// The values by field name (empty for a page).
    Accept(Value),
    Decline,
    Cancel,
}

type Handler = Box<dyn Fn(&Question) -> Reply + Send + Sync>;

static HANDLER: OnceLock<Handler> = OnceLock::new();

/// Sets who answers. Called on a thread of its own, it may block.
pub fn set_handler(handler: impl Fn(&Question) -> Reply + Send + Sync + 'static) {
    let _ = HANDLER.set(Box::new(handler));
}

/// The client capabilities to announce.
pub(crate) fn capabilities() -> Value {
    if HANDLER.get().is_some() {
        json!({ "elicitation": { "form": {}, "url": {} } })
    } else {
        json!({})
    }
}

/// The JSON-RPC response to `message` when it is a request from `server`;
/// `None` for responses and notifications.
pub(crate) async fn respond(server: &str, message: &Value) -> Option<Value> {
    let method = message.get("method")?.as_str()?;
    let id = message.get("id").filter(|id| !id.is_null())?;
    let result = match method {
        "ping" => Ok(json!({})),
        "elicitation/create" => match question(server, message.get("params")) {
            Some(question) => Ok(ask(question).await),
            None => Err((-32602, "invalid elicitation parameters".to_string())),
        },
        other => Err((-32601, format!("ene does not support {other}"))),
    };
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message }
        }),
    })
}

fn question(server: &str, params: Option<&Value>) -> Option<Question> {
    let params = params?;
    let kind = if params.get("mode").and_then(Value::as_str) == Some("url") {
        QuestionKind::Url(params.get("url")?.as_str()?.to_string())
    } else {
        QuestionKind::Form(params.get("requestedSchema").cloned().unwrap_or(json!({})))
    };
    Some(Question {
        server: server.to_string(),
        message: params.get("message")?.as_str()?.to_string(),
        kind,
    })
}

async fn ask(question: Question) -> Value {
    let waiting = Waiting::start();
    let reply = tokio::task::spawn_blocking(move || {
        HANDLER
            .get()
            .map_or(Reply::Cancel, |handler| handler(&question))
    })
    .await
    .unwrap_or(Reply::Cancel);
    drop(waiting);
    match reply {
        Reply::Accept(content) => json!({ "action": "accept", "content": content }),
        Reply::Decline => json!({ "action": "decline" }),
        Reply::Cancel => json!({ "action": "cancel" }),
    }
}

/// Questions open now, and how long earlier ones were open in total.
static OPEN: AtomicUsize = AtomicUsize::new(0);
static WAITED_MS: AtomicU64 = AtomicU64::new(0);

struct Waiting(Instant);

impl Waiting {
    fn start() -> Self {
        OPEN.fetch_add(1, Ordering::SeqCst);
        Self(Instant::now())
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let waited = u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX);
        WAITED_MS.fetch_add(waited, Ordering::SeqCst);
        OPEN.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `future` with a time limit that stands still while the user is being
/// asked something; `None` when the time is up.
pub(crate) async fn within<F: Future>(limit: Duration, future: F) -> Option<F::Output> {
    const CHECK: Duration = Duration::from_millis(100);
    let mut future = std::pin::pin!(future);
    let waited_before = WAITED_MS.load(Ordering::SeqCst);
    let mut deadline = Instant::now() + limit;
    let mut added = 0;
    loop {
        if let Ok(output) = tokio::time::timeout_at(deadline, &mut future).await {
            return Some(output);
        }
        let waited = WAITED_MS.load(Ordering::SeqCst) - waited_before;
        if OPEN.load(Ordering::SeqCst) > 0 {
            deadline = Instant::now() + CHECK;
        } else if waited > added {
            deadline = Instant::now() + Duration::from_millis(waited - added).min(limit);
            added = waited;
        } else {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The handler is process-wide, so its uses are in one test.
    #[tokio::test]
    async fn questions_reach_the_handler_and_do_not_use_up_the_time_limit() {
        set_handler(|question| {
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(question.server, "srv");
            match &question.kind {
                QuestionKind::Form(schema) => {
                    Reply::Accept(json!({ "name": schema["properties"]["name"]["default"] }))
                }
                QuestionKind::Url(_) => Reply::Decline,
            }
        });
        let form = json!({"jsonrpc": "2.0", "id": 7, "method": "elicitation/create", "params": {
            "message": "Who?", "requestedSchema": {"properties": {"name": {"default": "Ada"}}}}});
        let answer = within(Duration::from_millis(150), respond("srv", &form)).await;
        assert_eq!(
            answer.expect("in time").expect("a request"),
            json!({"jsonrpc": "2.0", "id": 7,
                "result": {"action": "accept", "content": {"name": "Ada"}}})
        );
        let page = json!({"id": "a", "method": "elicitation/create", "params": {
            "mode": "url", "message": "Sign in", "url": "https://example.com"}});
        let answer = respond("srv", &page).await.expect("a request");
        assert_eq!(answer["result"], json!({"action": "decline"}));

        let never = within(Duration::from_millis(20), std::future::pending::<()>()).await;
        assert_eq!(never, None);
        assert!(capabilities()["elicitation"].is_object());
    }

    #[tokio::test]
    async fn pings_are_answered_and_unknown_requests_refused() {
        let ping = respond("srv", &json!({"id": 1, "method": "ping"})).await;
        assert_eq!(ping.expect("answer")["result"], json!({}));
        let other = respond("srv", &json!({"id": 2, "method": "sampling/createMessage"})).await;
        assert_eq!(other.expect("answer")["error"]["code"], -32601);
        let notice = json!({"method": "notifications/progress"});
        assert_eq!(respond("srv", &notice).await, None);
        assert_eq!(respond("srv", &json!({"id": 3, "result": {}})).await, None);
    }
}
