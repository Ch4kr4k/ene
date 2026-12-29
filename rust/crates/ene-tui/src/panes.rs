//! Live panes beside the conversation: those plugins add (`panes` in
//! `plugin.json`, with buttons and keys) and the workflow view. A pane's
//! content is worked out again every few seconds while it is open.
//!
//! A plugin's pane is a program: what it prints is the pane. It runs as the
//! plugin's tools do, outside the sandbox, so installing the plugin lists it
//! for review. Nothing it prints reaches the model.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::turn_keys::screen::{self, PanelButton, PanelRender};
use plugins::{PluginButton, PluginPaneManifest};
use tools::workflow::{self, Run};

use crate::keybindings::{Binding, Chord};

/// A pane's program is stopped after this long.
const PROGRAM_LIMIT: Duration = Duration::from_secs(30);
const MAX_OUTPUT: u64 = 256 * 1024;

/// A pane of an enabled plugin.
#[derive(Debug, Clone)]
pub(crate) struct Pane {
    plugin: String,
    root: PathBuf,
    manifest: PluginPaneManifest,
}

impl Pane {
    fn title(&self) -> &str {
        match self.manifest.title.trim() {
            "" => &self.manifest.name,
            title => title,
        }
    }
}

static PANES: Mutex<Vec<Pane>> = Mutex::new(Vec::new());

