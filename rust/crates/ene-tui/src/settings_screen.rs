//! The settings screen (`/config`, `/status`, `/usage`, `/stats`): four tabs,
//! like Claude Code's. On/off settings change in place; a row that ends in
//! `›` runs a command line (`/model`, `/theme`), whose own menu shows, and
//! then the screen comes back.
//!
//! While a reply runs it shows the session as [`SessionView`] knows it
//! ([`show_during_turn`]), and closes when the turn needs the keyboard.
//!
//! Keys ([`Screen::handle_key`]) and drawing ([`Screen::frame`]) are separate
//! from the terminal so they can be tested without one.

use std::env;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::Local;
use commands::SlashCommand;
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::terminal;
use serde_json::json;
use unicode_width::UnicodeWidthChar;

use crate::render::{current_theme, ThemeName, OUTPUT_MARGIN};
use crate::session_view::{Figures, SessionView};
use crate::turn_keys::screen;
use crate::usage_stats::{self, History, Range};
use crate::LiveCli;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) const ACCENT: &str = crate::turn_keys::ACCENT_SGR;
pub(crate) const DIM: &str = crate::turn_keys::DIM_SGR;
pub(crate) const BOLD: &str = "\x1b[1m";
/// From little to much; the last is also the colour of figures.
pub(crate) const HEAT: [&str; 4] = [
    "\x1b[38;2;104;76;72m",
    "\x1b[38;2;142;92;80m",
    "\x1b[38;2;179;105;84m",
    "\x1b[38;2;215;119;87m",
];
const GREEN: &str = "\x1b[38;2;78;170;98m";
const YELLOW: &str = "\x1b[38;2;229;170;20m";
const RED: &str = "\x1b[38;2;255;107;128m";
/// Black on the accent colour, on the figures' colour, and on gray.
const ON_ACCENT: &str = "\x1b[1;38;5;16;48;2;177;185;249m";
const ON_HEAT: &str = "\x1b[1;38;5;16;48;2;215;119;87m";
const ON_GRAY: &str = "\x1b[1;38;5;16;48;5;246m";

/// Cells of the context bar.
const BAR: usize = 50;
/// How often to look whether the history has been read.
const LOADING_REDRAW: Duration = Duration::from_millis(120);
/// How often to look whether the turn wants the keyboard.
const WANTED_CHECK: Duration = Duration::from_millis(100);
const LOADING: &str = "Reading the usage log and saved sessions…";

pub(crate) fn paint(color: bool, sgr: &str, text: &str) -> String {
    if color && !text.is_empty() {
        format!("{sgr}{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// `line` split into escape sequences (true) and characters (false).
fn pieces(line: &str) -> impl Iterator<Item = (bool, &str)> {
    let mut rest = line;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let end = if first == '\x1b' {
            // Only colours are drawn here, and they end in `m`.
            rest.find('m').map_or(rest.len(), |at| at + 1)
        } else {
            first.len_utf8()
        };
        let (piece, after) = rest.split_at(end);
        rest = after;
        Some((first == '\x1b', piece))
    })
}

fn char_width(piece: &str) -> usize {
    piece
        .chars()
        .map(|ch| UnicodeWidthChar::width(ch).unwrap_or(0))
        .sum()
}

/// Columns `line` takes, without its colours.
pub(crate) fn shown_width(line: &str) -> usize {
    pieces(line)
        .filter(|(escape, _)| !escape)
        .map(|(_, piece)| char_width(piece))
        .sum()
}

fn plain(line: &str) -> String {
    pieces(line)
        .filter(|(escape, _)| !escape)
        .map(|(_, piece)| piece)
        .collect()
}

/// `line` cut to `width` columns, with an ellipsis when something is gone.
fn clip(line: &str, width: usize) -> String {
    if shown_width(line) <= width {
        return line.to_string();
    }
    let mut kept = String::new();
    let mut used = 0;
    for (escape, piece) in pieces(line) {
        if !escape {
            used += char_width(piece);
            if used >= width {
                break;
            }
        }
        kept.push_str(piece);
    }
    kept.push('…');
    if line.contains('\x1b') {
        kept.push_str("\x1b[0m");
    }
    kept
}

/// `lines` from `scroll`, at most `height`, saying how many are hidden.
fn window(lines: &[String], scroll: usize, height: usize, color: bool) -> Vec<String> {
    let mut shown = lines
        .iter()
        .skip(scroll)
        .take(height)
        .cloned()
        .collect::<Vec<_>>();
    let below = lines.len().saturating_sub(scroll + height);
    if height > 2 {
        if below > 0 {
            shown[height - 1] = paint(color, DIM, &format!("  ↓ {} more", below + 1));
        }
        if scroll > 0 {
            shown[0] = paint(color, DIM, &format!("  ↑ {} more", scroll + 1));
        }
    }
    shown
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    Status,
    Config,
    Usage,
    Stats,
}

impl Tab {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Status, "Status"),
        (Self::Config, "Config"),
        (Self::Usage, "Usage"),
        (Self::Stats, "Stats"),
    ];

    /// The tab a bare command opens.
    pub(crate) fn of(command: &SlashCommand) -> Option<Self> {
        match command {
            SlashCommand::Status => Some(Self::Status),
            SlashCommand::Config { section: None } => Some(Self::Config),
            SlashCommand::Usage { .. } | SlashCommand::Cost => Some(Self::Usage),
            SlashCommand::Stats => Some(Self::Stats),
            _ => None,
        }
    }

    fn step(self, by: usize) -> Self {
        let at = Self::ALL.iter().position(|(tab, _)| *tab == self);
        Self::ALL[(at.unwrap_or(0) + by) % Self::ALL.len()].0
    }
}

const STATS_VIEWS: [&str; 3] = ["Overview", "Models", "Speed"];

