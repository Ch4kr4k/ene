//! Keyboard watcher for the time a turn is running: Esc cancels the reply,
//! a line finished with Enter is queued as the next prompt (like Claude
//! Code), and unfinished text is kept as type-ahead for the next prompt.
//!
//! While the watcher runs, a block is drawn right under the output, like
//! Claude Code: an animated activity row (what the agent is doing), then the
//! input box (a rule, the `❯` row with what is being typed, a rule) and the
//! status line (permission mode, model, context, background shells). It
//! follows the output down the screen; see the `live` module for how.
//!
//! The terminal stays in cooked output mode (only echo and line buffering are
//! turned off), so streamed output and Ctrl+C behave exactly as without the
//! watcher. Code that reads the keyboard mid-turn (approval prompts, questions
//! to the user) must hold a [`pause`] guard while it reads.
//!
//! Ported from `KeyListener` in `AzureAiHarness`.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use runtime::HookAbortSignal;

#[cfg(unix)]
mod live;
#[cfg(unix)]
pub mod screen;
pub mod side;
#[cfg(unix)]
mod vt;

/// Full-screen mode is Unix-only; elsewhere these do nothing.
#[cfg(not(unix))]
pub mod screen {
    use super::Scroll;

    pub struct ScreenGuard(());

    #[must_use]
    pub fn enter() -> Option<ScreenGuard> {
        None
    }
    #[must_use]
    pub fn active() -> bool {
        false
    }
    pub fn write_pane(bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        let mut stdout = std::io::stdout();
        stdout.write_all(bytes)?;
        stdout.flush()
    }
    pub fn begin_pane() {}
    pub fn commit_pane() {}
    pub fn clear_pane() {}
    pub fn clear_conversation() {}
    pub fn scroll(_: Scroll) {}
    pub fn wheel(_: Scroll, _: usize, _: usize) {}
    pub type PanelRender = std::sync::Arc<dyn Fn(usize) -> Vec<String> + Send + Sync>;
    pub const SIDE_PANEL_MIN_COLS: usize = 110;
    pub fn set_side_panel(_: &str, _: Option<PanelRender>) {}
    pub fn set_side_panel_closed(_: bool) {}
    #[must_use]
    pub fn side_panel_closed() -> bool {
        false
    }
    #[must_use]
    pub fn conversation_cols() -> Option<usize> {
        None
    }
    #[must_use]
    pub fn side_panel_width() -> Option<usize> {
        None
    }
    #[must_use]
    pub fn side_panel_shown() -> bool {
        false
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Mouse {
        Press { row: usize, col: usize },
        Drag { row: usize, col: usize },
        Release { row: usize, col: usize },
        Move { row: usize, col: usize },
    }
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Target {
        Link(String),
        File(std::path::PathBuf, Option<usize>),
        Image(u32),
    }
    #[derive(Debug, Clone, Default)]
    pub struct ViewerContent {
        pub setup: Vec<u8>,
        pub rows: Vec<String>,
    }
    pub type ViewerRender = std::sync::Arc<dyn Fn(usize, usize) -> ViewerContent + Send + Sync>;
    pub fn wheel_sideways(_: isize, _: usize, _: usize) {}
    pub fn open_file_panel(_: &str, _: usize, _: PanelRender) {}
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct PanelButton {
        pub label: String,
        pub action: String,
    }
    pub fn open_pane(_: &str, _: Vec<PanelButton>, _: PanelRender) {}
    pub fn update_pane(_: &str, _: Vec<PanelButton>, _: PanelRender) -> bool {
        false
    }
    #[must_use]
    pub fn pane_open(_: &str) -> bool {
        false
    }
    pub(super) fn scroll_side_pane(_: Scroll) {}
    pub fn close_file_panel() -> bool {
        false
    }
    #[must_use]
    pub fn file_panel_fits() -> bool {
        false
    }
    pub fn open_viewer(_: &str, _: usize, _: ViewerRender) {}
    pub fn close_viewer() -> bool {
        false
    }
    pub fn show_notice(_: &str) {}
    pub fn set_open_handler(_: fn(Target)) {}
    pub fn mouse(_: Mouse) {}
    #[must_use]
    pub fn pane_row(_: usize) -> Option<usize> {
        None
    }
    pub fn set_copy_handler(_: fn(&str) -> bool) {}
    pub fn focus_write(_: &[u8]) {}
    pub fn set_focus(_: bool) {}
    #[must_use]
    pub fn focus() -> bool {
        false
    }
    pub fn open_tasks_view(_: Option<&str>) -> bool {
        false
    }
    pub fn close_tasks_view() {}
    #[must_use]
    pub fn tasks_view_open() -> bool {
        false
    }
    pub fn tasks_view_step(_: isize) {}
    pub fn fold_begin() {}
    pub fn fold_begin_live() {}
    pub fn fold_drop_live() {}
    pub fn fold_keep() {}
    pub fn fold_full() {}
    pub fn fold_end() {}
    pub fn toggle_all_folds() {}
}

/// Moves the conversation in full-screen mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scroll {
    /// Back (older) by this many rows.
    Up(usize),
    /// Forward (newer) by this many rows.
    Down(usize),
    PageUp,
    PageDown,
    Top,
    /// Back to the end; new output is followed again.
    Bottom,
}

/// Set while a watcher thread is running.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Asks the watcher to stop reading (see [`pause`]).
static PAUSED: AtomicBool = AtomicBool::new(false);
/// Set by the watcher once it has stopped reading after [`PAUSED`].
static PARKED: AtomicBool = AtomicBool::new(false);
static TYPE_AHEAD: Mutex<TypeAhead> = Mutex::new(TypeAhead::new());

/// The slash commands and their descriptions, for the `/` menu while
/// typing during a turn (see [`set_command_menu`]).
static COMMAND_MENU: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Rows of the `/` menu shown at once.
const MENU_ROWS: usize = 5;

/// The commands the `/` menu offers while typing during a turn, as (name
/// without the slash, description), in the order to list them.
pub fn set_command_menu(commands: Vec<(String, String)>) {
    *COMMAND_MENU.lock().unwrap_or_else(|e| e.into_inner()) = commands;
}

/// The commands matching `text` (a `/` and part of a name, nothing after
/// it): exact name first, then names starting with it, then containing it.
fn menu_matches(text: &str, commands: &[(String, String)]) -> Vec<usize> {
    let Some(query) = text
        .strip_prefix('/')
        .filter(|query| !query.contains(char::is_whitespace))
    else {
        return Vec::new();
    };
    let query = query.to_ascii_lowercase();
    let mut ranked: Vec<(u8, usize)> = commands
        .iter()
        .enumerate()
        .filter_map(|(index, (name, _))| {
            let name = name.to_ascii_lowercase();
            let rank = if name == query {
                0
            } else if name.starts_with(&query) {
                1
            } else if name.contains(&query) {
                2
            } else {
                return None;
            };
            Some((rank, index))
        })
        .collect();
    ranked.sort_unstable();
    ranked.into_iter().map(|(_, index)| index).collect()
}

/// One row of the `/` menu, as Claude Code draws it: `❯` before the chosen
/// command and the descriptions in one column.
#[must_use]
pub fn menu_row(name: &str, description: &str, chosen: bool) -> String {
    let pointer = if chosen { "❯" } else { " " };
    format!("  {pointer} {:<27} {description}", format!("/{name}"))
}

/// The colour of the chosen menu row, prompts and inline code.
pub const ACCENT_SGR: &str = "\x1b[38;2;177;185;249m";
/// The colour of secondary text.
pub const DIM_SGR: &str = "\x1b[38;5;248m";

/// The `/` menu's rows over the input box, `width` columns wide.
fn menu_rows(width: usize) -> Vec<String> {
    let commands = COMMAND_MENU.lock().unwrap_or_else(|e| e.into_inner());
    let (matches, selected) = TYPE_AHEAD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .menu(&commands);
    if matches.is_empty() || width < 20 {
        return Vec::new();
    }
    let top = selected.saturating_sub(MENU_ROWS - 1);
    matches[top..(top + MENU_ROWS).min(matches.len())]
        .iter()
        .enumerate()
        .map(|(offset, &index)| {
            let (name, description) = &commands[index];
            let chosen = top + offset == selected;
            let line: String = menu_row(name, description, chosen)
                .chars()
                .take(width)
                .collect();
            let style = if chosen { ACCENT_SGR } else { DIM_SGR };
            format!("{style}{line}\x1b[0m")
        })
        .collect()
}

/// Esc with the `/` menu open closes it; returns whether it was open.
fn close_command_menu() -> bool {
    let commands = COMMAND_MENU.lock().unwrap_or_else(|e| e.into_inner());
    let mut type_ahead = TYPE_AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    if type_ahead.menu(&commands).0.is_empty() {
        return false;
    }
    type_ahead.menu_closed_for = Some(type_ahead.text.clone());
    true
}

/// Text typed during a turn and where its cursor is.
struct TypeAhead {
    text: String,
    /// Cursor position in chars, `0..=text.chars().count()`.
    cursor: usize,
    /// The `/` menu's selected row, and the text it was chosen for (a
    /// different text starts again at the top).
    menu_index: usize,
    menu_for: String,
    /// The text the menu was closed for with Esc.
    menu_closed_for: Option<String>,
}

impl TypeAhead {
    const fn new() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            menu_index: 0,
            menu_for: String::new(),
            menu_closed_for: None,
        }
    }

    /// The `/` menu for what is typed: indexes into `commands`, best first,
    /// and the selected one's position. Empty while no menu shows.
    fn menu(&mut self, commands: &[(String, String)]) -> (Vec<usize>, usize) {
        if self.menu_closed_for.as_ref() == Some(&self.text) {
            return (Vec::new(), 0);
        }
        self.menu_closed_for = None;
        let matches = menu_matches(&self.text, commands);
        if self.menu_for != self.text {
            self.menu_for.clone_from(&self.text);
            self.menu_index = 0;
        }
        self.menu_index = self.menu_index.min(matches.len().saturating_sub(1));
        (matches, self.menu_index)
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// Byte offset of char position `pos`.
    fn byte_at(&self, pos: usize) -> usize {
        self.text
            .char_indices()
            .nth(pos)
            .map_or(self.text.len(), |(index, _)| index)
    }

    fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }
}
/// Prompts submitted with Enter while a turn was running, oldest first.
static QUEUED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Set once something other than the key watcher (ene desktop's agent)
/// queues prompts for the running turn.
static EXTERNAL_QUEUE: AtomicBool = AtomicBool::new(false);
/// Answers `/btw` typed during a turn right away (set by the CLI); without
/// it the question waits in the queue until the turn ends.
static SIDE_QUESTION_HANDLER: OnceLock<fn(String)> = OnceLock::new();
/// Runs a slash command typed during a turn; see [`set_command_handler`].
static COMMAND_HANDLER: OnceLock<fn(&str) -> bool> = OnceLock::new();
/// Slash commands typed during a turn, for the watcher to run once it has
/// let go of the type-ahead.
static TYPED_COMMANDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// `/btw` questions being answered while the turn runs.
static SIDE_PENDING: AtomicUsize = AtomicUsize::new(0);
/// Answered `/btw` questions waiting to be printed: (question, answer).
static SIDE_ANSWERS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static ACTIVITY: Mutex<Option<Activity>> = Mutex::new(None);
/// SGR sequence for the spinner and label (set from the CLI theme).
static ACTIVITY_COLOR: Mutex<String> = Mutex::new(String::new());
/// What the status line under the input box shows (set by the CLI).
static FOOTER: Mutex<Option<FooterStatus>> = Mutex::new(None);
/// Rows one mouse-wheel step scrolls the conversation.
pub const WHEEL_ROWS: usize = 3;

static WHEEL_STEP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(WHEEL_ROWS);

/// Rows one mouse-wheel step scrolls (`/scroll-speed`; default [`WHEEL_ROWS`]).
#[must_use]
pub fn wheel_rows() -> usize {
    WHEEL_STEP.load(Ordering::Relaxed)
}

/// Sets the rows one wheel step scrolls (1 to 20).
pub fn set_wheel_rows(rows: usize) {
    WHEEL_STEP.store(rows.clamp(1, 20), Ordering::Relaxed);
}
/// Shift+Tab presses during the current turn. The running turn keeps its
/// permission mode; the CLI applies the presses when the turn ends.
static MODE_PRESSES: AtomicU32 = AtomicU32::new(0);
/// The presses in MODE_PRESSES were made at the idle prompt, not during a
/// turn: they apply as soon as the prompt returns, so the footer shows the new
/// mode without "(after this reply)".
static MODE_PRESSES_IDLE: AtomicBool = AtomicBool::new(false);
/// Reads the terminal size as `(rows, cols)`; set by the CLI. Without it the
/// block is laid out for 80 columns.
static SIZE_PROBE: OnceLock<SizeProbe> = OnceLock::new();
/// Returns the terminal size as `(rows, cols)`.
pub type SizeProbe = fn() -> Option<(u16, u16)>;
/// Text counts as streaming while chunks arrived this recently.
const STREAMING_WINDOW: Duration = Duration::from_millis(1500);
/// After this much silence mid-reply, the activity row says why it may be quiet.
const SILENCE_NOTE_AFTER: Duration = Duration::from_secs(20);
/// Claude Code-style spinner, played forwards then backwards.
/// None that terminals draw as an emoji (`✳`, `✴`): two cells wide and in
/// its own colours.
const SPINNER_FRAMES: &[&str] = &["·", "✢", "✱", "✶", "✻", "✽"];
const SPINNER_FRAME_MS: u128 = 120;
/// The activity row's verb, picked once per turn (Claude Code style).
const VERBS: &[&str] = &[
    "Pondering",
    "Spelunking",
    "Tinkering",
    "Noodling",
    "Percolating",
    "Ruminating",
    "Crafting",
    "Conjuring",
    "Mulling",
    "Brewing",
    "Cogitating",
    "Wrangling",
    "Untangling",
    "Forging",
    "Scheming",
    "Deliberating",
    "Hatching",
    "Whirring",
];

/// The status line under the input box: the permission mode (coloured, e.g.
/// `⏵⏵ auto mode on`) followed by plain details (model, context use).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FooterStatus {
    pub mode: String,
    /// SGR sequence for `mode`; empty for no colour.
    pub mode_sgr: String,
    /// Shown at the right edge.
    pub details: Vec<String>,
    /// The reasoning effort (one of [`EFFORTS`]); empty for the model's
    /// own.
    pub effort: String,
    /// Shift+Up/Down cannot change the effort (`lockedEffortLevel`).
    pub effort_locked: bool,
    /// The mode and its SGR after one, two, ... Shift+Tab presses, shown
    /// while presses made during a turn wait for the turn to end.
    pub cycle: Vec<(String, String)>,
}