fn panes() -> Vec<Pane> {
    PANES.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Takes the panes of the enabled plugins; opens the first that asks to be
/// open from the start.
pub(crate) fn load(registry: &plugins::PluginRegistry) {
    let found: Vec<Pane> = registry
        .panes()
        .into_iter()
        .map(|(plugin, root, manifest)| Pane {
            plugin,
            root,
            manifest,
        })
        .collect();
    *PANES.lock().unwrap_or_else(PoisonError::into_inner) = found;
}

pub(crate) fn open_initial() {
    if let Some(pane) = panes().into_iter().find(|pane| pane.manifest.open) {
        if screen::file_panel_fits() {
            open_plugin_pane(pane);
        }
    }
}

/// The keys plugins bind to their buttons. The user's own come first.
pub(crate) fn bindings() -> Vec<(Chord, Binding)> {
    let mut bindings = Vec::new();
    for pane in panes() {
        for (number, button) in pane.manifest.buttons.iter().enumerate() {
            if let Some(chord) = button.key.as_deref().and_then(Chord::parse) {
                let press = format!("/pane press {} {}", pane.manifest.name, number + 1);
                bindings.push((chord, Binding::Command(press)));
            }
        }
    }
    bindings
}

/// `/pane [list|open <name>|close|refresh|press <name> <number>]`.
pub(crate) fn run_command(args: Option<&str>) {
    let words: Vec<&str> = args.unwrap_or_default().split_whitespace().collect();
    match words.as_slice() {
        [] if panes().len() == 1 => toggle(&panes()[0].manifest.name),
        [] | ["list"] => list(),
        ["close"] => {
            screen::close_file_panel();
        }
        ["refresh"] => refresh_now(),
        ["press", name, number] => match (find(name), number.parse::<usize>()) {
            (Some(pane), Ok(number)) if number > 0 => match pane.manifest.buttons.get(number - 1) {
                Some(button) => press(&pane, button),
                None => eprintln!("The pane {name} has no button {number}."),
            },
            _ => eprintln!("No pane called {name}."),
        },
        ["open", name] | [name] => toggle(name),
        _ => eprintln!("usage: /pane [list|open <name>|close|refresh|press <name> <number>]"),
    }
}

fn list() {
    let panes = panes();
    if panes.is_empty() {
        println!("No panes. Plugins add them with `panes` in plugin.json.");
        return;
    }
    println!("Panes  (/pane <name> opens or closes one)");
    for pane in panes {
        println!(
            "  {:<14} {}  (plugin {})",
            pane.manifest.name,
            pane.title(),
            pane.plugin
        );
        for (number, button) in pane.manifest.buttons.iter().enumerate() {
            let key = button.key.as_deref().unwrap_or("-");
            println!(
                "    {}. {:<18} key {key:<8} {}",
                number + 1,
                button.label,
                button.what()
            );
        }
    }
}

fn find(name: &str) -> Option<Pane> {
    panes().into_iter().find(|pane| pane.manifest.name == name)
}

fn toggle(name: &str) {
    let Some(pane) = find(name) else {
        eprintln!("No pane called {name} (/pane lists them).");
        return;
    };
    if screen::pane_open(pane.title()) {
        screen::close_file_panel();
    } else if screen::file_panel_fits() {
        open_plugin_pane(pane);
    } else {
        // No room beside the conversation: print it once.
        for line in clean(&run_program(
            &pane,
            &pane.manifest.command,
            &pane.manifest.args,
            80,
        )) {
            println!("{}", clip(&line, 200));
        }
    }
}

fn open_plugin_pane(pane: Pane) {
    let title = pane.title().to_string();
    let every = pane
        .manifest
        .refresh_seconds
        .map(|seconds| Duration::from_secs(seconds.max(1)));
    let buttons = pane
        .manifest
        .buttons
        .iter()
        .enumerate()
        .map(|(number, button)| PanelButton {
            label: button.label.clone(),
            action: format!("/pane press {} {}", pane.manifest.name, number + 1),
        })
        .collect::<Vec<_>>();
    open_live(title, every, move || {
        let width = screen::side_panel_width().unwrap_or(44);
        let lines = clean(&run_program(
            &pane,
            &pane.manifest.command,
            &pane.manifest.args,
            width,
        ));
        let render: PanelRender = Arc::new(move |width| {
            let inner = width.saturating_sub(2);
            lines
                .iter()
                .map(|line| format!(" {}", clip(line, inner)))
                .collect()
        });
        (buttons.clone(), render)
    });
}

/// Set when a pane should be worked out again before its time.
static AGAIN: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
/// Which live pane is the current one; an older one's thread ends.
static CURRENT: AtomicU64 = AtomicU64::new(0);

/// Redraws the open pane now (a turn ended, a button did something).
pub(crate) fn refresh_now() {
    *AGAIN.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
    AGAIN.1.notify_all();
}

/// Opens a pane whose content is worked out on a thread of its own, again
/// every `every` and on [`refresh_now`], until it is closed or replaced.
fn open_live(
    title: String,
    every: Option<Duration>,
    content: impl Fn() -> (Vec<PanelButton>, PanelRender) + Send + 'static,
) {
    let own = CURRENT.fetch_add(1, Ordering::SeqCst) + 1;
    let loading: PanelRender = Arc::new(|_| vec![" \x1b[2m…\x1b[0m".to_string()]);
    screen::open_pane(&title, Vec::new(), loading);
    let _ = std::thread::Builder::new()
        .name("ene-pane".to_string())
        .spawn(move || loop {
            let (buttons, render) = content();
            if CURRENT.load(Ordering::SeqCst) != own
                || !screen::update_pane(&title, buttons, render)
            {
                return;
            }
            let since = Instant::now();
            let mut again = AGAIN.0.lock().unwrap_or_else(PoisonError::into_inner);
            while !*again && every.is_none_or(|every| since.elapsed() < every) {
                again = AGAIN
                    .1
                    .wait_timeout(again, Duration::from_millis(500))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                if CURRENT.load(Ordering::SeqCst) != own || !screen::pane_open(&title) {
                    return;
                }
            }
            *again = false;
        });
}

/// What a click on a pane's button does (from the screen's open handler).
pub(crate) fn clicked(action: &str) {
    let words: Vec<&str> = action.split_whitespace().collect();
    match words.as_slice() {
        ["/pane", "press", name, number] => {
            let pane = find(name);
            let button = number.parse::<usize>().ok().and_then(|number| {
                let buttons = &pane.as_ref()?.manifest.buttons;
                buttons.get(number.checked_sub(1)?).cloned()
            });
            if let (Some(pane), Some(button)) = (pane, button) {
                press(&pane, &button);
            }
        }
        ["/workflows", verb @ ("stop" | "resume"), id] => {
            let done = if *verb == "stop" {
                workflow::stop(id).map(|()| format!("Stopping {id}"))
            } else {
                workflow::resume(id, None).map(|id| format!("Resumed {id}"))
            };
            screen::show_notice(&done.unwrap_or_else(|error| error));
            refresh_now();
        }
        _ => {}
    }
}

fn press(pane: &Pane, button: &PluginButton) {
    if let Some(prompt) = &button.prompt {
        crate::turn_keys::submit(prompt);
        return;
    }
    let Some(command) = &button.command else {
        return;
    };
    let (pane, label) = (pane.clone(), button.label.clone());
    let (command, args) = (command.clone(), button.args.clone());
    let _ = std::thread::Builder::new()
        .name("ene-pane-button".to_string())
        .spawn(move || {
            let lines = clean(&run_program(&pane, &command, &args, 80));
            let last = lines.iter().rev().find(|line| !line.trim().is_empty());
            let said = last.map_or("done", String::as_str);
            screen::show_notice(&format!("{label}: {}", clip(&strip_sgr(said), 80)));
            refresh_now();
        });
}

/// Runs one of a plugin's programs in the working directory; its output, or
/// what went wrong.
fn run_program(pane: &Pane, command: &str, args: &[String], width: usize) -> String {
    let program = if command.starts_with("./") || command.starts_with("../") {
        pane.root.join(command)
    } else {
        PathBuf::from(command)
    };
    let mut process = Command::new(&program);
    process
        .args(args)
        .env("ENE_PLUGIN_ID", &pane.plugin)
        .env("ENE_PLUGIN_ROOT", &pane.root)
        .env("ENE_PANE", &pane.manifest.name)
        .env("COLUMNS", width.saturating_sub(2).to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut process, 0);
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => return format!("{}: {error}", program.display()),
    };
    let reader = child.stdout.take().map(|stdout| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.take(MAX_OUTPUT).read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    });
    let started = Instant::now();
    let failed = loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break None,
            Ok(Some(status)) => break Some(format!("({status})")),
            Ok(None) if started.elapsed() < PROGRAM_LIMIT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                // The whole group, or a child keeps the output open.
                let _ = Command::new("kill")
                    .args(["-KILL", &format!("-{}", child.id())])
                    .stderr(Stdio::null())
                    .status();
                let _ = child.kill();
                let _ = child.wait();
                break Some("(stopped after 30 s)".to_string());
            }
        }
    };
    let mut output = reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    if let Some(failed) = failed {
        output.push_str(&format!("\n{failed}"));
    }
    output
}

