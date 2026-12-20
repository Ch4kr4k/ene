//! Messages an MCP server sends on its own: notifications in between the
//! responses claw waits for. Changes to a subscribed resource
//! (`notifications/resources/updated`, after `resources/subscribe`) and to
//! a server's lists (`notifications/*/list_changed`) become notices the
//! model sees at its next step, like a finished background job.
//!
//! claw reads a server only while it waits for one of its responses, so an
//! event arrives with the next request to that server, not on its own.

use serde_json::Value;

/// Looks at one message from `server`; true when it was a notification or
/// a server request (not a response), so the caller should skip it.
pub fn observe(server: &str, message: &Value) -> bool {
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return false;
    };
    if let Some(notice) = notice_for(server, method, message.get("params")) {
        crate::global_background_jobs().push_notice(notice);
    }
    true
}

/// The notice for an event the model should hear of, if it is one.
#[must_use]
pub fn notice_for(server: &str, method: &str, params: Option<&Value>) -> Option<String> {
    match method {
        "notifications/resources/updated" => {
            let uri = params
                .and_then(|params| params.get("uri"))
                .and_then(Value::as_str)
                .unwrap_or("a resource");
            Some(format!(
                "MCP server `{server}`: the subscribed resource {uri} changed. Read it again (ReadMcpResourceTool) if it matters to the task."
            ))
        }
        "notifications/resources/list_changed" => Some(format!(
            "MCP server `{server}`: its list of resources changed."
        )),
        "notifications/tools/list_changed" => Some(format!(
            "MCP server `{server}`: its tools changed; they are listed again at the next reconnect (/mcp reconnect {server})."
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resource_updates_become_notices_and_responses_are_kept() {
        let update = json!({"jsonrpc": "2.0", "method": "notifications/resources/updated", "params": {"uri": "file:///log"}});
        assert!(notice_for(
            "srv",
            "notifications/resources/updated",
            update.get("params")
        )
        .is_some_and(|notice| notice.contains("file:///log")));
        assert!(notice_for("srv", "notifications/message", None).is_none());
        assert!(!observe(
            "srv",
            &json!({"jsonrpc": "2.0", "id": 1, "result": {}})
        ));
        assert!(observe(
            "srv",
            &json!({"jsonrpc": "2.0", "method": "notifications/progress"})
        ));
    }
}