/// Reasoning efforts, lowest first.
pub const EFFORTS: [&str; 5] = api::EFFORT_LEVELS;

/// Shift+Up presses less Shift+Down presses that were not applied yet.
static EFFORT_STEPS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The effort `steps` above (below, when negative) `effort`; the model's own
/// effort counts as medium.
#[must_use]
pub fn effort_after(effort: &str, steps: i32) -> String {
    if steps == 0 {
        return effort.to_string();
    }
    let at = EFFORTS.iter().position(|known| *known == effort);
    let at = i32::try_from(at.unwrap_or(1)).unwrap_or(1);
    let last = EFFORTS.len() - 1;
    EFFORTS[usize::try_from(at.saturating_add(steps))
        .unwrap_or(0)
        .min(last)]
    .to_string()
}

/// Shift+Up (`1`) or Shift+Down (`-1`): the status line shows the new effort
/// at once; the session takes it with [`take_effort_steps`].
pub fn note_effort_step(step: i32) {
    let footer = FOOTER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default();
    if footer.effort_locked {
        return;
    }
    let steps = EFFORT_STEPS.load(Ordering::SeqCst);
    // Presses past the last effort are not saved up.
    if effort_after(&footer.effort, steps + step) != effort_after(&footer.effort, steps) {
        EFFORT_STEPS.store(steps + step, Ordering::SeqCst);
    }
}

/// The effort steps made since the last call.
#[must_use]
pub fn take_effort_steps() -> i32 {
    EFFORT_STEPS.swap(0, Ordering::SeqCst)
}

/// How the status line shows an effort.
fn effort_label(effort: &str) -> Option<String> {
    let mark = match effort {
        "low" => "○",
        "medium" => "◐",
        "high" => "●",
        "xhigh" => "◉",
        "max" => "◆",
        _ => return None,
    };
    Some(format!("{mark} {effort} · /effort"))
}

/// Child agent threads running on the asynchronous engine, shown in the
/// status line next to background shells.
static LIVE_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Sets how many child agent threads are running (0 hides the count).
pub fn set_live_threads(threads: usize) {
    LIVE_THREADS.store(threads, Ordering::SeqCst);
}

/// Sets what the status line shows, idle and during a turn.
pub fn set_footer_status(status: FooterStatus) {
    *FOOTER.lock().unwrap_or_else(|e| e.into_inner()) = Some(status);
}

/// The status line for a terminal `width` columns wide, with the number of
/// running background shells added, cut to fit (details go first).
#[must_use]
pub fn footer_status_line(width: usize, colored: bool) -> String {
    footer_line(width, colored, false)
}

fn footer_line(width: usize, colored: bool, in_turn: bool) -> String {
    let footer = FOOTER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default();
    let mut details = Vec::new();
    if in_turn {
        details.push("esc to interrupt".to_string());
    }
    let mut right = footer.details.clone();
    let effort = effort_after(&footer.effort, EFFORT_STEPS.load(Ordering::SeqCst));
    if let Some(label) = effort_label(&effort) {
        right.insert(0, label);
    }
    let presses = MODE_PRESSES.load(Ordering::SeqCst) as usize;
    let (mode, mode_sgr) = if presses > 0 && !footer.cycle.is_empty() {
        let (mode, sgr) = &footer.cycle[(presses - 1) % footer.cycle.len()];
        if MODE_PRESSES_IDLE.load(Ordering::SeqCst) {
            (format!("{mode} (shift+tab to cycle)"), sgr.clone())
        } else {
            (format!("{mode} (after this reply)"), sgr.clone())
        }
    } else {
        (footer.mode.clone(), footer.mode_sgr.clone())
    };
    let shells = runtime::global_background_jobs().running_ids().len();
    if shells > 0 {
        details.push(format!(
            "{shells} shell{}",
            if shells == 1 { "" } else { "s" }
        ));
    }
    let threads = LIVE_THREADS.load(Ordering::SeqCst);
    if threads > 0 {
        details.push(format!(
            "{threads} thread{}",
            if threads == 1 { "" } else { "s" }
        ));
    }
    compose_footer(&mode, &mode_sgr, &details, &right, width, colored)
}

fn compose_footer(
    mode: &str,
    mode_sgr: &str,
    details: &[String],
    right: &[String],
    width: usize,
    colored: bool,
) -> String {
    let room = width.saturating_sub(3);
    let mode: String = mode.chars().take(room).collect();
    let mut used = mode.chars().count();
    let mut rest = String::new();
    for detail in details {
        let piece = if used == 0 {
            detail.clone()
        } else {
            format!(" · {detail}")
        };
        if used + piece.chars().count() > room {
            break;
        }
        used += piece.chars().count();
        rest.push_str(&piece);
    }
    // The right side gives up its last pieces first.
    let mut pieces = right;
    let right = loop {
        let text = pieces.join(" · ");
        if text.is_empty() || used + 2 + text.chars().count() <= room {
            break text;
        }
        pieces = &pieces[..pieces.len() - 1];
    };
    if !right.is_empty() {
        let gap = room - used - right.chars().count();
        rest.push_str(&" ".repeat(gap));
        rest.push_str(&right);
    }
    if !colored {
        return format!("  {mode}{rest}");
    }
    let mode = if mode_sgr.is_empty() {
        mode
    } else {
        format!("{mode_sgr}{mode}\x1b[0m")
    };
    format!("  {mode}{DIM_SGR}{rest}\x1b[0m")
}

/// A dim horizontal rule across the terminal.
#[must_use]
pub fn rule_line(width: usize, colored: bool) -> String {
    let rule = "─".repeat(width.clamp(10, 400));
    if colored {
        format!("\x1b[{}m{rule}\x1b[0m", prompt_color_sgr())
    } else {
        rule
    }
}

/// The colors `/color` offers for the input box, as (name, 256-color SGR).
pub const PROMPT_COLORS: &[(&str, &str)] = &[
    ("red", "38;5;203"),
    ("blue", "38;5;75"),
    ("green", "38;5;114"),
    ("yellow", "38;5;221"),
    ("purple", "38;5;141"),
    ("orange", "38;5;215"),
    ("pink", "38;5;211"),
    ("cyan", "38;5;80"),
    ("gray", "38;2;136;136;136"),
];
/// The input box color when none is chosen.
pub const DEFAULT_PROMPT_COLOR: &str = "gray";

/// Index into [`PROMPT_COLORS`] of the session's input box color.
static PROMPT_COLOR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(8);

/// Sets the input box color (`/color`); `false` for an unknown name.
pub fn set_prompt_color(name: &str) -> bool {
    let wanted = if name.eq_ignore_ascii_case("default") {
        DEFAULT_PROMPT_COLOR
    } else {
        name
    };
    match PROMPT_COLORS
        .iter()
        .position(|(known, _)| known.eq_ignore_ascii_case(wanted))
    {
        Some(index) => {
            PROMPT_COLOR.store(index, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

/// The input box color's name.
#[must_use]
pub fn prompt_color_name() -> &'static str {
    PROMPT_COLORS[PROMPT_COLOR.load(Ordering::Relaxed) % PROMPT_COLORS.len()].0
}

/// The SGR parameters of the input box color (rules and the `❯`).
#[must_use]
pub fn prompt_color_sgr() -> &'static str {
    PROMPT_COLORS[PROMPT_COLOR.load(Ordering::Relaxed) % PROMPT_COLORS.len()].1
}

/// The style of the `❯`: plain with the default color, else bold in the
/// session's.
#[must_use]
pub fn prompt_mark_sgr() -> String {
    if prompt_color_name() == DEFAULT_PROMPT_COLOR {
        "\x1b[39m".to_string()
    } else {
        format!("\x1b[1;{}m", prompt_color_sgr())
    }
}

fn pick_verb(now: Instant) -> &'static str {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos() as usize)
        ^ (now.elapsed().subsec_nanos() as usize);
    VERBS[seed % VERBS.len()]
}

/// What the agent is doing during the current turn.
#[derive(Debug, Clone)]
struct Activity {
    turn_started: Instant,
    /// The turn's verb, e.g. `Spelunking`.
    verb: &'static str,
    /// Set while a tool runs (or the model is streaming a tool call):
    /// the whole activity label, e.g. `Running bash · cargo test`.
    tool: Option<RunningTool>,
    /// Whether the current model request has produced visible text.
    request_output: bool,
    last_text: Option<Instant>,
    last_reasoning: Option<Instant>,
    /// Characters received from the model this turn (text and reasoning).
    chars: usize,
    /// How far a local server has read this request's prompt (done, total).
    prompt_progress: Option<(u64, u64)>,
}

/// How long a tool runs before its rows show: most finish sooner, and rows
/// that come and go at once only flicker and push the conversation around.
const TOOL_ROWS_AFTER: Duration = Duration::from_millis(500);
/// How long its rows stay at least, once they show.
const TOOL_ROWS_FOR: Duration = Duration::from_millis(700);
/// How long a single tool call runs before the activity row flags how long it
/// has been waiting — the signal that a call (often an MCP request to a server
/// that has stopped responding) may be wedged, rather than a silent hang.
const WAITING_NOTE_AFTER: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
struct RunningTool {
    label: String,
    /// When the tool started, to show how long it has been running once that
    /// crosses [`WAITING_NOTE_AFTER`] — the signal that a call (often an MCP
    /// request) may be wedged.
    started: Instant,
    /// When its rows show.
    rows_from: Instant,
    ended: bool,
}

impl RunningTool {
    fn rows_visible(&self, now: Instant) -> bool {
        now >= self.rows_from && (!self.ended || now < self.rows_from + TOOL_ROWS_FOR)
    }
}

impl Activity {
    fn begin_tool(&mut self, label: &str, now: Instant) {
        // Rows on screen go straight over to the next tool.
        let rows_from = self
            .tool
            .as_ref()
            .filter(|tool| tool.rows_visible(now))
            .map_or(now + TOOL_ROWS_AFTER, |tool| tool.rows_from);
        self.tool = Some(RunningTool {
            label: label.to_string(),
            started: now,
            rows_from,
            ended: false,
        });
    }

    fn end_tool(&mut self, now: Instant) {
        self.tool = self.tool.take().filter(|tool| tool.rows_visible(now));
        if let Some(tool) = &mut self.tool {
            tool.ended = true;
        }
    }

    /// The label of the tool that runs now.
    fn running(&self) -> Option<&str> {
        let tool = self.tool.as_ref().filter(|tool| !tool.ended)?;
        Some(&tool.label)
    }

    fn new(now: Instant) -> Self {
        Self {
            turn_started: now,
            verb: pick_verb(now),
            tool: None,
            request_output: false,
            last_text: None,
            last_reasoning: None,
            chars: 0,
            prompt_progress: None,
        }
    }

    /// The label and an optional note, e.g. `("Working", Some("silent 45s …"))`.
    fn label(&self, now: Instant) -> (String, Option<String>) {
        if let Some(tool) = self.running() {
            return (tool.to_string(), None);
        }
        let recent = |at: Option<Instant>| at.is_some_and(|at| now - at < STREAMING_WINDOW);
        if recent(self.last_text) {
            return ("Writing".to_string(), None);
        }
        if let (false, Some((done, total))) = (self.request_output, self.prompt_progress) {
            if total > 0 && done < total {
                return (format!("Reading the prompt {}%", done * 100 / total), None);
            }
        }
        if recent(self.last_reasoning) || !self.request_output {
            return ("Thinking".to_string(), None);
        }
        let last = self.last_text.into_iter().chain(self.last_reasoning).max();
        let silent = last.map_or(Duration::ZERO, |at| now - at);
        let note = (silent >= SILENCE_NOTE_AFTER).then(|| {
            format!(
                "silent {} · the model may be writing a file",
                format_duration(silent)
            )
        });
        ("Working".to_string(), note)
    }

    /// The activity row, without colours: the turn's verb, then elapsed
    /// time, tokens received and what the model is doing, e.g. `Spelunking…`
    /// and `36s · ↓ 2.5k tokens · thinking`.
    fn render(&self, now: Instant) -> (String, String) {
        let (label, note) = self.label(now);
        let mut details = vec![format_duration(now - self.turn_started)];
        let tokens = runtime::tokens::text(self.chars);
        if tokens > 0 {
            details.push(format!("↓ {} tokens", format_count(tokens)));
        }
        if let Some(tool) = self.tool.as_ref().filter(|tool| !tool.ended) {
            let waited = now.saturating_duration_since(tool.started);
            if waited >= WAITING_NOTE_AFTER {
                details.push(format!("waiting {}", format_duration(waited)));
            }
        }
        if self.running().is_none() && (label == "Thinking" || label.starts_with("Reading")) {
            details.push(label.to_lowercase());
        }
        if let Some(note) = note {
            details.push(note);
        }
        (format!("{}…", self.verb), details.join(" · "))
    }

    /// The running tool, over the activity row: what it does and, marked
    /// with `⎿`, its command, file or pattern.
    fn tool_rows(&self, width: usize, now: Instant) -> Vec<String> {
        let Some(tool) = self.tool.as_ref().filter(|tool| tool.rows_visible(now)) else {
            return Vec::new();
        };
        let cut = |text: &str, room: usize| -> String {
            if text.chars().count() <= room {
                return text.to_string();
            }
            let mut cut: String = text.chars().take(room.saturating_sub(1)).collect();
            cut.push('…');
            cut
        };
        let mut lines = tool.label.lines();
        let headline = lines.next().unwrap_or_default();
        let mut rows = vec![if let Some(call) = headline.strip_prefix("● ") {
            format!("{DIM_SGR}●\x1b[0m {}", cut(call, width.saturating_sub(2)))
        } else {
            format!("  {}", cut(headline, width.saturating_sub(2)))
        }];
        if let Some(detail) = lines.next() {
            rows.push(format!(
                "{DIM_SGR}  ⎿  {}\x1b[0m",
                cut(detail, width.saturating_sub(5))
            ));
        }
        rows.push(String::new());
        rows
    }
}

/// Shortens the label and details to fit `width` columns after the margin
/// and spinner: the label (cut with `…` if needed) first, then as many
/// details as fit.
fn fit_activity(label: &str, details: &str, width: usize) -> (String, String) {
    let room = width.saturating_sub(4);
    let label = if label.chars().count() > room {
        let mut cut = label
            .chars()
            .take(room.saturating_sub(1))
            .collect::<String>();
        cut.push('…');
        cut
    } else {
        label.to_string()
    };
    // " (" + ")" around the details.
    let left = room.saturating_sub(label.chars().count() + 3);
    let details = if left < 4 {
        String::new()
    } else {
        details.chars().take(left).collect()
    };
    (label, details)
}

fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

fn format_count(count: usize) -> String {
    if count < 1000 {
        count.to_string()
    } else {
        #[allow(clippy::cast_precision_loss)]
        let thousands = count as f64 / 1000.0;
        format!("{thousands:.1}k")
    }
}

fn spinner_frame(elapsed: Duration) -> &'static str {
    let cycle = 2 * SPINNER_FRAMES.len() - 2;
    #[allow(clippy::cast_possible_truncation)]
    let step = (elapsed.as_millis() / SPINNER_FRAME_MS) as usize % cycle;
    let index = if step < SPINNER_FRAMES.len() {
        step
    } else {
        cycle - step
    };
    SPINNER_FRAMES[index]
}