/// Where an on/off setting is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Switch {
    /// A key of `~/.ene/settings.json`.
    User(&'static str),
    /// The same for a `disable…` key: on is `false`.
    UserOff(&'static str),
    /// A key of this project's `.ene/settings.local.json`.
    Local(&'static str),
    Learning,
    Vim,
    Focus,
    DiffPanel,
}

impl Switch {
    /// Whether the running session has to be told.
    const fn needs_refresh(self) -> bool {
        matches!(self, Self::UserOff(_) | Self::Local(_))
    }

    fn save(self, on: bool) -> Result<()> {
        let word = if on { "on" } else { "off" };
        match self {
            Self::User(key) => runtime::save_user_setting_value(key, json!(on))?,
            Self::UserOff(key) => runtime::save_user_setting_value(key, json!(!on))?,
            Self::Local(key) => crate::command_actions::save_local_setting(key, json!(on))?,
            Self::Learning => {
                // The setting of the earlier learning loop would keep it off.
                if on {
                    runtime::remove_user_setting("learning")?;
                }
                runtime::save_user_setting_value("learningLoop", json!(on))?;
            }
            Self::Vim => {
                let mode = if on { "vim" } else { "normal" };
                runtime::save_user_setting("editorMode", Some(mode))?;
                crate::input::set_vim_enabled(on);
            }
            Self::Focus => {
                LiveCli::run_focus(Some(word))?;
            }
            Self::DiffPanel => {
                LiveCli::run_diff_panel(Some(word))?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Toggle(Switch, bool),
    Run(&'static str),
}

#[derive(Debug, Clone)]
struct Setting {
    name: &'static str,
    value: String,
    about: &'static str,
    change: Change,
}

impl Setting {
    fn matches(&self, query: &str) -> bool {
        let text = format!("{} {} {}", self.name, self.value, self.about).to_lowercase();
        query
            .to_lowercase()
            .split_whitespace()
            .all(|word| text.contains(word))
    }
}

/// What a key asks of the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Stay,
    Close,
    Toggle(Switch, bool),
    Run(&'static str),
    Copy,
}

/// A setting changed during a reply that the session is told of after it.
static CHANGED_IN_TURN: AtomicBool = AtomicBool::new(false);

pub(crate) fn take_changed_in_turn() -> bool {
    CHANGED_IN_TURN.swap(false, Ordering::SeqCst)
}

struct Screen {
    tab: Tab,
    /// The tab row has the arrow keys, not the Stats views under it.
    on_tabs: bool,
    view: usize,
    range: Range,
    settings: Vec<Setting>,
    query: String,
    searching: bool,
    cursor: usize,
    scroll: usize,
    /// The furthest the last frame could scroll.
    max_scroll: usize,
    /// Lines above the scrolled ones in the last frame, and how many of
    /// those it showed.
    body: (usize, usize),
    notice: Option<String>,
    status: Vec<String>,
    figures: Option<Figures>,
    history: Arc<OnceLock<History>>,
    color: bool,
}

impl Screen {
    fn new(tab: Tab) -> Self {
        Self {
            tab,
            on_tabs: matches!(tab, Tab::Status | Tab::Usage),
            view: 0,
            range: Range::All,
            settings: Vec::new(),
            query: String::new(),
            searching: false,
            cursor: 0,
            scroll: 0,
            max_scroll: 0,
            body: (0, 0),
            notice: None,
            status: Vec::new(),
            figures: None,
            history: Arc::default(),
            color: current_theme() != ThemeName::None,
        }
    }

    fn matching(&self) -> Vec<&Setting> {
        let settings = self.settings.iter();
        settings.filter(|row| row.matches(&self.query)).collect()
    }

    fn go_to(&mut self, tab: Tab) {
        self.tab = tab;
        self.on_tabs = true;
        self.scroll = 0;
        self.searching = false;
    }

    fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        if key.kind == KeyEventKind::Release {
            return Outcome::Stay;
        }
        self.notice = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c' | 'd') if ctrl => return Outcome::Close,
            KeyCode::Char('s') if ctrl => return Outcome::Copy,
            KeyCode::Tab => self.go_to(self.tab.step(1)),
            KeyCode::BackTab => self.go_to(self.tab.step(Tab::ALL.len() - 1)),
            _ if self.tab == Tab::Config => return self.config_key(key.code, ctrl),
            KeyCode::Esc => return Outcome::Close,
            KeyCode::Right | KeyCode::Left => {
                let back = key.code == KeyCode::Left;
                if self.tab == Tab::Stats && !self.on_tabs {
                    let views = STATS_VIEWS.len();
                    self.view = (self.view + if back { views - 1 } else { 1 }) % views;
                    self.scroll = 0;
                } else {
                    self.go_to(self.tab.step(if back { Tab::ALL.len() - 1 } else { 1 }));
                }
            }
            KeyCode::Up | KeyCode::Char('k') if self.scroll == 0 => self.on_tabs = true,
            KeyCode::Down | KeyCode::Char('j') if self.tab == Tab::Stats && self.on_tabs => {
                self.on_tabs = false;
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(1),
            KeyCode::PageUp => self.scroll_by(-10),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(10),
            KeyCode::Char('r') if self.tab == Tab::Stats => self.range = self.range.next(),
            _ => {}
        }
        Outcome::Stay
    }

    fn scroll_by(&mut self, rows: isize) {
        self.scroll = self.scroll.saturating_add_signed(rows).min(self.max_scroll);
    }

    fn move_cursor(&mut self, rows: isize) {
        let last = self.matching().len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(rows).min(last);
    }

    fn config_key(&mut self, code: KeyCode, ctrl: bool) -> Outcome {
        if self.searching {
            match code {
                KeyCode::Char('u') if ctrl => self.query.clear(),
                KeyCode::Char(ch) if !ctrl => self.query.push(ch),
                KeyCode::Backspace => {
                    if self.query.pop().is_none() {
                        self.searching = false;
                    }
                }
                KeyCode::Enter | KeyCode::Down | KeyCode::Up => self.searching = false,
                KeyCode::Esc => {
                    self.query.clear();
                    self.searching = false;
                }
                _ => {}
            }
            self.cursor = 0;
            return Outcome::Stay;
        }
        match code {
            KeyCode::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.cursor = 0;
            }
            KeyCode::Esc => return Outcome::Close,
            KeyCode::Char('/') => self.searching = true,
            KeyCode::Left => self.go_to(self.tab.step(Tab::ALL.len() - 1)),
            KeyCode::Right => self.go_to(self.tab.step(1)),
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-10),
            KeyCode::PageDown => self.move_cursor(10),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.move_cursor(isize::MAX),
            KeyCode::Char(' ') | KeyCode::Enter => {
                return match self.matching().get(self.cursor).map(|row| row.change) {
                    Some(Change::Toggle(switch, on)) => Outcome::Toggle(switch, !on),
                    Some(Change::Run(line)) => Outcome::Run(line),
                    None => Outcome::Stay,
                }
            }
            _ => {}
        }
        Outcome::Stay
    }

    fn wheel(&mut self, rows: isize) {
        if self.tab == Tab::Config {
            self.move_cursor(rows);
        } else {
            self.scroll_by(rows);
        }
    }

    /// A click on `line` of the last frame, `col` columns in.
    fn click(&mut self, line: usize, col: usize) -> Outcome {
        self.notice = None;
        let (top, shown) = self.body;
        if line == 0 {
            let names = Tab::ALL.map(|(tab, name)| (name, tab == self.tab));
            let before = shown_width("Settings ");
            if let Some(at) = Self::choice_at(&names, col.checked_sub(before)) {
                self.go_to(Tab::ALL[at].0);
            }
        } else if self.tab == Tab::Stats && line == 2 {
            let names = STATS_VIEWS.map(|name| (name, false));
            if let Some(at) = Self::choice_at(&names, Some(col)) {
                self.view = at;
                self.on_tabs = false;
                self.scroll = 0;
            }
        } else if self.tab == Tab::Config && line == 2 {
            self.searching = true;
        } else if self.tab == Tab::Config && (top..top + shown).contains(&line) {
            let row = self.scroll + line - top;
            if row < self.matching().len() {
                self.searching = false;
                // The first click chooses, one on the chosen row changes it.
                if self.cursor == row {
                    return self.config_key(KeyCode::Enter, false);
                }
                self.cursor = row;
            }
        }
        Outcome::Stay
    }

    /// Which of the names drawn by [`Self::choices`] is at column `col`.
    fn choice_at(names: &[(&str, bool)], col: Option<usize>) -> Option<usize> {
        let mut left = 0;
        names.iter().position(|(name, _)| {
            // A space or bracket on each side, then a space between two.
            let right = left + shown_width(name) + 2;
            let hit = col.is_some_and(|col| (left..right).contains(&col));
            left = right + 1;
            hit
        })
    }

    fn tab_row(&self) -> String {
        let chosen = if self.on_tabs { ON_ACCENT } else { ON_GRAY };
        let title = paint(self.color, BOLD, "Settings");
        let names = Tab::ALL.map(|(tab, name)| (name, tab == self.tab));
        format!("{title} {}", self.choices(&names, chosen))
    }

    fn choices(&self, names: &[(&str, bool)], chosen: &str) -> String {
        names
            .iter()
            .map(|(name, on)| match (on, self.color) {
                (true, true) => paint(true, chosen, &format!(" {name} ")),
                (true, false) => format!("[{name}]"),
                (false, _) => format!(" {name} "),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The whole screen in `height` lines at most; `fill` uses all of them,
    /// so the tabs stay where they are.
    fn frame(&mut self, width: usize, height: usize, fill: bool) -> Vec<String> {
        let mut head = vec![self.tab_row(), String::new()];
        let mut foot = vec![String::new()];
        let body_lines = if self.tab == Tab::Config {
            let query = if self.query.is_empty() && !self.searching {
                paint(self.color, DIM, "⌕ Search settings…")
            } else {
                let caret = if self.searching { "▏" } else { "" };
                format!("⌕ {}{caret}", self.query)
            };
            head.extend([query, String::new()]);
            let rows = self.matching();
            if let Some(row) = rows.get(self.cursor) {
                foot.push(paint(self.color, DIM, row.about));
            }
            let column = 46.min(width / 2);
            if rows.is_empty() {
                vec![format!("  Nothing matches “{}”", self.query)]
            } else {
                rows.iter()
                    .enumerate()
                    .map(|(index, row)| self.setting_row(row, index == self.cursor, column))
                    .collect()
            }
        } else {
            if self.tab == Tab::Stats {
                let names: Vec<_> = STATS_VIEWS
                    .iter()
                    .enumerate()
                    .map(|(index, name)| (*name, index == self.view))
                    .collect();
                head.extend([self.choices(&names, ON_HEAT), String::new()]);
            }
            self.content(width)
        };
        if let Some(notice) = &self.notice {
            foot.push(paint(self.color, YELLOW, notice));
        }
        foot.push(paint(self.color, DIM, self.hint()));
        let room = height.saturating_sub(head.len() + foot.len()).max(1);
        self.max_scroll = body_lines.len().saturating_sub(room);
        if self.tab == Tab::Config {
            // A row of margin: the edges say how much is hidden.
            let low = (self.cursor + 2).saturating_sub(room);
            self.scroll = self
                .scroll
                .clamp(low, self.cursor.saturating_sub(1).max(low));
        }
        self.scroll = self.scroll.min(self.max_scroll);
        self.body = (head.len(), room);
        let mut lines = head;
        lines.extend(window(&body_lines, self.scroll, room, self.color));
        if fill {
            lines.resize(
                (height.saturating_sub(foot.len())).max(lines.len()),
                String::new(),
            );
        }
        lines.extend(foot);
        lines.iter().map(|line| clip(line, width)).collect()
    }

    fn setting_row(&self, row: &Setting, chosen: bool, column: usize) -> String {
        let more = match row.change {
            Change::Run(_) => " ›",
            Change::Toggle(..) => "",
        };
        let pointer = if chosen { "❯" } else { " " };
        let name = clip(row.name, column - 3);
        let name = format!("{pointer} {name:<0$}", column - 2);
        let name = if chosen {
            paint(self.color, ACCENT, &name)
        } else {
            name
        };
        format!("{name}{}{more}", row.value)
    }

    const fn hint(&self) -> &'static str {
        match self.tab {
            Tab::Config if self.searching => "type to search · enter keep · esc clear",
            Tab::Config => "↑/↓ navigate · space change · / search · ←/→ switch · esc close",
            Tab::Stats if self.on_tabs => {
                "↓ navigate · ←/→ switch · r cycle dates · ctrl+s copy · esc close"
            }
            Tab::Stats => "↑ navigate · ←/→ switch · r cycle dates · ctrl+s copy · esc close",
            Tab::Status | Tab::Usage => "←/→ switch · ↑/↓ scroll · ctrl+s copy · esc close",
        }
    }

    /// All lines of a tab that only shows something.
    fn content(&self, width: usize) -> Vec<String> {
        let today = Local::now().date_naive();
        match (self.tab, self.view, self.history.get()) {
            (Tab::Config, ..) => self
                .matching()
                .iter()
                .map(|row| self.setting_row(row, false, 46))
                .collect(),
            (Tab::Status, ..) => self.status.clone(),
            (Tab::Usage, _, history) => {
                let Some(figures) = &self.figures else {
                    return Vec::new();
                };
                let mut lines = usage_lines(figures, self.color);
                lines.push(String::new());
                match history {
                    Some(history) => lines.extend(
                        crate::usage_graph::graphs(
                            &figures.model,
                            &figures.calls,
                            &history.calls,
                            width,
                            self.color,
                        )
                        .lines()
                        .map(str::to_string),
                    ),
                    None => lines.push(LOADING.to_string()),
                }
                lines
            }
            (Tab::Stats, 2, _) => crate::step_stats::report()
                .lines()
                .map(str::to_string)
                .collect(),
            (Tab::Stats, _, None) => vec![LOADING.to_string()],
            (Tab::Stats, 0, Some(history)) => {
                usage_stats::overview(history, self.range, today, width, self.color)
            }
            (Tab::Stats, _, Some(history)) => {
                usage_stats::models(history, self.range, today, width, self.color)
            }
        }
    }
}

/// `label` bold in a column of its own, then `value`.
fn field(color: bool, label: &str, value: &str) -> String {
    format!("{}{value}", paint(color, BOLD, &format!("{label:<20}")))
}

fn usage_lines(figures: &Figures, color: bool) -> Vec<String> {
    let short = crate::usage_graph::tokens;
    let bold = |text: &str| paint(color, BOLD, text);
    let context = figures.breakdown.iter().map(|part| part.1).sum::<usize>();
    let mut lines = vec![
        field(color, "Provider:", crate::provider_label(&figures.model)),
        field(color, "Model:", &figures.model),
        String::new(),
        bold("Context window"),
    ];
    let compact = format!("compacted at {}", short(figures.compact_at.into()));
    match figures.window.map(|window| window as usize) {
        Some(window) if window > 0 => {
            let filled = (context * BAR).div_ceil(window).min(BAR);
            let (used, rest) = ("█".repeat(filled), BAR - filled);
            lines.push(format!(
                "{}{} {}% used",
                paint(color, ACCENT, &used),
                if color {
                    paint(true, "\x1b[38;2;80;83;112m", &"█".repeat(rest))
                } else {
                    "░".repeat(rest)
                },
                context * 100 / window
            ));
            lines.push(format!(
                "~{} of {} tokens · {compact}",
                short(context as u64),
                short(window as u64)
            ));
        }
        _ => lines.push(format!(
            "~{} tokens · size of the window unknown · {compact}",
            short(context as u64)
        )),
    }
    lines.extend([
        String::new(),
        bold("What fills the context?"),
        "Estimated, about 4 characters a token · /compact summarizes older messages".to_string(),
        String::new(),
    ]);
    let mut parts = figures.breakdown.clone();
    parts.retain(|part| part.1 > 0);
    parts.sort_by_key(|part| std::cmp::Reverse(part.1));
    for (name, tokens, detail) in parts {
        let detail = if detail.is_empty() {
            detail
        } else {
            format!(" · {detail}")
        };
        lines.push(format!(
            "{:>3}%  {name:<16} {:>6}{detail}",
            tokens * 100 / context.max(1),
            short(tokens as u64)
        ));
    }
    let (total, last) = (figures.total, figures.last);
    lines.extend([
        String::new(),
        bold("Session"),
        field(
            color,
            "Estimated cost:",
            &crate::cost::describe(Some(&figures.model), total),
        ),
        field(
            color,
            "Turns:",
            &format!("{} · {} messages", figures.turns, figures.messages),
        ),
        field(
            color,
            "Tokens:",
            &format!(
                "{} input, {} output, {} cache read, {} cache write",
                short(total.input_tokens.into()),
                short(total.output_tokens.into()),
                short(total.cache_read_input_tokens.into()),
                short(total.cache_creation_input_tokens.into())
            ),
        ),
        field(
            color,
            "Last turn:",
            &format!(
                "{} input, {} output",
                short(last.input_tokens.into()),
                short(last.output_tokens.into())
            ),
        ),
    ]);
    let read = u64::from(total.cache_read_input_tokens);
    let input = read + u64::from(total.input_tokens) + u64::from(total.cache_creation_input_tokens);
    if let Some(percent) = (read * 100).checked_div(input) {
        let share = format!("{percent}% of input tokens from cache");
        lines.push(field(color, "Prompt cache:", &share));
    }
    lines
}

/// The screen on the terminal: in the bottom pane of the full-screen view,
/// under the output otherwise. Raw mode lasts as long as it does.
struct Drawn(usize);

impl Drawn {
    fn begin() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        screen::write_pane(b"\x1b[?25l")?;
        Ok(Self(0))
    }

    fn draw(&mut self, screen: &mut Screen) -> io::Result<()> {
        let (cols, rows) = terminal::size().map_or((80, 24), |(cols, rows)| {
            (usize::from(cols), usize::from(rows))
        });
        let width = cols.saturating_sub(2 * OUTPUT_MARGIN).max(20);
        // The full-screen view keeps two rows of the conversation.
        let height = rows.saturating_sub(2).max(8);
        let lines = screen.frame(width, height, screen::active());
        let mut frame = self.back_to_top();
        for line in &lines {
            frame.push_str(&format!("\x1b[2K{}{line}\r\n", " ".repeat(OUTPUT_MARGIN)));
        }
        frame.push_str("\x1b[J");
        screen::write_pane(frame.as_bytes())?;
        self.0 = lines.len();
        Ok(())
    }

    fn back_to_top(&self) -> String {
        if self.0 > 0 {
            format!("\x1b[{}A\r", self.0)
        } else {
            "\r".to_string()
        }
    }
}

impl Drop for Drawn {
    fn drop(&mut self) {
        if screen::active() {
            screen::clear_pane();
        } else {
            let frame = format!("{}\x1b[J\x1b[?25h", self.back_to_top());
            let _ = screen::write_pane(frame.as_bytes());
        }
        let _ = terminal::disable_raw_mode();
    }
}

/// Opens the screen while a reply runs, on a thread of its own. False when
/// it cannot: no reply runs, or its text would be drawn over the screen
/// (outside the full-screen view).
pub(crate) fn show_during_turn(tab: Tab) -> bool {
    if !screen::active() || !crate::turn_keys::watching() {
        return false;
    }
    std::thread::spawn(move || {
        let Some(keyboard) = crate::turn_keys::borrow() else {
            return;
        };
        let mut screen = Screen::new(tab);
        let view = || {
            let mut copy = None;
            crate::session_view::during_turn(|view| copy = Some(view.clone()));
            copy
        };
        let wanted = || keyboard.wanted();
        let mut refresh = false;
        while let Some(now) = view() {
            now.fill(&mut screen);
            match use_screen(&mut screen, &mut refresh, &now, Some(&wanted)) {
                Ok(Some(line)) => {
                    screen.notice = Some(format!(
                        "{line} needs the reply to end: close this and type it, it then runs"
                    ));
                }
                Ok(None) => break,
                Err(error) => {
                    eprintln!("error: {error}");
                    break;
                }
            }
        }
        if refresh {
            CHANGED_IN_TURN.store(true, Ordering::SeqCst);
        }
    });
    true
}

/// The command line of the row chosen, `None` when the screen was closed,
/// also because `wanted` said so.
fn use_screen(
    screen: &mut Screen,
    refresh: &mut bool,
    view: &SessionView,
    wanted: Option<&dyn Fn() -> bool>,
) -> io::Result<Option<&'static str>> {
    let mut reading = false;
    let mut drawn = Drawn::begin()?;
    loop {
        let wants_history = matches!(screen.tab, Tab::Usage | Tab::Stats);
        let waiting = wants_history && screen.history.get().is_none();
        if waiting && !reading {
            reading = true;
            let history = Arc::clone(&screen.history);
            std::thread::spawn(move || history.set(History::load()));
        }
        drawn.draw(screen)?;
        if let Some(wanted) = wanted {
            let mut waited = Duration::ZERO;
            while !event::poll(WANTED_CHECK)? {
                if wanted() {
                    return Ok(None);
                }
                waited += WANTED_CHECK;
                if waiting && waited >= LOADING_REDRAW {
                    break;
                }
            }
            if wanted() {
                return Ok(None);
            }
        }
        if (waiting || wanted.is_some()) && !event::poll(LOADING_REDRAW)? {
            continue;
        }
        let outcome = match event::read()? {
            Event::Key(key) => screen.handle_key(key),
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => {
                    screen.wheel(-3);
                    Outcome::Stay
                }
                MouseEventKind::ScrollDown => {
                    screen.wheel(3);
                    Outcome::Stay
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    let col = usize::from(mouse.column).checked_sub(OUTPUT_MARGIN);
                    match (screen::pane_row(mouse.row.into()), col) {
                        (Some(line), Some(col)) => screen.click(line, col),
                        _ => Outcome::Stay,
                    }
                }
                _ => Outcome::Stay,
            },
            _ => Outcome::Stay,
        };
        match outcome {
            Outcome::Stay => {}
            Outcome::Close => return Ok(None),
            Outcome::Run(line) => return Ok(Some(line)),
            Outcome::Copy => {
                let lines = screen.content(100);
                let text = lines.iter().map(|line| plain(line)).collect::<Vec<_>>();
                screen.notice = Some(
                    match crate::repl_commands::copy_to_clipboard(&text.join("\n")) {
                        Ok(_) => "Copied.".to_string(),
                        Err(error) => format!("Copy failed: {error}"),
                    },
                );
            }
            Outcome::Toggle(switch, on) => {
                let saved = switch.save(on);
                *refresh |= switch.needs_refresh();
                screen.settings = view.settings();
                let now = screen
                    .settings
                    .iter()
                    .any(|row| row.change == Change::Toggle(switch, on));
                screen.notice = match saved {
                    Err(error) => Some(error.to_string()),
                    Ok(()) if !now => Some(
                        "Saved, but an environment variable or another settings file overrides it."
                            .to_string(),
                    ),
                    Ok(()) if wanted.is_some() && switch.needs_refresh() => {
                        Some("Saved; it counts from the end of this reply.".to_string())
                    }
                    Ok(()) => None,
                };
            }
        }
    }
}

impl LiveCli {
    /// Shows the settings screen until the user closes it. True when a
    /// command it ran changed the session.
    pub(crate) fn show_settings(&mut self, tab: Tab) -> Result<bool> {
        let mut screen = Screen::new(tab);
        let mut changed = false;
        let mut refresh = false;
        loop {
            let view = self.view();
            view.fill(&mut screen);
            let Some(line) = use_screen(&mut screen, &mut refresh, &view, None)? else {
                break;
            };
            // The command's menu takes the screen's place.
            let ran = match SlashCommand::parse(line) {
                Ok(Some(command)) => self.handle_repl_command(command),
                Ok(None) => Ok(false),
                Err(error) => Err(error.into()),
            };
            match ran {
                Ok(true) => changed = true,
                Ok(false) => {}
                Err(error) => screen.notice = Some(error.to_string()),
            }
        }
        if refresh {
            self.refresh_settings()?;
        }
        Ok(changed)
    }
}

impl SessionView {
    /// Everything that a command or a switch may have changed.
    fn fill(&self, screen: &mut Screen) {
        screen.color = current_theme() != ThemeName::None;
        screen.settings = self.settings();
        screen.status = self.status_lines(screen.color);
        screen.figures = Some(self.figures());
    }

    /// The Config tab's rows, with the values in effect.
    fn settings(&self) -> Vec<Setting> {
        let config = env::current_dir()
            .ok()
            .and_then(|cwd| runtime::ConfigLoader::default_for(cwd).load().ok())
            .unwrap_or_else(runtime::RuntimeConfig::empty);
        let flag = |key: &str, default: bool| {
            let value = config.get(key).and_then(|value| value.as_bool());
            value.unwrap_or(default)
        };
        let user = |key: &str| {
            runtime::read_user_setting_value(key)
                .and_then(|value| value.as_bool())
                .unwrap_or(true)
        };
        let toggle = |name, on: bool, switch, about| Setting {
            name,
            value: if on { "on" } else { "off" }.to_string(),
            about,
            change: Change::Toggle(switch, on),
        };
        let run = |name, value: String, line, about| Setting {
            name,
            value,
            about,
            change: Change::Run(line),
        };
        let tokens = crate::usage_graph::tokens(
            crate::effective_auto_compaction_threshold(&self.model).into(),
        );
        let compact = match runtime::read_user_setting("autoCompactWindow") {
            Some(_) => format!("{tokens} tokens"),
            None => format!("auto ({tokens} tokens)"),
        };
        let or = |value: Option<&str>, other: &str| value.unwrap_or(other).to_string();
        let full = screen::active();
        let servers = config.mcp().servers().len();
        let mut rows = vec![
            run(
                "Model",
                self.model.clone(),
                "/model",
                "The model that answers; also saved for the next start",
            ),
            run(
                "Provider and sign-in",
                String::new(),
                "/login",
                "Set up a provider and its key",
            ),
            run(
                "Reasoning effort",
                or(self.reasoning_effort.as_deref(), "default"),
                "/effort",
                "How long the model thinks before it answers",
            ),
            run(
                "Advisor",
                or(self.advisor.as_deref(), "off"),
                "/advisor",
                "A second model consulted at key moments",
            ),
            run(
                "Permission mode",
                self.permission_mode.as_str().to_string(),
                "/permissions",
                "What the model may do",
            ),
            run(
                "Approval presets",
                String::new(),
                "/auto-mode-setup",
                "How much runs without asking, in this project",
            ),
            toggle(
                "Shell sandbox",
                config.sandbox().enabled.unwrap_or(true),
                Switch::Local("sandbox.enabled"),
                "Commands run isolated from the rest of the system (this project)",
            ),
            toggle(
                "Sandbox without network",
                config.sandbox().network_isolation.unwrap_or(false),
                Switch::Local("sandbox.networkIsolation"),
                "Commands in the sandbox cannot reach the network (this project)",
            ),
            toggle(
                "Sandbox hides secrets",
                config.sandbox().hide_secrets.unwrap_or(false),
                Switch::Local("sandbox.hideSecrets"),
                "Commands get a clean environment and cannot read keys and tokens (this project)",
            ),
            run(
                "Auto-compact window",
                compact,
                "/autocompact",
                "Older messages are summarized when the context reaches this size",
            ),
            toggle(
                "Local model summarizes itself",
                user("localCompactionSummary"),
                Switch::User("localCompactionSummary"),
                "A local main model writes its own compaction summaries",
            ),
            toggle(
                "Auto memory",
                runtime::memory_enabled(&config),
                Switch::Local("autoMemoryEnabled"),
                "Memory files are part of the prompt (this project)",
            ),
            toggle(
                "Recall memories",
                runtime::memory_recall::recall_enabled(),
                Switch::User("memoryRecall"),
                "Saved memories that match a prompt are added to it",
            ),
            toggle(
                "Save memories on exit",
                flag("memoryReflectOnExit", true),
                Switch::User("memoryReflectOnExit"),
                "What a longer session learned is saved when it ends",
            ),
            toggle(
                "Learning loop",
                runtime::learning::learning_enabled(),
                Switch::Learning,
                "Background reviews save skills and memories",
            ),
            toggle(
                "Check edits before finishing",
                crate::verify_on_stop_enabled(),
                Switch::User("verifyOnStop"),
                "The model is reminded once to check code it changed",
            ),
            toggle(
                "LeanGate",
                tools::leangate::enabled(),
                Switch::User("leanGate"),
                "Lean checks after edits",
            ),
            toggle(
                "Hooks",
                !flag("disableAllHooks", false),
                Switch::UserOff("disableAllHooks"),
                "Hook commands from your settings run",
            ),
            toggle(
                "Shell commands in skills",
                !flag("disableSkillShellExecution", false),
                Switch::UserOff("disableSkillShellExecution"),
                "The !`command` lines of skills are run",
            ),
            toggle(
                "MCP prompts as commands",
                !flag("disableDirectMcpSkills", false),
                Switch::UserOff("disableDirectMcpSkills"),
                "Prompts of MCP servers are offered as /server:name",
            ),
        ];
        if servers > 0 {
            rows.push(run(
                "MCP servers",
                servers.to_string(),
                "/mcp",
                "Turn servers on and off, reconnect them",
            ));
        }
        rows.extend([
            run(
                "Theme",
                current_theme().as_str().to_string(),
                "/theme",
                "Colours of the terminal view",
            ),
            run(
                "Output style",
                or(self.output_style.as_deref(), "default"),
                "/output-style",
                "How the model writes its replies",
            ),
            run(
                "Input box color",
                crate::turn_keys::prompt_color_name().to_string(),
                "/color",
                "For this session",
            ),
            toggle(
                "Vim keys",
                crate::input::vim_enabled(),
                Switch::Vim,
                "Vim normal and insert modes in the input box",
            ),
            run(
                "View",
                if full { "fullscreen" } else { "default" }.to_string(),
                "/tui",
                "ene draws the window, or output stays in the terminal's history",
            ),
        ]);
        if full {
            rows.extend([
                toggle(
                    "Focus view",
                    screen::focus(),
                    Switch::Focus,
                    "Only the last prompt, a line per tool call and the final reply",
                ),
                toggle(
                    "Diff panel",
                    crate::diff_panel::enabled() && !screen::side_panel_closed(),
                    Switch::DiffPanel,
                    "Uncommitted changes beside the conversation, in a wide window",
                ),
                run(
                    "Rows per mouse wheel step",
                    crate::turn_keys::wheel_rows().to_string(),
                    "/scroll-speed",
                    "How far a step of the wheel scrolls",
                ),
            ]);
        }
        rows.push(run(
            "Edit the settings file",
            ".ene/settings.local.json".to_string(),
            "/config edit",
            "This project's own settings, in your editor",
        ));
        rows
    }

    fn status_lines(&self, color: bool) -> Vec<String> {
        let field = |label: &str, value: String| field(color, label, &value);
        let title = self.session.title.clone();
        let mut lines = vec![
            field("Version:", crate::VERSION.to_string()),
            field(
                "Session name:",
                title.unwrap_or_else(|| "none · /rename <name>".to_string()),
            ),
            field("Session ID:", self.session_id.clone()),
        ];
        let status = crate::status_context(Some(&self.session_path));
        if let Ok(status) = &status {
            lines.push(field("cwd:", status.cwd.display().to_string()));
            if status.project_root.is_some() {
                let branch = status.git_branch.as_deref().unwrap_or("no branch");
                let state = status.git_summary.headline();
                lines.push(field("Git:", format!("{branch} · {state}")));
            }
        }
        let provider = crate::provider_label(&self.model);
        let effort = self.reasoning_effort.as_deref().unwrap_or("default");
        lines.extend([
            String::new(),
            field("Model:", format!("{} · {provider}", self.model)),
            field("Reasoning effort:", effort.to_string()),
            field(
                "Permission mode:",
                self.permission_mode.as_str().to_string(),
            ),
        ]);
        let status = match status {
            Ok(status) => status,
            Err(error) => {
                lines.push(field("Workspace:", paint(color, RED, &error.to_string())));
                return lines;
            }
        };
        let sandbox = match (status.sandbox_status.enabled, status.sandbox_status.active) {
            (true, true) => "on",
            (true, false) => "on, but not available here",
            (false, _) => "off",
        };
        lines.push(field("Shell sandbox:", sandbox.to_string()));
        let config = runtime::ConfigLoader::default_for(&status.cwd).load();
        if let Ok(config) = &config {
            lines.push(field("MCP servers:", self.server_summary(config, color)));
            let sources = config
                .loaded_entries()
                .iter()
                .map(|entry| {
                    let path = entry.path.display().to_string();
                    match env::var("HOME") {
                        Ok(home) if path.starts_with(&home) => format!("~{}", &path[home.len()..]),
                        _ => path,
                    }
                })
                .collect::<Vec<_>>();
            let sources = if sources.is_empty() {
                vec!["none".to_string()]
            } else {
                sources
            };
            for (index, path) in sources.into_iter().enumerate() {
                let label = if index == 0 { "Setting sources:" } else { "" };
                lines.push(field(label, path));
            }
        }
        lines.push(field(
            "Memory files:",
            format!("{} · /memory", status.memory_file_count),
        ));
        if let Some(error) = &status.config_load_error {
            lines.extend([
                String::new(),
                paint(color, RED, "Settings could not be read"),
            ]);
            lines.extend(error.lines().map(|line| format!("  {line}")));
        }
        let broken = commands::broken_definition_files(&status.cwd);
        if !broken.is_empty() {
            lines.extend([
                String::new(),
                paint(color, BOLD, "Broken definition files (not loaded)"),
            ]);
            for (path, reason) in broken {
                lines.push(format!("  {}  {reason}", path.display()));
            }
        }
        let off = crate::live_reports::turned_off_features(&status.cwd);
        if !off.is_empty() {
            lines.extend([String::new(), paint(color, BOLD, "Turned off")]);
            for (feature, by) in off {
                lines.push(format!("  {feature:<28} {by}"));
            }
        }
        lines
    }

    /// `3 connected, 1 failed, 2 off · /mcp`.
    fn server_summary(&self, config: &runtime::RuntimeConfig, color: bool) -> String {
        let total = config.mcp().servers().len();
        if total == 0 {
            return "none".to_string();
        }
        let disabled = crate::disabled_servers(config);
        let names = config.mcp().servers().keys();
        let off = names.filter(|name| disabled.contains(*name)).count();
        let failed = self.failed_servers;
        let connected = total.saturating_sub(off + failed);
        let parts = [
            (connected, "connected", GREEN),
            (failed, "failed", RED),
            (off, "off", DIM),
        ]
        .into_iter()
        .filter(|(count, ..)| *count > 0)
        .map(|(count, word, sgr)| paint(color, sgr, &format!("{count} {word}")))
        .collect::<Vec<_>>();
        format!("{} · /mcp", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_starts_with_the_provider_in_use() {
        let figures = Figures {
            model: "chatgpt/gpt-6-sol".to_string(),
            window: Some(1000),
            compact_at: 800,
            breakdown: Vec::new(),
            total: runtime::TokenUsage::default(),
            last: runtime::TokenUsage::default(),
            turns: 0,
            messages: 0,
            calls: Vec::new(),
        };
        let lines = usage_lines(&figures, false);
        assert_eq!(lines[0], "Provider:           ChatGPT");
        assert_eq!(lines[1], "Model:              chatgpt/gpt-6-sol");
    }

    fn screen(tab: Tab) -> Screen {
        let mut screen = Screen::new(tab);
        screen.color = false;
        screen.settings = (0..30)
            .map(|index| Setting {
                name: if index == 20 { "Vim keys" } else { "Hooks" },
                value: "off".to_string(),
                about: "about",
                change: if index == 1 {
                    Change::Run("/model")
                } else {
                    Change::Toggle(Switch::Vim, false)
                },
            })
            .collect();
        screen.history.set(History::default()).unwrap();
        screen
    }

    fn press(screen: &mut Screen, code: KeyCode) -> Outcome {
        screen.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn arrows_switch_tabs_and_stats_views() {
        let mut screen = screen(Tab::Status);
        for tab in [Tab::Config, Tab::Usage, Tab::Stats] {
            press(&mut screen, KeyCode::Right);
            assert_eq!(screen.tab, tab);
        }
        // Down moves from the tabs into the views, up goes back.
        press(&mut screen, KeyCode::Down);
        press(&mut screen, KeyCode::Right);
        assert_eq!((screen.tab, screen.view), (Tab::Stats, 1));
        press(&mut screen, KeyCode::Up);
        press(&mut screen, KeyCode::Right);
        assert_eq!(screen.tab, Tab::Status);
        press(&mut screen, KeyCode::BackTab);
        assert_eq!(screen.tab, Tab::Stats);
        press(&mut screen, KeyCode::Char('r'));
        assert_eq!(screen.range, Range::Week);
        assert_eq!(press(&mut screen, KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn clicks_choose_tabs_views_and_rows() {
        let mut screen = screen(Tab::Status);
        let find = |screen: &mut Screen, text: &str| {
            let lines = screen.frame(80, 20, true);
            let at = |line: &String| Some(line[..line.find(text)?].chars().count());
            let line = lines.iter().position(|line| line.contains(text)).unwrap();
            (line, at(&lines[line]).unwrap())
        };
        for (name, tab) in [
            ("Stats", Tab::Stats),
            ("Usage", Tab::Usage),
            ("Config", Tab::Config),
        ] {
            let (line, col) = find(&mut screen, name);
            assert_eq!(screen.click(line, col), Outcome::Stay);
            assert_eq!(screen.tab, tab);
        }
        // The row under the pointer, also when the list is scrolled.
        for _ in 0..25 {
            press(&mut screen, KeyCode::Down);
        }
        let (line, col) = find(&mut screen, "Vim keys");
        assert_eq!(screen.click(line, col), Outcome::Stay);
        assert_eq!(screen.cursor, 20);
        let (line, col) = find(&mut screen, "Vim keys");
        assert_eq!(screen.click(line, col), Outcome::Toggle(Switch::Vim, true));
        screen.go_to(Tab::Stats);
        let (line, col) = find(&mut screen, "Models");
        screen.click(line, col);
        assert_eq!((screen.view, screen.on_tabs), (1, false));
        // Beside everything.
        assert_eq!(screen.click(0, 79), Outcome::Stay);
        assert_eq!(screen.tab, Tab::Stats);
    }

    #[test]
    fn rows_toggle_or_run_and_search_narrows_them() {
        let mut screen = screen(Tab::Config);
        assert_eq!(
            press(&mut screen, KeyCode::Char(' ')),
            Outcome::Toggle(Switch::Vim, true)
        );
        press(&mut screen, KeyCode::Down);
        assert_eq!(press(&mut screen, KeyCode::Enter), Outcome::Run("/model"));
        for ch in "/vim k".chars() {
            press(&mut screen, KeyCode::Char(ch));
        }
        assert_eq!(screen.matching().len(), 1);
        assert_eq!(press(&mut screen, KeyCode::Enter), Outcome::Stay);
        assert_eq!(
            press(&mut screen, KeyCode::Enter),
            Outcome::Toggle(Switch::Vim, true)
        );
        // Esc first drops the search.
        assert_eq!(press(&mut screen, KeyCode::Esc), Outcome::Stay);
        assert_eq!(press(&mut screen, KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn the_chosen_row_stays_in_sight_and_frames_fit() {
        let mut screen = screen(Tab::Config);
        for down in 0..40 {
            let lines = screen.frame(60, 14, true);
            assert_eq!(lines.len(), 14);
            assert!(lines.iter().any(|line| line.starts_with('❯')), "{lines:?}");
            assert!(lines.iter().all(|line| shown_width(line) <= 60));
            if down == 0 {
                assert!(lines.iter().any(|line| line.contains("↓ ")));
            }
            press(&mut screen, KeyCode::Down);
        }
        for _ in 0..40 {
            press(&mut screen, KeyCode::Up);
            let lines = screen.frame(60, 14, true);
            assert!(lines.iter().any(|line| line.starts_with('❯')), "{lines:?}");
        }
        for tab in [Tab::Status, Tab::Usage, Tab::Stats] {
            screen.go_to(tab);
            assert_eq!(screen.frame(60, 20, true).len(), 20);
        }
    }

    #[test]
    fn clip_counts_columns_and_keeps_colours() {
        assert_eq!(clip("short", 5), "short");
        assert_eq!(clip("longer", 5), "long…");
        assert_eq!(clip("日本語", 5), "日本…");
        let red = clip("\x1b[31mlonger\x1b[0m", 5);
        assert_eq!(red, "\x1b[31mlong…\x1b[0m");
        assert_eq!(shown_width(&red), 5);
        assert_eq!(plain(&red), "long…");
    }

    #[test]
    fn bare_commands_open_their_tab_and_others_none() {
        let tab = |line: &str| Tab::of(&SlashCommand::parse(line).unwrap().unwrap());
        assert_eq!(tab("/config"), Some(Tab::Config));
        assert_eq!(tab("/settings"), Some(Tab::Config));
        assert_eq!(tab("/status"), Some(Tab::Status));
        assert_eq!(tab("/usage"), Some(Tab::Usage));
        assert_eq!(tab("/cost"), Some(Tab::Usage));
        assert_eq!(tab("/stats"), Some(Tab::Stats));
        assert_eq!(tab("/config env"), None);
        assert_eq!(tab("/config theme=light"), None);
    }

    #[test]
    fn every_command_row_is_a_valid_command() {
        // The rows are built from a session; their lines are in this file.
        let source = include_str!("settings_screen.rs");
        let rows = source.split("fn settings(&self)").nth(1).unwrap();
        let rows = rows.split("fn status_lines").next().unwrap();
        let lines = rows.split('"').filter(|text| text.starts_with('/'));
        let mut count = 0;
        for line in lines {
            count += 1;
            assert!(
                !matches!(
                    SlashCommand::parse(line),
                    Ok(None | Some(SlashCommand::Unknown(_))) | Err(_)
                ),
                "{line}"
            );
        }
        assert!(count > 10);
    }
}
