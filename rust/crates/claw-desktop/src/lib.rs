//! The chat-app core shared by `claw --web` (crate `claw-web`) and the
//! optional iced desktop window (`--features gui`, `src/main.rs`).
//!
//! Every chat runs a `claw desktop-agent` process in its working folder
//! ([`agent`]), so a front end uses the same settings, permissions, tools and
//! sessions as claw in the terminal. [`sessions`] finds and reads sessions on
//! disk, [`store`] keeps the app's own state (`~/.claw/desktop.json`),
//! [`settings`] edits skills, MCP servers and turned-off tools, and
//! [`headless`] runs scheduled tasks while no app is open.

pub mod agent;
pub mod headless;
pub mod sessions;
pub mod settings;
pub mod store;

use std::path::{Path, PathBuf};

/// A desktop notification (`notify-send`), when available.
pub fn notify(summary: &str, body: &str) {
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "Claw", "-i", "claw", summary, body])
        .spawn();
}

/// `~/x` -> `$HOME/x`; relative paths are taken from the home folder.
#[must_use]
pub fn expand_path(path: &str) -> PathBuf {
    let home = sessions::home_dir();
    if path == "~" {
        home
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        home.join(path)
    }
}