fn with_activity(update: impl FnOnce(&mut Activity)) {
    let mut activity = ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(activity) = activity.as_mut() {
        update(activity);
    }
}

/// Colours the activity row's spinner and label (an SGR escape sequence);
/// empty for no colour.
pub fn set_activity_color(sgr: &str) {
    *ACTIVITY_COLOR.lock().unwrap_or_else(|e| e.into_inner()) = sgr.to_string();
}

/// Whether the activity row is on screen, so callers can skip their own
/// inline "thinking" animation.
#[must_use]
pub fn status_rows_active() -> bool {
    #[cfg(unix)]
    {
        live::active() || screen::active()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Whether stdout is a terminal. During a turn stdout goes through a pipe to
/// the block under the output, but it still ends up on the terminal; check
/// this instead of `io::stdout().is_terminal()`.
#[must_use]
pub fn stdout_is_terminal() -> bool {
    status_rows_active() || std::io::IsTerminal::is_terminal(&std::io::stdout())
}

/// A new model request started: the agent is thinking until output arrives.
pub fn begin_model_request() {
    // A Ctrl+Enter during a tool step was for that step: its messages are
    // passed before this request, which is not cut off for them.
    clear_send_now();
    with_activity(|activity| {
        activity.end_tool(Instant::now());
        activity.request_output = false;
        activity.last_text = None;
        activity.last_reasoning = None;
        activity.prompt_progress = None;
    });
}

/// A local server has read `done` of the request's `total` prompt tokens.
pub fn note_prompt_progress(done: u64, total: u64) {
    with_activity(|activity| activity.prompt_progress = Some((done, total)));
}

/// Visible reply text arrived.
pub fn note_text(chars: usize) {
    with_activity(|activity| {
        activity.request_output = true;
        activity.last_text = Some(Instant::now());
        activity.chars += chars;
    });
}

/// Reasoning ("thinking") text arrived.
pub fn note_reasoning(chars: usize) {
    with_activity(|activity| {
        activity.request_output = true;
        activity.last_reasoning = Some(Instant::now());
        activity.chars += chars;
    });
}

/// Shows `label` (e.g. `Running bash · cargo test`) until [`end_tool`].
pub fn begin_tool(label: &str) {
    with_activity(|activity| activity.begin_tool(label, Instant::now()));
    draw_status_line();
}

/// The tool finished; the model is next.
pub fn end_tool() {
    with_activity(|activity| activity.end_tool(Instant::now()));
}

/// Sets how the footer reads the terminal size, so it can follow resizes.
pub fn set_terminal_size_probe(probe: SizeProbe) {
    let _ = SIZE_PROBE.set(probe);
}

/// The terminal's size as `(rows, cols)`, when known.
fn terminal_size() -> Option<(u16, u16)> {
    SIZE_PROBE.get().and_then(|probe| probe())
}

/// The terminal's width in columns (80 when unknown).
fn terminal_cols() -> usize {
    SIZE_PROBE
        .get()
        .and_then(|probe| probe())
        .map_or(80, |(_, cols)| usize::from(cols))
}

/// Takes the Shift+Tab presses made during the last turn.
#[must_use]
pub fn take_mode_presses() -> u32 {
    MODE_PRESSES_IDLE.store(false, Ordering::SeqCst);
    MODE_PRESSES.swap(0, Ordering::SeqCst)
}

/// Shift+Tab at the idle prompt: counted like a press during a turn, so the
/// line editor only redraws its status line; the REPL applies the presses
/// when the prompt returns ([`take_mode_presses`]).
pub fn note_idle_mode_press() {
    MODE_PRESSES_IDLE.store(true, Ordering::SeqCst);
    MODE_PRESSES.fetch_add(1, Ordering::SeqCst);
}

/// Takes the unfinished text typed while the last turn was running.
#[must_use]
pub fn take_type_ahead() -> String {
    TYPE_AHEAD.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Takes the oldest prompt queued with Enter during a turn.
#[must_use]
pub fn take_queued() -> Option<String> {
    let mut queued = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
    (!queued.is_empty()).then(|| queued.remove(0))
}

/// Sends `text` as if it was typed and Enter pressed (a pane's button):
/// at the idle prompt it runs next, during a turn it goes to the model, or
/// runs when it is a slash command.
pub fn submit(text: &str) {
    let line = text.trim().to_string();
    if ACTIVE.load(Ordering::SeqCst) && COMMAND_HANDLER.get().is_some() && is_slash_command(&line) {
        TYPED_COMMANDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(line);
        run_typed_commands();
        return;
    }
    QUEUED.lock().unwrap_or_else(|e| e.into_inner()).push(line);
    if ACTIVE.load(Ordering::SeqCst) {
        draw_status_line();
    }
}

/// How many prompts are waiting to run.
#[must_use]
pub fn queued_count() -> usize {
    QUEUED.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Takes every queued prompt so the running turn can pass it to the model
/// before its next step. Empty unless a watcher is running (interactive
/// REPL turns only), so other callers of the conversation loop are unaffected.
#[must_use]
pub fn take_queued_for_running_turn() -> Vec<String> {
    if !ACTIVE.load(Ordering::SeqCst) && !EXTERNAL_QUEUE.load(Ordering::SeqCst) {
        return Vec::new();
    }
    #[cfg(test)]
    if !simulating_here() {
        return Vec::new();
    }
    let mut all = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
    // A `/btw` side question is not for the running task: it stays queued
    // and is answered on its own when the turn ends. So does a message with
    // an image.
    let (side, queued): (Vec<String>, Vec<String>) = std::mem::take(&mut *all)
        .into_iter()
        .partition(|line| waits_for_turn_end(line));
    *all = side;
    drop(all);
    if !queued.is_empty() {
        draw_status_line();
    }
    queued
}

/// Queues `text` for the running turn from outside the terminal (ene
/// desktop): it reaches the model before its next step, like a line typed
/// with Enter during a REPL turn.
pub fn queue_for_running_turn(text: &str) {
    EXTERNAL_QUEUE.store(true, Ordering::SeqCst);
    QUEUED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(text.trim().to_string());
}

/// Lets `/btw` typed during a turn be answered at once by `handler`
/// (which gets the question and must return quickly, answering on its own
/// thread and handing the answer to [`push_side_answer`]), like Claude Code.
pub fn set_side_question_handler(handler: fn(String)) {
    let _ = SIDE_QUESTION_HANDLER.set(handler);
}

/// Lets slash commands typed during a turn run at once, like Claude Code:
/// `handler` runs the ones that can (it gets the line, on the key watcher's
/// thread, so it must be quick) and returns false for the ones that must
/// wait for the turn to end. Those stay queued, run as commands when the
/// turn ends, and are never passed to the model.
pub fn set_command_handler(handler: fn(&str) -> bool) {
    let _ = COMMAND_HANDLER.set(handler);
}

/// How the token for an image pasted into the prompt starts (`[Image #1]`).
pub const IMAGE_TOKEN_START: &str = "[Image #";

/// What a paste during a turn puts into the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pasted {
    /// The token that stands for an attached image.
    Image(String),
    Text(String),
}

type PasteHandler = fn(Option<&str>) -> Result<Pasted, String>;

static PASTE_HANDLER: OnceLock<PasteHandler> = OnceLock::new();

/// Sets what a paste during a turn stands for: `handler` gets the text the
/// terminal pasted, or `None` for Ctrl+V (it then reads the clipboard), and
/// returns what to insert or why there is nothing. A message with an image
/// waits for the turn to end, because the running turn takes only text.
pub fn set_paste_handler(handler: PasteHandler) {
    let _ = PASTE_HANDLER.set(handler);
}

/// The popup for what is typed, the cursor's position in it (in chars) and
/// the window's width.
type PromptPopupHandler = fn(&str, usize, usize) -> Option<screen::Popup>;

static PROMPT_POPUP_HANDLER: OnceLock<PromptPopupHandler> = OnceLock::new();

/// Shows a popup over the input box during a turn, as the prompt does: the
/// image whose token the cursor is on.
pub fn set_prompt_popup_handler(handler: PromptPopupHandler) {
    let _ = PROMPT_POPUP_HANDLER.set(handler);
}

/// Shows the popup for what is typed now, or none.
fn update_prompt_popup() {
    let Some(handler) = PROMPT_POPUP_HANDLER.get().filter(|_| screen::active()) else {
        return;
    };
    let popup = {
        let type_ahead = TYPE_AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        type_ahead
            .text
            .contains(IMAGE_TOKEN_START)
            .then(|| (type_ahead.text.clone(), type_ahead.cursor))
    };
    screen::set_popup(popup.and_then(|(text, cursor)| handler(&text, cursor, terminal_cols())));
}

/// Whether a queued line is not for the running turn.
fn waits_for_turn_end(line: &str) -> bool {
    is_btw(line)
        || line.contains(IMAGE_TOKEN_START)
        || (COMMAND_HANDLER.get().is_some() && is_slash_command(line))
}

/// Puts a paste into what is being typed: `text` as the terminal sent it, or
/// the clipboard for Ctrl+V (`None`). Pasted line breaks stay in the text;
/// they never send it.
fn paste(text: Option<&str>) {
    // A `!shell` or `/command` line wants an image's path, not the image.
    let as_typed = text.filter(|text| {
        !text.is_empty()
            && TYPE_AHEAD
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .text
                .starts_with(['!', '/'])
    });
    let pasted = match (as_typed, PASTE_HANDLER.get()) {
        (None, Some(handler)) if !side::focused() || text.is_none() => {
            // No lock is held: reading the clipboard takes a moment.
            handler(text.filter(|text| !text.is_empty()))
        }
        _ => Ok(Pasted::Text(text.unwrap_or_default().to_string())),
    };
    match pasted {
        Ok(pasted) => insert_pasted(&pasted),
        Err(reason) => screen::show_notice(&reason),
    }
}

fn insert_pasted(pasted: &Pasted) {
    let text: String = match pasted {
        Pasted::Image(token) => format!("{token} "),
        Pasted::Text(text) => text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
            .collect(),
    };
    if side::focused() {
        for ch in text.chars() {
            side::key(if ch.is_control() { ' ' } else { ch });
        }
        return;
    }
    let mut type_ahead = TYPE_AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    let at = type_ahead.byte_at(type_ahead.cursor);
    type_ahead.text.insert_str(at, &text);
    type_ahead.cursor += text.chars().count();
}

/// Whether `line` is a slash command (`/name …`), not a path or a message.
fn is_slash_command(line: &str) -> bool {
    let name = line.split_whitespace().next().unwrap_or_default();
    name.strip_prefix('/').is_some_and(|name| {
        name.starts_with(|ch: char| ch.is_ascii_alphabetic()) && !name.contains('/')
    })
}

/// Shows a slash command run during a turn in the conversation, or `note`
/// about it.
fn echo_command(command: &str, note: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = if note.is_empty() {
        writeln!(
            stdout,
            "\n\n{}❯\x1b[0m {COMMAND_SGR}{command}\x1b[0m",
            prompt_mark_sgr()
        )
    } else {
        writeln!(stdout, "  \x1b[2m⎿ {note}\x1b[0m\n")
    };
    let _ = stdout.flush();
}

/// Runs the slash commands typed since the last call (see
/// [`set_command_handler`]).
fn run_typed_commands() {
    let commands = std::mem::take(&mut *TYPED_COMMANDS.lock().unwrap_or_else(|e| e.into_inner()));
    let Some(handler) = COMMAND_HANDLER.get() else {
        return;
    };
    for command in commands {
        if side::enabled() && is_btw(&command) {
            match btw_question(&command) {
                Some(question) => side::ask(question),
                None => side::toggle(),
            }
            continue;
        }
        // The command, then what it prints: not onto a line of the reply.
        echo_command(&command, "");
        if !handler(&command) {
            echo_command("", "(runs when the reply ends)");
            QUEUED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(command);
        }
    }
    draw_status_line();
}

/// Hands over the answer to a `/btw` asked during the turn. It is printed
/// as soon as it arrives while a turn runs or ene draws the window;
/// otherwise at the next prompt ([`print_side_answers`]).
pub fn push_side_answer(question: String, answer: String) {
    SIDE_ANSWERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((question, answer));
    if ACTIVE.load(Ordering::SeqCst) || screen::active() {
        print_side_answers();
    }
    SIDE_PENDING
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            Some(n.saturating_sub(1))
        })
        .ok();
    draw_status_line();
}

/// Prints the `/btw` answers that are ready (between the turn's steps and
/// after it, so they never cut into streamed output).
pub fn print_side_answers() {
    let answers = std::mem::take(&mut *SIDE_ANSWERS.lock().unwrap_or_else(|e| e.into_inner()));
    if answers.is_empty() {
        return;
    }
    let mut stdout = std::io::stdout().lock();
    for (question, answer) in answers {
        let _ = write!(
            stdout,
            "\n\x1b[2m/btw {question}\x1b[0m\n{answer}\n\x1b[2m(side question, not added to the conversation)\x1b[0m\n"
        );
    }
    let _ = stdout.flush();
}

/// Waits up to `limit` for `/btw` answers still being written, so a side
/// question asked near the end of a turn is shown right after it.
pub fn wait_for_side_answers(limit: Duration) {
    if SIDE_PENDING.load(Ordering::SeqCst) > 0 {
        println!("\x1b[2m  waiting for the /btw answer…\x1b[0m");
    }
    let deadline = Instant::now() + limit;
    while SIDE_PENDING.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

/// The question of a `/btw` line (`None` for other lines and a bare `/btw`).
#[must_use]
pub fn btw_question(line: &str) -> Option<&str> {
    line.trim_start()
        .strip_prefix("/btw ")
        .map(str::trim)
        .filter(|question| !question.is_empty())
}

fn is_btw(line: &str) -> bool {
    let line = line.trim_start();
    line == "/btw" || line.starts_with("/btw ")
}

/// Test support: queues `text` as if typed during a turn with a watcher
/// running. Returns a guard that ends the simulated turn when dropped.
#[cfg(test)]
static SIMULATING_THREAD: Mutex<Option<thread::ThreadId>> = Mutex::new(None);

/// Test support: tests run in parallel and share the queue, so only the
/// thread that simulates a turn gets its prompts.
#[cfg(test)]
fn simulating_here() -> bool {
    *SIMULATING_THREAD.lock().unwrap_or_else(|e| e.into_inner()) == Some(thread::current().id())
}

#[cfg(test)]
pub(crate) fn simulate_queued_during_turn(text: &str) -> SimulatedTurn {
    let exclusive = exclusive_queue();
    *SIMULATING_THREAD.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread::current().id());
    ACTIVE.store(true, Ordering::SeqCst);
    QUEUED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(text.to_string());
    SimulatedTurn(exclusive)
}

/// Test support: the queue is global, so a test running many tool steps
/// holds this to keep a simulated prompt from landing in its turn.
#[cfg(test)]
pub(crate) fn exclusive_queue() -> std::sync::MutexGuard<'static, ()> {
    static QUEUE_TESTS: Mutex<()> = Mutex::new(());
    QUEUE_TESTS.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) struct SimulatedTurn(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

#[cfg(test)]
impl Drop for SimulatedTurn {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::SeqCst);
        *SIMULATING_THREAD.lock().unwrap_or_else(|e| e.into_inner()) = None;
        QUEUED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// Shows a queued prompt that was just passed to the running turn.
pub fn announce_sent_to_running_turn(text: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = write!(
        stdout,
        "\n\x1b[1;36m> \x1b[0m{text}  \x1b[2m(sent to the agent)\x1b[0m\n"
    );
    let _ = stdout.flush();
}

/// Draws the block under the output again (a no-op outside a turn).
fn draw_status_line() {
    #[cfg(unix)]
    {
        live::redraw();
        screen::mark_dirty();
    }
}

/// The block's rows for a `cols`-wide terminal: a blank row, the animated
/// activity row, the input box (a rule, what is being typed with a cursor, a
/// rule) and the status line, each cut to fit.
fn block_rows(cols: usize) -> Vec<String> {
    let cols = cols.max(20);
    let width = cols - 1;
    let color = ACTIVITY_COLOR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let colored = !color.is_empty();
    let activity_rows = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|activity| {
            let now = Instant::now();
            let (label, details) = activity.render(now);
            let frame = spinner_frame(now - activity.turn_started);
            let (label, details) = fit_activity(&label, &details, width);
            let mut rows = activity.tool_rows(width, now);
            rows.push(if details.is_empty() {
                format!("{color}{frame} {label}\x1b[0m")
            } else {
                format!("{color}{frame} {label}\x1b[0m {DIM_SGR}({details})\x1b[0m")
            });
            rows
        })
        .unwrap_or_else(|| vec![String::new()]);
    let (typed, cursor) = {
        let type_ahead = TYPE_AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        (type_ahead.text.clone(), type_ahead.cursor)
    };
    let queued_prompts = QUEUED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let queued = queued_prompts.len();
    let mut queued_note = if queued > 0 {
        format!("  [{queued} queued · ↑ to edit]")
    } else {
        String::new()
    };
    match SIDE_PENDING.load(Ordering::SeqCst) {
        0 => {}
        1 => queued_note.push_str("  [answering /btw…]"),
        n => queued_note.push_str(&format!("  [answering {n} /btw…]")),
    }
    // The cursor is where typing goes.
    let cursor_sgr = if side::focused() { "" } else { "\x1b[7m" };
    let input_line = if typed.is_empty() {
        format!(
            "{}❯\x1b[0m {cursor_sgr} \x1b[0m{DIM_SGR}{queued_note}\x1b[0m",
            prompt_mark_sgr()
        )
    } else {
        format!(
            "{}❯\x1b[0m {}{DIM_SGR}{queued_note}\x1b[0m",
            prompt_mark_sgr(),
            type_ahead_field(
                &typed,
                cursor,
                width.saturating_sub(2 + queued_note.chars().count())
            )
        )
    };
    let rule = rule_line(cols, colored);
    let mut rows = vec![String::new()];
    rows.extend(activity_rows);
    rows.push(String::new());
    rows.extend(queued_rows(&queued_prompts, width));
    // The `/` menu, while one is being typed, is over the box as at the
    // prompt.
    rows.extend(side::box_rows(cols));
    rows.extend(menu_rows(width));
    rows.extend([rule.clone(), input_line, rule]);
    rows.push(footer_line(cols, colored, true));
    rows
}

