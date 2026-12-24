//! The `/btw` side chat: quick questions asked beside the conversation,
//! which never sees them. In a wide full-screen window it is a pane to the
//! right of the conversation, elsewhere a box over the input box. It stays
//! open while the agent works, takes follow-up questions, and is typed in
//! after Ctrl+X Tab. The CLI answers the questions ([`enable`]).
//!
//! Locks: the screen draws the chat while it holds its own state, so nothing
//! here may call into the screen with [`CHAT`] locked.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use unicode_width::UnicodeWidthChar;

use super::{
    draw_status_line, screen, stdout_is_terminal, type_ahead_field, ACCENT_SGR, CTRL_A, CTRL_B,
    CTRL_D, CTRL_E, CTRL_ENTER, CTRL_F, CTRL_K, CTRL_N, CTRL_P, CTRL_U, DIM_SGR,
};

/// The pane's name among the screen's panes.
pub(super) const PANE: &str = "btw";
/// The prefix of the chat's own keys.
const CTRL_X: u8 = 0x18;
const PLACEHOLDER: &str = "Ask a side question";
/// The background of a question.
const QUESTION_SGR: &str = "\x1b[48;2;50;50;50m\x1b[38;2;255;255;255m";
/// Rows of the conversation the box shows at most.
const BOX_ROWS: usize = 12;

/// What Ctrl+X c/f/s ask for; the CLI does them with the chat's exchanges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Copies the last answer.
    Copy,
    /// Goes on with the chat as a session of its own.
    Fork,
    /// Gives the last exchange to the agent.
    Send,
}

/// What the CLI does for the chat.
pub struct Handlers {
    /// Answers a question on a thread of its own, ending in [`answered`].
    pub ask: fn(String),
    /// Does an [`Action`]; what it returns is shown under the chat.
    pub act: fn(Action) -> String,
    /// Markdown as terminal text (not wrapped).
    pub markdown: fn(&str) -> String,
}

static HANDLERS: OnceLock<Handlers> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub question: String,
    /// `None` while it is being answered.
    pub answer: Option<String>,
}

struct Chat {
    exchanges: Vec<Exchange>,
    open: bool,
    /// Typing goes here, not to the prompt.
    focused: bool,
    draft: String,
    cursor: usize,
    /// Ctrl+X was pressed: the next key is one of the chat's.
    prefix: bool,
    /// What the last action said, until the next key.
    note: String,
    /// Rows the box is scrolled from the last question.
    scroll: isize,
    /// Rows for a width, and the last question's row among them.
    drawn: Option<(usize, Vec<String>, usize)>,
}

static CHAT: Mutex<Chat> = Mutex::new(Chat::new());
/// Counts changes, so the idle prompt knows when to draw again.
static VERSION: AtomicU64 = AtomicU64::new(0);

fn chat() -> MutexGuard<'static, Chat> {
    CHAT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Turns the side chat on (the REPL). Without it `/btw` answers are printed.
pub fn enable(handlers: Handlers) {
    if stdout_is_terminal() {
        let _ = HANDLERS.set(handlers);
    }
}

#[must_use]
pub fn enabled() -> bool {
    HANDLERS.get().is_some()
}

/// Whether typing goes to the side chat.
#[must_use]
pub fn focused() -> bool {
    let chat = chat();
    chat.open && chat.focused
}

/// Changes with everything that has to be drawn.
#[must_use]
pub fn version() -> u64 {
    VERSION.load(Ordering::SeqCst)
}

/// The answered questions, oldest first.
#[must_use]
pub fn exchanges() -> Vec<Exchange> {
    let mut exchanges = chat().exchanges.clone();
    exchanges.retain(|exchange| exchange.answer.is_some());
    exchanges
}

/// Asks `question` and opens the chat. In the box typing goes on in it; the
/// pane leaves the prompt the keyboard.
pub fn ask(question: &str) {
    let question = question.trim().to_string();
    let Some(handlers) = HANDLERS.get().filter(|_| !question.is_empty()) else {
        return;
    };
    let pane = screen::file_panel_fits();
    {
        let mut chat = chat();
        let was_focused = chat.open && chat.focused;
        chat.open = true;
        chat.focused = was_focused || !pane;
        chat.add(&question);
    }
    show(true);
    (handlers.ask)(question);
}

/// The answer to `question`.
pub fn answered(question: &str, answer: String) {
    chat().answer(question, answer);
    show(true);
}

