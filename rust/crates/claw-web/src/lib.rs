//! `claw --web`: the claw chat app in a browser.
//!
//! The server keeps the state (open chats, each with a `claw desktop-agent`
//! process in its folder; sessions on disk; projects; preferences; Settings;
//! scheduled tasks) and the page in `assets/` shows it. It shares its core
//! with the old desktop window: crate `claw-desktop`, built as a library
//! without a GUI toolkit. See `server.rs` for access control and `render.rs`
//! for how replies become HTML.

mod render;
mod server;
mod state;

use std::io::Read as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use claw_desktop::{agent, headless, sessions, store};
use tokio::sync::{broadcast, Notify};

pub use claw_desktop::headless::RUN_DUE_FLAG;

/// The port `claw --web` tries first.
pub const DEFAULT_PORT: u16 = 8787;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebOptions {
    pub host: IpAddr,
    /// `None`: [`DEFAULT_PORT`], or the next free one.
    pub port: Option<u16>,
    /// Open the page in the default browser.
    pub open: bool,
}

impl Default for WebOptions {
    fn default() -> Self {
        Self {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            open: true,
        }
    }
}

/// `claw --run-due-tasks`: the systemd timer's run while no app is open.
#[must_use]
pub fn run_due_tasks() -> i32 {
    if let Ok(exe) = std::env::current_exe() {
        agent::set_claw_program(exe);
    }
    headless::run_due_tasks()
}

/// The access token: kept in `~/.claw/web-token` (only you can read it), so
/// the browser's cookie outlives a restart.
fn access_token() -> Result<String, String> {
    let path = sessions::config_home().join("web-token");
    if let Ok(token) = std::fs::read_to_string(&path) {
        let token = token.trim();
        if token.len() >= 32 && token.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(token.to_string());
        }
    }
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bytes))
        .map_err(|error| format!("could not read /dev/urandom for the access token: {error}"))?;
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    write_private(&path, &token).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(token)
}

#[cfg(unix)]
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
}

#[cfg(not(unix))]
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    std::fs::write(path, text)
}

/// Host headers the server answers to.
fn allowed_hosts(host: IpAddr, port: u16) -> Vec<String> {
    if host.is_unspecified() {
        return Vec::new();
    }
    let mut hosts = vec![match host {
        IpAddr::V4(ip) => format!("{ip}:{port}"),
        IpAddr::V6(ip) => format!("[{ip}]:{port}"),
    }];
    if host.is_loopback() {
        hosts.extend([
            format!("localhost:{port}"),
            format!("127.0.0.1:{port}"),
            format!("[::1]:{port}"),
        ]);
    }
    hosts
}