/// Most queued prompts shown over the input box.
const QUEUED_ROWS: usize = 4;

/// The prompts waiting for the agent, oldest first, one row each: cut to
/// `width` cells, line breaks as `↵`. Past [`QUEUED_ROWS`] the rest are
/// counted.
fn queued_rows(queued: &[String], width: usize) -> Vec<String> {
    let mut rows: Vec<String> = queued
        .iter()
        .take(QUEUED_ROWS)
        .map(|text| {
            let room = width.saturating_sub(2);
            let (mut shown, mut used) = (String::new(), 0);
            for ch in text.chars() {
                let ch = match ch {
                    '\n' => '↵',
                    '\t' => ' ',
                    ch if ch.is_control() => ' ',
                    ch => ch,
                };
                used += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                // One cell is kept for the `…`.
                if used >= room {
                    shown.push('…');
                    break;
                }
                shown.push(ch);
            }
            format!("{DIM_SGR}❯ {shown}\x1b[0m")
        })
        .collect();
    if queued.len() > QUEUED_ROWS {
        rows.push(format!(
            "{DIM_SGR}  … {} more\x1b[0m",
            queued.len() - QUEUED_ROWS
        ));
    }
    rows
}

/// The colour of a slash command in what is typed and sent.
pub const COMMAND_SGR: &str = "\x1b[0;1;36m";

/// How many characters of `text` are the slash command it starts with (0 for
/// a path or a message).
#[must_use]
pub fn command_len(text: &[char]) -> usize {
    if text.first() != Some(&'/') {
        return 0;
    }
    let end = text
        .iter()
        .position(|ch| ch.is_whitespace())
        .unwrap_or(text.len());
    if text[1..end].contains(&'/') {
        0
    } else {
        end
    }
}

/// `typed` in a field `room` cells wide, with the cursor drawn in reverse
/// video. Long input scrolls like a text field: the end shows unless the
/// cursor is further left. Line breaks (between queued messages pulled back
/// with Up) show as `↵`, so the field stays one row.
fn type_ahead_field(typed: &str, cursor: usize, room: usize) -> String {
    let chars = typed
        .chars()
        .map(|ch| match ch {
            '\n' => '↵',
            '\t' => ' ',
            ch => ch,
        })
        .collect::<Vec<_>>();
    let cursor = cursor.min(chars.len());
    // One more cell than the text, for the cursor after its last char.
    let room = room.max(1);
    let start = (chars.len() + 1).saturating_sub(room).min(cursor);
    let end = (start + room).min(chars.len() + usize::from(cursor == chars.len()));
    let mut field = String::new();
    let command = command_len(&chars);
    for (pos, ch) in (start..end).map(|pos| (pos, chars.get(pos).copied().unwrap_or(' '))) {
        if pos == cursor {
            field.push_str(&format!("\x1b[7m{ch}\x1b[0m"));
        } else if pos < command {
            field.push_str(&format!("{COMMAND_SGR}{ch}\x1b[0m"));
        } else {
            field.push(ch);
        }
    }
    field
}

/// What was read from the keyboard during a turn.
#[derive(Debug, Default, PartialEq, Eq)]
struct Keys {
    /// Typed text (escape sequences removed).
    text: Vec<u8>,
    /// Shift+Tab presses (`ESC [ Z`).
    back_tabs: u32,
    /// Shift+Up presses less Shift+Down presses.
    effort_steps: i32,
    /// PgUp/PgDn, Ctrl+Home/Ctrl+End.
    scrolls: Vec<Scroll>,
    /// Mouse wheel turns, with the (row, col) of the pointer.
    wheels: Vec<(Scroll, usize, usize)>,
    /// Sideways wheel turns: columns to the right, and the pointer's cell.
    sideways: Vec<(isize, usize, usize)>,
    /// Left-button presses, drags and releases (text selection), and
    /// movement (what the pointer is on).
    mice: Vec<screen::Mouse>,
    /// Ctrl+O presses: expand or collapse every fold.
    fold_toggles: u32,
    /// Esc presses sent as `ESC [ 27 u` (kitty keyboard protocol).
    escapes: u32,
    /// Ctrl+C presses sent as `ESC [ 99 ; 5 u`: with the protocol on they
    /// do not raise SIGINT, so they stop the reply here.
    interrupts: u32,
    /// Ctrl+Shift+C presses (kitty keyboard protocol): copy the selection.
    copies: u32,
}

/// Caps Lock (64) and Num Lock (128) in a kitty keyboard protocol modifier
/// field: kitty reports them as modifiers once the protocol is on, so with
/// Num Lock on Esc arrives as `ESC [ 27 ; 129 u` and Left as `ESC [ 1 ; 129
/// D`. They change nothing about the key.
const LOCK_MODIFIERS: u32 = 64 | 128;

/// `params` of a key report (`code;mods[:event]`) without the lock keys in
/// its modifiers, in the shortest form the legacy encoding uses: an
/// unmodified `1;129D` becomes `D`'s empty parameters, `3;129~` becomes `3`,
/// and `1;133H` (Ctrl, Num Lock) becomes `1;5`.
fn without_lock_modifiers(params: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    use std::borrow::Cow;
    let Ok(text) = std::str::from_utf8(params) else {
        return Cow::Borrowed(params);
    };
    let Some((code, rest)) = text.split_once(';') else {
        return Cow::Borrowed(params);
    };
    let (mods, event) = rest
        .split_once(':')
        .map_or((rest, None), |(m, e)| (m, Some(e)));
    let Ok(mods) = mods.parse::<u32>() else {
        return Cow::Borrowed(params);
    };
    let modifiers = mods.saturating_sub(1) & !LOCK_MODIFIERS;
    let mut out = if modifiers == 0 && event.is_none_or(|event| event == "1") {
        if code == "1" {
            String::new()
        } else {
            code.to_string()
        }
    } else {
        format!("{code};{}", modifiers + 1)
    };
    if let Some(event) = event.filter(|event| *event != "1") {
        out.push(':');
        out.push_str(event);
    }
    Cow::Owned(out.into_bytes())
}