/// `/btw` without a question: hides the chat, or shows it again.
pub fn toggle() {
    let pane = screen::file_panel_fits();
    {
        let mut chat = chat();
        chat.open = !chat.open;
        chat.focused = chat.open && (!pane || chat.exchanges.is_empty());
    }
    show(true);
}

/// The chat's ✕ was clicked. Called with the screen locked.
pub(super) fn closed() {
    chat().close();
    VERSION.fetch_add(1, Ordering::SeqCst);
}

/// Another pane took its place: hidden, not over. Called with the screen
/// locked.
pub(super) fn replaced() {
    let mut chat = chat();
    chat.open = false;
    chat.focused = false;
    drop(chat);
    VERSION.fetch_add(1, Ordering::SeqCst);
}

/// Esc: back to the prompt; false when the chat was not being typed in.
pub fn escape() -> bool {
    let mut chat = chat();
    let used = chat.open && (chat.focused || chat.prefix);
    if used {
        if !std::mem::take(&mut chat.prefix) {
            chat.focused = false;
        }
        chat.note.clear();
    }
    drop(chat);
    if used {
        show(false);
    }
    used
}

/// A typed character (control keys as the bytes terminals send); false when
/// it is for the prompt.
pub fn key(ch: char) -> bool {
    let did = {
        let mut chat = chat();
        if !chat.open {
            return false;
        }
        chat.key(ch)
    };
    let submitted = match did {
        Did::NotMine => return false,
        Did::Edited => None,
        Did::Submit(question) => Some(question),
        Did::Act(action) => {
            // Not under the lock: it reads the exchanges.
            if let Some(handlers) = HANDLERS.get() {
                let note = (handlers.act)(action);
                chat().note = note;
            }
            None
        }
        Did::Scroll(rows) => {
            if !screen::file_panel_fits() {
                chat().scroll += rows;
            } else if rows < 0 {
                screen::scroll_side_pane(super::Scroll::Up(1));
            } else {
                screen::scroll_side_pane(super::Scroll::Down(1));
            }
            None
        }
    };
    match submitted.as_deref().map(str::trim) {
        Some("/btw") => toggle(),
        Some(line) => ask(super::btw_question(line).unwrap_or(line)),
        None => show(false),
    }
    true
}

/// Opens, redraws or closes the pane to match the chat.
fn show(last_question: bool) {
    VERSION.fetch_add(1, Ordering::SeqCst);
    if screen::active() {
        let open = chat().open;
        if !open {
            if screen::pane_open(PANE) {
                screen::close_file_panel();
            }
        } else {
            let render: screen::PanelRender = Arc::new(pane_rows);
            if !screen::update_pane(PANE, Vec::new(), Arc::clone(&render)) {
                screen::open_pane(PANE, Vec::new(), render);
            }
            if last_question {
                screen::scroll_side_pane(super::Scroll::Bottom);
            }
        }
    }
    draw_status_line();
}

enum Did {
    NotMine,
    Edited,
    Submit(String),
    Act(Action),
    Scroll(isize),
}

impl Chat {
    const fn new() -> Self {
        Self {
            exchanges: Vec::new(),
            open: false,
            focused: false,
            draft: String::new(),
            cursor: 0,
            prefix: false,
            note: String::new(),
            scroll: 0,
            drawn: None,
        }
    }

    fn add(&mut self, question: &str) {
        self.exchanges.push(Exchange {
            question: question.to_string(),
            answer: None,
        });
        self.note.clear();
        self.scroll = 0;
        self.drawn = None;
    }

    fn answer(&mut self, question: &str, answer: String) {
        let waiting = self
            .exchanges
            .iter_mut()
            .find(|exchange| exchange.answer.is_none() && exchange.question == question);
        // None waits when the chat was closed meanwhile.
        if let Some(exchange) = waiting {
            exchange.answer = Some(answer);
            self.drawn = None;
        }
    }

    fn close(&mut self) {
        *self = Self::new();
    }

    fn byte_at(&self, pos: usize) -> usize {
        self.draft
            .char_indices()
            .nth(pos)
            .map_or(self.draft.len(), |(index, _)| index)
    }