/// Lines with colours kept and every other control sequence taken out, so
/// a pane cannot draw outside its space.
fn clean(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| {
            let mut out = String::new();
            let mut chars = line.chars().peekable();
            while let Some(ch) = chars.next() {
                match ch {
                    '\x1b' if chars.peek() == Some(&'[') => {
                        chars.next();
                        let mut sequence = String::new();
                        for ch in chars.by_ref() {
                            sequence.push(ch);
                            if ('@'..='~').contains(&ch) {
                                break;
                            }
                        }
                        let plain = |ch: char| ch.is_ascii_digit() || matches!(ch, ';' | ':' | 'm');
                        if sequence.ends_with('m') && sequence.chars().all(plain) {
                            out.push_str(&format!("\x1b[{sequence}"));
                        }
                    }
                    // OSC and the like: up to its end.
                    '\x1b' if matches!(chars.peek(), Some(']' | 'P' | '_' | '^' | 'X')) => {
                        while let Some(ch) = chars.next() {
                            if ch == '\x07' || (ch == '\x1b' && chars.next().is_some()) {
                                break;
                            }
                        }
                    }
                    '\x1b' => {
                        chars.next();
                    }
                    '\t' => out.push_str("    "),
                    ch if ch.is_control() => {}
                    ch => out.push(ch),
                }
            }
            out
        })
        .collect()
}

fn strip_sgr(line: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for ch in line.chars() {
        match ch {
            '\x1b' => inside = true,
            'm' if inside => inside = false,
            ch if !inside => out.push(ch),
            _ => {}
        }
    }
    out
}

/// `line` cut to `width` columns, its colours closed.
fn clip(line: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthChar as _;
    let mut out = String::new();
    let mut used = 0;
    let mut inside = false;
    for ch in line.chars() {
        if ch == '\x1b' {
            inside = true;
        }
        if inside {
            out.push(ch);
            inside = ch != 'm';
            continue;
        }
        let cells = ch.width().unwrap_or(0);
        if used + cells > width {
            break;
        }
        used += cells;
        out.push(ch);
    }
    if line.contains('\x1b') {
        out.push_str("\x1b[0m");
    }
    out
}

const WORKFLOWS: &str = "Workflows";