/// The key a kitty keyboard protocol report (`ESC [ code ; mods u`) stands
/// for, as the bytes the legacy encoding would have sent; `None` to drop it.
fn kitty_key(params: &[u8], keys: &mut Keys) -> Option<u8> {
    let params = std::str::from_utf8(params).ok()?;
    let mut fields = params.split(';');
    let code: u32 = fields.next()?.split(':').next()?.parse().ok()?;
    let mods: u32 = fields
        .next()
        .and_then(|mods| mods.split(':').next()?.parse().ok())
        .unwrap_or(1);
    let modifiers = mods.saturating_sub(1) & !LOCK_MODIFIERS;
    let (shift, alt, ctrl) = (modifiers & 1 != 0, modifiers & 2 != 0, modifiers & 4 != 0);
    match code {
        27 if modifiers == 0 => {
            keys.escapes += 1;
            None
        }
        13 if ctrl && !alt => Some(CTRL_ENTER),
        13 if !alt => Some(b'\r'),
        9 if shift && !ctrl && !alt => {
            keys.back_tabs += 1;
            None
        }
        // The terminal's copy key, passed on when the terminal itself has
        // nothing selected: it must not stop the reply.
        _ if ctrl && shift && !alt && code == u32::from(b'c') => {
            keys.copies += 1;
            None
        }
        _ if ctrl && !alt && code == u32::from(b'c') => {
            keys.interrupts += 1;
            None
        }
        // Ctrl+letter: the control byte the editing keys are read from.
        _ if ctrl && !alt && (u32::from(b'a')..=u32::from(b'z')).contains(&code) => {
            u8::try_from(code).ok().map(|letter| letter & 0x1f)
        }
        _ => None,
    }
}

/// Splits what was read from the keyboard into typed text, Shift+Tab
/// presses and scrolling. Up/Down, Left/Right, Home/End and Delete stay in
/// the text, in order, as the Ctrl+P/N/B/F/A/E/D bytes that
/// [`record_type_ahead`] reads as editing keys; other escape sequences (function keys,
/// Alt+key, modified arrows, mouse clicks) are dropped.
fn split_keys(bytes: &[u8]) -> Keys {
    let mut keys = Keys::default();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == CTRL_O {
            keys.fold_toggles += 1;
            i += 1;
            continue;
        }
        if bytes[i] != 0x1b {
            keys.text.push(bytes[i]);
            i += 1;
            continue;
        }
        match bytes.get(i + 1) {
            Some(b'[' | b'O') => {
                // CSI/SS3: parameters, then a final byte in 0x40..=0x7e.
                let mut end = i + 2;
                while end < bytes.len() && !(0x40..=0x7e).contains(&bytes[end]) {
                    end += 1;
                }
                let params = without_lock_modifiers(&bytes[i + 2..end.min(bytes.len())]);
                let params: &[u8] = &params;
                // Normal and application cursor mode (`ESC O D`), and the
                // `ESC [ n ~` forms of Home/End/Delete.
                let csi = bytes[i + 1] == b'[';
                let cursor_key = match (params, bytes.get(end)) {
                    (b"", Some(b'A')) => Some(CTRL_P),
                    (b"", Some(b'B')) => Some(CTRL_N),
                    (b"", Some(b'D')) => Some(CTRL_B),
                    (b"", Some(b'C')) => Some(CTRL_F),
                    (b"", Some(b'H')) => Some(CTRL_A),
                    (b"", Some(b'F')) => Some(CTRL_E),
                    (b"1" | b"7", Some(b'~')) if csi => Some(CTRL_A),
                    (b"4" | b"8", Some(b'~')) if csi => Some(CTRL_E),
                    (b"3", Some(b'~')) if csi => Some(CTRL_D),
                    _ => None,
                };
                if let Some(byte) = cursor_key {
                    keys.text.push(byte);
                } else if csi && bytes.get(end) == Some(&b'u') {
                    if let Some(byte) = kitty_key(params, &mut keys) {
                        if byte == CTRL_O {
                            keys.fold_toggles += 1;
                        } else {
                            keys.text.push(byte);
                        }
                    }
                } else if csi {
                    match (params, bytes.get(end)) {
                        (b"", Some(b'Z')) => keys.back_tabs += 1,
                        (b"1;2", Some(b'A')) => keys.effort_steps += 1,
                        (b"1;2", Some(b'B')) => keys.effort_steps -= 1,
                        (b"5", Some(b'~')) => keys.scrolls.push(Scroll::PageUp),
                        (b"6", Some(b'~')) => keys.scrolls.push(Scroll::PageDown),
                        (b"1;5", Some(b'H')) => keys.scrolls.push(Scroll::Top),
                        (b"1;5", Some(b'F')) => keys.scrolls.push(Scroll::Bottom),
                        // SGR mouse report: `<button;x;y`, then M (press or
                        // motion) or m (release).
                        ([b'<', rest @ ..], Some(&kind @ (b'M' | b'm'))) => {
                            if let Some(event) = parse_sgr_mouse(rest, kind == b'm') {
                                match event {
                                    SgrMouse::Wheel(scroll, row, col) => {
                                        keys.wheels.push((scroll, row, col));
                                    }
                                    SgrMouse::Sideways(cols, row, col) => {
                                        keys.sideways.push((cols, row, col));
                                    }
                                    SgrMouse::Pointer(mouse) => keys.mice.push(mouse),
                                }
                            }
                        }
                        _ => {}
                    }
                }
                i = end + 1;
            }
            Some(_) => i += 2,
            None => i += 1,
        }
    }
    keys
}

enum SgrMouse {
    /// A wheel turn and the pointer's (row, col).
    Wheel(Scroll, usize, usize),
    /// A sideways turn: columns to the right, and the pointer's (row, col).
    Sideways(isize, usize, usize),
    Pointer(screen::Mouse),
}

/// Columns one sideways wheel turn scrolls.
pub const SIDEWAYS_COLS: isize = 6;

/// Reads the `button;x;y` of an SGR mouse report (1-based cells). Shift
/// turns the wheel sideways; other events with Shift, Alt or Ctrl held are
/// left to the terminal.
fn parse_sgr_mouse(params: &[u8], release: bool) -> Option<SgrMouse> {
    let text = std::str::from_utf8(params).ok()?;
    let mut fields = text.split(';').map(str::parse::<usize>);
    let (button, col, row) = (
        fields.next()?.ok()?,
        fields.next()?.ok()?,
        fields.next()?.ok()?,
    );
    let (row, col) = (row.saturating_sub(1), col.saturating_sub(1));
    match (button, release) {
        (66 | 68, false) => return Some(SgrMouse::Sideways(-SIDEWAYS_COLS, row, col)),
        (67 | 69, false) => return Some(SgrMouse::Sideways(SIDEWAYS_COLS, row, col)),
        _ => {}
    }
    if button & 0b1_1100 != 0 {
        return None;
    }
    Some(match (button, release) {
        (64, false) => SgrMouse::Wheel(Scroll::Up(wheel_rows()), row, col),
        (65, false) => SgrMouse::Wheel(Scroll::Down(wheel_rows()), row, col),
        (0, false) => SgrMouse::Pointer(screen::Mouse::Press { row, col }),
        (32, false) => SgrMouse::Pointer(screen::Mouse::Drag { row, col }),
        (0, true) => SgrMouse::Pointer(screen::Mouse::Release { row, col }),
        (35, _) => SgrMouse::Pointer(screen::Mouse::Move { row, col }),
        _ => return None,
    })
}

/// Moves queued prompts back into the type-ahead, so they are pre-filled in
/// the input instead of running (used when the user stops a reply with Esc).
pub fn unqueue_into_type_ahead() {
    pull_queued_into(&mut TYPE_AHEAD.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Watches the keyboard until dropped. Does nothing when stdin is not a
/// terminal or on non-Unix platforms.
pub struct TurnKeyWatcher {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    #[cfg(unix)]
    terminal: Option<imp::TerminalModes>,
}

impl TurnKeyWatcher {
    /// Starts watching; Esc calls `abort.abort()`.
    #[must_use]
    pub fn start(abort: HookAbortSignal) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(unix)]
        {
            if let Some(terminal) = imp::TerminalModes::enter_watch_mode() {
                ACTIVE.store(true, Ordering::SeqCst);
                PAUSED.store(false, Ordering::SeqCst);
                let thread_stop = Arc::clone(&stop);
                let handle = thread::Builder::new()
                    .name("ene-turn-keys".to_string())
                    .spawn(move || imp::watch(&thread_stop, &abort))
                    .ok();
                return Self {
                    stop,
                    handle,
                    terminal: Some(terminal),
                };
            }
            Self {
                stop,
                handle: None,
                terminal: None,
            }
        }
        #[cfg(not(unix))]
        {
            let _ = abort;
            Self { stop, handle: None }
        }
    }
}

impl Drop for TurnKeyWatcher {
    fn drop(&mut self) {
        // The prompt reads the keyboard next.
        take_from_borrower();
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        ACTIVE.store(false, Ordering::SeqCst);
        PAUSED.store(false, Ordering::SeqCst);
        #[cfg(unix)]
        if let Some(terminal) = self.terminal.take() {
            terminal.restore_original();
        }
    }
}

/// Whether a turn is running with the key watcher on the terminal (so
/// [`pause`] hands the keyboard over), not the idle prompt's line editor.
#[must_use]
pub fn watching() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

/// Suspends the watcher (and restores normal terminal input) while the guard
/// lives, so the holder can read the keyboard itself.
#[must_use]
pub fn pause() -> PauseGuard {
    if !ACTIVE.load(Ordering::SeqCst) {
        return PauseGuard { active: false };
    }
    take_from_borrower();
    pause_now()
}

/// Something that can wait has the keyboard ([`borrow`]).
static BORROWED: AtomicBool = AtomicBool::new(false);
/// Something that cannot wait (a question about a tool call, the prompt after
/// the turn) wants it.
static WANTED: AtomicBool = AtomicBool::new(false);

/// The keyboard during a turn, until [`Borrowed::wanted`] says to give it
/// back. `None` when no turn runs or something else has it.
#[must_use]
pub fn borrow() -> Option<Borrowed> {
    if !ACTIVE.load(Ordering::SeqCst)
        || PAUSED.load(Ordering::SeqCst)
        || BORROWED.swap(true, Ordering::SeqCst)
    {
        return None;
    }
    WANTED.store(false, Ordering::SeqCst);
    Some(Borrowed {
        pause: Some(pause_now()),
    })
}

pub struct Borrowed {
    pause: Option<PauseGuard>,
}

impl Borrowed {
    /// Whether to give the keyboard back now: the turn waits for it.
    #[must_use]
    pub fn wanted(&self) -> bool {
        WANTED.load(Ordering::SeqCst)
    }
}

impl Drop for Borrowed {
    fn drop(&mut self) {
        self.pause.take();
        BORROWED.store(false, Ordering::SeqCst);
    }
}

/// Waits until a borrower, if any, has given the keyboard back.
fn take_from_borrower() {
    let deadline = Instant::now() + Duration::from_secs(5);
    while BORROWED.load(Ordering::SeqCst) && Instant::now() < deadline {
        WANTED.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(5));
    }
}

fn pause_now() -> PauseGuard {
    PARKED.store(false, Ordering::SeqCst);
    PAUSED.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_millis(500);
    while !PARKED.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    #[cfg(unix)]
    {
        live::pause();
        screen::pause_turn();
        imp::TerminalModes::apply_original();
    }
    PauseGuard { active: true }
}

pub struct PauseGuard {
    active: bool,
}

impl Drop for PauseGuard {
    fn drop(&mut self) {
        if self.active && ACTIVE.load(Ordering::SeqCst) {
            #[cfg(unix)]
            {
                imp::TerminalModes::apply_watch();
                live::resume();
                screen::resume_turn();
                update_prompt_popup();
            }
            PAUSED.store(false, Ordering::SeqCst);
        }
    }
}

/// Cursor keys in the type-ahead, as the terminal sends them for Ctrl+letter
/// (and as [`split_keys`] turns arrows, Home/End and Delete into).
const CTRL_A: u8 = 0x01;
const CTRL_B: u8 = 0x02;
const CTRL_D: u8 = 0x04;
const CTRL_E: u8 = 0x05;
const CTRL_F: u8 = 0x06;
const CTRL_K: u8 = 0x0b;
/// Expands or collapses every fold (see [`screen::toggle_all_folds`]).
const CTRL_O: u8 = 0x0f;
/// Up (as Ctrl+P): pull the queued messages back to edit them.
const CTRL_P: u8 = 0x10;
/// Down (as Ctrl+N): the next row of the `/` menu.
const CTRL_N: u8 = 0x0e;
const CTRL_U: u8 = 0x15;
/// Pastes the clipboard (see [`set_paste_handler`]).
const CTRL_V: u8 = 0x16;
/// Ctrl+Enter, as [`split_keys`] passes it on from the kitty keyboard
/// protocol's `ESC [ 13 ; 5 u` (the legacy encoding is a plain Enter).
const CTRL_ENTER: u8 = 0x1e;

/// The terminal speaks the kitty keyboard protocol (the prompt found out):
/// the watcher turns it on during a turn so Ctrl+Enter can be told from Enter.
static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);
/// Ctrl+Enter was pressed with messages queued: the reply being streamed is
/// cut off so the agent reads them now instead of after its step.
static SEND_NOW: AtomicBool = AtomicBool::new(false);

/// Records whether the terminal supports the kitty keyboard protocol.
pub fn set_keyboard_enhancement(supported: bool) {
    KEYBOARD_ENHANCED.store(supported, Ordering::SeqCst);
}

