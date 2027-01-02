//! Full-screen mode, like Claude Code's: ene draws the whole window. The
//! conversation fills the top and scrolls inside ene (mouse wheel, PgUp/
//! PgDn, Ctrl+Home/Ctrl+End), and the input box and status line stay at the
//! bottom whatever is scrolled, growing for a long prompt or a question and
//! shrinking back afterwards.
//!
//! For the whole session stdout and stderr go into a pipe. A relay thread
//! feeds what arrives into the conversation (a [`Buffer`] of styled lines),
//! except bytes marked as the bottom pane (the input box and prompts, see
//! [`write_pane`]), which go into a second buffer that wraps like a real
//! terminal so their cursor-relative redraws keep working. A draw thread
//! paints the window from both, changed rows only, and follows resizes.
//! During a turn the pane shows the activity block instead.
//!
//! On exit the window is given back and the conversation is printed into the
//! terminal's history, so it is still there to scroll through.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::live::{split_marks, Event, MARK_END, MARK_START};
use super::vt::{self, Buffer};
use super::{side, Scroll};

/// Lines of conversation kept; older ones are dropped.
const MAX_LINES: usize = 20_000;

/// Shortest time between two draws, so a burst of output is drawn once.
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// The activity block's animation step.
const ANIMATION: Duration = Duration::from_millis(100);
/// How often the size is checked while nothing happens.
const IDLE_CHECK: Duration = Duration::from_millis(250);
/// Alternate screen, mouse reports with drags and movement (SGR encoding),
/// no autowrap, cleared.
const ENTER: &[u8] = b"\x1b[?1049h\x1b[?1002h\x1b[?1003h\x1b[?1006h\x1b[?7l\x1b[2J";
const LEAVE: &[u8] = b"\x1b]22;default\x1b\\\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l\x1b[?7h\x1b[?25h\x1b[?1049l";
const JUMP_HINT: &str = " Jump to bottom (ctrl+End) ↓ ";
/// The first line of the focus view.
const FOCUS_HEADER: &str = "\x1b[2m── focus view · /focus for all ──\x1b[0m\r\n";
/// Longest wait for the rest of a pane redraw before drawing anyway.
const PANE_WRITE_WAIT: Duration = Duration::from_millis(50);
/// The same for a group of tool calls, whose results can be long.
const FOLD_WRITE_WAIT: Duration = Duration::from_millis(300);
/// How long "Copied" stays in the bottom row after a selection.
const NOTICE_TIME: Duration = Duration::from_secs(2);
/// Narrowest window that has room for the side panel.
pub const SIDE_PANEL_MIN_COLS: usize = 110;
/// The rule between the conversation and the side panel.
const PANEL_RULE: &str = "\x1b[38;5;240m│\x1b[0m";
const CLOSE_MARK: &str = "✕";

/// Draws the side panel's content `width` columns wide: one string per row,
/// each exactly `width` columns. Called from the draw thread, outside the
/// screen's lock, and again only when the width changes.
pub type PanelRender = Arc<dyn Fn(usize) -> Vec<String> + Send + Sync>;

/// A panel to the right of the conversation (the diff panel).
struct Panel {
    /// What it shows, for the notice when the window is too narrow.
    name: String,
    render: PanelRender,
    /// The rows last drawn and the width they were drawn for.
    rows: Option<(usize, Arc<Vec<String>>)>,
    /// First content row shown.
    scroll: usize,
    buttons: Vec<PanelButton>,
}

/// A button at the top of a pane; a click hands `action` to the open
/// handler ([`Target::Button`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelButton {
    pub label: String,
    pub action: String,
}

/// Draws a viewer's content for a space `cols` by `rows`. Called from the
/// draw thread, outside the screen's lock, when the size changes.
pub type ViewerRender = Arc<dyn Fn(usize, usize) -> ViewerContent + Send + Sync>;

/// What a viewer shows.
#[derive(Debug, Clone, Default)]
pub struct ViewerContent {
    /// Sent to the terminal once, before the rows (an image's data).
    pub setup: Vec<u8>,
    pub rows: Vec<String>,
}

/// Something shown large in place of the conversation: an image that was
/// clicked, a file in a window too narrow for the side panel.
struct Viewer {
    title: String,
    render: ViewerRender,
    /// The rows last drawn and the size they were drawn for.
    rows: Option<DrawnRows>,
    scroll: usize,
}

type DrawnRows = ((usize, usize), Arc<Vec<String>>);

/// A small box over the lower right corner of the conversation (the image
/// the cursor is on).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Popup {
    /// Sent to the terminal once, before the rows (an image's data).
    pub setup: Vec<u8>,
    /// Its rows, each `cols` wide.
    pub rows: Vec<String>,
    pub cols: usize,
}

/// The animated picture at the top of the conversation.
struct Mascot {
    frames: Vec<(Vec<vt::Line>, Duration)>,
    /// The conversation line it starts on; `None` until its mark arrives.
    line: Option<usize>,
    shown: usize,
    since: Instant,
}

/// Something in the conversation a click opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A web address.
    Link(String),
    /// An existing file, and the line after its name (`main.rs:12`).
    File(PathBuf, Option<usize>),
    /// An inline image, by its id (its placeholder's colour).
    Image(u32),
    /// A pane's button, by its action. Never made from conversation text.
    Button(String),
}

/// A target under the pointer: its conversation line and cells, and where
/// the pointer is on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hover {
    line: usize,
    from: usize,
    to: usize,
    target: Target,
    row: usize,
    col: usize,
}

/// Output with a short and a full form (a tool call, its result, a
/// thinking block): the conversation holds one, the other waits here until
/// a click on it or Ctrl+O swaps them.
struct Fold {
    /// Its first conversation line and how many lines it takes now.
    start: usize,
    len: usize,
    /// The form not shown.
    other: Vec<vt::Line>,
    open: bool,
    /// Still being added to: [`fold_drop_live`] takes it back.
    live: bool,
}

/// The background-task view: one shell's live output in place of the
/// conversation (see [`open_tasks_view`]).
struct TasksView {
    id: String,
    /// Rows scrolled up from the end; 0 follows new output.
    scroll: usize,
}

/// Output of a task kept for the view: its last part is enough.
const TASK_VIEW_BYTES: usize = 64 * 1024;
/// The footer's count of running shells, which a click opens the view on.
const FOOTER_SHELLS: &str = " shell";

/// A live fold taken back, to show its newer form the same way.
struct ReplacedFold {
    since: Instant,
    start: usize,
    len: usize,
    /// It was expanded, so its newer form is too.
    open: bool,
    /// Where the user had scrolled to and what was selected.
    anchor: Option<(usize, usize)>,
    selection: Option<Selection>,
    selecting: bool,
}

/// A fold being received (between the `fold` and `fold-end` marks).
struct FoldBuild {
    start: usize,
    /// Where the short form ended; set once the full form is arriving.
    brief_end: Option<usize>,
    full: Buffer,
    live: bool,
}

/// Where the last frame put things, for mouse hits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Layout {
    /// Columns the conversation used.
    conversation_cols: usize,
    /// Rows the conversation (and panel) used.
    height: usize,
    /// The first row of the pane.
    pane_top: usize,
    /// The panel's first column (its rule), when it is shown.
    panel_left: Option<usize>,
    /// The panel's ✕, as (row, col).
    panel_close: Option<(usize, usize)>,
    /// The ✕ of the `/btw` box.
    chat_close: Option<(usize, usize)>,
    /// The too-narrow notice's ✕, as (row, col).
    notice_close: Option<(usize, usize)>,
    /// The "Jump to bottom" hint, as (row, first col, past last col).
    jump_hint: Option<(usize, usize, usize)>,
    /// The footer's "N shells", as (row, first col, past last col).
    footer_shells: Option<(usize, usize, usize)>,
    /// The viewer's ✕, as (row, first col, past last col).
    viewer_close: Option<(usize, usize, usize)>,
    /// The task view's ✕ and stop button, as (row, first col, past last col).
    view_close: Option<(usize, usize, usize)>,
    view_stop: Option<(usize, usize, usize)>,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Leaving does not print the conversation (see [`leave_nothing_behind`]).
static LEAVE_NOTHING: AtomicBool = AtomicBool::new(false);
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
/// Puts selected text on the clipboard; set by the binary (see
/// [`set_copy_handler`]). Returns false when nothing could take it.
static COPY_HANDLER: Mutex<Option<CopyHandler>> = Mutex::new(None);
type CopyHandler = fn(&str) -> bool;
/// Opens what was clicked; set by the binary (see [`set_open_handler`]).
static OPEN_HANDLER: Mutex<Option<OpenHandler>> = Mutex::new(None);
type OpenHandler = fn(Target);

/// A mouse event over the window, in 0-based screen cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    /// Left button pressed.
    Press { row: usize, col: usize },
    /// Moved with the left button held.
    Drag { row: usize, col: usize },
    /// Left button released.
    Release { row: usize, col: usize },
    /// Moved with no button held.
    Move { row: usize, col: usize },
}

/// A mouse selection in the conversation, as (line, cell) positions, so it
/// stays on the same text while scrolling and while output arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Selection {
    anchor: (usize, usize),
    head: (usize, usize),
}

impl Selection {
    /// First position and the position just past the last selected cell.
    fn range(self) -> ((usize, usize), (usize, usize)) {
        let (start, end) = if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        };
        (start, (end.0, end.1 + 1))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Session {
    shared: Arc<Shared>,
    /// The terminal's own stdout and stderr, to put back.
    stdout: OwnedFd,
    stderr: OwnedFd,
    draw: Option<JoinHandle<()>>,
    /// `stty -g` from before the session, to put back.
    tty_modes: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    stop: AtomicBool,
    /// `sync` marks sent and handled, so [`leave`] can wait for the relay.
    sent: AtomicU64,
    handled: AtomicU64,
}

struct State {
    conversation: Buffer,
    pane: Buffer,
    /// A turn is running: the activity block replaces the pane.
    block: bool,
    /// The relay is inside marked pane bytes.
    in_pane: bool,
    /// When the relay entered the pane bytes it is in.
    pane_since: Instant,
    /// The focus view: the last prompt, one line per tool call and the
    /// final reply (see [`focus_write`]); shown instead of the
    /// conversation while `focus_mode` is on.
    focus: Buffer,
    focus_mode: bool,
    /// The relay is inside marked focus bytes.
    in_focus: bool,
    /// The top row shown while scrolled up, as (line, row within the
    /// line); `None` follows the end of the conversation.
    anchor: Option<(usize, usize)>,
    /// The conversation area at the last draw (rows, columns).
    view: (usize, usize),
    dirty: bool,
    passthrough: Vec<u8>,
    selection: Option<Selection>,
    /// The left button is down and moving it extends the selection.
    selecting: bool,
    /// The conversation rows of the last draw, as (line, start cell, end
    /// cell), to map mouse positions to text.
    shown_rows: Vec<(usize, usize, usize)>,
    /// A short message in the bottom row ("Copied …"), until it expires.
    notice: Option<(String, Instant)>,
    panel: Option<Panel>,
    /// A file opened beside the conversation, shown in place of `panel`.
    file_panel: Option<Panel>,
    /// The shown pane's buttons, as (row, first col, past last col, action).
    panel_buttons: Vec<(usize, usize, usize, String)>,
    viewer: Option<Viewer>,
    /// What the pointer is on.
    hover: Option<Hover>,
    /// A target that was clicked, to be opened outside the lock.
    clicked: Option<Target>,
    /// The pointer has the shape of a hand.
    pointer_is_hand: bool,
    /// Columns each unwrapped block is scrolled to the right.
    sideways: HashMap<u32, usize>,
    /// The user closed the panel (its ✕, `/diffpanel off`).
    panel_closed: bool,
    /// The user dismissed the "too narrow for the panel" notice.
    narrow_notice_dismissed: bool,
    layout: Layout,
    /// Collapsible output, in conversation order.
    folds: Vec<Fold>,
    fold_build: Option<FoldBuild>,
    /// The live fold that is gone while its newer form is not complete yet.
    fold_replaced: Option<ReplacedFold>,
    tasks_view: Option<TasksView>,
    popup: Option<Popup>,
    mascot: Option<Mascot>,
}

/// Whether full-screen mode is wanted: `ENE_FULLSCREEN=0` turns it off,
/// else the `tui` user setting (`/tui default` saves `"default"`).
#[must_use]
pub fn enabled() -> bool {
    std::env::var("ENE_FULLSCREEN").map_or_else(
        |_| runtime::read_user_setting("tui").as_deref() != Some("default"),
        |value| {
            !matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        },
    )
}

/// Whether ene is drawing the whole window.
#[must_use]
pub fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

/// Gives the window back when dropped (see [`enter`]).
pub struct ScreenGuard(());

impl Drop for ScreenGuard {
    fn drop(&mut self) {
        leave();
    }
}

/// Starts full-screen mode when it is enabled and stdin and stdout are a
/// terminal. Keep the guard for as long as the window should be drawn.
#[must_use]
pub fn enter() -> Option<ScreenGuard> {
    if active() || !enabled() || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return None;
    }
    let session = start().ok()?;
    *lock(&SESSION) = Some(session);
    ACTIVE.store(true, Ordering::SeqCst);
    install_panic_hook();
    Some(ScreenGuard(()))
}

fn start() -> io::Result<Session> {
    let _ = io::stdout().flush();
    // Mouse reports stay on for the whole session, but the keyboard is only
    // read while the input box, a prompt or the turn watcher is up. With echo
    // on, wheel reports arriving in between (a slow command, auto-compaction)
    // would be printed over the window as `^[[<64;10;5M`. Everything that
    // reads the keyboard saves and restores the modes it finds, so turning
    // echo off here keeps it off for all of them.
    let tty_modes = super::imp::stty(&["-g"]);
    if tty_modes.is_some() {
        super::imp::stty(&["-echo"]);
    }
    let stdout = rustix::io::dup(io::stdout())?;
    let stderr = rustix::io::dup(io::stderr())?;
    let tty = File::from(stdout.try_clone()?);
    let (reader, writer) = io::pipe()?;
    let shared = Arc::new(Shared {
        state: Mutex::new(State::new()),
        wake: Condvar::new(),
        stop: AtomicBool::new(false),
        sent: AtomicU64::new(0),
        handled: AtomicU64::new(0),
    });
    let relay_shared = Arc::clone(&shared);
    thread::Builder::new()
        .name("ene-screen-relay".to_string())
        .spawn(move || relay(&relay_shared, reader))?;
    let draw_shared = Arc::clone(&shared);
    let draw = thread::Builder::new()
        .name("ene-screen-draw".to_string())
        .spawn(move || draw_loop(&draw_shared, tty))?;
    let redirected =
        rustix::stdio::dup2_stdout(&writer).and_then(|()| rustix::stdio::dup2_stderr(&writer));
    if let Err(error) = redirected {
        let _ = rustix::stdio::dup2_stdout(&stdout);
        let _ = rustix::stdio::dup2_stderr(&stderr);
        shared.stop.store(true, Ordering::SeqCst);
        shared.wake.notify_all();
        let _ = draw.join();
        restore_tty_modes(tty_modes.as_deref());
        return Err(error.into());
    }
    drop(writer);
    Ok(Session {
        shared,
        stdout,
        stderr,
        draw: Some(draw),
        tty_modes,
    })
}