    fn key(&mut self, ch: char) -> Did {
        let control = u8::try_from(u32::from(ch)).ok();
        if std::mem::take(&mut self.prefix) {
            match ch {
                '\t' => self.focused = !self.focused,
                'x' => self.close(),
                'c' => return Did::Act(Action::Copy),
                'f' => return Did::Act(Action::Fork),
                's' => return Did::Act(Action::Send),
                _ => {}
            }
            return Did::Edited;
        }
        if control == Some(CTRL_X) {
            self.prefix = true;
            return Did::Edited;
        }
        if !self.focused {
            return Did::NotMine;
        }
        self.note.clear();
        let len = self.draft.chars().count();
        match ch {
            '\r' | '\n' => {
                self.cursor = 0;
                let draft = std::mem::take(&mut self.draft);
                if !draft.trim().is_empty() {
                    return Did::Submit(draft);
                }
            }
            _ if control == Some(CTRL_ENTER) => return self.key('\r'),
            '\u{7f}' | '\u{8}' if self.cursor > 0 => {
                self.cursor -= 1;
                let at = self.byte_at(self.cursor);
                self.draft.remove(at);
            }
            _ if control == Some(CTRL_D) && self.cursor < len => {
                let at = self.byte_at(self.cursor);
                self.draft.remove(at);
            }
            _ if control == Some(CTRL_A) => self.cursor = 0,
            _ if control == Some(CTRL_E) => self.cursor = len,
            _ if control == Some(CTRL_B) => self.cursor = self.cursor.saturating_sub(1),
            _ if control == Some(CTRL_F) => self.cursor = (self.cursor + 1).min(len),
            _ if control == Some(CTRL_U) => {
                let at = self.byte_at(self.cursor);
                self.draft.drain(..at);
                self.cursor = 0;
            }
            _ if control == Some(CTRL_K) => {
                let at = self.byte_at(self.cursor);
                self.draft.truncate(at);
            }
            _ if control == Some(CTRL_P) => return Did::Scroll(-1),
            _ if control == Some(CTRL_N) => return Did::Scroll(1),
            ch if !ch.is_control() => {
                let at = self.byte_at(self.cursor);
                self.draft.insert(at, ch);
                self.cursor += 1;
            }
            _ => {}
        }
        Did::Edited
    }

    /// The questions and answers `width` columns wide.
    fn rows(&mut self, width: usize) -> &(usize, Vec<String>, usize) {
        if self
            .drawn
            .as_ref()
            .is_none_or(|(drawn_for, ..)| *drawn_for != width)
        {
            let mut rows = Vec::new();
            let mut last = 0;
            for exchange in &self.exchanges {
                if !rows.is_empty() {
                    rows.push(String::new());
                }
                last = rows.len();
                for (index, line) in wrap(&exchange.question, width.saturating_sub(2))
                    .into_iter()
                    .enumerate()
                {
                    let mark = if index == 0 { "❯ " } else { "  " };
                    let line = fit(&format!("{mark}{line}"), width);
                    rows.push(format!("{QUESTION_SGR}{line}\x1b[0m"));
                }
                rows.push(String::new());
                let Some(answer) = &exchange.answer else {
                    rows.push(format!("{DIM_SGR}● Answering…\x1b[0m"));
                    continue;
                };
                let text = HANDLERS
                    .get()
                    .map_or_else(|| answer.clone(), |handlers| (handlers.markdown)(answer));
                for (index, line) in wrap(text.trim(), width.saturating_sub(2))
                    .into_iter()
                    .enumerate()
                {
                    let mark = if index == 0 { "● " } else { "  " };
                    rows.push(format!("{mark}{line}\x1b[0m"));
                }
            }
            self.drawn = Some((width, rows, last));
        }
        self.drawn.get_or_insert_with(|| (width, Vec::new(), 0))
    }

    fn input_row(&self, width: usize) -> String {
        let room = width.saturating_sub(2);
        let mark = if self.focused { ACCENT_SGR } else { DIM_SGR };
        let text = match (self.draft.is_empty(), self.focused) {
            (true, true) => {
                let mut rest = PLACEHOLDER.chars();
                let first = rest.next().unwrap_or(' ');
                format!("\x1b[7m{first}\x1b[0m{DIM_SGR}{} ⏎\x1b[0m", rest.as_str())
            }
            (true, false) => format!("{DIM_SGR}{PLACEHOLDER}\x1b[0m"),
            (false, true) => type_ahead_field(&self.draft, self.cursor, room),
            (false, false) => format!("{DIM_SGR}{}\x1b[0m", self.draft),
        };
        fit(&format!("{mark}❯\x1b[0m {text}"), width)
    }