/// Whether Ctrl+Enter asked for the streaming reply to be cut off now.
#[must_use]
pub fn send_now_requested() -> bool {
    SEND_NOW.load(Ordering::SeqCst)
}

/// Clears a Ctrl+Enter request (it is for the reply that was streaming).
pub fn clear_send_now() {
    SEND_NOW.store(false, Ordering::SeqCst);
}

/// Moves every queued message, oldest first and one per line, in front of
/// what is being typed, with the cursor after them. Returns whether any were
/// queued. Messages the running turn has already taken are gone from the
/// queue and stay sent.
fn pull_queued_into(type_ahead: &mut TypeAhead) -> bool {
    let queued = std::mem::take(&mut *QUEUED.lock().unwrap_or_else(|e| e.into_inner()));
    if queued.is_empty() {
        return false;
    }
    let mut text = queued.join("\n");
    let cursor = text.chars().count();
    if !type_ahead.text.is_empty() {
        text.push('\n');
        text.push_str(&type_ahead.text);
    }
    type_ahead.text = text;
    type_ahead.cursor = cursor;
    true
}

/// Applies typed bytes: text goes into the type-ahead at its cursor, Enter
/// queues it, Up pulls queued messages back into it, and the cursor keys
/// (Ctrl+A/E/B/F, Ctrl+D deletes forward, Ctrl+U/K delete to the start/end)
/// edit it like the prompt.
fn record_type_ahead(bytes: &[u8]) {
    for (index, typed) in bytes.split(|&byte| byte == CTRL_V).enumerate() {
        if index > 0 {
            paste(None);
        }
        record_typed(typed);
    }
    update_prompt_popup();
}