/// ene is ending: [`leave`] gives the window back as it was before, without
/// printing the conversation into the terminal's history.
pub fn leave_nothing_behind() {
    LEAVE_NOTHING.store(true, Ordering::SeqCst);
}

/// Gives the window back and prints the conversation into the terminal's
/// history (unless [`leave_nothing_behind`] was called).
pub fn leave() {
    if !active() {
        return;
    }
    sync();
    let Some(mut session) = lock(&SESSION).take() else {
        return;
    };
    ACTIVE.store(false, Ordering::SeqCst);
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    let _ = rustix::stdio::dup2_stdout(&session.stdout);
    let _ = rustix::stdio::dup2_stderr(&session.stderr);
    session.shared.stop.store(true, Ordering::SeqCst);
    session.shared.wake.notify_all();
    if let Some(draw) = session.draw.take() {
        let _ = draw.join();
    }
    restore_tty_modes(session.tty_modes.as_deref());
    if LEAVE_NOTHING.load(Ordering::SeqCst) {
        return;
    }
    let state = lock(&session.shared.state);
    let lines = &state.conversation.lines;
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(0, |last| last + 1);
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(&state.conversation.graphics);
    for line in &lines[..end] {
        let _ = writeln!(stdout, "{}", vt::render_cells(line));
    }
    let _ = stdout.flush();
}

/// Puts the terminal back for an unexpected exit, such as a fatal signal
/// (SIGTERM/SIGHUP) where neither the guards' `Drop` nor the panic hook runs.
/// Safe to call from a signal-handling thread: it never waits on anything.
pub fn restore_for_exit() {
    emergency_restore();
}

/// After a panic: put the terminal back without waiting for anything.
fn emergency_restore() {
    // Undo the turn watcher's raw/no-echo modes first, so a panic never leaves
    // the terminal in `-echo`. This matters outside the full-screen view too,
    // where the early return below (screen not active) would otherwise skip
    // every restore.
    super::imp::TerminalModes::emergency_restore_modes();
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let Ok(guard) = SESSION.try_lock() else {
        return;
    };
    if let Some(session) = guard.as_ref() {
        session.shared.stop.store(true, Ordering::SeqCst);
        let _ = rustix::stdio::dup2_stdout(&session.stdout);
        let _ = rustix::stdio::dup2_stderr(&session.stderr);
        let _ = io::stdout().write_all(LEAVE);
        let _ = io::stdout().flush();
        restore_tty_modes(session.tty_modes.as_deref());
    }
}

fn restore_tty_modes(modes: Option<&str>) {
    if let Some(modes) = modes {
        super::imp::stty(&[modes]);
    }
}

fn install_panic_hook() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            emergency_restore();
            previous(info);
        }));
    });
}

fn shared() -> Option<Arc<Shared>> {
    lock(&SESSION)
        .as_ref()
        .map(|session| Arc::clone(&session.shared))
}

fn with_state(update: impl FnOnce(&mut State)) {
    if let Some(shared) = shared() {
        let mut state = lock(&shared.state);
        update(&mut state);
        state.dirty = true;
        drop(state);
        shared.wake.notify_all();
    }
}

fn mark_bytes(name: &[u8]) -> Vec<u8> {
    let mut mark = MARK_START.to_vec();
    mark.extend_from_slice(name);
    mark.extend_from_slice(MARK_END);
    mark
}

/// Writes a mark behind everything printed so far.
fn mark(name: &[u8]) {
    let _ = io::stderr().flush();
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(&mark_bytes(name));
    let _ = stdout.flush();
}

/// Waits (briefly) until the relay has taken in everything printed so far.
fn sync() {
    let Some(shared) = shared() else {
        return;
    };
    let target = shared.sent.fetch_add(1, Ordering::SeqCst) + 1;
    mark(b"sync");
    let deadline = Instant::now() + Duration::from_secs(1);
    while shared.handled.load(Ordering::SeqCst) < target && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(2));
    }
}

/// Draws into the bottom pane: `bytes` are what the caller would write to a
/// terminal (relative cursor moves, erases, text). Without full-screen mode
/// they go to stdout as they are.
pub fn write_pane(bytes: &[u8]) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    if active() {
        let mut framed = mark_bytes(b"p");
        framed.extend_from_slice(bytes);
        framed.extend_from_slice(&mark_bytes(b"o"));
        stdout.write_all(&framed)?;
    } else {
        stdout.write_all(bytes)?;
    }
    stdout.flush()
}

/// Starts a new, empty pane (an input box or prompt is about to draw).
pub fn begin_pane() {
    if active() {
        mark(b"begin");
    }
}

/// Moves what the pane shows above its cursor into the conversation (a
/// submitted prompt), then empties it.
pub fn commit_pane() {
    if active() {
        mark(b"commit");
    }
}

/// Empties the pane.
pub fn clear_pane() {
    if active() {
        mark(b"clear");
    }
}

/// Which row of the pane is at `row` of the window, for clicks on what a
/// prompt drew.
#[must_use]
pub fn pane_row(row: usize) -> Option<usize> {
    let shared = shared()?;
    let top = lock(&shared.state).layout.pane_top;
    row.checked_sub(top)
}

/// Empties the conversation (Ctrl+L, `/clear`).
pub fn clear_conversation() {
    with_state(|state| {
        state.conversation = Buffer::new(None);
        state.focus = Buffer::new(None);
        state.anchor = None;
        state.selection = None;
        state.selecting = false;
        state.folds.clear();
        state.fold_build = None;
        state.hover = None;
        state.sideways.clear();
        state.viewer = None;
        state.mascot = None;
    });
}

/// Shows `popup` over the conversation's lower right corner, or nothing.
pub fn set_popup(popup: Option<Popup>) {
    with_state(|state| {
        state.popup = popup.map(|mut popup| {
            state.passthrough.append(&mut popup.setup);
            popup
        });
    });
}

/// Animates the picture that is printed next: `frames` (rows of equal width,
/// and how long each shows) loop over its first cells while it is in view.
/// `setup` holds the escapes that send the images they show.
pub fn start_mascot(mut setup: Vec<u8>, frames: Vec<(Vec<String>, Duration)>) {
    if !active() || frames.is_empty() {
        return;
    }
    let frames = frames
        .into_iter()
        .map(|(rows, time)| {
            let lines = rows
                .iter()
                .map(|row| {
                    let mut buffer = Buffer::new(None);
                    buffer.feed(row.as_bytes());
                    buffer.lines.into_iter().next().unwrap_or_default()
                })
                .collect();
            (lines, time)
        })
        .collect();
    with_state(|state| {
        state.passthrough.append(&mut setup);
        state.mascot = Some(Mascot {
            frames,
            line: None,
            shown: 0,
            since: Instant::now(),
        });
    });
    mark(b"mascot");
}

/// Scrolls the conversation.
pub fn scroll(scroll: Scroll) {
    with_state(|state| state.scroll(scroll));
}

/// The mouse wheel at a screen cell: scrolls the side panel when the
/// pointer is over it, otherwise the conversation.
pub fn wheel(scroll: Scroll, row: usize, col: usize) {
    with_state(|state| {
        if state.over_panel(row, col) {
            state.scroll_panel(scroll);
        } else {
            state.scroll(scroll);
        }
    });
}

/// A sideways wheel turn at a screen cell: scrolls the code block or table
/// under the pointer `cols` columns to the right (to the left when negative).
pub fn wheel_sideways(cols: isize, row: usize, col: usize) {
    with_state(|state| state.scroll_sideways(cols, row, col));
}

/// Shows a file (`name`) beside the conversation, content row `top` first,
/// in place of the diff panel until its ✕ is clicked. The window must be
/// wide enough, see [`file_panel_fits`].
pub fn open_file_panel(name: &str, top: usize, render: PanelRender) {
    with_state(|state| {
        state.make_room_for(name);
        state.file_panel = Some(Panel {
            name: name.to_string(),
            render,
            rows: None,
            scroll: top,
            buttons: Vec::new(),
        });
    });
}

/// Shows a pane (`name`) in the file panel's place, with `buttons` above
/// its content.
pub fn open_pane(name: &str, buttons: Vec<PanelButton>, render: PanelRender) {
    with_state(|state| {
        state.make_room_for(name);
        state.file_panel = Some(Panel {
            name: name.to_string(),
            render,
            rows: None,
            scroll: 0,
            buttons,
        });
    });
}

/// New content for the open pane `name`, which keeps its scroll position;
/// false when it is no longer shown.
pub fn update_pane(name: &str, buttons: Vec<PanelButton>, render: PanelRender) -> bool {
    let mut updated = false;
    with_state(|state| {
        if let Some(panel) = state.file_panel.as_mut().filter(|panel| panel.name == name) {
            panel.buttons = buttons;
            panel.render = render;
            panel.rows = None;
            updated = true;
        }
    });
    updated
}

/// Scrolls the `/btw` chat in its pane; `Bottom` goes to the last question.
pub(super) fn scroll_side_pane(scroll: Scroll) {
    with_state(|state| {
        if state.chat_shown() {
            state.scroll_panel(scroll);
        }
    });
}

/// Whether the pane `name` is open.
#[must_use]
pub fn pane_open(name: &str) -> bool {
    shared().is_some_and(|shared| {
        lock(&shared.state)
            .file_panel
            .as_ref()
            .is_some_and(|panel| panel.name == name)
    })
}

/// Closes the file panel; false when none was open.
pub fn close_file_panel() -> bool {
    let mut open = false;
    with_state(|state| {
        state.make_room_for("");
        open = state.file_panel.take().is_some();
    });
    open
}

/// Whether the window has room for a file beside the conversation.
#[must_use]
pub fn file_panel_fits() -> bool {
    active() && super::terminal_cols() >= SIDE_PANEL_MIN_COLS
}

/// Shows something large in place of the conversation until Esc or its ✕,
/// content row `top` first.
pub fn open_viewer(title: &str, top: usize, render: ViewerRender) {
    with_state(|state| {
        state.hover = None;
        state.viewer = Some(Viewer {
            title: title.to_string(),
            render,
            rows: None,
            scroll: top,
        });
    });
}

/// Closes the viewer; false when none was open.
pub fn close_viewer() -> bool {
    let mut open = false;
    with_state(|state| open = state.viewer.take().is_some());
    open
}

/// Shows a short message in the bottom row for a moment.
pub fn show_notice(text: &str) {
    with_state(|state| state.notice = Some((text.to_string(), Instant::now())));
}

/// Shows `render`'s rows in a panel right of the conversation (when the
/// window is at least [`SIDE_PANEL_MIN_COLS`] wide), or removes the panel
/// with `None`. `name` says what it is ("diff"). Replacing the content keeps
/// the panel's scroll position.
pub fn set_side_panel(name: &str, render: Option<PanelRender>) {
    with_state(|state| match render {
        Some(render) => {
            let scroll = state.panel.as_ref().map_or(0, |panel| panel.scroll);
            state.panel = Some(Panel {
                name: name.to_string(),
                render,
                rows: None,
                scroll,
                buttons: Vec::new(),
            });
        }
        None => state.panel = None,
    });
}

/// Closes the side panel, or opens it again (which also brings back the
/// "too narrow" notice).
pub fn set_side_panel_closed(closed: bool) {
    with_state(|state| {
        state.panel_closed = closed;
        if !closed {
            state.narrow_notice_dismissed = false;
        }
    });
}

/// Whether the user closed the side panel.
#[must_use]
pub fn side_panel_closed() -> bool {
    shared().is_some_and(|shared| lock(&shared.state).panel_closed)
}

/// The width (without its rule) a side panel gets at the window's current
/// size, when one would be shown: the window is wide enough and the user
/// has not closed it.
#[must_use]
pub fn side_panel_width() -> Option<usize> {
    let shared = shared()?;
    let closed = {
        let state = lock(&shared.state);
        state.panel_closed && state.file_panel.is_none()
    };
    let cols = super::terminal_cols();
    (!closed && cols >= SIDE_PANEL_MIN_COLS).then(|| side_panel_width_for(cols))
}

/// Two fifths of a window `cols` wide, at least 44 columns.
fn side_panel_width_for(cols: usize) -> usize {
    (cols * 2 / 5).max(44)
}

/// Whether a side panel takes room from the conversation now.
#[must_use]
pub fn side_panel_shown() -> bool {
    shared().is_some_and(|shared| {
        lock(&shared.state)
            .panel_width(super::terminal_cols())
            .is_some()
    })
}

/// Columns the conversation gets: the window's width, less the side panel
/// when one is shown. `None` outside full-screen mode.
#[must_use]
pub fn conversation_cols() -> Option<usize> {
    let shared = shared()?;
    let state = lock(&shared.state);
    let cols = super::terminal_cols();
    Some(
        state
            .panel_width(cols)
            .map_or(cols, |width| cols - width - 1),
    )
}

/// Adds to the focus view (a tool call's one-line summary, the final
/// reply); `bytes` are terminal text. Kept in order with other output.
pub fn focus_write(bytes: &[u8]) {
    if !active() {
        return;
    }
    let mut framed = mark_bytes(b"F");
    framed.extend_from_slice(bytes);
    framed.extend_from_slice(&mark_bytes(b"f"));
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(&framed);
    let _ = stdout.flush();
}

/// Shows the focus view instead of the whole conversation, or back.
pub fn set_focus(on: bool) {
    with_state(|state| state.set_focus_mode(on));
}

/// Whether the focus view is shown.
#[must_use]
pub fn focus() -> bool {
    shared().is_some_and(|shared| lock(&shared.state).focus_mode)
}

/// Starts collapsible output: what is printed next is its short form,
/// up to [`fold_full`]. Print whole lines (end with a newline).
pub fn fold_begin() {
    if active() {
        mark(b"fold");
    }
}