    fn hint_row(&self, width: usize) -> String {
        let hint = if !self.note.is_empty() {
            self.note.as_str()
        } else if self.prefix {
            "ctrl+x … tab type · c copy · f fork · s send · x close"
        } else if self.focused && width >= 70 {
            "esc to go back · ctrl+x c/f/s to copy/fork/send · ctrl+x x to close"
        } else if self.focused {
            "esc back · ctrl+x c copy, f fork, s send, x close"
        } else {
            "ctrl+x tab to type here · /btw to hide"
        };
        fit(&format!("{DIM_SGR}  {hint}\x1b[0m"), width)
    }

    /// The chat as a box `cols` wide.
    fn boxed(&mut self, cols: usize) -> Vec<String> {
        if !self.open || cols < 30 {
            return Vec::new();
        }
        let inner = cols - 4;
        let (_, rows, last) = self.rows(inner);
        let (total, last) = (rows.len(), *last);
        let height = total.min(BOX_ROWS);
        let end = total - height;
        let from = last.saturating_add_signed(self.scroll).min(end);
        // Kept inside, so turning back shows at once.
        self.scroll = isize::try_from(from).unwrap_or(0) - isize::try_from(last).unwrap_or(0);
        let more = end - from;
        let (_, rows, _) = self.rows(inner);
        let shown = rows[from..from + height].to_vec();
        let line = |row: &str| format!("{DIM_SGR}│\x1b[0m {} {DIM_SGR}│\x1b[0m", fit(row, inner));
        let mut out = vec![format!(
            "{DIM_SGR}╭{}✕─╮\x1b[0m",
            "─".repeat(cols.saturating_sub(4))
        )];
        out.extend(shown.iter().map(|row| line(row)));
        if more > 0 {
            out.push(line(&format!("{DIM_SGR}  … {more} more rows (↓)\x1b[0m")));
        }
        out.push(line(&self.input_row(inner)));
        out.push(line(&self.hint_row(inner)));
        out.push(format!("{DIM_SGR}╰{}╯\x1b[0m", "─".repeat(cols - 2)));
        out
    }
}

/// The box over the input box, `cols` wide; nothing while the pane shows
/// the chat.
#[must_use]
pub fn box_rows(cols: usize) -> Vec<String> {
    if screen::file_panel_fits() {
        return Vec::new();
    }
    chat().boxed(cols)
}

/// The pane's content.
fn pane_rows(width: usize) -> Vec<String> {
    let mut chat = chat();
    let mut rows = vec![String::new()];
    rows.extend(
        chat.rows(width.saturating_sub(2))
            .1
            .iter()
            .map(|row| format!(" {row}")),
    );
    rows
}

/// The row of the pane's content the last question starts on.
pub(super) fn last_question_row(width: usize) -> usize {
    chat().rows(width.saturating_sub(2)).2 + 1
}

/// What the pane ends with: the chat's input box.
pub(super) fn pane_footer(width: usize) -> Vec<String> {
    let chat = chat();
    let inner = width.saturating_sub(2);
    let rule = format!("{DIM_SGR}{}\x1b[0m", "─".repeat(width));
    vec![
        rule.clone(),
        format!(" {}", chat.input_row(inner)),
        rule,
        format!(" {}", chat.hint_row(inner)),
    ]
}

/// `text` cut or filled to exactly `width` columns, styles kept.
fn fit(text: &str, width: usize) -> String {
    let (mut out, mut used, mut escape) = (String::new(), 0, false);
    for ch in text.chars() {
        if ch == '\x1b' {
            escape = true;
        }
        if escape {
            out.push(ch);
            escape = !ch.is_ascii_alphabetic();
            continue;
        }
        let cells = ch.width().unwrap_or(0);
        if used + cells <= width {
            out.push(ch);
            used += cells;
        }
    }
    out.push_str(&" ".repeat(width - used));
    out
}