fn record_typed(bytes: &[u8]) {
    // What is typed in the `/btw` chat; it calls into the screen, which must
    // not wait for these locks.
    let typed: String = String::from_utf8_lossy(bytes)
        .chars()
        .filter(|ch| !side::key(*ch))
        .collect();
    let commands = COMMAND_MENU.lock().unwrap_or_else(|e| e.into_inner());
    let mut type_ahead = TYPE_AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    for ch in typed.chars() {
        let control = u8::try_from(u32::from(ch)).ok();
        // The `/` menu takes ↑/↓, Tab and Enter while it is open.
        let enter = matches!(ch, '\r' | '\n') || control == Some(CTRL_ENTER);
        let (menu, selected) = if ch == '\t'
            || enter
            || control.is_some_and(|byte| byte == CTRL_P || byte == CTRL_N)
        {
            type_ahead.menu(&commands)
        } else {
            (Vec::new(), 0)
        };
        if !menu.is_empty() {
            let name = &commands[menu[selected]].0;
            match ch {
                _ if control == Some(CTRL_P) => {
                    type_ahead.menu_index = (selected + menu.len() - 1) % menu.len();
                    continue;
                }
                _ if control == Some(CTRL_N) => {
                    type_ahead.menu_index = (selected + 1) % menu.len();
                    continue;
                }
                '\t' => {
                    type_ahead.text = format!("/{name} ");
                    type_ahead.cursor = type_ahead.len();
                    continue;
                }
                // Enter runs the selected command, as at the prompt.
                _ => {
                    type_ahead.text = format!("/{name}");
                }
            }
        }
        match ch {
            // At the start (Backspace) or end (Delete) they do nothing.
            '\u{7f}' | '\u{8}' if type_ahead.cursor > 0 => {
                type_ahead.cursor -= 1;
                let at = type_ahead.byte_at(type_ahead.cursor);
                type_ahead.text.remove(at);
            }
            _ if control == Some(CTRL_D) && type_ahead.cursor < type_ahead.len() => {
                let at = type_ahead.byte_at(type_ahead.cursor);
                type_ahead.text.remove(at);
            }
            _ if control == Some(CTRL_A) => type_ahead.cursor = 0,
            _ if control == Some(CTRL_E) => type_ahead.cursor = type_ahead.len(),
            _ if control == Some(CTRL_B) => {
                type_ahead.cursor = type_ahead.cursor.saturating_sub(1);
            }
            _ if control == Some(CTRL_F) => {
                type_ahead.cursor = (type_ahead.cursor + 1).min(type_ahead.len());
            }
            _ if control == Some(CTRL_U) => {
                let at = type_ahead.byte_at(type_ahead.cursor);
                type_ahead.text.drain(..at);
                type_ahead.cursor = 0;
            }
            _ if control == Some(CTRL_K) => {
                let at = type_ahead.byte_at(type_ahead.cursor);
                type_ahead.text.truncate(at);
            }
            _ if control == Some(CTRL_P) => {
                pull_queued_into(&mut type_ahead);
            }
            _ if enter => {
                let line = type_ahead.take();
                if side::enabled() && is_btw(&line) {
                    TYPED_COMMANDS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(line.trim().to_string());
                } else if let (Some(question), Some(handler)) =
                    (btw_question(&line), SIDE_QUESTION_HANDLER.get())
                {
                    SIDE_PENDING.fetch_add(1, Ordering::SeqCst);
                    handler(question.to_string());
                } else if COMMAND_HANDLER.get().is_some() && is_slash_command(&line) {
                    TYPED_COMMANDS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(line.trim().to_string());
                } else if !line.trim().is_empty() {
                    QUEUED
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(line.trim().to_string());
                }
                // Ctrl+Enter: what is queued goes to the agent now; the
                // reply it is writing is cut off for it.
                let for_this_turn = || {
                    let queued = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
                    queued.iter().any(|line| !waits_for_turn_end(line))
                };
                if control == Some(CTRL_ENTER) && for_this_turn() {
                    SEND_NOW.store(true, Ordering::SeqCst);
                }
            }
            ch if !ch.is_control() => {
                let at = type_ahead.byte_at(type_ahead.cursor);
                type_ahead.text.insert(at, ch);
                type_ahead.cursor += 1;
            }
            _ => {}
        }
        // A menu closed with Esc opens again once the text changes, even
        // when it comes back to the same text within one read.
        if type_ahead
            .menu_closed_for
            .as_ref()
            .is_some_and(|closed| *closed != type_ahead.text)
        {
            type_ahead.menu_closed_for = None;
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    use std::time::Instant;

    use super::{
        close_command_menu, draw_status_line, live, record_type_ahead, run_typed_commands, screen,
        side, split_keys, Activity, ACTIVITY, CTRL_B, CTRL_F, MODE_PRESSES, PARKED, PAUSED,
    };
    use runtime::HookAbortSignal;

    /// `stty -g` output for the terminal's settings before the watcher.
    static ORIGINAL: Mutex<Option<String>> = Mutex::new(None);
    /// No echo, no line buffering, and reads that return after 0.1 s even
    /// without input, so the watcher can notice `stop` and `PAUSED`. `\r` is not
    /// turned into `\n`, which would double the line breaks of a `\r\n` paste.
    const WATCH_SETTINGS: &[&str] = &["-icanon", "-echo", "-icrnl", "min", "0", "time", "1"];

    pub(super) fn stty(args: &[&str]) -> Option<String> {
        let output = Command::new("stty")
            .args(args)
            .stdin(File::open("/dev/tty").ok()?)
            .stderr(Stdio::null())
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub(super) struct TerminalModes;

    impl TerminalModes {
        pub(super) fn enter_watch_mode() -> Option<Self> {
            if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                return None;
            }
            let original = stty(&["-g"])?;
            stty(WATCH_SETTINGS)?;
            *ORIGINAL.lock().unwrap_or_else(|e| e.into_inner()) = Some(original);
            set_kitty_keys(true);
            set_bracketed_paste(true);
            if super::stdout_is_terminal() {
                *ACTIVITY.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(Activity::new(Instant::now()));
                if screen::active() {
                    screen::begin_turn();
                } else {
                    live::start();
                }
            }
            Some(Self)
        }

        pub(super) fn apply_original() {
            set_kitty_keys(false);
            set_bracketed_paste(false);
            if let Some(original) = ORIGINAL.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                let _ = stty(&[&original]);
            }
        }

        /// Best-effort restore of the terminal from the watcher's raw/no-echo
        /// settings, for the panic hook. Unlike [`apply_original`] it never
        /// blocks on the lock (`try_lock`), so a panic while another thread
        /// holds it still returns; it does nothing when the watcher never
        /// changed the modes (nothing saved). This keeps a panic mid-turn from
        /// leaving the terminal in `-echo` outside the full-screen view, where
        /// [`screen::emergency_restore`] alone would not put the modes back.
        pub(super) fn emergency_restore_modes() {
            set_kitty_keys(false);
            // Not through stdout, which the panicking thread may hold.
            if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
                let _ = std::io::Write::write_all(&mut tty, b"\x1b[?2004l");
            }
            if let Ok(guard) = ORIGINAL.try_lock() {
                if let Some(original) = guard.as_ref() {
                    let _ = stty(&[original]);
                }
            }
        }

        pub(super) fn apply_watch() {
            let _ = stty(WATCH_SETTINGS);
            set_kitty_keys(true);
            set_bracketed_paste(true);
        }

        pub(super) fn restore_original(self) {
            live::stop();
            screen::end_turn();
            *ACTIVITY.lock().unwrap_or_else(|e| e.into_inner()) = None;
            Self::apply_original();
            *ORIGINAL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    /// Whether the watcher pushed the kitty keyboard flags (popped once).
    static KITTY_PUSHED: AtomicBool = AtomicBool::new(false);

    /// Turns the kitty keyboard protocol's "disambiguate" mode on or off for
    /// the watcher, where the terminal supports it: Ctrl+Enter then arrives
    /// as `ESC [ 13 ; 5 u` instead of the same `\r` as Enter.
    fn set_kitty_keys(on: bool) {
        use std::io::Write;
        if on && !super::KEYBOARD_ENHANCED.load(Ordering::SeqCst) {
            return;
        }
        if KITTY_PUSHED.swap(on, Ordering::SeqCst) == on {
            return;
        }
        if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
            let _ = tty.write_all(if on { b"\x1b[>1u" } else { b"\x1b[<u" });
            let _ = tty.flush();
        }
    }

    /// Has the terminal mark pasted text, so its line breaks are not taken for
    /// Enter. Written to stdout, not `/dev/tty`: the prompt turns this off
    /// through stdout, which the full-screen view relays, and that must not
    /// arrive after this.
    fn set_bracketed_paste(on: bool) {
        use std::io::Write;
        if super::stdout_is_terminal() {
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(if on { b"\x1b[?2004h" } else { b"\x1b[?2004l" });
            let _ = stdout.flush();
        }
    }

    const PASTE_START: &[u8] = b"\x1b[200~";
    const PASTE_END: &[u8] = b"\x1b[201~";
    /// Empty reads (0.1 s each) after which a paste without an end is over.
    const PASTE_IDLE_READS: u32 = 10;

    /// A piece of what was read from the keyboard.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Input {
        Keys(Vec<u8>),
        Paste(String),
    }

    /// Puts the reads back together: a read can end anywhere.
    #[derive(Default)]
    pub(super) struct InputReader {
        /// The start of an escape sequence cut off by the end of a read (a
        /// burst of wheel reports easily fills the buffer), kept for the next
        /// read so its rest is not taken for typed text.
        pending: Vec<u8>,
        /// What has arrived of a paste that has not ended.
        paste: Option<Vec<u8>>,
        idle_reads: u32,
    }

    fn find(bytes: &[u8], marker: &[u8], from: usize) -> Option<usize> {
        bytes[from..]
            .windows(marker.len())
            .position(|window| window == marker)
            .map(|at| from + at)
    }

    impl InputReader {
        fn pasting(&self) -> bool {
            self.paste.is_some()
        }

        pub(super) fn feed(&mut self, mut bytes: &[u8]) -> Vec<Input> {
            let mut inputs = Vec::new();
            self.idle_reads = 0;
            loop {
                if let Some(mut paste) = self.paste.take() {
                    let from = paste.len().saturating_sub(PASTE_END.len());
                    let before = paste.len();
                    paste.extend_from_slice(bytes);
                    let Some(at) = find(&paste, PASTE_END, from) else {
                        self.paste = Some(paste);
                        return inputs;
                    };
                    bytes = &bytes[at + PASTE_END.len() - before..];
                    paste.truncate(at);
                    inputs.push(Input::Paste(String::from_utf8_lossy(&paste).into_owned()));
                }
                self.pending.extend_from_slice(bytes);
                let Some(at) = find(&self.pending, PASTE_START, 0) else {
                    let rest = self.pending.split_off(complete_len(&self.pending));
                    let keys = std::mem::replace(&mut self.pending, rest);
                    if !keys.is_empty() {
                        inputs.push(Input::Keys(keys));
                    }
                    return inputs;
                };
                let after = self.pending.len() - at - PASTE_START.len();
                bytes = &bytes[bytes.len() - after..];
                self.pending.truncate(at);
                if at > 0 {
                    inputs.push(Input::Keys(std::mem::take(&mut self.pending)));
                }
                self.pending.clear();
                self.paste = Some(Vec::new());
            }
        }

        /// A read timed out: nothing more is coming for what was held back.
        /// A paste gets longer, its text can arrive in bursts.
        pub(super) fn idle(&mut self) -> Option<Input> {
            if self.pasting() {
                self.idle_reads += 1;
                if self.idle_reads < PASTE_IDLE_READS {
                    return None;
                }
                return self
                    .paste
                    .take()
                    .map(|paste| Input::Paste(String::from_utf8_lossy(&paste).into_owned()));
            }
            (!self.pending.is_empty()).then(|| Input::Keys(std::mem::take(&mut self.pending)))
        }
    }

    pub(super) fn watch(stop: &AtomicBool, abort: &HookAbortSignal) {
        // A separate, unbuffered handle: reading through `io::stdin()` would
        // leave bytes in its shared buffer.
        let Ok(mut tty) = File::open("/dev/tty") else {
            return;
        };
        let mut buffer = [0_u8; 256];
        let mut reader = InputReader::default();
        // A paste is read to its end first: whatever reads the keyboard next
        // would take the rest for typing.
        while reader.pasting() || !stop.load(Ordering::SeqCst) {
            if PAUSED.load(Ordering::SeqCst) && !reader.pasting() {
                reader = InputReader::default();
                PARKED.store(true, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            match tty.read(&mut buffer) {
                Ok(0) => {
                    // The 0.1 s read timeout passed; the animation advances.
                    if let Some(input) = reader.idle() {
                        handle_input(input, abort);
                    }
                    draw_status_line();
                }
                Ok(read) => {
                    for input in reader.feed(&buffer[..read]) {
                        handle_input(input, abort);
                    }
                }
                // A signal (Ctrl+C, a window resize) cut the read short.
                // Returning here left the rest of the turn without Esc.
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }

    fn handle_input(input: Input, abort: &HookAbortSignal) {
        match input {
            Input::Keys(bytes) => handle_keys(&bytes, abort),
            Input::Paste(text) => {
                super::paste(Some(&text));
                super::update_prompt_popup();
                draw_status_line();
            }
        }
    }

    /// How much of `bytes` can be handled now: all of it, unless it ends
    /// inside an escape sequence, which is left for the next read.
    pub(super) fn complete_len(bytes: &[u8]) -> usize {
        let Some(start) = bytes.iter().rposition(|&b| b == 0x1b) else {
            return bytes.len();
        };
        match bytes.get(start + 1) {
            // A lone ESC as the whole read is the Esc key.
            None if start == 0 => bytes.len(),
            None => start,
            Some(b'[' | b'O') => {
                let finished = bytes[start + 2..].iter().any(|b| (0x40..=0x7e).contains(b));
                if finished {
                    bytes.len()
                } else {
                    start
                }
            }
            Some(_) => bytes.len(),
        }
    }

    fn handle_keys(bytes: &[u8], abort: &HookAbortSignal) {
        if bytes.is_empty() {
            return;
        }
        if bytes == [0x1b] {
            // A lone ESC is the Esc key; arrow and function keys send
            // ESC followed by more bytes in the same read. With the
            // background-task view open it closes the view instead.
            // The same for an open `/` menu.
            if screen::close_viewer() || side::escape() {
                // Esc closed the enlarged image or file, or left the
                // `/btw` chat, not the turn.
            } else if screen::tasks_view_open() {
                screen::close_tasks_view();
            } else if !close_command_menu() {
                abort.abort();
            }
            return;
        }
        let mut keys = split_keys(bytes);
        if keys.interrupts > 0 {
            abort.abort();
        }
        for _ in 0..keys.escapes {
            if screen::close_viewer() || side::escape() {
                // Esc closed the enlarged image or file, or left the
                // `/btw` chat, not the turn.
            } else if screen::tasks_view_open() {
                screen::close_tasks_view();
            } else if !close_command_menu() {
                abort.abort();
            }
        }
        if screen::tasks_view_open() {
            // ←/→ (here as Ctrl+B/F) switch the task the view shows.
            keys.text.retain(|&byte| match byte {
                CTRL_B | CTRL_F => {
                    screen::tasks_view_step(if byte == CTRL_B { -1 } else { 1 });
                    false
                }
                _ => true,
            });
        }
        if keys.back_tabs > 0 {
            MODE_PRESSES.fetch_add(keys.back_tabs, Ordering::SeqCst);
        }
        for _ in 0..keys.effort_steps.unsigned_abs() {
            super::note_effort_step(keys.effort_steps.signum());
        }
        for scroll in keys.scrolls {
            screen::scroll(scroll);
        }
        for (scroll, row, col) in keys.wheels {
            screen::wheel(scroll, row, col);
        }
        for (cols, row, col) in keys.sideways {
            screen::wheel_sideways(cols, row, col);
        }
        for mouse in keys.mice {
            screen::mouse(mouse);
        }
        if keys.copies > 0 {
            screen::copy_selection();
        }
        for _ in 0..keys.fold_toggles {
            screen::toggle_all_folds();
        }
        record_type_ahead(&keys.text);
        run_typed_commands();
        draw_status_line();
    }
}

/// Model output that is part of a tool call (counted, not shown as text).
pub fn note_tool_input(chars: usize) {
    with_activity(|activity| {
        activity.request_output = true;
        activity.chars += chars;
    });
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_command_is_told_from_a_path_or_a_message() {
        let len = |text: &str| super::command_len(&text.chars().collect::<Vec<_>>());
        assert_eq!(len("/usage"), 6);
        assert_eq!(len("/btw what is it"), 4);
        assert_eq!(len("/etc/passwd says"), 0);
        assert_eq!(len("see /usage"), 0);
        assert_eq!(len(""), 0);
    }

    #[test]
    fn keys_from_kitty_with_num_lock_or_caps_lock_on_still_work() {
        // What kitty sends in "disambiguate" mode with Num Lock on (128):
        // Esc, Left, Right, Up, then Home, Delete and Ctrl+Home.
        let keys = super::split_keys(b"\x1b[27;129u");
        assert_eq!(keys.escapes, 1, "Esc");
        let keys = super::split_keys(b"ab\x1b[1;129D\x1b[1;129C\x1b[1;129A");
        assert_eq!(keys.text, b"ab\x02\x06\x10", "Left, Right, Up");
        let keys = super::split_keys(b"\x1b[1;65H\x1b[3;129~");
        assert_eq!(keys.text, b"\x01\x04", "Home with Caps Lock, Delete");
        let keys = super::split_keys(b"\x1b[1;133H");
        assert_eq!(keys.scrolls.len(), 1, "Ctrl+Home keeps its Ctrl");
        let keys = super::split_keys(b"\x1b[99;133u");
        assert_eq!(keys.interrupts, 1, "Ctrl+C with Num Lock");
        // A really modified arrow (Shift) is still not a plain one.
        assert!(super::split_keys(b"\x1b[1;130D").text.is_empty());
    }

    #[test]
    fn the_slash_menu_ranks_commands_and_keeps_its_selection() {
        use super::{menu_matches, TypeAhead};
        let commands: Vec<(String, String)> = ["model", "compact", "cost", "mode"]
            .iter()
            .map(|name| ((*name).to_string(), String::new()))
            .collect();
        assert_eq!(menu_matches("/mode", &commands), vec![3, 0], "exact first");
        assert_eq!(menu_matches("/co", &commands), vec![1, 2]);
        assert_eq!(menu_matches("/st", &commands), vec![2], "contains");
        assert!(
            menu_matches("/model opus", &commands).is_empty(),
            "arguments"
        );
        assert!(menu_matches("plain text", &commands).is_empty());

        let mut typed = TypeAhead::new();
        typed.text = "/co".to_string();
        assert_eq!(typed.menu(&commands), (vec![1, 2], 0));
        typed.menu_index = 1;
        assert_eq!(typed.menu(&commands).1, 1, "kept while the text stays");
        typed.text = "/c".to_string();
        assert_eq!(typed.menu(&commands).1, 0, "back to the top on new text");
        // Esc closes it for this text only.
        typed.menu_closed_for = Some(typed.text.clone());
        assert!(typed.menu(&commands).0.is_empty());
        typed.text = "/com".to_string();
        assert_eq!(typed.menu(&commands).0, vec![1]);
    }

    #[test]
    fn slash_commands_are_told_from_paths_and_messages() {
        use super::is_slash_command;
        assert!(is_slash_command("/model opus"));
        assert!(is_slash_command("  /help"));
        assert!(!is_slash_command("/tmp/x.log has the error"));
        assert!(!is_slash_command("/ alone"));
        assert!(!is_slash_command("fix /help"));
        assert!(!is_slash_command(""));
    }

    #[test]
    fn btw_lines_name_their_question() {
        assert_eq!(
            super::btw_question("/btw what is the codename?"),
            Some("what is the codename?")
        );
        assert_eq!(super::btw_question("  /btw   spaced  "), Some("spaced"));
        assert_eq!(super::btw_question("/btw"), None);
        assert_eq!(super::btw_question("/btw   "), None);
        assert_eq!(super::btw_question("/btwx no"), None);
        assert_eq!(super::btw_question("fix the build"), None);
    }

    use std::time::{Duration, Instant};

    use super::{
        format_duration, queued_count, record_type_ahead, spinner_frame, take_queued,
        take_type_ahead, unqueue_into_type_ahead, Activity, SPINNER_FRAMES,
    };

    #[test]
    fn activity_label_follows_what_the_model_is_doing() {
        let start = Instant::now();
        let mut activity = Activity::new(start);
        assert_eq!(activity.label(start).0, "Thinking", "before any output");

        activity.request_output = true;
        activity.last_reasoning = Some(start);
        assert_eq!(
            activity.label(start + Duration::from_millis(500)).0,
            "Thinking"
        );

        activity.last_text = Some(start + Duration::from_secs(1));
        assert_eq!(activity.label(start + Duration::from_secs(2)).0, "Writing");

        let (label, note) = activity.label(start + Duration::from_secs(5));
        assert_eq!(label, "Working", "silent after output");
        assert!(note.is_none(), "no note for a short pause");

        let (_, note) = activity.label(start + Duration::from_secs(60));
        assert!(note.is_some_and(|note| note.contains("may be writing a file")));

        activity.begin_tool("Running bash · cargo test", start);
        assert_eq!(
            activity.label(start + Duration::from_secs(60)).0,
            "Running bash · cargo test"
        );
    }

    #[test]
    fn activity_row_shows_elapsed_time_and_tokens() {
        let start = Instant::now();
        let mut activity = Activity::new(start);
        activity.chars = 9_200;
        let (label, details) = activity.render(start + Duration::from_secs(75));
        assert_eq!(label, format!("{}…", activity.verb));
        assert_eq!(details, "1m 15s · ↓ 2.3k tokens · thinking");
        activity.begin_tool("Running 1 shell command…\n$ ls", start);
        let (_, details) = activity.render(start + Duration::from_secs(5));
        assert_eq!(details, "5s · ↓ 2.3k tokens");
        let rows = activity.tool_rows(60, start + Duration::from_secs(5));
        assert_eq!(rows[0], "  Running 1 shell command…");
        assert!(rows[1].contains("⎿  $ ls"));
        assert_eq!(format_duration(Duration::from_secs(9)), "9s");
    }

    #[test]
    fn activity_row_flags_a_long_running_tool_as_waiting() {
        let start = Instant::now();
        let mut activity = Activity::new(start);
        activity.begin_tool("Running mcp__rea__scan…", start);
        // Under the threshold: no waiting note, so quick calls stay quiet.
        let (_, details) = activity.render(start + Duration::from_secs(10));
        assert!(!details.contains("waiting"), "{details}");
        // Past it: the row shows how long the call has been waiting, so a
        // wedged tool (often an MCP request) is visible instead of a silent
        // hang.
        let (_, details) =
            activity.render(start + super::WAITING_NOTE_AFTER + Duration::from_secs(5));
        assert!(details.contains("waiting 20s"), "{details}");
        // Once the tool ends, the note goes away.
        activity.end_tool(start + super::WAITING_NOTE_AFTER + Duration::from_secs(5));
        let (_, details) =
            activity.render(start + super::WAITING_NOTE_AFTER + Duration::from_secs(6));
        assert!(!details.contains("waiting"), "{details}");
    }

    #[test]
    fn rows_of_a_quick_tool_never_flash() {
        let start = Instant::now();
        let at = |millis: u64| start + Duration::from_millis(millis);
        let mut activity = Activity::new(start);
        let rows = |activity: &Activity, millis| activity.tool_rows(60, at(millis)).len();

        // Over in 80 ms: nothing shows, then or later.
        activity.begin_tool("quick", at(0));
        assert_eq!(rows(&activity, 50), 0);
        activity.end_tool(at(80));
        assert_eq!(rows(&activity, 600), 0);

        // One that ends just after its rows came up keeps them a moment.
        activity.begin_tool("slower", at(1000));
        assert!(rows(&activity, 1500) > 0);
        activity.end_tool(at(1510));
        assert_eq!(activity.running(), None);
        assert!(rows(&activity, 1600) > 0);
        // The next tool takes them over without a gap.
        activity.begin_tool("next", at(1700));
        assert!(activity.tool_rows(60, at(1700))[0].contains("next"));
        activity.end_tool(at(3000));
        assert_eq!(rows(&activity, 3000), 0);
    }

    #[test]
    fn shift_up_and_down_step_the_effort_and_stop_at_the_ends() {
        let keys = super::split_keys(b"a\x1b[1;2A\x1b[1;2A\x1b[1;2Bb");
        assert_eq!((keys.effort_steps, keys.text), (1, b"ab".to_vec()));
        assert_eq!(super::effort_after("", 0), "");
        assert_eq!(super::effort_after("", 1), "high");
        assert_eq!(super::effort_after("medium", -1), "low");
        assert_eq!(super::effort_after("low", -5), "low");
        assert_eq!(super::effort_after("high", 1), "xhigh");
        assert_eq!(super::effort_after("high", 9), "max");
    }

    #[test]
    fn long_activity_labels_are_cut_to_the_row() {
        let (label, details) = super::fit_activity(&"x".repeat(200), "12s", 60);
        assert_eq!(label.chars().count(), 56);
        assert!(label.ends_with('…'));
        assert!(details.is_empty());
        let (label, details) = super::fit_activity("Writing…", "12s · ~300 tokens", 60);
        assert_eq!(
            (label.as_str(), details.as_str()),
            ("Writing…", "12s · ~300 tokens")
        );
    }

    #[test]
    fn shift_tab_is_counted_and_other_escape_sequences_are_dropped() {
        let keys = super::split_keys(b"ab\x1b[Zc\x1b[B\x1bOP\x1b[1;5Cd\x1b[Z");
        // Down stays, as Ctrl+N, for the `/` menu (typed text ignores it).
        assert_eq!(keys.text, b"abc\x0ed");
        assert_eq!(keys.back_tabs, 2);
        assert!(keys.scrolls.is_empty());
    }

    #[test]
    fn kitty_keyboard_reports_become_the_legacy_keys() {
        // Ctrl+Enter, Enter, Esc, Ctrl+C, Ctrl+A, Shift+Tab, Ctrl+O, Alt+x.
        let keys = super::split_keys(
            b"a\x1b[13;5ub\x1b[13u\x1b[27u\x1b[99;5u\x1b[97;5u\x1b[9;2u\x1b[111;5u\x1b[120;3u",
        );
        assert_eq!(keys.text, b"a\x1eb\r\x01");
        assert_eq!(keys.escapes, 1);
        assert_eq!(keys.interrupts, 1);
        assert_eq!(keys.back_tabs, 1);
        assert_eq!(keys.fold_toggles, 1);
    }

    #[test]
    fn a_message_with_an_image_waits() {
        assert_eq!(super::split_keys(b"see \x1b[118;5u!").text, b"see \x16!");
        assert!(super::waits_for_turn_end("see [Image #1]"));
        assert!(!super::waits_for_turn_end("just text"));
    }

    #[test]
    fn ctrl_shift_c_copies_and_does_not_stop_the_reply() {
        let keys = super::split_keys(b"\x1b[99;6u");
        assert_eq!((keys.copies, keys.interrupts), (1, 0));
    }

    #[cfg(unix)]
    #[test]
    fn a_paste_is_told_from_typing_however_the_reads_cut_it() {
        use super::imp::{Input, InputReader};
        let bytes = "ab\x1b[200~one\r\ntwö \x1b[31m\x1b[201~c\x1b[D\x1b[200~x\x1b[201~".as_bytes();
        let pastes = ["one\r\ntwö \x1b[31m", "x"];
        for size in 1..=bytes.len() {
            let mut reader = InputReader::default();
            let (mut keys, mut pasted) = (Vec::new(), Vec::new());
            for part in bytes.chunks(size) {
                for input in reader.feed(part) {
                    match input {
                        Input::Keys(typed) => keys.extend(typed),
                        Input::Paste(text) => pasted.push(text),
                    }
                }
            }
            // A read of just ESC is the Esc key, so single bytes differ.
            if size > 1 {
                assert_eq!(pasted, pastes, "reads of {size}");
                assert_eq!(keys, b"abc\x1b[D", "reads of {size}");
            }
        }
        // A paste whose end never comes is over after a while.
        let mut reader = InputReader::default();
        assert!(reader.feed(b"\x1b[200~lost").is_empty());
        let ended = (0..10).find_map(|_| reader.idle());
        assert_eq!(ended, Some(Input::Paste("lost".to_string())));
    }

    #[test]
    fn cursor_keys_stay_in_the_text_as_control_bytes() {
        let keys = super::split_keys(
            b"a\x1b[Db\x1b[C\x1bOD\x1bOC\x1b[H\x1bOH\x1b[1~\x1b[7~\x1b[F\x1bOF\x1b[4~\x1b[8~\x1b[3~\x1b[A\x1bOA",
        );
        assert_eq!(
            keys.text,
            b"a\x02b\x06\x02\x06\x01\x01\x01\x01\x05\x05\x05\x05\x04\x10\x10"
        );
    }

    #[test]
    fn wheel_and_page_keys_scroll() {
        use super::Scroll;
        let keys = super::split_keys(b"\x1b[<64;10;5M\x1b[<65;10;5M\x1b[<0;3;3M\x1b[<0;3;3m\x1b[5~\x1b[6~\x1b[1;5H\x1b[1;5Fx");
        assert_eq!(
            keys.wheels,
            vec![
                (Scroll::Up(super::wheel_rows()), 4, 9),
                (Scroll::Down(super::wheel_rows()), 4, 9),
            ],
            "wheel turns keep where the pointer is"
        );
        assert_eq!(
            keys.scrolls,
            vec![
                Scroll::PageUp,
                Scroll::PageDown,
                Scroll::Top,
                Scroll::Bottom,
            ]
        );
        assert_eq!(keys.text, b"x", "clicks are not typed text");
        assert_eq!(
            keys.mice,
            vec![
                super::screen::Mouse::Press { row: 2, col: 2 },
                super::screen::Mouse::Release { row: 2, col: 2 },
            ]
        );
    }

    #[test]
    fn drags_are_read_and_modified_clicks_left_alone() {
        use super::screen::Mouse;
        let keys =
            super::split_keys(b"\x1b[<0;1;1M\x1b[<32;9;4M\x1b[<0;9;4m\x1b[<4;2;2M\x1b[<2;2;2M");
        assert_eq!(
            keys.mice,
            vec![
                Mouse::Press { row: 0, col: 0 },
                Mouse::Drag { row: 3, col: 8 },
                Mouse::Release { row: 3, col: 8 },
            ]
        );
        assert!(keys.text.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn escape_sequences_cut_by_a_read_are_held_back() {
        use super::imp::complete_len;
        // A wheel report split across two reads: the head waits.
        assert_eq!(complete_len(b"\x1b[<64;10;5M\x1b[<6"), 11);
        assert_eq!(complete_len(b"ab\x1b"), 2);
        // Complete input, a lone Esc and Alt+key go through whole.
        assert_eq!(complete_len(b"x\x1b[<65;10;5M"), 12);
        assert_eq!(complete_len(b"\x1b"), 1);
        assert_eq!(complete_len(b"\x1bb"), 2);
        assert_eq!(complete_len(b"plain"), 5);
    }

    #[test]
    fn btw_lines_wait_for_the_end_of_the_turn() {
        let _turn = super::simulate_queued_during_turn("/btw what is trident?");
        super::QUEUED
            .lock()
            .unwrap()
            .push("also run the tests".to_string());
        assert_eq!(
            super::take_queued_for_running_turn(),
            vec!["also run the tests".to_string()]
        );
        assert_eq!(
            super::take_queued(),
            Some("/btw what is trident?".to_string())
        );
        assert!(!super::is_btw("/btwx"));
    }

    #[test]
    fn spinner_plays_forwards_then_backwards() {
        let frames = (0..10)
            .map(|step| spinner_frame(Duration::from_millis(step * 120)))
            .collect::<Vec<_>>();
        assert_eq!(frames[0], SPINNER_FRAMES[0]);
        assert_eq!(frames[5], SPINNER_FRAMES[5]);
        assert_eq!(frames[6], SPINNER_FRAMES[4]);
        assert_eq!(frames[9], SPINNER_FRAMES[1]);
    }

    #[test]
    fn footer_keeps_the_mode_and_drops_details_that_do_not_fit() {
        let hints = vec!["esc to interrupt".to_string()];
        let right = vec![
            "local/qwen3.6".to_string(),
            "ctx 6.3k/16k (39%)".to_string(),
        ];
        let line = super::compose_footer("⏵⏵ auto mode on", "", &hints, &right, 80, false);
        assert!(line.starts_with("  ⏵⏵ auto mode on · esc to interrupt  "));
        assert!(line.ends_with("  local/qwen3.6 · ctx 6.3k/16k (39%)"));
        assert_eq!(line.chars().count(), 79);
        let line = super::compose_footer("⏵⏵ auto mode on", "", &[], &right, 40, false);
        assert!(line.starts_with("  ⏵⏵ auto mode on  "));
        assert!(line.ends_with("  local/qwen3.6"));
    }

    /// The buffers are process-wide, so the steps run in one test.
    #[test]
    fn typing_during_a_turn_queues_lines_and_keeps_unfinished_text() {
        let _exclusive = super::exclusive_queue();
        while take_queued().is_some() {}
        let _ = take_type_ahead();

        // Pasted line breaks stay in the text until Enter is pressed.
        record_type_ahead(b"fix: !\x02");
        super::paste(Some("a\r\n\tb\rc\x07"));
        assert_eq!(queued_count(), 0);
        record_type_ahead(b"\r");
        assert_eq!(take_queued().as_deref(), Some("fix: a\n\tb\nc!"));
        super::insert_pasted(&super::Pasted::Image("[Image #1]".to_string()));
        assert_eq!(take_type_ahead(), "[Image #1] ");

        record_type_ahead(b"helo\x7flo\rsecond one\r  \rdraft\x01");
        assert_eq!(queued_count(), 2);
        assert_eq!(take_queued().as_deref(), Some("hello"));
        assert_eq!(take_queued().as_deref(), Some("second one"));
        assert_eq!(take_queued(), None, "blank lines are not queued");
        assert_eq!(take_type_ahead(), "draft");

        // Ctrl+Enter queues like Enter and asks for the reply to be cut off,
        // only when something is queued; a new model request clears it.
        super::clear_send_now();
        record_type_ahead(b"\x1e");
        assert!(!super::send_now_requested(), "nothing queued");
        record_type_ahead(b"stop, use the other file\x1e");
        assert!(super::send_now_requested());
        assert_eq!(take_queued().as_deref(), Some("stop, use the other file"));
        super::begin_model_request();
        assert!(!super::send_now_requested());

        record_type_ahead(b"a\rb\rtail");
        unqueue_into_type_ahead();
        assert_eq!(queued_count(), 0);
        assert_eq!(take_type_ahead(), "a\nb\ntail");

        // Arrows move the cursor: typing and Backspace act there, in the
        // order the keys arrived.
        record_type_ahead(
            &super::split_keys(b"fix teh bug\x1b[D\x1b[D\x1b[D\x1b[D\x7f\x7fhe").text,
        );
        record_type_ahead(&super::split_keys(b"\x1bOH!\x1b[F?").text);
        assert_eq!(take_type_ahead(), "!fix the bug?");
        record_type_ahead(&super::split_keys(b"h\xc3\xa9llo\x1b[1~\x1b[3~\x1b[C\x1b[C\x15").text);
        record_type_ahead(&super::split_keys(b"\x1b[4~\x1b[D\x0b").text);
        assert_eq!(
            take_type_ahead(),
            "l",
            "Ctrl+U and Ctrl+K cut around the cursor, by chars"
        );
        record_type_ahead(b"x\rnext");
        assert_eq!(take_queued().as_deref(), Some("x"));
        record_type_ahead(&super::split_keys(b"\x1b[D\x1b[D!").text);
        assert_eq!(
            take_type_ahead(),
            "ne!xt",
            "Enter leaves the cursor in the new line"
        );

        // Up pulls queued messages back to edit, in front of what is being
        // typed, with the cursor after them; Enter queues the result again.
        record_type_ahead(b"fix teh tests\rand docs\rdraft");
        assert_eq!(queued_count(), 2);
        record_type_ahead(&super::split_keys(b"\x1b[A").text);
        assert_eq!(queued_count(), 0);
        let right7 = b"\x1b[C".repeat(7);
        let mut keys = b" too\x1b[H".to_vec();
        keys.extend_from_slice(&right7);
        keys.extend_from_slice(b"\x7f\x7fhe\r");
        record_type_ahead(&super::split_keys(&keys).text);
        assert_eq!(
            take_queued().as_deref(),
            Some("fix the tests\nand docs too\ndraft")
        );
        record_type_ahead(&super::split_keys(b"\x1b[Ax").text);
        assert_eq!(
            take_type_ahead(),
            "x",
            "Up with nothing queued does nothing"
        );
    }

    #[test]
    fn queued_prompts_show_their_text() {
        let rows = |queued: &[&str], width| {
            let queued: Vec<String> = queued.iter().map(ToString::to_string).collect();
            super::queued_rows(&queued, width)
                .iter()
                .map(|row| row.replace(super::DIM_SGR, "").replace("\x1b[0m", ""))
                .collect::<Vec<_>>()
        };
        assert!(rows(&[], 40).is_empty());
        assert_eq!(
            rows(&["run the tests", "a\nb"], 40),
            ["❯ run the tests", "❯ a↵b"]
        );
        assert_eq!(rows(&["abcdefgh"], 8), ["❯ abcde…"]);
        assert_eq!(rows(&["日本語日本語"], 8), ["❯ 日本…"]);
        assert_eq!(
            rows(&["1", "2", "3", "4", "5", "6"], 40).last().unwrap(),
            "  … 2 more"
        );
    }

    #[test]
    fn type_ahead_field_draws_the_cursor_where_it_is() {
        let field = super::type_ahead_field;
        assert_eq!(field("abc", 3, 20), "abc\x1b[7m \x1b[0m");
        assert_eq!(field("abc", 1, 20), "a\x1b[7mb\x1b[0mc");
        // Too long: the end shows, unless the cursor is further left.
        assert_eq!(field("abcdefgh", 8, 4), "fgh\x1b[7m \x1b[0m");
        assert_eq!(field("abcdefgh", 2, 4), "\x1b[7mc\x1b[0mdef");
        assert_eq!(field("abcdefgh", 6, 4), "f\x1b[7mg\x1b[0mh");
        assert_eq!(
            field("a\nb", 3, 20),
            "a↵b\x1b[7m \x1b[0m",
            "line breaks keep one row"
        );
    }
}