/// `/workflows [list|view <id>|run <name> [args]|stop|resume|save …]`.
pub(crate) fn run_workflows(args: Option<&str>) {
    let args = args.unwrap_or_default().trim();
    let words: Vec<&str> = args.split_whitespace().collect();
    let result = match words.as_slice() {
        [] if screen::pane_open(WORKFLOWS) => {
            screen::close_file_panel();
            Ok(None)
        }
        [] if screen::file_panel_fits() && !workflow::runs().is_empty() => {
            open_workflows();
            Ok(None)
        }
        [] | ["list"] => {
            list_workflows();
            Ok(None)
        }
        ["view", id] => match workflow::find(id) {
            Some(run) => {
                for line in run_lines(&run, 100, usize::MAX) {
                    println!("{line}");
                }
                println!("{}", run.output);
                Ok(None)
            }
            None => Err(format!("no workflow `{id}`")),
        },
        ["run", name, ..] => {
            let rest = args.splitn(3, char::is_whitespace).nth(2).unwrap_or("");
            workflow::start_saved(name, rest.trim()).map(|id| Some(format!("Started {id}.")))
        }
        ["stop", id] => workflow::stop(id).map(|()| Some(format!("Stopping {id}."))),
        ["resume", id] => workflow::resume(id, None).map(|id| Some(format!("Resumed {id}."))),
        ["save", id, name] => workflow::save_as(id, name)
            .map(|path| Some(format!("Saved as {}; run it with /workflows run {name}", path.display()))),
        _ => Err("usage: /workflows [list|view <id>|run <name> [args]|stop <id>|resume <id>|save <id> <name>]".to_string()),
    };
    match result {
        Ok(Some(message)) => println!("{message}"),
        Ok(None) => {}
        Err(error) => eprintln!("{error}"),
    }
    refresh_now();
}

/// `/findings [list|view <id>|clear]`: the engagement's shared findings.
pub(crate) fn run_findings(args: Option<&str>) {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(error) => {
            println!("cannot find the project directory: {error}");
            return;
        }
    };
    let args = args.unwrap_or("").trim();
    let parts: Vec<&str> = args.split_whitespace().collect();
    match parts.as_slice() {
        [] | ["list"] => match runtime::findings::list(&cwd) {
            Ok(items) if items.is_empty() => println!("No findings yet for this project."),
            Ok(items) => {
                println!("Findings  (/findings view <id> | clear)");
                let field = |finding: &serde_json::Value, key: &str| {
                    finding
                        .get(key)
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string()
                };
                for finding in &items {
                    println!(
                        "  {:<16} {:<10} {}  —  {}",
                        field(finding, "id"),
                        field(finding, "status"),
                        field(finding, "target"),
                        field(finding, "title")
                    );
                }
            }
            Err(error) => println!("{error}"),
        },
        ["view", id] => match runtime::findings::get(&cwd, id) {
            Ok(finding) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&finding).unwrap_or_default()
                );
            }
            Err(error) => println!("{error}"),
        },
        ["clear"] => match runtime::findings::clear(&cwd) {
            Ok(count) => println!("Cleared {count} finding(s)."),
            Err(error) => println!("{error}"),
        },
        ["export", rest @ ..] => {
            match runtime::findings::to_sarif(&cwd, "ene", env!("CARGO_PKG_VERSION")) {
                Ok(sarif) => match rest.first() {
                    Some(path) => match std::fs::write(path, &sarif) {
                        Ok(()) => println!("Wrote SARIF to {path}"),
                        Err(error) => println!("{error}"),
                    },
                    None => println!("{sarif}"),
                },
                Err(error) => println!("{error}"),
            }
        }
        _ => println!("usage: /findings [list|view <id>|clear|export [path]]"),
    }
}

fn list_workflows() {
    let runs = workflow::runs();
    if runs.is_empty() {
        println!("No workflows yet. Ask for one (\"review every module with a workflow\").");
    } else {
        println!("Workflows  (/workflows view|stop|resume <id>)");
        let limiter = runtime::agent_limiter::global_agent_limiter();
        let (running, queued) = limiter.counts();
        println!(
            "  agents: {running} running, {queued} queued (max {})",
            limiter.capacity()
        );
        for run in runs.iter().take(20) {
            println!(
                "  {:<10} {:<8} {:>6}  {} agents  {}",
                run.id,
                run.status,
                time(run.seconds()),
                run.agents.len(),
                run.description
            );
        }
    }
    let saved = workflow::saved();
    if !saved.is_empty() {
        println!("Saved  (/workflows run <name>): {}", saved.join(", "));
    }
}