/// [`fold_begin`] for output that is printed again when it grows (a group of
/// tool calls), see [`fold_drop_live`].
pub fn fold_begin_live() {
    if active() {
        mark(b"fold-live");
    }
}

/// Takes the last live fold's output back, so a newer form can be printed.
pub fn fold_drop_live() {
    if active() {
        mark(b"fold-drop");
    }
}

/// The live folds are complete.
pub fn fold_keep() {
    if active() {
        mark(b"fold-keep");
    }
}

/// What is printed next, up to [`fold_end`], is the full form: kept aside
/// and shown instead of the short form on a click or Ctrl+O.
pub fn fold_full() {
    if active() {
        mark(b"fold-full");
    }
}

pub fn fold_end() {
    if active() {
        mark(b"fold-end");
    }
}

/// Ctrl+O: expands every fold, or collapses them all when all are open.
pub fn toggle_all_folds() {
    with_state(State::toggle_all_folds);
}

/// Shows background task `id`'s output, live, in place of the
/// conversation; without an id the first running task, else the newest.
/// Returns false when there is no such task.
pub fn open_tasks_view(id: Option<&str>) -> bool {
    let Some(id) = pick_task(id) else {
        return false;
    };
    with_state(|state| state.tasks_view = Some(TasksView { id, scroll: 0 }));
    true
}

fn pick_task(id: Option<&str>) -> Option<String> {
    let jobs = runtime::global_background_jobs().list();
    match id {
        Some(id) => jobs.iter().any(|job| job.id == id).then(|| id.to_string()),
        None => jobs
            .iter()
            .find(|job| job.state == runtime::JobState::Running)
            .or_else(|| jobs.last())
            .map(|job| job.id.clone()),
    }
}

pub fn close_tasks_view() {
    with_state(|state| state.tasks_view = None);
}

/// Whether the background-task view is shown.
#[must_use]
pub fn tasks_view_open() -> bool {
    shared().is_some_and(|shared| lock(&shared.state).tasks_view.is_some())
}

/// Shows the next (`1`) or previous (`-1`) background task in the view.
pub fn tasks_view_step(step: isize) {
    with_state(|state| state.step_task(step));
}

/// Sets what copies a finished mouse selection to the clipboard.
pub fn set_copy_handler(handler: CopyHandler) {
    *lock(&COPY_HANDLER) = Some(handler);
}

/// Sets what opens a clicked link, file or image. It runs on a thread of
/// its own.
pub fn set_open_handler(handler: OpenHandler) {
    *lock(&OPEN_HANDLER) = Some(handler);
}

/// Selects conversation text with the mouse, like a terminal does: press,
/// drag, release. The selection is copied to the clipboard on release and
/// stays highlighted until the next click.
pub fn mouse(event: Mouse) {
    if let Mouse::Move { row, col } = event {
        // Every cell the pointer crosses is reported: draw only when what
        // it is on changes.
        let Some(shared) = shared() else {
            return;
        };
        if lock(&shared.state).pointer_moved(row, col) {
            shared.wake.notify_all();
        }
        return;
    }
    let mut copied = None;
    let mut clicked = None;
    with_state(|state| {
        copied = state.mouse(event);
        clicked = state.clicked.take();
    });
    if let (Some(target), Some(handler)) = (clicked, *lock(&OPEN_HANDLER)) {
        // Reading a file or starting a browser must not hold up input.
        let _ = thread::Builder::new()
            .name("ene-open".to_string())
            .spawn(move || handler(target));
        return;
    }
    if let Some(text) = copied {
        copy(text);
    }
}

/// Copies the selected conversation text again (Ctrl+Shift+C).
pub fn copy_selection() {
    let mut selected = None;
    with_state(|state| selected = state.selection.map(|_| state.selected_text()));
    if let Some(text) = selected.filter(|text| !text.is_empty()) {
        copy(text);
    }
}

/// Puts `text` on the clipboard and says so in the bottom row.
fn copy(text: String) {
    let Some(handler) = *lock(&COPY_HANDLER) else {
        return;
    };
    // Clipboard programs can be slow to start; input must not wait.
    let _ = thread::Builder::new()
        .name("ene-copy".to_string())
        .spawn(move || {
            let chars = text.chars().count();
            let notice = if handler(&text) {
                format!("Copied {chars} characters")
            } else {
                "Could not copy: no clipboard tool found".to_string()
            };
            with_state(|state| state.notice = Some((notice, Instant::now())));
        });
}

/// A turn started: show the activity block in the pane.
pub(super) fn begin_turn() {
    with_state(|state| {
        state.block = true;
        state.reset_pane();
    });
}

pub(super) fn end_turn() {
    with_state(|state| {
        state.block = false;
        state.popup = None;
        state.reset_pane();
    });
}

/// A prompt mid-turn reads the keyboard: it draws in the pane instead.
pub(super) fn pause_turn() {
    with_state(|state| {
        state.block = false;
        state.popup = None;
        state.reset_pane();
    });
}

pub(super) fn resume_turn() {
    with_state(|state| {
        state.block = true;
        state.reset_pane();
    });
}

/// Something in the activity block changed (typing, a new activity).
pub(super) fn mark_dirty() {
    with_state(|_| {});
}

fn relay(shared: &Shared, mut pipe: impl Read) {
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut pending = Vec::new();
    loop {
        let read = match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        pending.extend_from_slice(&buffer[..read]);
        let (events, rest) = split_marks(&pending);
        pending = rest;
        let mut state = lock(&shared.state);
        for event in events {
            match event {
                Event::Output(bytes) => state.feed(&bytes),
                Event::Mark(name) => match name.as_slice() {
                    b"p" => {
                        state.in_pane = true;
                        state.pane_since = Instant::now();
                    }
                    b"o" => state.in_pane = false,
                    b"F" => state.in_focus = true,
                    b"f" => state.in_focus = false,
                    b"begin" | b"clear" => state.reset_pane(),
                    b"commit" => state.commit_pane(),
                    b"fold" | b"fold-live" | b"fold-full" | b"fold-end" => state.fold_mark(&name),
                    b"mascot" => {
                        let line = state.next_line();
                        if let Some(mascot) = &mut state.mascot {
                            mascot.line = Some(line);
                            mascot.since = Instant::now();
                        }
                    }
                    b"fold-drop" => state.drop_live_fold(),
                    b"fold-keep" => {
                        for fold in &mut state.folds {
                            fold.live = false;
                        }
                    }
                    b"sync" => {
                        shared.handled.fetch_add(1, Ordering::SeqCst);
                    }
                    _ => {}
                },
            }
        }
        state.dirty = true;
        drop(state);
        shared.wake.notify_all();
    }
}

fn draw_loop(shared: &Shared, mut tty: File) {
    let _ = tty.write_all(ENTER);
    let _ = tty.flush();
    let mut shown: Vec<String> = Vec::new();
    let mut shown_size = (0, 0);
    let mut last_animation = Instant::now();
    while !shared.stop.load(Ordering::SeqCst) {
        let mut state = lock(&shared.state);
        if !state.dirty {
            let live = state.block || state.tasks_view.is_some();
            let wait = if live { ANIMATION } else { IDLE_CHECK };
            let wait = state.mascot_wait().map_or(wait, |due| wait.min(due));
            state = shared
                .wake
                .wait_timeout(state, wait)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        state.step_mascot();
        let size = super::terminal_size().unwrap_or((24, 80));
        let animate =
            (state.block || state.tasks_view.is_some()) && last_animation.elapsed() >= ANIMATION;
        if !state.dirty && !animate && size == shown_size {
            continue;
        }
        // A pane redraw (the input box after a keystroke) reaches the pipe in
        // pieces, because stdout is line-buffered: drawing between them
        // shows a half-drawn box for a frame, which flickers on every key.
        // So would a group of tool calls between its old line and its new one.
        if state.half_written() {
            drop(state);
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        state.dirty = false;
        if animate {
            last_animation = Instant::now();
        }
        if let Some((render, area)) = state.viewer_render_needed(usize::from(size.1)) {
            drop(state);
            let content = render(area.0, area.1);
            state = lock(&shared.state);
            state.store_viewer_content(&render, area, content);
        }
        if let Some((render, width)) = state.panel_render_needed(usize::from(size.1)) {
            // Drawn without the lock: output keeps flowing meanwhile.
            drop(state);
            let rows = render(width);
            state = lock(&shared.state);
            state.store_panel_rows(&render, width, rows);
        }
        let (frame, cursor) = state.compose(usize::from(size.0), usize::from(size.1));
        let passthrough = std::mem::take(&mut state.passthrough);
        drop(state);

        let mut out = passthrough;
        out.extend_from_slice(b"\x1b[?2026h");
        if size != shown_size {
            out.extend_from_slice(b"\x1b[2J");
            shown.clear();
            shown_size = size;
        }
        for (index, row) in frame.iter().enumerate() {
            if shown.get(index) != Some(row) {
                out.extend_from_slice(format!("\x1b[{};1H\x1b[2K{row}", index + 1).as_bytes());
            }
        }
        match cursor {
            Some((row, col)) => {
                out.extend_from_slice(format!("\x1b[{};{}H\x1b[?25h", row + 1, col + 1).as_bytes());
            }
            None => out.extend_from_slice(b"\x1b[?25l"),
        }
        out.extend_from_slice(b"\x1b[?2026l");
        shown = frame;
        let _ = tty.write_all(&out);
        let _ = tty.flush();
        thread::sleep(FRAME_INTERVAL);
    }
    let _ = tty.write_all(LEAVE);
    let _ = tty.flush();
}

/// `text` without escape sequences.
/// A pane's buttons as rows `width` wide, and where each is on screen when
/// the pane starts at column `left` (they are below the title row).
#[allow(clippy::type_complexity)]
fn button_rows(
    buttons: &[PanelButton],
    width: usize,
    left: usize,
) -> (Vec<String>, Vec<(usize, usize, usize, String)>) {
    let mut rows: Vec<String> = Vec::new();
    let mut spans = Vec::new();
    let mut used = width;
    for button in buttons {
        let label: String = button
            .label
            .chars()
            .filter(|ch| !ch.is_control())
            .take(width.saturating_sub(4))
            .collect();
        let cells = unicode_width::UnicodeWidthStr::width(label.as_str()) + 2;
        if used + 1 + cells > width {
            rows.push(String::new());
            used = 0;
        }
        let row = rows.len();
        if let Some(text) = rows.last_mut() {
            text.push_str(&format!(" \x1b[7m {label} \x1b[0m"));
        }
        let from = left + used + 1;
        spans.push((row, from, from + cells, button.action.clone()));
        used += 1 + cells;
    }
    (rows, spans)
}

fn strip_escapes(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        if chars.next_if_eq(&'[').is_some() {
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
        } else if chars.next_if_eq(&']').is_some() {
            // A hyperlink or title: up to BEL or `ESC \`.
            while let Some(ch) = chars.next() {
                if ch == '\x07' || (ch == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                    break;
                }
            }
        } else {
            chars.next();
        }
    }
    out
}

/// What a click on the word `word` opens: a web address, or a file that
/// exists (`src/main.rs`, `main.rs:12`, `~/notes.md`).
fn target_of_word(word: &str) -> Option<Target> {
    let word = word.trim_end_matches(['.', ':', '!', '?', '…']);
    if word.starts_with("https://") || word.starts_with("http://") {
        return Some(Target::Link(word.to_string()));
    }
    if let Some(path) = word.strip_prefix("file://") {
        let (path, line) = path
            .split_once("#L")
            .map_or((path, None), |(path, line)| (path, line.parse().ok()));
        return existing_file(&path.replace("%20", " ")).map(|path| Target::File(path, line));
    }
    // A bare word like "test" may be a file too, but is mostly just a word.
    if !word.contains(['/', '.']) {
        return None;
    }
    if let Some(path) = existing_file(word) {
        return Some(Target::File(path, None));
    }
    // `path:line` and `path:line:column`.
    let mut parts = word.split(':');
    let path = existing_file(parts.next()?)?;
    let line = parts.next()?;
    let line = line.split('-').next().unwrap_or(line);
    Some(Target::File(path, line.parse().ok()))
}

fn existing_file(path: &str) -> Option<PathBuf> {
    let path = match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(path),
    };
    path.is_file().then_some(path)
}

/// The id in a "background job bg3" line, when that job exists.
fn background_job_named(line: &str) -> Option<String> {
    let at = line.find("background job ")? + "background job ".len();
    let id: String = line[at..]
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect();
    runtime::global_background_jobs()
        .list()
        .iter()
        .any(|job| job.id == id)
        .then_some(id)
}

/// Where the footer's "N shells" is in a plain row, in columns.
fn footer_shells_span(row: &str) -> Option<(usize, usize)> {
    let at = row.find(FOOTER_SHELLS)?;
    let digits = row[..at]
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .count();
    if digits == 0 {
        return None;
    }
    let tail = &row[at + FOOTER_SHELLS.len()..];
    let end = at + FOOTER_SHELLS.len() + usize::from(tail.starts_with('s'));
    let from = row[..at - digits].chars().count();
    let to = row[..end].chars().count();
    Some((from, to))
}