/// `text` (with SGR styles) in lines of at most `width` columns, broken at
/// spaces where there are any. Styles go on over a break.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    // The styles in effect, to start a continuation with.
    let mut styles = String::new();
    for line in text.replace('\t', "    ").lines() {
        // A list item's or quote's text goes on under its start.
        let plain: String = strip(line);
        let body = plain.trim_start();
        let marker = usize::from(body.starts_with("- ") || body.starts_with("• ")) * 2;
        let indent = (plain.chars().count() - body.chars().count() + marker).min(width / 2);
        let mut row = styles.clone();
        let mut used = 0;
        // Where the row can be broken: its bytes, columns and styles there.
        let mut space: Option<(usize, usize, String)> = None;
        let mut chars = line.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                let mut sequence = String::from(ch);
                for ch in chars.by_ref() {
                    sequence.push(ch);
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
                if sequence.ends_with('m') {
                    if matches!(sequence.as_str(), "\x1b[0m" | "\x1b[m") {
                        styles.clear();
                    } else {
                        styles.push_str(&sequence);
                    }
                    row.push_str(&sequence);
                }
                continue;
            }
            let cells = ch.width().unwrap_or(0);
            if used + cells > width {
                let mut next = " ".repeat(indent);
                let mut next_used = indent;
                match space.take().filter(|(_, at, _)| *at > indent) {
                    Some((bytes, at, styles_there)) => {
                        let rest = row.split_off(bytes);
                        next.push_str(&styles_there);
                        next.push_str(rest.strip_prefix(' ').unwrap_or(&rest));
                        next_used += used - at - 1;
                    }
                    None => next.push_str(&styles),
                }
                rows.push(std::mem::replace(&mut row, next));
                used = next_used;
                if ch == ' ' && used == indent {
                    continue;
                }
            }
            if ch == ' ' {
                space = Some((row.len(), used, styles.clone()));
            }
            row.push(ch);
            used += cells;
        }
        rows.push(row);
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

fn strip(text: &str) -> String {
    let mut escape = false;
    text.chars()
        .filter(|&ch| {
            if ch == '\x1b' {
                escape = true;
            }
            let shown = !escape;
            if escape && ch.is_ascii_alphabetic() {
                escape = false;
            }
            shown
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{strip, wrap, Action, Chat, Did};
    use unicode_width::UnicodeWidthStr;

    fn open() -> Chat {
        let mut chat = Chat::new();
        chat.open = true;
        chat.focused = true;
        chat
    }

    fn type_in(chat: &mut Chat, text: &str) -> Vec<Did> {
        text.chars().map(|ch| chat.key(ch)).collect()
    }

    #[test]
    fn a_question_is_edited_and_sent() {
        let mut chat = open();
        type_in(&mut chat, "whaat\u{2}\u{7f}\u{5}?");
        let Some(Did::Submit(question)) = type_in(&mut chat, "\r").pop() else {
            panic!("Enter sends it");
        };
        assert_eq!(question, "what?");
        assert!(chat.draft.is_empty());
        assert!(matches!(chat.key('\r'), Did::Edited), "nothing to send");
    }

    #[test]
    fn typing_is_for_the_prompt_until_ctrl_x_tab() {
        let mut chat = open();
        chat.focused = false;
        assert!(matches!(chat.key('a'), Did::NotMine));
        type_in(&mut chat, "\u{18}\ta");
        assert_eq!(chat.draft, "a");
        type_in(&mut chat, "\u{18}\t");
        assert!(matches!(chat.key('b'), Did::NotMine));
        assert!(matches!(
            type_in(&mut chat, "\u{18}s").pop(),
            Some(Did::Act(Action::Send))
        ));
        chat.add("q");
        type_in(&mut chat, "\u{18}x");
        assert!(!chat.open && chat.exchanges.is_empty());
        // An answer that comes after that is dropped.
        chat.answer("q", "late".to_string());
        assert!(chat.exchanges.is_empty());
    }

    #[test]
    fn the_box_keeps_its_width_and_scrolls() {
        let mut chat = open();
        chat.add("what is agi");
        chat.answer("what is agi", "wide 漢字 words here\n".repeat(30));
        let rows = chat.boxed(40);
        for row in &rows {
            assert_eq!(strip(row).width(), 40, "{:?}", strip(row));
        }
        assert!(strip(&rows[1]).contains("❯ what is agi"));
        assert!(rows.iter().any(|row| row.contains("more rows")));
        chat.scroll = 1000;
        let end = chat.boxed(40);
        assert!(!end.iter().any(|row| row.contains("more rows")));
        chat.scroll -= 1;
        assert!(chat.boxed(40).iter().any(|row| row.contains("1 more rows")));
    }

    #[test]
    fn wrapping_breaks_at_spaces_and_keeps_styles() {
        let rows = wrap("- \x1b[1mbold words\x1b[0m and more", 10);
        let plain: Vec<String> = rows.iter().map(|row| strip(row)).collect();
        assert_eq!(plain, ["- bold", "  words", "  and more"]);
        assert!(rows[1].contains("\x1b[1m"), "{rows:?}");
        assert!(!rows[2].contains("\x1b[1m"), "{rows:?}");
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
        for row in wrap(&"some 漢字 text ".repeat(9), 11) {
            assert!(strip(&row).width() <= 11);
        }
    }
}