/// Shows the workflows of this folder live beside the conversation.
fn open_workflows() {
    open_live(WORKFLOWS.to_string(), Some(Duration::from_secs(1)), || {
        let here = std::env::current_dir().unwrap_or_default();
        let runs: Vec<Run> = workflow::runs()
            .into_iter()
            .filter(|run| run.cwd == here || run.status == "running")
            .take(5)
            .collect();
        let buttons = runs
            .iter()
            .filter_map(|run| {
                let verb = match run.status.as_str() {
                    "running" => "stop",
                    "stopped" | "failed" => "resume",
                    _ => return None,
                };
                Some(PanelButton {
                    label: format!("{verb} {}", run.id),
                    action: format!("/workflows {verb} {}", run.id),
                })
            })
            .take(3)
            .collect();
        let render: PanelRender = Arc::new(move |width| {
            let mut lines = Vec::new();
            for (index, run) in runs.iter().enumerate() {
                // The newest in full, the others in short.
                let agents = if index == 0 { usize::MAX } else { 6 };
                lines.extend(run_lines(run, width.saturating_sub(2), agents));
                lines.push(String::new());
            }
            lines.into_iter().map(|line| format!(" {line}")).collect()
        });
        (buttons, render)
    });
}

fn time(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    }
}

/// A run as rows: its state, its agents by phase (the last `agents` of
/// them), and the end of its log.
fn run_lines(run: &Run, width: usize, agents: usize) -> Vec<String> {
    let mark = |status: &str| match status {
        "running" => "\x1b[33m●\x1b[0m",
        "done" | "kept" => "\x1b[32m✔\x1b[0m",
        "failed" => "\x1b[31m✘\x1b[0m",
        _ => "\x1b[2m◌\x1b[0m",
    };
    let finished = run
        .agents
        .iter()
        .filter(|agent| matches!(agent.status.as_str(), "done" | "kept"))
        .count();
    let description = clean(&run.description).concat();
    let mut lines = vec![
        format!("{} \x1b[1m{description}\x1b[0m", mark(&run.status)),
        format!(
            "\x1b[2m{} · {} · {finished}/{} agents · {}\x1b[0m",
            run.id,
            run.status,
            run.agents.len(),
            time(run.seconds())
        ),
    ];
    // Agents of parallel pipelines mix their phases: put them together, in
    // the order the phases began.
    let mut phases: Vec<&str> = Vec::new();
    for agent in &run.agents {
        if !phases.contains(&agent.phase.as_str()) {
            phases.push(&agent.phase);
        }
    }
    let skip = run.agents.len().saturating_sub(agents);
    if skip > 0 {
        lines.push(format!("\x1b[2m  … {skip} more\x1b[0m"));
    }
    for phase in phases {
        let mut titled = phase.is_empty();
        for agent in run.agents.iter().skip(skip).filter(|a| a.phase == phase) {
            if !titled {
                lines.push(format!("  \x1b[1m{}\x1b[0m", clean(phase).concat()));
                titled = true;
            }
            let note = match agent.status.as_str() {
                "waiting" => "waiting".to_string(),
                "kept" => "kept".to_string(),
                _ => time(agent.seconds),
            };
            lines.push(format!(
                "  {} {} \x1b[2m{note}\x1b[0m",
                mark(&agent.status),
                clean(&agent.label).concat()
            ));
        }
    }
    for line in run.log.iter().rev().take(5).rev() {
        lines.push(format!("  \x1b[2m{}\x1b[0m", clean(line).concat()));
    }
    lines.iter().map(|line| clip(line, width)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pane_keeps_colours_but_cannot_move_the_cursor() {
        let lines = clean("\x1b[31mred\x1b[0m\x1b[2J\x1b[5;5Hx\n\x1b]0;title\x07a\tb\x1b[?25l");
        assert_eq!(lines, ["\x1b[31mred\x1b[0mx", "a    b"]);
        assert_eq!(clip("\x1b[31mréd wide\x1b[0m", 3), "\x1b[31mréd\x1b[0m");
        assert_eq!(strip_sgr("\x1b[1;31mred\x1b[0m!"), "red!");
    }

    #[test]
    fn a_plugin_program_runs_in_time_and_reports_failure() {
        let pane = Pane {
            plugin: "p@external".to_string(),
            root: std::env::temp_dir(),
            manifest: serde_json::from_value(serde_json::json!({"name": "x", "command": "sh"}))
                .expect("manifest"),
        };
        let run = |script: &str| run_program(&pane, "sh", &["-c".into(), script.into()], 42);
        assert_eq!(run("echo $ENE_PANE $COLUMNS"), "x 40\n");
        assert!(run("echo a; exit 3").contains("exit status: 3"));
        assert!(run_program(&pane, "./no-such-program", &[], 42).contains("No such file"));
    }
}