impl State {
    fn new() -> Self {
        Self {
            conversation: Buffer::new(None),
            pane: Buffer::new(Some(super::terminal_cols())),
            block: false,
            in_pane: false,
            pane_since: Instant::now(),
            focus: Buffer::new(None),
            focus_mode: false,
            in_focus: false,
            anchor: None,
            view: (0, 0),
            dirty: true,
            passthrough: Vec::new(),
            selection: None,
            selecting: false,
            shown_rows: Vec::new(),
            notice: None,
            panel: None,
            file_panel: None,
            panel_buttons: Vec::new(),
            viewer: None,
            hover: None,
            clicked: None,
            pointer_is_hand: false,
            sideways: HashMap::new(),
            panel_closed: false,
            narrow_notice_dismissed: false,
            layout: Layout::default(),
            folds: Vec::new(),
            fold_build: None,
            fold_replaced: None,
            tasks_view: None,
            popup: None,
            mascot: None,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.in_pane {
            self.pane.set_wrap(super::terminal_cols());
            self.pane.feed(bytes);
            self.passthrough.append(&mut self.pane.passthrough);
            // Images in a submitted prompt move into the conversation.
            self.conversation.graphics.append(&mut self.pane.graphics);
        } else if self.in_focus {
            self.focus.feed(bytes);
            self.focus.passthrough.clear();
        } else if let Some(build) = self
            .fold_build
            .as_mut()
            .filter(|build| build.brief_end.is_some())
        {
            build.full.feed(bytes);
            self.passthrough.append(&mut build.full.passthrough);
        } else {
            self.conversation.feed(bytes);
            self.passthrough.append(&mut self.conversation.passthrough);
            let dropped = self.conversation.trim(MAX_LINES);
            if dropped > 0 {
                self.hover = None;
                self.selection = self.selection.and_then(|selection| {
                    let shift = |(line, cell): (usize, usize)| {
                        line.checked_sub(dropped).map(|line| (line, cell))
                    };
                    Some(Selection {
                        anchor: shift(selection.anchor)?,
                        head: shift(selection.head)?,
                    })
                });
                self.anchor = self
                    .anchor
                    .map(|(line, sub)| match line.checked_sub(dropped) {
                        Some(line) => (line, sub),
                        None => (0, 0),
                    });
                self.mascot = self.mascot.take().and_then(|mut mascot| {
                    mascot.line = match mascot.line {
                        Some(line) => Some(line.checked_sub(dropped)?),
                        None => None,
                    };
                    Some(mascot)
                });
                self.folds.retain_mut(|fold| {
                    fold.start
                        .checked_sub(dropped)
                        .map(|start| fold.start = start)
                        .is_some()
                });
                if let Some(build) = &mut self.fold_build {
                    build.start = build.start.saturating_sub(dropped);
                }
            }
        }
    }

    /// The conversation line the next output starts on.
    fn next_line(&self) -> usize {
        let buffer = &self.conversation;
        if buffer.col == 0 {
            buffer.row
        } else {
            buffer.row + 1
        }
    }

    /// Whether output that belongs together is only partly here. Not for
    /// long: a writer that stops halfway must not stop the drawing.
    fn half_written(&self) -> bool {
        self.in_pane && self.pane_since.elapsed() < PANE_WRITE_WAIT
            || self
                .fold_replaced
                .as_ref()
                .is_some_and(|fold| fold.since.elapsed() < FOLD_WRITE_WAIT)
    }

    fn fold_mark(&mut self, name: &[u8]) {
        match name {
            b"fold" | b"fold-live" => {
                self.fold_build = Some(FoldBuild {
                    live: name == b"fold-live",
                    start: self.next_line(),
                    brief_end: None,
                    full: Buffer::new(None),
                });
            }
            b"fold-full" => {
                let end = self.next_line();
                if let Some(build) = &mut self.fold_build {
                    build.brief_end = Some(end);
                }
            }
            _ => {
                let replaced = self.fold_replaced.take();
                let Some(build) = self.fold_build.take() else {
                    return;
                };
                let Some(end) = build.brief_end else {
                    return;
                };
                let rows = if build.full.col == 0 {
                    build.full.row
                } else {
                    build.full.row + 1
                };
                let full = build.full.take_lines(rows);
                if end > build.start && !full.is_empty() {
                    self.folds.push(Fold {
                        start: build.start,
                        len: end - build.start,
                        other: full,
                        open: false,
                        live: build.live,
                    });
                    if let Some(replaced) = replaced.filter(|_| build.live) {
                        self.restore_view(&replaced);
                    }
                }
            }
        }
    }

    /// Shows the newest fold as the one it replaces was shown: expanded,
    /// scrolled and selected alike. It starts with the same lines.
    fn restore_view(&mut self, old: &ReplacedFold) {
        let index = self.folds.len() - 1;
        let start = self.folds[index].start;
        if old.open {
            self.toggle_fold(index);
        }
        let end = old.start + old.len;
        // Lines before the fold stayed; its own moved with its start.
        let moved = |line: usize| {
            if line < old.start {
                Some(line)
            } else {
                (line < end).then(|| line - old.start + start)
            }
        };
        if let Some((line, sub)) = old.anchor.filter(|(line, _)| *line >= old.start) {
            if let Some(line) = moved(line) {
                self.anchor = Some((line, sub));
            }
        }
        self.selection = old.selection.and_then(|selection| {
            let place = |(line, cell): (usize, usize)| moved(line).map(|line| (line, cell));
            Some(Selection {
                anchor: place(selection.anchor)?,
                head: place(selection.head)?,
            })
        });
        self.selecting = old.selecting && self.selection.is_some();
    }

    fn drop_live_fold(&mut self) {
        let Some(index) = self.folds.iter().rposition(|fold| fold.live) else {
            return;
        };
        let fold = &self.folds[index];
        let replaced = ReplacedFold {
            since: Instant::now(),
            start: fold.start,
            len: fold.len,
            open: fold.open,
            anchor: self.anchor,
            selection: self.selection,
            selecting: self.selecting,
        };
        // Emptied by swapping its forms, so what is below moves with it.
        self.folds[index].other = Vec::new();
        self.toggle_fold(index);
        self.folds.remove(index);
        self.fold_replaced = Some(replaced);
        self.dirty = true;
    }

    /// Swaps fold `index`'s two forms; what is below moves with it.
    fn toggle_fold(&mut self, index: usize) {
        let fold = &mut self.folds[index];
        let (start, old_len) = (fold.start, fold.len);
        let other = std::mem::take(&mut fold.other);
        let new_len = other.len();
        fold.other = self.conversation.splice_lines(start, old_len, other);
        fold.len = new_len;
        fold.open = !fold.open;
        let end = start + old_len;
        let shift = |line: usize| {
            if line >= end {
                line - old_len + new_len
            } else {
                line
            }
        };
        for later in &mut self.folds[index + 1..] {
            later.start = shift(later.start);
        }
        if let Some(build) = &mut self.fold_build {
            build.start = shift(build.start);
            build.brief_end = build.brief_end.map(shift);
        }
        self.anchor = self.anchor.map(|(line, sub)| {
            if line >= end {
                (shift(line), sub)
            } else if line >= start {
                (start, 0)
            } else {
                (line, sub)
            }
        });
        self.selection = None;
        self.selecting = false;
        self.hover = None;
    }

    /// A click on conversation line `line`: opens or closes the fold it is
    /// in, keeping the fold's first row where it was on screen.
    fn click_fold(&mut self, line: usize) -> bool {
        let Some(index) = self
            .folds
            .iter()
            .position(|fold| (fold.start..fold.start + fold.len).contains(&line))
        else {
            return false;
        };
        let start = self.folds[index].start;
        let screen_row = self
            .shown_rows
            .iter()
            .position(|&(shown, _, _)| shown == start)
            .unwrap_or(0);
        self.toggle_fold(index);
        let (height, cols) = (self.view.0, self.view.1.max(1));
        // An opened fold moves up as far as it must for its end to show,
        // but never past the top of the window.
        let fold = &self.folds[index];
        let rows: usize = self.conversation.lines[fold.start..fold.start + fold.len]
            .iter()
            .map(|line| vt::row_count(line, cols))
            .sum();
        let top_row = if fold.open {
            screen_row.min(height.saturating_sub(rows + 1))
        } else {
            screen_row
        };
        self.anchor = Some(self.step_back((start, 0), top_row, cols));
        true
    }

    fn toggle_all_folds(&mut self) {
        if self.focus_mode {
            return;
        }
        let open = self.folds.iter().any(|fold| !fold.open);
        // Last first: toggling a fold moves only the folds below it.
        for index in (0..self.folds.len()).rev() {
            if self.folds[index].open != open {
                self.toggle_fold(index);
            }
        }
    }

    fn step_task(&mut self, step: isize) {
        let Some(view) = &mut self.tasks_view else {
            return;
        };
        let jobs = runtime::global_background_jobs().list();
        if jobs.is_empty() {
            return;
        }
        let at = jobs.iter().position(|job| job.id == view.id).unwrap_or(0);
        let next = (at as isize + step).rem_euclid(jobs.len() as isize) as usize;
        view.id = jobs[next].id.clone();
        view.scroll = 0;
    }

    /// The task view, `height` rows `cols` wide: a header with the task and
    /// its buttons, a rule, the end of its output, and a row of keys.
    fn tasks_view_rows(&mut self, height: usize, cols: usize) -> Vec<String> {
        let Some(view) = self.tasks_view.as_mut() else {
            return Vec::new();
        };
        let jobs = runtime::global_background_jobs().list();
        let position = jobs.iter().position(|job| job.id == view.id);
        let Some((job, output)) = runtime::global_background_jobs().peek(&view.id, TASK_VIEW_BYTES)
        else {
            self.tasks_view = None;
            return self.conversation_rows(height, cols);
        };
        let running = job.state == runtime::JobState::Running;
        // Header: what runs, then the buttons at the right edge.
        let close = " ✕ ";
        let stop = if running { " stop " } else { "" };
        let buttons = stop.chars().count() + 1 + close.chars().count();
        let state = if running {
            format!("running {}s", job.elapsed_secs)
        } else {
            job.state.to_string()
        };
        let title: String = format!(" {} · {}", job.id, job.command)
            .replace('\n', " ")
            .chars()
            .take(cols.saturating_sub(buttons + 1))
            .collect();
        let pad = cols.saturating_sub(title.chars().count() + buttons);
        let stop_col = title.chars().count() + pad;
        let header = format!(
            "\x1b[1m{title}\x1b[0m{}{}{}\x1b[7m{close}\x1b[0m",
            " ".repeat(pad),
            if running {
                format!("\x1b[7m{stop}\x1b[0m")
            } else {
                String::new()
            },
            if running { " " } else { "" },
        );
        self.layout.view_stop = running.then(|| (0, stop_col, stop_col + stop.chars().count()));
        let close_col = cols.saturating_sub(close.chars().count());
        self.layout.view_close = Some((0, close_col, cols));
        let rule = format!("\x1b[2m{}\x1b[0m", "─".repeat(cols));
        let keys = match position {
            Some(index) if jobs.len() > 1 => format!(
                " {state} · ←/→ task {} of {} · PgUp/PgDn, wheel: scroll · Esc: back",
                index + 1,
                jobs.len()
            ),
            _ => format!(" {state} · PgUp/PgDn, wheel: scroll · Esc: back"),
        };
        let keys = format!(
            "\x1b[2m{}\x1b[0m",
            keys.chars().take(cols).collect::<String>()
        );

        // The output, through the terminal emulator so colours and
        // carriage-return progress bars come out as a terminal shows them.
        let mut buffer = Buffer::new(None);
        buffer.feed(output.replace('\n', "\r\n").as_bytes());
        let mut rows: Vec<String> = Vec::new();
        for line in &buffer.lines {
            for (start, end) in vt::wrap_ranges(line, cols) {
                rows.push(vt::render_cells(&line[start..end]));
            }
        }
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        if rows.is_empty() {
            rows.push("\x1b[2m(no output yet)\x1b[0m".to_string());
        }
        let body = height.saturating_sub(3);
        let max_scroll = rows.len().saturating_sub(body);
        view.scroll = view.scroll.min(max_scroll);
        let end = rows.len() - view.scroll;
        let start = end.saturating_sub(body);
        let mut frame = vec![header, rule];
        frame.extend(rows[start..end].iter().cloned());
        frame.resize(height.saturating_sub(1), String::new());
        frame.push(keys);
        frame.truncate(height);
        self.shown_rows.clear();
        frame
    }

    fn reset_pane(&mut self) {
        self.pane = Buffer::new(Some(super::terminal_cols()));
    }

    fn commit_pane(&mut self) {
        let rows = if self.pane.col == 0 {
            self.pane.row
        } else {
            self.pane.row + 1
        };
        let lines = self.pane.take_lines(rows);
        // A new prompt starts a new focus view.
        self.focus = Buffer::new(None);
        self.focus.feed(FOCUS_HEADER.as_bytes());
        self.focus.append_lines(lines.clone());
        self.conversation.append_lines(lines);
        self.reset_pane();
    }

    fn set_focus_mode(&mut self, on: bool) {
        if self.focus_mode != on {
            self.focus_mode = on;
            self.anchor = None;
            self.selection = None;
            self.selecting = false;
        }
    }

    /// The window's rows (each a string to draw at column 1) and where the
    /// cursor goes, if it is shown.
    fn compose(&mut self, rows: usize, cols: usize) -> (Vec<String>, Option<(usize, usize)>) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let (mut pane_rows, mut cursor) = if self.block {
            (super::block_rows(cols), None)
        } else {
            let pane_rows = (0..self.pane.height())
                .map(|row| {
                    self.pane
                        .lines
                        .get(row)
                        .map_or_else(String::new, |line| vt::render_cells(vt::clip(line, cols)))
                })
                .collect::<Vec<_>>();
            let cursor = self
                .pane
                .cursor_visible
                .then(|| (self.pane.row, self.pane.col.min(cols - 1)));
            (pane_rows, cursor)
        };
        // Leave the conversation at least a couple of rows.
        let room = rows.saturating_sub(2).max(1);
        if pane_rows.len() > room {
            let skip = pane_rows.len() - room;
            pane_rows.drain(..skip);
            cursor = cursor.and_then(|(row, col)| row.checked_sub(skip).map(|row| (row, col)));
        }
        let mut height = rows.saturating_sub(pane_rows.len());
        self.layout = Layout::default();
        let notice_rows = self.narrow_notice_rows(cols, height);
        height -= notice_rows.len();
        if !notice_rows.is_empty() {
            self.layout.notice_close = Some((height, cols.saturating_sub(3)));
        }
        let panel_width = self.panel_width(cols);
        let conversation_cols = panel_width.map_or(cols, |width| cols - width - 1);
        self.layout.conversation_cols = conversation_cols;
        self.layout.height = height;
        self.view = (height, conversation_cols);
        let mut frame = if self.viewer.is_some() {
            self.viewer_rows(height, conversation_cols)
        } else if self.tasks_view.is_some() {
            self.tasks_view_rows(height, conversation_cols)
        } else {
            self.conversation_rows(height, conversation_cols)
        };
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= NOTICE_TIME)
        {
            self.notice = None;
        }
        let hint = match &self.notice {
            Some((notice, _)) => Some(format!(" {notice} ")),
            None => self.anchor.is_some().then(|| JUMP_HINT.to_string()),
        };
        let is_jump_hint = self.notice.is_none() && self.anchor.is_some();
        if let (Some(hint), Some(last)) = (hint, frame.last_mut()) {
            let width = hint.chars().count();
            let pad = conversation_cols.saturating_sub(width) / 2;
            *last = format!("{}\x1b[7m{hint}\x1b[0m", " ".repeat(pad));
            if is_jump_hint {
                self.layout.jump_hint = Some((height - 1, pad, pad + width));
            }
        }
        self.add_tooltip(&mut frame, conversation_cols);
        self.add_popup(&mut frame, conversation_cols);
        if let Some(width) = panel_width {
            self.add_panel(&mut frame, conversation_cols, width);
        }
        let cursor = cursor.map(|(row, col)| (height + notice_rows.len() + row, col));
        let pane_top = height + notice_rows.len();
        self.layout.pane_top = pane_top;
        self.layout.footer_shells = pane_rows.iter().enumerate().find_map(|(index, row)| {
            let (from, to) = footer_shells_span(&strip_escapes(row))?;
            Some((pane_top + index, from, to))
        });
        // The ✕ of the `/btw` box, drawn with the input box.
        self.layout.chat_close = pane_rows.iter().enumerate().find_map(|(index, row)| {
            let row = strip_escapes(row);
            (row.starts_with('╭') && row.trim_end().ends_with("✕─╮"))
                .then(|| (pane_top + index, row.trim_end().chars().count() - 3))
        });
        let cursor = cursor.filter(|_| !side::focused());
        frame.extend(notice_rows);
        frame.extend(pane_rows);
        (frame, cursor)
    }

    /// The `/btw` chat is the pane that shows.
    fn chat_shown(&self) -> bool {
        self.file_panel
            .as_ref()
            .is_some_and(|panel| panel.name == side::PANE)
    }

    /// Hides the `/btw` chat before pane `name` takes its place.
    fn make_room_for(&self, name: &str) {
        if self.chat_shown() && name != side::PANE {
            side::replaced();
        }
    }

    /// Whether a panel is set and the user has not closed it.
    fn panel_wanted(&self) -> bool {
        self.file_panel.is_some() || (self.panel.is_some() && !self.panel_closed)
    }

    /// The panel that shows: an opened file goes before the diff.
    fn front_panel(&mut self) -> Option<&mut Panel> {
        self.file_panel.as_mut().or(self.panel.as_mut())
    }

    /// The address or path under the pointer, in a small box below it
    /// (above it on the last row).
    fn add_tooltip(&self, frame: &mut [String], cols: usize) {
        let Some(hover) = &self.hover else {
            return;
        };
        let text = match &hover.target {
            Target::Link(url) => url.clone(),
            Target::File(path, Some(line)) => format!("{}:{line} · click to open", path.display()),
            Target::File(path, None) => format!("{} · click to open", path.display()),
            Target::Button(_) => return,
            Target::Image(_) => "click to enlarge".to_string(),
        };
        let room = cols.saturating_sub(4);
        if room < 10 || frame.len() < 2 {
            return;
        }
        let mut shown: String = text
            .chars()
            .filter(|ch| !ch.is_control())
            .take(room)
            .collect();
        if text.chars().count() > room {
            shown.pop();
            shown.push('…');
        }
        let width = shown.chars().count() + 2;
        let left = hover.col.min(cols.saturating_sub(width));
        let row = if hover.row + 1 < frame.len() {
            hover.row + 1
        } else {
            hover.row - 1
        };
        frame[row].push_str(&format!(
            "\x1b[0m\x1b[{}G\x1b[38;5;252;48;5;238m {shown} \x1b[0m",
            left + 1
        ));
    }

    /// The popup, a column in from the right edge and right above the pane.
    fn add_popup(&self, frame: &mut [String], cols: usize) {
        let Some(popup) = &self.popup else {
            return;
        };
        if popup.rows.len() > frame.len() || popup.cols + 1 > cols {
            return;
        }
        let top = frame.len() - popup.rows.len();
        let left = cols - popup.cols - 1;
        for (row, line) in frame[top..].iter_mut().zip(&popup.rows) {
            row.push_str(&format!("\x1b[0m\x1b[{}G{line}\x1b[0m", left + 1));
        }
    }

    /// The mascot's first and past-last conversation line, while it is in
    /// view and can move.
    fn mascot_lines(&self) -> Option<(usize, usize)> {
        let mascot = self.mascot.as_ref()?;
        let first = mascot.line?;
        let past = first + mascot.frames[mascot.shown].0.len();
        let hidden = self.focus_mode || self.viewer.is_some() || self.tasks_view.is_some();
        let in_view = self
            .shown_rows
            .iter()
            .any(|(line, ..)| (first..past).contains(line));
        (!hidden && in_view).then_some((first, past))
    }

    /// Time until the mascot's next frame; `None` while it is not in view.
    fn mascot_wait(&self) -> Option<Duration> {
        self.mascot_lines()?;
        let mascot = self.mascot.as_ref()?;
        let time = mascot.frames[mascot.shown].1;
        Some(time.saturating_sub(mascot.since.elapsed()))
    }

    /// Puts the mascot's next frame in the conversation when it is due.
    fn step_mascot(&mut self) {
        if self.mascot_wait() != Some(Duration::ZERO) {
            return;
        }
        let Some(mascot) = &mut self.mascot else {
            return;
        };
        mascot.shown = (mascot.shown + 1) % mascot.frames.len();
        mascot.since = Instant::now();
        let first = mascot.line.unwrap_or(0);
        for (offset, cells) in mascot.frames[mascot.shown].0.iter().enumerate() {
            if let Some(line) = self.conversation.lines.get_mut(first + offset) {
                let width = cells.len().min(line.len());
                line[..width].clone_from_slice(&cells[..width]);
            }
        }
        self.dirty = true;
    }

    /// The viewer, `height` rows `cols` wide: its title and ✕, a rule, then
    /// its content from the scroll position.
    fn viewer_rows(&mut self, height: usize, cols: usize) -> Vec<String> {
        self.shown_rows.clear();
        let Some(viewer) = self.viewer.as_mut() else {
            return Vec::new();
        };
        let close = " esc ✕ ";
        let close_width = close.chars().count();
        let room = cols.saturating_sub(close_width + 1);
        let title: String = format!(" {}", viewer.title).chars().take(room).collect();
        let pad = cols.saturating_sub(title.chars().count() + close_width);
        self.layout.viewer_close = Some((0, cols.saturating_sub(close_width), cols));
        let mut frame = vec![
            format!(
                "\x1b[1m{title}\x1b[0m{}\x1b[38;5;245m{close}\x1b[0m",
                " ".repeat(pad)
            ),
            format!("\x1b[2m{}\x1b[0m", "─".repeat(cols)),
        ];
        let body = height.saturating_sub(2);
        if let Some((_, rows)) = &viewer.rows {
            viewer.scroll = viewer.scroll.min(rows.len().saturating_sub(body));
            frame.extend(rows.iter().skip(viewer.scroll).take(body).cloned());
        }
        frame.resize(height, String::new());
        frame
    }

    /// The viewer's renderer and the space it has, when it must draw again.
    /// The height is the last frame's, as the pane's is not known yet.
    fn viewer_render_needed(&self, cols: usize) -> Option<(ViewerRender, (usize, usize))> {
        let viewer = self.viewer.as_ref()?;
        let cols = self
            .panel_width(cols)
            .map_or(cols, |width| cols - width - 1);
        let area = (cols, self.layout.height.saturating_sub(2).max(1));
        match &viewer.rows {
            Some((drawn_for, _)) if *drawn_for == area => None,
            _ => Some((Arc::clone(&viewer.render), area)),
        }
    }

    fn store_viewer_content(
        &mut self,
        render: &ViewerRender,
        area: (usize, usize),
        content: ViewerContent,
    ) {
        self.passthrough.extend_from_slice(&content.setup);
        if let Some(viewer) = self.viewer.as_mut() {
            if Arc::ptr_eq(&viewer.render, render) {
                viewer.rows = Some((area, Arc::new(content.rows)));
            }
        }
    }

    /// The target at a screen cell, with the cells it covers.
    fn target_at(&self, row: usize, col: usize) -> Option<Hover> {
        if self.over_panel(row, col) || self.viewer.is_some() || self.tasks_view.is_some() {
            return None;
        }
        let &(index, start, end) = self.shown_rows.get(row)?;
        let line = self.shown().get(index)?;
        let end = end.min(line.len());
        if start >= end || col >= vt::width_of(&line[start..end]) {
            return None;
        }
        let (_, cell) = self.position_at(row, col)?;
        let hover = |from, to, target| Hover {
            line: index,
            from,
            to,
            target,
            row,
            col,
        };
        if let Some(id) = vt::image_at(line, cell) {
            return Some(hover(0, 0, Target::Image(id)));
        }
        if let Some((from, to, url)) = vt::link_at(line, cell) {
            return target_of_word(&url).map(|target| hover(from, to, target));
        }
        let (from, to, word) = vt::word_at(line, cell)?;
        target_of_word(&word).map(|target| hover(from, to, target))
    }

    /// The action of the pane's button at a screen cell.
    fn panel_button_at(&self, row: usize, col: usize) -> Option<&str> {
        self.panel_buttons
            .iter()
            .filter(|_| self.over_panel(row, col))
            .find(|(r, from, to, _)| *r == row && (*from..*to).contains(&col))
            .map(|(_, _, _, action)| action.as_str())
    }

    /// Whether a click at a screen cell does something (its ✕ and buttons).
    fn button_at(&self, row: usize, col: usize) -> bool {
        let layout = &self.layout;
        let near = |target: Option<(usize, usize)>| {
            target.is_some_and(|(r, c)| r == row && col + 1 >= c && col <= c + 1)
        };
        self.panel_button_at(row, col).is_some()
            || near(layout.panel_close)
            || near(layout.notice_close)
            || [
                layout.jump_hint,
                layout.footer_shells,
                layout.viewer_close,
                layout.view_close,
                layout.view_stop,
            ]
            .into_iter()
            .flatten()
            .any(|(r, from, to)| r == row && (from..to).contains(&col))
    }

    /// The pointer moved with no button held; true when the window must be
    /// drawn again.
    fn pointer_moved(&mut self, row: usize, col: usize) -> bool {
        let hand = self.pointer_is_hand;
        let hover = self.target_at(row, col);
        self.pointer_is_hand = hover.is_some() || self.button_at(row, col);
        if self.pointer_is_hand != hand {
            // OSC 22: the pointer's shape, where the terminal supports it.
            let shape = if self.pointer_is_hand {
                "pointer"
            } else {
                "default"
            };
            self.passthrough
                .extend_from_slice(format!("\x1b]22;{shape}\x1b\\").as_bytes());
            self.dirty = true;
        }
        let same = match (&self.hover, &hover) {
            (Some(old), Some(new)) => {
                (old.line, old.from, &old.target) == (new.line, new.from, &new.target)
            }
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.hover = hover;
            self.dirty = true;
        }
        self.dirty
    }

    /// Scrolls the unwrapped block under a screen cell.
    fn scroll_sideways(&mut self, by: isize, row: usize, col: usize) {
        if self.over_panel(row, col) {
            return;
        }
        let cols = self.view.1;
        let Some(&(index, _, _)) = self.shown_rows.get(row) else {
            return;
        };
        let lines = self.shown();
        let Some(block) = lines.get(index).and_then(|line| vt::block_of(line)) else {
            return;
        };
        // The block's lines are next to each other, blank ones among them.
        let part = |line: &&vt::Line| line.is_empty() || vt::block_of(line) == Some(block);
        let widest = lines[..index]
            .iter()
            .rev()
            .take_while(part)
            .chain(lines[index..].iter().take_while(part))
            .map(|line| vt::width_of(line))
            .max()
            .unwrap_or(0);
        let most = widest.saturating_sub(cols);
        let offset = self.sideways.get(&block).copied().unwrap_or(0);
        let offset = offset.saturating_add_signed(by).min(most);
        if offset == 0 {
            self.sideways.remove(&block);
        } else {
            self.sideways.insert(block, offset);
        }
        self.hover = None;
    }

    /// The panel's width (without its rule) in a window `cols` wide, when
    /// it is shown: two fifths of the window, at least 44 columns.
    fn panel_width(&self, cols: usize) -> Option<usize> {
        (self.panel_wanted() && cols >= SIDE_PANEL_MIN_COLS).then(|| side_panel_width_for(cols))
    }

    /// The boxed "too narrow for the panel" notice, with a ✕ to dismiss it.
    fn narrow_notice_rows(&self, cols: usize, height: usize) -> Vec<String> {
        let Some(panel) = &self.panel else {
            return Vec::new();
        };
        if self.panel_closed
            || self.narrow_notice_dismissed
            || !(20..SIDE_PANEL_MIN_COLS).contains(&cols)
            || height < 8
        {
            return Vec::new();
        }
        let inner = cols - 2;
        let text = format!(
            " Resize your terminal to at least {SIDE_PANEL_MIN_COLS} columns to show the {} panel",
            panel.name
        );
        let text: String = text.chars().take(inner).collect();
        let pad = inner.saturating_sub(text.chars().count());
        vec![
            format!(
                "\x1b[38;5;245m╭{}{CLOSE_MARK}─╮\x1b[0m",
                "─".repeat(inner.saturating_sub(2))
            ),
            format!(
                "\x1b[38;5;245m│\x1b[0m{text}{}\x1b[38;5;245m│\x1b[0m",
                " ".repeat(pad)
            ),
            format!("\x1b[38;5;245m╰{}╯\x1b[0m", "─".repeat(inner)),
        ]
    }

    /// Draws the panel into the right of `frame`'s rows: a row with its ✕,
    /// then its content from the scroll position.
    fn add_panel(&mut self, frame: &mut [String], conversation_cols: usize, width: usize) {
        let height = frame.len();
        let is_chat = self.chat_shown();
        let is_file = self.file_panel.is_some() && !is_chat;
        let footer = if is_chat {
            side::pane_footer(width)
        } else {
            Vec::new()
        };
        let body = height.saturating_sub(footer.len());
        let Some(panel) = self.file_panel.as_mut().or(self.panel.as_mut()) else {
            return;
        };
        let content: Arc<Vec<String>> = match &panel.rows {
            Some((drawn_for, rows)) if *drawn_for == width => Arc::clone(rows),
            _ => Arc::new(Vec::new()),
        };
        let left = conversation_cols + 1;
        let (button_rows, spans) = button_rows(&panel.buttons, width, left);
        self.panel_buttons = spans;
        let above = 1 + button_rows.len();
        let max_scroll = content.len().saturating_sub(body.saturating_sub(above));
        if is_chat && panel.scroll == usize::MAX && !content.is_empty() {
            panel.scroll = side::last_question_row(width);
        }
        panel.scroll = panel.scroll.min(max_scroll);
        self.layout.panel_left = Some(conversation_cols);
        self.layout.panel_close = Some((0, left + width.saturating_sub(2)));
        for (index, row) in frame.iter_mut().enumerate() {
            let cells = if index == 0 {
                let name = if is_file { panel.name.as_str() } else { "" };
                let room = width.saturating_sub(4);
                let chars = name.chars().count();
                // A long path keeps its end, where the file's name is.
                let name: String = if chars > room {
                    format!(
                        "…{}",
                        name.chars().skip(chars + 1 - room).collect::<String>()
                    )
                } else {
                    name.to_string()
                };
                format!(
                    " \x1b[1m{name}\x1b[0m{}\x1b[38;5;245m{CLOSE_MARK}\x1b[0m ",
                    " ".repeat(width.saturating_sub(3 + name.chars().count()))
                )
            } else if index >= body {
                footer.get(index - body).cloned().unwrap_or_default()
            } else if let Some(buttons) = button_rows.get(index - 1) {
                buttons.clone()
            } else {
                content
                    .get(panel.scroll + index - above)
                    .cloned()
                    .unwrap_or_default()
            };
            row.push_str(&format!("\x1b[0m\x1b[{left}G{PANEL_RULE}{cells}\x1b[0m"));
        }
    }

    /// The panel's content needs drawing for this window width: its
    /// renderer and the width.
    fn panel_render_needed(&self, cols: usize) -> Option<(PanelRender, usize)> {
        let width = self.panel_width(cols)?;
        let panel = self.file_panel.as_ref().or(self.panel.as_ref())?;
        match &panel.rows {
            Some((drawn_for, _)) if *drawn_for == width => None,
            _ => Some((Arc::clone(&panel.render), width)),
        }
    }

    fn store_panel_rows(&mut self, render: &PanelRender, width: usize, rows: Vec<String>) {
        if let Some(panel) = self.front_panel() {
            // The panel may have been replaced while it was drawn.
            if Arc::ptr_eq(&panel.render, render) {
                panel.rows = Some((width, Arc::new(rows)));
            }
        }
    }

    fn over_panel(&self, row: usize, col: usize) -> bool {
        self.layout
            .panel_left
            .is_some_and(|left| col >= left && row < self.layout.height)
    }

    fn scroll_panel(&mut self, scroll: Scroll) {
        let page = self.layout.height.saturating_sub(2).max(1);
        if let Some(panel) = self.front_panel() {
            panel.scroll = match scroll {
                Scroll::Up(rows) => panel.scroll.saturating_sub(rows),
                Scroll::Down(rows) => panel.scroll + rows,
                Scroll::PageUp => panel.scroll.saturating_sub(page),
                Scroll::PageDown => panel.scroll + page,
                Scroll::Top => 0,
                Scroll::Bottom => usize::MAX,
            };
        }
    }

    /// A click on a ✕ (the panel's or the notice's); true when it hit one.
    fn click_close(&mut self, row: usize, col: usize) -> bool {
        let hit = |target: Option<(usize, usize)>| {
            target.is_some_and(|(r, c)| r == row && col + 1 >= c && col <= c + 1)
        };
        if hit(self.layout.panel_close) {
            if self.chat_shown() {
                side::closed();
            }
            if self.file_panel.take().is_none() {
                self.panel_closed = true;
            }
            return true;
        }
        if hit(self.layout.chat_close) {
            side::closed();
            self.file_panel = None;
            return true;
        }
        if hit(self.layout.notice_close) {
            self.narrow_notice_dismissed = true;
            return true;
        }
        false
    }

    /// The conversation's lines, without the empty line the cursor waits
    /// on after the last newline (it would be a blank row above the pane).
    fn shown(&self) -> &[vt::Line] {
        let lines = if self.focus_mode {
            &self.focus.lines
        } else {
            &self.conversation.lines
        };
        match lines.last() {
            Some(last) if last.is_empty() => &lines[..lines.len() - 1],
            _ => lines,
        }
    }

    /// `height` rows of conversation `cols` wide: from the anchor when
    /// scrolled up, otherwise the end (top-aligned while it is short).
    fn conversation_rows(&mut self, height: usize, cols: usize) -> Vec<String> {
        let mut picked: Vec<(usize, usize, usize)> = Vec::new();
        if let Some((line, sub)) = self.anchor {
            picked = self.rows_forward(line, sub, height + 1, cols);
            if picked.len() <= height {
                // Scrolled back down to the end: follow it again.
                self.anchor = None;
                picked.clear();
            } else {
                picked.truncate(height);
            }
        }
        let lines = self.shown();
        if self.anchor.is_none() {
            'lines: for (index, line) in lines.iter().enumerate().rev() {
                for &(start, end) in vt::wrap_ranges(line, cols).iter().rev() {
                    if picked.len() == height {
                        break 'lines;
                    }
                    picked.push((index, start, end));
                }
            }
            picked.reverse();
        }
        for row in &mut picked {
            let line = &lines[row.0];
            if let Some(offset) = vt::block_of(line).and_then(|block| self.sideways.get(&block)) {
                (row.1, row.2) = vt::scrolled_range(line, *offset, cols);
            }
        }
        let hover = self.hover.as_ref();
        let selected = self.selection.map(Selection::range);
        let mut frame: Vec<String> = picked
            .iter()
            .map(|&(index, start, end)| {
                let line = &lines[index];
                let cells = &line[start..end];
                let marked;
                let cells = match hover.filter(|hover| hover.line == index) {
                    Some(hover) => {
                        let from = hover.from.clamp(start, end) - start;
                        let to = hover.to.clamp(start, end) - start;
                        marked = vt::underline(cells, from, to);
                        &marked[..]
                    }
                    None => cells,
                };
                let row = match selected {
                    Some(((first_line, first_cell), (last_line, past_cell)))
                        if (first_line..=last_line).contains(&index) =>
                    {
                        let from = if index == first_line { first_cell } else { 0 };
                        let to = if index == last_line {
                            past_cell
                        } else {
                            usize::MAX
                        };
                        let from = from.clamp(start, end) - start;
                        let to = to.clamp(start, end) - start;
                        vt::render_cells(&vt::highlight(cells, from, to))
                    }
                    _ => vt::render_cells(cells),
                };
                // Marks where an unwrapped line goes on past the edge.
                if vt::block_of(line).is_none() {
                    return row;
                }
                let before = if start > 0 {
                    "\x1b[1G\x1b[2m‹\x1b[0m"
                } else {
                    ""
                };
                let after = if end < line.len() {
                    format!("\x1b[{cols}G\x1b[2m›\x1b[0m")
                } else {
                    String::new()
                };
                format!("{row}{before}{after}")
            })
            .collect();
        frame.resize(height, String::new());
        self.shown_rows = picked;
        frame
    }

    /// The text position under a screen cell. Below the conversation (over
    /// the input box) it is the end of the last row shown.
    fn position_at(&self, row: usize, col: usize) -> Option<(usize, usize)> {
        let last = self.shown_rows.len().checked_sub(1)?;
        let (index, start, end) = self.shown_rows[row.min(last)];
        if row > last || end == start {
            return Some((index, end.saturating_sub(1).max(start)));
        }
        // The cells that fit left of `col`; the next one is under it.
        let offset = vt::clip(&self.shown()[index][start..end], col).len();
        Some((index, (start + offset).min(end - 1)))
    }

    /// The selected text, one line per conversation line.
    fn selected_text(&self) -> String {
        let Some(((first_line, first_cell), (last_line, past_cell))) =
            self.selection.map(Selection::range)
        else {
            return String::new();
        };
        let lines = self.shown();
        (first_line..=last_line.min(lines.len().saturating_sub(1)))
            .map(|index| {
                let line = &lines[index];
                let from = if index == first_line { first_cell } else { 0 };
                let to = if index == last_line {
                    past_cell
                } else {
                    line.len()
                };
                let to = to.min(line.len());
                vt::plain(&line[from.min(to)..to]).trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Applies a mouse event; returns the text to copy when a drag ends.
    fn mouse(&mut self, event: Mouse) -> Option<String> {
        if let Mouse::Press { row, col } = event {
            if self.viewer.is_some() && !self.over_panel(row, col) && row < self.layout.height {
                // A click on its ✕ or anywhere in it closes the viewer.
                self.viewer = None;
                return None;
            }
            if let Some(action) = self.panel_button_at(row, col) {
                self.clicked = Some(Target::Button(action.to_string()));
                return None;
            }
            if self.click_close(row, col) || self.over_panel(row, col) {
                return None;
            }
            let hit = |target: Option<(usize, usize, usize)>| {
                target.is_some_and(|(r, from, to)| r == row && (from..to).contains(&col))
            };
            if hit(self.layout.footer_shells) {
                if let Some(id) = pick_task(None) {
                    self.tasks_view = Some(TasksView { id, scroll: 0 });
                }
                return None;
            }
            if self.tasks_view.is_some() {
                if hit(self.layout.view_close) {
                    self.tasks_view = None;
                } else if hit(self.layout.view_stop) {
                    if let Some(view) = &self.tasks_view {
                        let _ = runtime::global_background_jobs().kill(&view.id);
                    }
                }
                // The view's text is not selectable.
                return None;
            }
            // A click on "Jump to bottom" does what Ctrl+End does.
            if let Some((hint_row, from, to)) = self.layout.jump_hint {
                if row == hint_row && (from..to).contains(&col) {
                    self.anchor = None;
                    self.selection = None;
                    self.selecting = false;
                    return None;
                }
            }
        }
        // A drag into the panel selects up to the conversation's edge.
        let event = match (event, self.layout.panel_left) {
            (Mouse::Drag { row, col }, Some(left)) => Mouse::Drag {
                row,
                col: col.min(left.saturating_sub(1)),
            },
            (Mouse::Release { row, col }, Some(left)) => Mouse::Release {
                row,
                col: col.min(left.saturating_sub(1)),
            },
            (event, _) => event,
        };
        match event {
            Mouse::Move { .. } => None,
            Mouse::Press { row, col } => {
                self.hover = None;
                self.selection = self.position_at(row, col).map(|position| Selection {
                    anchor: position,
                    head: position,
                });
                self.selecting = self.selection.is_some();
                None
            }
            Mouse::Drag { row, col } => {
                if !self.selecting {
                    return None;
                }
                // Dragging past the top or bottom edge scrolls.
                if row == 0 {
                    self.scroll(Scroll::Up(1));
                } else if row + 1 >= self.view.0 {
                    self.scroll(Scroll::Down(1));
                }
                let head = self.position_at(row, col);
                if let (Some(selection), Some(head)) = (self.selection.as_mut(), head) {
                    selection.head = head;
                }
                None
            }
            Mouse::Release { row, col } => {
                if !self.selecting {
                    return None;
                }
                self.selecting = false;
                let head = self.position_at(row, col);
                if let (Some(selection), Some(head)) = (self.selection.as_mut(), head) {
                    selection.head = head;
                }
                let selection = self.selection?;
                if selection.anchor == selection.head {
                    // A click, not a drag: nothing is selected, and a
                    // click on collapsible output opens or closes it.
                    self.selection = None;
                    if let Some(hover) = self.target_at(row, col) {
                        self.clicked = Some(hover.target);
                        return None;
                    }
                    // (Not below it: that is the input box.)
                    if !self.focus_mode && row < self.shown_rows.len() {
                        // "Started background job bg3" opens that job's view.
                        let line = vt::plain(&self.shown()[selection.anchor.0]);
                        if let Some(id) = background_job_named(&line) {
                            self.tasks_view = Some(TasksView { id, scroll: 0 });
                            return None;
                        }
                        self.click_fold(selection.anchor.0);
                    }
                    return None;
                }
                let text = self.selected_text();
                (!text.is_empty()).then_some(text)
            }
        }
    }

    /// Up to `count` rows starting at row `sub` of line `line`, as (line,
    /// start cell, end cell).
    fn rows_forward(
        &self,
        line: usize,
        sub: usize,
        count: usize,
        cols: usize,
    ) -> Vec<(usize, usize, usize)> {
        let mut rows = Vec::new();
        for (index, cells) in self.shown().iter().enumerate().skip(line) {
            let ranges = vt::wrap_ranges(cells, cols);
            let skip = if index == line {
                sub.min(ranges.len() - 1)
            } else {
                0
            };
            for &(start, end) in &ranges[skip..] {
                if rows.len() == count {
                    return rows;
                }
                rows.push((index, start, end));
            }
        }
        rows
    }

    /// The first row shown while following the end, or `None` when the
    /// whole conversation fits.
    fn follow_top(&self, height: usize, cols: usize) -> Option<(usize, usize)> {
        let mut seen = 0;
        for (index, line) in self.shown().iter().enumerate().rev() {
            let count = vt::row_count(line, cols);
            if seen + count >= height {
                let sub = count - (height - seen);
                // A row above this one must exist to scroll to.
                return (index > 0 || sub > 0).then_some((index, sub));
            }
            seen += count;
        }
        None
    }

    fn step_back(
        &self,
        (mut line, mut sub): (usize, usize),
        rows: usize,
        cols: usize,
    ) -> (usize, usize) {
        for _ in 0..rows {
            if sub > 0 {
                sub -= 1;
            } else if line > 0 {
                line -= 1;
                sub = vt::row_count(&self.shown()[line], cols) - 1;
            } else {
                break;
            }
        }
        (line, sub)
    }

    fn step_forward(
        &self,
        (mut line, mut sub): (usize, usize),
        rows: usize,
        cols: usize,
    ) -> (usize, usize) {
        let lines = self.shown();
        for _ in 0..rows {
            let count = lines
                .get(line)
                .map_or(1, |cells| vt::row_count(cells, cols));
            if sub + 1 < count {
                sub += 1;
            } else if line + 1 < lines.len() {
                line += 1;
                sub = 0;
            } else {
                break;
            }
        }
        (line, sub)
    }

    fn scroll(&mut self, scroll: Scroll) {
        let (height, cols) = self.view;
        if height == 0 {
            return;
        }
        // What was under the pointer is somewhere else now.
        self.hover = None;
        if let Some(viewer) = &mut self.viewer {
            let page = height.saturating_sub(3).max(1);
            viewer.scroll = match scroll {
                Scroll::Up(rows) => viewer.scroll.saturating_sub(rows),
                Scroll::PageUp => viewer.scroll.saturating_sub(page),
                Scroll::Down(rows) => viewer.scroll + rows,
                Scroll::PageDown => viewer.scroll + page,
                Scroll::Top => 0,
                Scroll::Bottom => usize::MAX / 2,
            };
            return;
        }
        if let Some(view) = &mut self.tasks_view {
            let page = height.saturating_sub(4).max(1);
            view.scroll = match scroll {
                Scroll::Up(rows) => view.scroll + rows,
                Scroll::PageUp => view.scroll + page,
                Scroll::Down(rows) => view.scroll.saturating_sub(rows),
                Scroll::PageDown => view.scroll.saturating_sub(page),
                Scroll::Top => usize::MAX / 2,
                Scroll::Bottom => 0,
            };
            return;
        }
        let page = height.saturating_sub(1).max(1);
        match scroll {
            Scroll::Bottom => self.anchor = None,
            Scroll::Top => {
                if self.follow_top(height, cols).is_some() {
                    self.anchor = Some((0, 0));
                }
            }
            Scroll::Up(_) | Scroll::PageUp => {
                let rows = if let Scroll::Up(rows) = scroll {
                    rows
                } else {
                    page
                };
                let top = match self.anchor {
                    Some(top) => Some(top),
                    None => self.follow_top(height, cols),
                };
                if let Some(top) = top {
                    self.anchor = Some(self.step_back(top, rows, cols));
                }
            }
            Scroll::Down(_) | Scroll::PageDown => {
                let rows = if let Scroll::Down(rows) = scroll {
                    rows
                } else {
                    page
                };
                if let Some(top) = self.anchor {
                    // Drawing goes back to following once the end is in view.
                    self.anchor = Some(self.step_forward(top, rows, cols));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Mouse, Scroll, State, JUMP_HINT};

    #[test]
    fn focus_view_shows_the_last_prompt_and_focus_text_only() {
        let mut state = state_with(5);
        state.in_pane = true;
        state.feed("❯ do it\r\n".as_bytes());
        state.in_pane = false;
        state.commit_pane();
        state.feed(b"lots of tool output\n");
        state.in_focus = true;
        state.feed("● Bash(ls) ✓\nDone.\n".as_bytes());
        state.in_focus = false;

        state.set_focus_mode(true);
        let (frame, _) = state.compose(10, 40);
        let rows: Vec<String> = frame.iter().map(|row| plain(row)).collect();
        assert!(rows[0].contains("focus view"));
        assert_eq!(rows[1], "❯ do it");
        assert_eq!(rows[2], "● Bash(ls) ✓");
        assert_eq!(rows[3], "Done.");
        assert!(!rows.iter().any(|row| row.contains("tool output")));

        state.set_focus_mode(false);
        let (frame, _) = state.compose(10, 40);
        assert!(frame.iter().any(|row| plain(row) == "lots of tool output"));
    }

    #[test]
    fn dragging_selects_text_across_lines_and_highlights_it() {
        let mut state = state_with(3);
        state.compose(10, 40);
        // From "1" in "line 1" to the "n" of "line 2".
        assert_eq!(state.mouse(Mouse::Press { row: 1, col: 5 }), None);
        assert_eq!(state.mouse(Mouse::Drag { row: 2, col: 2 }), None);
        let copied = state.mouse(Mouse::Release { row: 2, col: 2 });
        assert_eq!(copied.as_deref(), Some("1\nlin"));

        let (frame, _) = state.compose(10, 40);
        assert!(frame[1].contains("\x1b[0;7m"), "selection is highlighted");
        assert!(!frame[0].contains(";7m"));
        assert_eq!(plain(&frame[1]), "line 1", "text itself is unchanged");
    }

    #[test]
    fn a_click_without_drag_selects_nothing_and_clears_the_old_selection() {
        let mut state = state_with(3);
        state.compose(10, 40);
        state.mouse(Mouse::Press { row: 0, col: 0 });
        assert!(state.mouse(Mouse::Release { row: 0, col: 3 }).is_some());
        state.mouse(Mouse::Press { row: 2, col: 1 });
        assert_eq!(state.mouse(Mouse::Release { row: 2, col: 1 }), None);
        assert_eq!(state.selection, None);
    }

    #[test]
    fn selection_ending_over_the_pane_runs_to_the_last_row() {
        let mut state = state_with(3);
        state.in_pane = true;
        state.feed("❯ ".as_bytes());
        state.in_pane = false;
        state.compose(10, 40);
        state.mouse(Mouse::Press { row: 2, col: 0 });
        // Rows 3.. are empty conversation rows and the pane.
        let copied = state.mouse(Mouse::Release { row: 9, col: 0 });
        assert_eq!(copied.as_deref(), Some("line 2"));
    }

    fn with_panel(state: &mut State, rows: usize) {
        let render: super::PanelRender = std::sync::Arc::new(move |width: usize| {
            (0..rows)
                .map(|n| format!("{:<width$}", format!("diff row {n}")))
                .collect()
        });
        state.panel = Some(super::Panel {
            name: "diff".to_string(),
            render,
            rows: None,
            scroll: 0,
            buttons: Vec::new(),
        });
    }

    /// What the draw thread does before composing: draws the panel's rows.
    fn compose_with_panel(state: &mut State, rows: usize, cols: usize) -> Vec<String> {
        if let Some((render, width)) = state.panel_render_needed(cols) {
            let drawn = render(width);
            state.store_panel_rows(&render, width, drawn);
        }
        state
            .compose(rows, cols)
            .0
            .iter()
            .map(|row| plain(row))
            .collect()
    }

    #[test]
    fn a_wide_window_shows_the_panel_right_of_the_conversation() {
        let mut state = state_with(3);
        with_panel(&mut state, 30);
        let frame = compose_with_panel(&mut state, 10, 120);
        let width = 120 * 2 / 5;
        assert_eq!(state.layout.conversation_cols, 120 - width - 1);
        assert!(frame[0].starts_with("line 0"));
        assert!(frame[0].ends_with("✕ "), "the panel's first row has its ✕");
        assert!(frame[1].contains("│diff row 0"));
        assert!(frame[2].contains("line 2") && frame[2].contains("diff row 1"));

        // The wheel over the panel scrolls the panel, not the conversation.
        let left = state.layout.panel_left.expect("panel shown");
        state.scroll_panel(Scroll::Down(5));
        let frame = compose_with_panel(&mut state, 10, 120);
        assert!(frame[1].contains("diff row 5"));
        assert!(state.over_panel(3, left + 2));
        assert!(!state.over_panel(3, left - 1));

        // Its ✕ closes it and gives the conversation the whole width.
        let (row, col) = state.layout.panel_close.expect("close mark");
        assert_eq!(state.mouse(Mouse::Press { row, col }), None);
        assert!(state.panel_closed);
        let frame = compose_with_panel(&mut state, 10, 120);
        assert!(!frame.iter().any(|row| row.contains("diff row")));
        assert_eq!(state.layout.conversation_cols, 120);
    }

    #[test]
    fn clicking_the_jump_hint_goes_back_to_the_end() {
        let mut state = state_with(40);
        state.compose(10, 40);
        state.scroll(Scroll::Up(10));
        let frame = compose_with_panel(&mut state, 10, 40);
        let (row, from, _) = state.layout.jump_hint.expect("hint shown");
        assert!(frame[row].contains("Jump to bottom"));
        assert_eq!(state.mouse(Mouse::Press { row, col: from + 2 }), None);
        assert_eq!(state.anchor, None, "following the end again");
        let frame = compose_with_panel(&mut state, 10, 40);
        assert!(!frame.iter().any(|row| row.contains("Jump to bottom")));
        assert_eq!(state.selection, None, "the click selected nothing");
    }

    #[test]
    fn a_narrow_window_says_how_wide_it_must_be_until_dismissed() {
        let mut state = state_with(3);
        with_panel(&mut state, 30);
        let frame = compose_with_panel(&mut state, 12, 80);
        assert!(frame.iter().any(|row| row
            .contains("Resize your terminal to at least 110 columns to show the diff panel")));
        assert!(!frame.iter().any(|row| row.contains("diff row")));
        assert_eq!(state.layout.conversation_cols, 80);

        let (row, col) = state.layout.notice_close.expect("notice ✕");
        state.mouse(Mouse::Press { row, col });
        let frame = compose_with_panel(&mut state, 12, 80);
        assert!(!frame.iter().any(|row| row.contains("Resize your terminal")));
    }

    fn state_with(lines: usize) -> State {
        let mut state = State::new();
        for n in 0..lines {
            state.feed(format!("line {n}\n").as_bytes());
        }
        state
    }

    fn plain(row: &str) -> String {
        let mut out = String::new();
        let mut chars = row.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn the_pane_stays_at_the_bottom_under_the_conversation() {
        let mut state = state_with(3);
        state.in_pane = true;
        state.feed("───\r\n❯ hi\r\n───\r\n  status".as_bytes());
        state.in_pane = false;
        let (frame, cursor) = state.compose(10, 40);
        let frame: Vec<String> = frame.iter().map(|row| plain(row)).collect();
        assert_eq!(frame.len(), 10);
        assert_eq!(frame[0], "line 0");
        assert_eq!(frame[2], "line 2");
        assert_eq!(frame[3], "", "short conversations are top-aligned");
        assert_eq!(frame[5], "");
        assert_eq!(&frame[6..], ["───", "❯ hi", "───", "  status"]);
        assert_eq!(cursor, Some((9, 8)));
    }

    #[test]
    fn scrolling_up_keeps_the_pane_and_shows_the_jump_hint() {
        let mut state = state_with(50);
        state.in_pane = true;
        state.feed("❯ ".as_bytes());
        state.in_pane = false;
        let (frame, _) = state.compose(10, 40);
        // Nine rows of conversation: lines 41..=49.
        assert_eq!(plain(&frame[0]), "line 41");
        assert_eq!(plain(&frame[9]), "❯ ");

        state.scroll(Scroll::Up(5));
        let (frame, _) = state.compose(10, 40);
        assert_eq!(plain(&frame[0]), "line 36");
        assert!(plain(&frame[8]).contains(JUMP_HINT.trim()));
        assert_eq!(plain(&frame[9]), "❯ ", "the input stays put");

        // New output does not move the view while scrolled up.
        state.feed(b"more\n");
        let (frame, _) = state.compose(10, 40);
        assert_eq!(plain(&frame[0]), "line 36");

        state.scroll(Scroll::Down(100));
        let (frame, _) = state.compose(10, 40);
        assert!(state.anchor.is_none(), "back at the end, following again");
        assert_eq!(plain(&frame[8]), "more");
    }

    #[test]
    fn page_keys_and_top_and_bottom() {
        let mut state = state_with(100);
        let _ = state.compose(11, 40);
        state.scroll(Scroll::Top);
        let (frame, _) = state.compose(11, 40);
        assert_eq!(plain(&frame[0]), "line 0");
        state.scroll(Scroll::PageDown);
        let (frame, _) = state.compose(11, 40);
        assert_eq!(plain(&frame[0]), "line 9");
        state.scroll(Scroll::Bottom);
        assert!(state.anchor.is_none());
        // Nothing to scroll when everything fits.
        let mut short = state_with(2);
        let _ = short.compose(11, 40);
        short.scroll(Scroll::PageUp);
        assert!(short.anchor.is_none());
    }

    #[test]
    fn long_lines_wrap_to_the_window_and_reflow() {
        let mut state = State::new();
        state.feed(format!("{}\n", "x".repeat(50)).as_bytes());
        let (frame, _) = state.compose(6, 20);
        assert_eq!(plain(&frame[0]), "x".repeat(20));
        assert_eq!(plain(&frame[2]), "x".repeat(10));
        let (frame, _) = state.compose(6, 60);
        assert_eq!(plain(&frame[0]), "x".repeat(50));
    }

    /// "before", a fold (short: one line; full: three), "after".
    fn state_with_fold() -> State {
        let mut state = State::new();
        state.feed(b"before\n");
        state.fold_mark(b"fold");
        state.feed(b"short +2 lines\n");
        state.fold_mark(b"fold-full");
        state.feed(b"full 1\nfull 2\nfull 3\n");
        state.fold_mark(b"fold-end");
        state.feed(b"after\n");
        state
    }

    fn rows(state: &mut State, height: usize) -> Vec<String> {
        let (frame, _) = state.compose(height, 40);
        frame.iter().map(|row| plain(row)).collect()
    }

    fn click(state: &mut State, row: usize) {
        state.mouse(Mouse::Press { row, col: 2 });
        state.mouse(Mouse::Release { row, col: 2 });
    }

    #[test]
    fn a_fold_shows_its_short_form_until_clicked() {
        let mut state = state_with_fold();
        assert_eq!(
            &rows(&mut state, 8)[..3],
            ["before", "short +2 lines", "after"]
        );
        click(&mut state, 1);
        assert_eq!(
            &rows(&mut state, 8)[..5],
            ["before", "full 1", "full 2", "full 3", "after"]
        );
        // Opened low in a short window, it moves up so its end shows.
        let mut low = state_with(12);
        low.fold_mark(b"fold");
        low.feed(b"short\n");
        low.fold_mark(b"fold-full");
        low.feed(b"long 1\nlong 2\nlong 3\nlong 4\n");
        low.fold_mark(b"fold-end");
        let shown = rows(&mut low, 6);
        let at = shown
            .iter()
            .position(|row| row == "short")
            .expect("short form shown");
        assert_eq!(at + 1, low.shown_rows.len(), "at the bottom: {shown:?}");
        click(&mut low, at);
        let shown = rows(&mut low, 6);
        assert!(shown.contains(&"long 1".to_string()), "{shown:?}");
        assert!(shown.contains(&"long 4".to_string()), "{shown:?}");
        // A click anywhere in the full form collapses it again.
        click(&mut state, 3);
        assert_eq!(
            &rows(&mut state, 8)[..3],
            ["before", "short +2 lines", "after"]
        );
        // Clicks elsewhere do nothing.
        click(&mut state, 0);
        click(&mut state, 2);
        assert_eq!(
            &rows(&mut state, 8)[..3],
            ["before", "short +2 lines", "after"]
        );
    }

    #[test]
    fn ctrl_o_opens_every_fold_then_closes_them() {
        let mut state = state_with_fold();
        state.fold_mark(b"fold");
        state.feed(b"second short\n");
        state.fold_mark(b"fold-full");
        state.feed(b"second full 1\nsecond full 2\n");
        state.fold_mark(b"fold-end");
        state.feed(b"end\n");
        state.toggle_all_folds();
        assert_eq!(
            &rows(&mut state, 12)[..8],
            [
                "before",
                "full 1",
                "full 2",
                "full 3",
                "after",
                "second full 1",
                "second full 2",
                "end"
            ]
        );
        state.toggle_all_folds();
        assert_eq!(
            &rows(&mut state, 12)[..5],
            ["before", "short +2 lines", "after", "second short", "end"]
        );
        // Output after a toggle still lands at the end.
        state.toggle_all_folds();
        state.feed(b"more\n");
        assert_eq!(rows(&mut state, 12)[8], "more");
    }

    #[test]
    fn the_footer_shell_count_is_found_in_its_row() {
        use super::footer_shells_span;
        assert_eq!(
            footer_shells_span("  auto · ctx 12% · 2 shells"),
            Some((19, 27))
        );
        assert_eq!(footer_shells_span("plan · 1 shell"), Some((7, 14)));
        assert_eq!(footer_shells_span("a shell"), None);
    }

    #[test]
    fn the_tasks_view_shows_a_jobs_output_until_closed() {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "echo first line; echo second line"]);
        let id = runtime::global_background_jobs()
            .start(command, "echo two lines")
            .expect("job starts");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while runtime::global_background_jobs()
            .peek(&id, 1000)
            .is_some_and(|(_, output)| !output.contains("second line"))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let mut state = state_with(3);
        state.tasks_view = Some(super::TasksView {
            id: id.clone(),
            scroll: 0,
        });
        let shown = rows(&mut state, 10);
        assert!(shown[0].contains(&id) && shown[0].contains("echo two lines"));
        assert!(shown.iter().any(|row| row == "first line"));
        assert!(shown.iter().any(|row| row == "second line"));
        assert!(
            !shown.iter().any(|row| row == "line 0"),
            "conversation hidden"
        );
        // Its ✕ closes it and the conversation is back.
        let (row, from, _) = state.layout.view_close.expect("close button");
        state.mouse(Mouse::Press { row, col: from + 1 });
        assert!(state.tasks_view.is_none());
        assert_eq!(rows(&mut state, 10)[0], "line 0");
    }

    #[test]
    fn a_submitted_prompt_moves_into_the_conversation() {
        let mut state = state_with(1);
        state.in_pane = true;
        state.feed("───\r\n❯ hello\r\n".as_bytes());
        state.in_pane = false;
        state.commit_pane();
        state.feed(b"reply\n");
        let (frame, _) = state.compose(8, 40);
        let rows: Vec<String> = frame.iter().map(|row| plain(row)).collect();
        assert_eq!(&rows[..4], ["line 0", "───", "❯ hello", "reply"]);
    }

    #[test]
    fn a_tall_pane_leaves_the_conversation_some_rows() {
        let mut state = state_with(5);
        state.in_pane = true;
        for n in 0..20 {
            state.feed(format!("option {n}\r\n").as_bytes());
        }
        state.in_pane = false;
        let (frame, cursor) = state.compose(10, 40);
        // Two rows of conversation stay: the last two lines.
        assert_eq!(plain(&frame[0]), "line 3");
        assert_eq!(plain(&frame[1]), "line 4");
        assert_eq!(cursor, Some((9, 0)));
    }

    fn open_at(state: &mut State, row: usize, col: usize) -> Option<super::Target> {
        state.mouse(Mouse::Press { row, col });
        state.mouse(Mouse::Release { row, col });
        state.clicked.take()
    }

    #[test]
    fn a_click_opens_links_addresses_and_existing_files() {
        // Other tests change the working directory.
        let _guard = crate::test_lock::lock();
        let mut state = State::new();
        state.feed(b"read \x1b]8;;https://example.com/docs\x1b\\the docs\x1b]8;;\x1b\\ now\n");
        state.feed(b"or https://example.com/plain.\n");
        state.feed(b"see Cargo.toml:3 and nothere.rs:4\n");
        state.compose(10, 60);
        assert_eq!(
            open_at(&mut state, 0, 8),
            Some(super::Target::Link("https://example.com/docs".to_string()))
        );
        assert_eq!(open_at(&mut state, 0, 2), None);
        assert_eq!(
            open_at(&mut state, 1, 10),
            Some(super::Target::Link("https://example.com/plain".to_string()))
        );
        assert_eq!(
            open_at(&mut state, 2, 6),
            Some(super::Target::File("Cargo.toml".into(), Some(3)))
        );
        assert_eq!(open_at(&mut state, 2, 25), None, "no such file");
        assert_eq!(open_at(&mut state, 2, 50), None, "right of the text");
    }

    #[test]
    fn a_click_on_an_inline_image_names_it() {
        let mut state = State::new();
        state.feed("  \x1b[38;2;1;2;3m\u{10EEEE}\u{0305}\u{10EEEE}\x1b[39m\n".as_bytes());
        state.compose(10, 60);
        assert_eq!(
            open_at(&mut state, 0, 3),
            Some(super::Target::Image(0x01_0203))
        );
        assert_eq!(open_at(&mut state, 0, 1), None);
    }

    #[test]
    fn pointing_at_a_link_shows_its_address_and_only_changes_redraw() {
        let mut state = State::new();
        state.feed(b"read \x1b]8;;https://example.com/docs\x1b\\the docs\x1b]8;;\x1b\\ now\n");
        state.compose(10, 60);
        state.dirty = false;
        assert!(!state.pointer_moved(0, 1));
        assert!(state.pointer_moved(0, 6));
        let (frame, _) = state.compose(10, 60);
        assert!(plain(&frame[1]).contains("https://example.com/docs"));
        assert!(String::from_utf8_lossy(&state.passthrough).contains("]22;pointer"));
        state.dirty = false;
        assert!(!state.pointer_moved(0, 7), "still on the same link");
        assert!(state.pointer_moved(0, 1));
        let (frame, _) = state.compose(10, 60);
        assert!(!plain(&frame[1]).contains("example.com"));
    }

    #[test]
    fn a_wide_block_scrolls_sideways_and_stops_at_its_end() {
        let mut state = State::new();
        state.feed(b"\x1b[?7l0123456789abcdefghij\nshort\n\x1b[?7hafter\n");
        let rows = |state: &mut State| {
            let (frame, _) = state.compose(8, 10);
            frame
        };
        let frame = rows(&mut state);
        assert!(frame[0].contains("0123456789"));
        assert!(frame[0].contains('›'), "goes on to the right");
        assert_eq!(plain(&frame[2]), "after", "one row per line");
        state.scroll_sideways(4, 1, 0);
        assert!(rows(&mut state)[0].contains("456789abcd"));
        state.scroll_sideways(100, 0, 0);
        let frame = rows(&mut state);
        assert!(frame[0].contains("abcdefghij"));
        assert!(frame[0].contains('‹') && !frame[0].contains('›'));
        state.scroll_sideways(-100, 0, 0);
        assert!(rows(&mut state)[0].contains("0123456789"));
        state.scroll_sideways(5, 2, 0);
        assert!(state.sideways.is_empty(), "wrapped text does not scroll");
    }

    #[test]
    fn a_viewer_covers_the_conversation_until_it_is_clicked() {
        let mut state = state_with(3);
        state.compose(10, 40);
        let render: super::ViewerRender = std::sync::Arc::new(|cols, rows| super::ViewerContent {
            setup: b"setup".to_vec(),
            rows: vec![format!("{cols}x{rows}")],
        });
        state.viewer = Some(super::Viewer {
            title: "picture".to_string(),
            render,
            rows: None,
            scroll: 0,
        });
        let (render, area) = state.viewer_render_needed(40).expect("must draw");
        let content = render(area.0, area.1);
        state.store_viewer_content(&render, area, content);
        assert!(state.viewer_render_needed(40).is_none());
        assert_eq!(state.passthrough, b"setup");
        let (frame, _) = state.compose(10, 40);
        assert!(plain(&frame[0]).contains("picture"));
        assert!(plain(&frame[2]).starts_with("40x"));
        assert!(!frame.iter().any(|row| row.contains("line 1")));
        state.mouse(Mouse::Press { row: 3, col: 3 });
        let (frame, _) = state.compose(10, 40);
        assert!(frame.iter().any(|row| row.contains("line 1")));
    }

    #[test]
    fn an_opened_file_shows_in_place_of_the_diff_until_closed() {
        let mut state = state_with(3);
        let panel = |name: &str| super::Panel {
            name: name.to_string(),
            render: std::sync::Arc::new(|_| Vec::new()),
            rows: None,
            scroll: 0,
            buttons: Vec::new(),
        };
        state.panel = Some(panel("diff"));
        state.panel_closed = true;
        assert!(state.panel_width(120).is_none());
        state.file_panel = Some(panel("src/main.rs"));
        let (frame, _) = state.compose(10, 120);
        assert!(plain(&frame[0]).contains("src/main.rs"));
        let (row, col) = state.layout.panel_close.expect("a close mark");
        state.mouse(Mouse::Press { row, col });
        assert!(state.file_panel.is_none());
        assert!(state.panel.is_some());
    }

    #[test]
    fn a_panes_buttons_are_clicked_where_they_are_drawn() {
        let mut state = state_with(3);
        let button = |label: &str| super::PanelButton {
            label: label.to_string(),
            action: format!("do {label}"),
        };
        state.file_panel = Some(super::Panel {
            name: "CI".to_string(),
            render: std::sync::Arc::new(|_| Vec::new()),
            rows: None,
            scroll: 0,
            buttons: vec![button("Run"), button("Stop")],
        });
        let frame = compose_with_panel(&mut state, 20, 140);
        assert!(
            plain(&frame[1]).contains(" Run   Stop "),
            "{}",
            plain(&frame[1])
        );
        let (at, from, to, _) = state.panel_buttons[1].clone();
        assert_eq!(at, 1);
        for col in from..to {
            state.clicked = None;
            state.mouse(Mouse::Press { row: at, col });
            assert_eq!(
                state.clicked,
                Some(super::Target::Button("do Stop".to_string()))
            );
        }
        state.clicked = None;
        state.mouse(Mouse::Press { row: at, col: to });
        assert_eq!(state.clicked, None);
    }

    #[test]
    fn a_live_fold_is_taken_back_and_what_follows_moves_up() {
        let mut state = state_with(1);
        let print = |state: &mut State, kind: &[u8], brief: &[u8]| {
            state.fold_mark(kind);
            state.feed(brief);
            state.fold_mark(b"fold-full");
            state.feed(b"full\n");
            state.fold_mark(b"fold-end");
        };
        print(&mut state, b"fold-live", b"Read 1 file\n");
        state.feed(b"between\n");
        assert!(!state.half_written());
        state.drop_live_fold();
        assert!(state.half_written(), "not drawn without its line");
        print(&mut state, b"fold-live", b"Read 2 files\n");
        assert!(!state.half_written());
        let (frame, _) = state.compose(10, 40);
        let rows: Vec<String> = frame.iter().map(|row| plain(row)).collect();
        assert_eq!(&rows[1..3], ["between", "Read 2 files"]);
        assert_eq!(state.folds.len(), 1);
        state.folds[0].live = false;
        state.drop_live_fold();
        assert_eq!(state.folds.len(), 1, "a finished one stays");
    }

    #[test]
    fn an_opened_live_fold_stays_open_and_in_place_as_it_grows() {
        let mut state = state_with(3);
        let print = |state: &mut State, calls: usize| {
            state.fold_mark(b"fold-live");
            state.feed(format!("Ran {calls} commands\n").as_bytes());
            state.fold_mark(b"fold-full");
            for call in 0..calls * 10 {
                state.feed(format!("output {call}\n").as_bytes());
            }
            state.fold_mark(b"fold-end");
        };
        let shown = |state: &mut State| -> Vec<String> {
            let (frame, _) = state.compose(8, 40);
            frame.iter().map(|row| plain(row)).collect()
        };
        print(&mut state, 3);
        shown(&mut state);
        let line = state.folds[0].start;
        assert!(state.click_fold(line));
        state.anchor = Some((line + 5, 0));
        let before = shown(&mut state);
        assert_eq!(before[0], "output 5");
        state.selection = Some(super::Selection {
            anchor: (line + 6, 0),
            head: (line + 6, 3),
        });
        for calls in 4..7 {
            state.drop_live_fold();
            print(&mut state, calls);
            assert_eq!(shown(&mut state)[..5], before[..5]);
            assert!(state.folds[0].open && state.selection.is_some());
        }
        // Closed again, it shows the newest count and stays closed.
        assert!(state.click_fold(line));
        state.drop_live_fold();
        print(&mut state, 7);
        assert!(!state.folds[0].open);
        assert!(shown(&mut state).contains(&"Ran 7 commands".to_string()));
    }

    #[test]
    fn a_popup_covers_the_lower_right_corner_only_while_set() {
        let mut state = state_with(30);
        state.popup = Some(super::Popup {
            setup: Vec::new(),
            rows: vec!["+--+".to_string(), "+__+".to_string()],
            cols: 4,
        });
        let shown = state.compose(10, 40).0;
        let at = shown.iter().position(|row| row.contains("+--+")).unwrap();
        assert!(shown[at].contains("\x1b[36G+--+"));
        assert!(shown[at + 1].contains("+__+"));
        // Too narrow: left out rather than drawn over the edge.
        assert!(!state.compose(10, 4).0.concat().contains("+--+"));
        state.popup = None;
        assert!(!state.compose(10, 40).0.concat().contains("+--+"));
    }

    #[test]
    fn the_mascot_moves_in_place_and_rests_out_of_view() {
        let line = |text: &str| {
            let mut buffer = super::Buffer::new(None);
            buffer.feed(text.as_bytes());
            buffer.lines
        };
        let mut state = State::new();
        state.feed(b"\r\n");
        state.mascot = Some(super::Mascot {
            frames: vec![
                (line("o_o"), std::time::Duration::ZERO),
                (line("-_-"), std::time::Duration::from_secs(60)),
            ],
            line: Some(state.next_line()),
            shown: 0,
            since: std::time::Instant::now(),
        });
        state.feed(b"o_o ene\r\n");
        // Not drawn yet, so not in view.
        state.step_mascot();
        assert!(state.compose(10, 40).0.concat().contains("o_o"));
        state.step_mascot();
        let shown = state.compose(10, 40).0.concat();
        assert!(shown.contains("-_-") && shown.contains("ene"));
        assert!(state.mascot_wait().is_some_and(|wait| !wait.is_zero()));
        for _ in 0..50 {
            state.feed(b"text\r\n");
        }
        state.compose(10, 40);
        assert_eq!(state.mascot_wait(), None);
    }
}
