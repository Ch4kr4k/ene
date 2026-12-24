//! Signing in to MCP servers from the terminal.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// Signs in to `server` in the browser when a user is there. Whether that
/// worked.
pub(crate) fn browser_sign_in(server: &str) -> bool {
    if !runtime::turn_keys::watching() || !io::stdin().is_terminal() {
        return false;
    }
    let Ok((url, oauth)) = mcp_sign_in_target(server) else {
        return false;
    };
    match tools::sign_in_to_mcp_server(server, &url, &oauth) {
        Ok(()) => true,
        Err(error) => {
            println!("{error}");
            false
        }
    }
}

/// `mcp login <server>` and `mcp logout <server>`.
pub(crate) fn mcp_login(action: &str, server: &str) -> Result<String, String> {
    let (url, oauth) = mcp_sign_in_target(server)?;
    if action == "logout" {
        return Ok(if runtime::mcp_oauth::sign_out(server, &url)? {
            format!("Signed out of MCP server `{server}`: its tokens were deleted here.")
        } else {
            format!("There is no sign-in to MCP server `{server}`.")
        });
    }
    let abort = runtime::HookAbortSignal::new();
    let signal = abort.clone();
    let name = server.to_string();
    let sign_in = thread::spawn(move || {
        let _scope = runtime::TurnAbortScope::enter(&signal);
        tools::sign_in_to_mcp_server(&name, &url, &oauth)
    });
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        let waited = crate::ask::wait_for(
            || "Waiting for the browser… (Esc cancels)".to_string(),
            || sign_in.is_finished().then_some(()),
            || {},
        );
        if !matches!(waited, Ok(Some(()))) {
            abort.abort();
        }
    }
    sign_in
        .join()
        .map_err(|_| "the sign-in stopped unexpectedly".to_string())??;
    Ok(format!("Signed in to MCP server `{server}`."))
}