/// Whether `claw --web` already answers at `address` (its locked page
/// names itself): a second start then only opens the browser.
fn running_instance(address: SocketAddr) -> bool {
    use std::io::Write as _;
    let timeout = Duration::from_millis(400);
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(&address, timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let host = match address {
        SocketAddr::V4(v4) => format!("{}:{}", v4.ip(), v4.port()),
        SocketAddr::V6(v6) => format!("[{}]:{}", v6.ip(), v6.port()),
    };
    if write!(stream, "GET / HTTP/1.0\r\nHost: {host}\r\n\r\n").is_err() {
        return false;
    }
    let mut response = Vec::new();
    let _ = stream.take(16 * 1024).read_to_end(&mut response);
    String::from_utf8_lossy(&response).contains("<code>claw --web</code> printed")
}

async fn bind(options: &WebOptions) -> Result<tokio::net::TcpListener, String> {
    let ports: Vec<u16> = match options.port {
        Some(port) => vec![port],
        None => (DEFAULT_PORT..DEFAULT_PORT + 20).collect(),
    };
    let mut last_error = String::new();
    for port in ports {
        match tokio::net::TcpListener::bind(SocketAddr::new(options.host, port)).await {
            Ok(listener) => return Ok(listener),
            Err(error) => last_error = format!("{}:{port}: {error}", options.host),
        }
    }
    Err(format!("could not listen: {last_error}"))
}

fn open_browser(url: &str) {
    let has_display =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    if !has_display && cfg!(target_os = "linux") {
        return;
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Runs the web app until Ctrl+C or Quit.
pub fn run(options: &WebOptions) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(serve(options))
}

#[allow(clippy::too_many_lines)]
async fn serve(options: &WebOptions) -> Result<(), String> {
    // Agents, model lists and scheduled tasks run this same claw.
    if let Ok(exe) = std::env::current_exe() {
        agent::set_claw_program(exe);
    }
    let token = access_token()?;
    // Started again (from the app menu, say): show the one already running.
    if options.port.is_none() {
        let host = if options.host.is_unspecified() {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            options.host
        };
        let address = SocketAddr::new(host, DEFAULT_PORT);
        if tokio::task::spawn_blocking(move || running_instance(address))
            .await
            .unwrap_or(false)
        {
            let url = format!("http://{address}/?token={token}");
            eprintln!("claw web is already running at {url}");
            if options.open {
                open_browser(&url);
            }
            return Ok(());
        }
    }
    let listener = bind(options).await?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    let port = address.port();
    let events = broadcast::channel::<String>(4096).0;
    let web = Arc::new(Mutex::new(state::Web::new(events.clone())));
    let quit = Arc::new(Notify::new());
    // The systemd timer leaves scheduled tasks to this process.
    headless::note_app_running();

    let app_state = server::AppState {
        web: web.clone(),
        events: events.clone(),
        token: Arc::new(token.clone()),
        cookie: Arc::new(format!("claw_web_{port}")),
        hosts: Arc::new(allowed_hosts(options.host, port)),
        hl_css: Arc::new(render::highlight_css()),
        quit: quit.clone(),
    };

    // Agent events into the state.
    if let Some(mut receiver) = agent::take_events() {
        let web = web.clone();
        tokio::spawn(async move {
            while let Some(event) = receiver.recv().await {
                web.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_agent_event(event);
            }
        });
    }
    // Streaming text goes out a few times a second, not per token.
    {
        let web = web.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(80));
            loop {
                interval.tick().await;
                web.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .flush();
            }
        });
    }
    // Sessions from the terminal and the local model list (every 8 s);
    // scheduled tasks (every 30 s); every model claw can reach (every 5 min).
    {
        let web = web.clone();
        tokio::spawn(async move {
            let mut tick: u64 = 0;
            let mut interval = tokio::time::interval(Duration::from_secs(8));
            loop {
                interval.tick().await;
                if tick.is_multiple_of(38) {
                    let listed = store::listed_models().await;
                    web.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .set_listed_models(listed);
                }
                let web_ref = web.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let mut web = web_ref
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    web.refresh_sessions();
                    web.refresh_models();
                })
                .await;
                if tick % 4 == 3 {
                    web.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .run_due_tasks();
                }
                tick += 1;
            }
        });
    }
    // First start: look for sessions made in the terminal.
    let scanned = web
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .store
        .scanned_home;
    if !scanned {
        let web = web.clone();
        web.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .scanning = true;
        tokio::spawn(async move {
            let found =
                tokio::task::spawn_blocking(|| sessions::scan_workspaces(&sessions::home_dir(), 6))
                    .await
                    .unwrap_or_default();
            web.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .add_scanned(found);
        });
    }

    let shown_host = match options.host {
        IpAddr::V4(ip) if ip.is_unspecified() => "127.0.0.1".to_string(),
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) if ip.is_unspecified() => "[::1]".to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let url = format!("http://{shown_host}:{port}/?token={token}");
    eprintln!("claw web is running at {url}");
    if !options.host.is_loopback() {
        eprintln!(
            "warning: listening on {} — anyone who can reach this port and has the link can run commands as you; there is no TLS.",
            options.host
        );
    }
    eprintln!("Ctrl+C stops it (and every chat's agent).");
    if options.open {
        open_browser(&url);
    }

    let router = server::router(app_state);
    let shutdown = {
        let quit = quit.clone();
        async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                () = quit.notified() => {}
            }
        }
    };
    let result = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|error| error.to_string());
    // End every agent before leaving, so model servers they started stop.
    let agents = web
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take_all_agents();
    if !agents.is_empty() {
        eprintln!("Ending {} chat agent(s)…", agents.len());
        let handles: Vec<_> = agents
            .into_iter()
            .map(|mut agent| {
                std::thread::spawn(move || {
                    agent.shutdown();
                    drop(agent);
                })
            })
            .collect();
        for handle in handles {
            let _ = handle.join();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_accepts_its_names() {
        let hosts = allowed_hosts(IpAddr::V4(Ipv4Addr::LOCALHOST), 8787);
        assert!(hosts.contains(&"127.0.0.1:8787".to_string()));
        assert!(hosts.contains(&"localhost:8787".to_string()));
        assert!(!hosts.contains(&"evil.example:8787".to_string()));
        assert!(allowed_hosts(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 1).is_empty());
    }
}
