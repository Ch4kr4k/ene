//! Permission prompt for a tool call, like Claude Code's: under a rule, what
//! the tool will do, then a menu picked with the arrow keys or a number:
//! allow once, for the session, for the project, everything from now on, or
//! refuse. Each choice shows its letter. Tab says what the model should do
//! instead.
//!
//! Key handling ([`Prompt::handle_key`]) is separate from drawing so it can
//! be tested without a terminal.

use std::io::{self, Write};

use crate::turn_keys::screen;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::diff_view;
use crate::render::{current_theme, ThemeName};

/// Lines of the command or input shown before the rest is elided.
const MAX_SUBJECT_LINES: usize = 16;
/// Rows of an edit shown before the rest is elided.
const MAX_DIFF_ROWS: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allow this and matching requests for the rest of the session.
    AllowForSession,
    /// The same, also in later sessions in this folder.
    AllowForProject,
    /// Allow this and ask nothing any more (`/autonomous`).
    Autonomous,
    /// Refuse; `Some` carries what the user wants done instead.
    Deny(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyOutcome {
    Continue,
    Done(Decision),
}

/// What the box shows. Built by the caller from the permission request.
pub struct Request {
    /// e.g. "Bash command", "Edit file".
    pub title: String,
    /// What it is for, or the file, shown dimmed under the title.
    pub description: Option<String>,
    /// The command, path or input summary, one entry per line.
    pub subject: Vec<String>,
    /// Full paths a command would delete.
    pub deletes: Vec<String>,
    /// Lines shown dimmed under the subject (why approval is needed).
    pub note: Option<String>,
    /// The change to a file, and its path (for the colours).
    pub diff: Option<(diff_view::Hunk, String)>,
    /// The question, and the name in bold that ends it.
    pub question: (String, String),
    /// The second choice, and what it covers in bold, e.g. "sudo emerge".
    /// `None` when "Yes" already lasts for the session.
    pub always: Option<(String, String)>,
    /// The same for the choice that lasts in this project; `None` when it
    /// cannot be kept.
    pub project: Option<(String, String)>,
}

/// One row of the menu.
struct Choice<'a> {
    label: &'a str,
    /// What it covers, in bold.
    scope: &'a str,
    /// The key that picks it, as shown.
    key: &'static str,
    decision: Decision,
}

struct Prompt {
    request: Request,
    cursor: usize,
    /// `Some` while the user types what to do instead (Tab).
    feedback: Option<String>,
    /// Ctrl+X was pressed: the next key completes a chord (`d`: deny).
    chord: bool,
}

impl Prompt {
    fn new(request: Request) -> Self {
        Self {
            request,
            cursor: 0,
            feedback: None,
            chord: false,
        }
    }

    /// The menu's rows; the last one refuses.
    fn choices(&self) -> Vec<Choice<'_>> {
        let choice = |label, scope, key, decision| Choice {
            label,
            scope,
            key,
            decision,
        };
        let yes = if self.request.always.is_some() {
            "Yes"
        } else {
            "Yes, for the rest of this session"
        };
        let mut choices = vec![choice(yes, "", "y", Decision::Allow)];
        if let Some((label, scope)) = &self.request.always {
            choices.push(choice(label, scope, "a", Decision::AllowForSession));
        }
        if let Some((label, scope)) = &self.request.project {
            choices.push(choice(label, scope, "p", Decision::AllowForProject));
        }
        choices.push(choice(
            "Yes to everything from now on (autonomous)",
            "",
            "shift+o",
            Decision::Autonomous,
        ));
        choices.push(choice("No", "", "n", Decision::Deny(None)));
        choices
    }

    fn handle_key(&mut self, key: KeyEvent) -> KeyOutcome {
        if key.kind == KeyEventKind::Release {
            return KeyOutcome::Continue;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('c' | 'd')) {
            return KeyOutcome::Done(Decision::Deny(None));
        }
        // Ctrl+X D: deny at once and go on to the next prompt, from any
        // state (also while typing feedback).
        if std::mem::take(&mut self.chord) {
            if matches!(key.code, KeyCode::Char('d' | 'D')) {
                return KeyOutcome::Done(Decision::Deny(None));
            }
            return KeyOutcome::Continue;
        }
        if ctrl && key.code == KeyCode::Char('x') {
            self.chord = true;
            return KeyOutcome::Continue;
        }
        let rows = self.choices().len();
        if let Some(text) = &mut self.feedback {
            match key.code {
                KeyCode::Enter => {
                    let text = text.trim().to_string();
                    return KeyOutcome::Done(Decision::Deny((!text.is_empty()).then_some(text)));
                }
                KeyCode::Esc => self.feedback = None,
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char('u') if ctrl => text.clear(),
                KeyCode::Char(ch) if !ctrl => text.push(ch),
                _ => {}
            }
            return KeyOutcome::Continue;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = (self.cursor + rows - 1) % rows,
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1) % rows,
            KeyCode::Tab => {
                self.cursor = rows - 1;
                self.feedback = Some(String::new());
            }
            KeyCode::Char(digit @ '1'..='9') => {
                let row = digit as usize - '1' as usize;
                if row < rows {
                    self.cursor = row;
                    return self.select();
                }
            }
            KeyCode::Char('y') => return KeyOutcome::Done(Decision::Allow),
            KeyCode::Char('a') => return KeyOutcome::Done(Decision::AllowForSession),
            KeyCode::Char('p') if self.request.project.is_some() => {
                return KeyOutcome::Done(Decision::AllowForProject);
            }
            // With Shift, so that a letter typed as the box opens does not
            // turn every later question off.
            KeyCode::Char('O') if !ctrl => return KeyOutcome::Done(Decision::Autonomous),
            KeyCode::Char('n') => return KeyOutcome::Done(Decision::Deny(None)),
            KeyCode::Enter => return self.select(),
            KeyCode::Esc => return KeyOutcome::Done(Decision::Deny(None)),
            _ => {}
        }
        KeyOutcome::Continue
    }

    fn select(&mut self) -> KeyOutcome {
        KeyOutcome::Done(self.choices().swap_remove(self.cursor).decision)
    }

    /// The prompt's screen lines, `width` columns wide.
    fn lines(&self, width: usize, colored: bool) -> Vec<String> {
        const BOLD: &str = "\x1b[1m";
        const ACCENT: &str = crate::turn_keys::ACCENT_SGR;
        const DIM: &str = crate::turn_keys::DIM_SGR;
        let paint = |style: &str, text: &str| {
            if colored && !style.is_empty() && !text.is_empty() {
                format!("{style}{text}\x1b[0m")
            } else {
                text.to_string()
            }
        };
        let inner = width.saturating_sub(2).max(10);
        let dashes = paint("\x1b[38;2;80;80;80m", &"╌".repeat(width));
        let mut lines = vec![
            paint(ACCENT, &"─".repeat(width)),
            paint(
                &format!("{ACCENT}{BOLD}"),
                &format!(" {}", fit(&self.request.title, inner)),
            ),
        ];
        if let Some(description) = &self.request.description {
            for line in wrap_width(description, inner) {
                lines.push(paint(DIM, &format!(" {line}")));
            }
        }
        lines.push(String::new());

        if let Some((hunk, path)) = &self.request.diff {
            lines.push(dashes.clone());
            lines.extend(diff_view::render(
                std::slice::from_ref(hunk),
                diff_view::Layout {
                    width,
                    indent: 1,
                    path,
                    max_rows: Some(MAX_DIFF_ROWS),
                },
            ));
            lines.push(dashes);
        } else {
            let mut subject = Vec::new();
            for line in &self.request.subject {
                subject.extend(wrap_width(line, inner));
            }
            let hidden = subject.len().saturating_sub(MAX_SUBJECT_LINES);
            subject.truncate(MAX_SUBJECT_LINES);
            lines.push(dashes.clone());
            lines.extend(subject.iter().map(|line| format!(" {line}")));
            if hidden > 0 {
                lines.push(paint(DIM, &format!(" … +{hidden} more lines")));
            }
            lines.push(dashes);
        }
        // Every path is shown: a hidden one could be the one that matters.
        for path in &self.request.deletes {
            for line in wrap_width(&format!("Deletes {path}"), inner) {
                lines.push(paint(BOLD, &format!(" {line}")));
            }
        }
        if let Some(note) = &self.request.note {
            for line in wrap_width(note, inner) {
                lines.push(paint(DIM, &format!(" {line}")));
            }
        }
        lines.push(String::new());

        let (question, name) = &self.request.question;
        lines.push(format!(
            " {question}{}?",
            paint(BOLD, &fit(name, inner.saturating_sub(question.width() + 1)))
        ));
        let choices = self.choices();
        let last = choices.len() - 1;
        for (index, choice) in choices.iter().enumerate() {
            let selected = index == self.cursor;
            let style = if selected { ACCENT } else { "" };
            let pointer = paint(style, if selected { "❯" } else { " " });
            let number = paint(DIM, &format!("{}.", index + 1));
            // While the user types after "No", its letter is only a letter.
            let key = if index == last && self.feedback.is_some() {
                String::new()
            } else {
                format!(" ({})", choice.key)
            };
            // Beside `❯ 2. ` and the key.
            let room = inner.saturating_sub(5 + key.width());
            let label = fit(choice.label, room);
            let scope = match room.saturating_sub(label.width()) {
                0 => String::new(),
                left => fit(choice.scope, left),
            };
            let mut row = format!(" {pointer} {number} {}", paint(style, &label));
            row.push_str(&paint(&format!("{style}{BOLD}"), &scope));
            row.push_str(&paint(DIM, &key));
            if let Some(text) = self.feedback.as_ref().filter(|_| index == last) {
                row.push_str(", ");
                if text.is_empty() {
                    row.push_str(&paint("\x1b[7m", "a"));
                    row.push_str(&paint(DIM, "nd tell ene what to do differently"));
                } else {
                    row.push_str(&fit_tail(&format!("{text}▏"), inner.saturating_sub(9)));
                }
            }
            lines.push(row);
        }
        lines.push(String::new());
        let hint = if self.feedback.is_some() {
            "enter to send · esc to go back"
        } else {
            "tab to amend · esc to cancel"
        };
        lines.push(paint(DIM, &format!(" {}", fit(hint, inner))));
        lines
    }
}

/// Cuts `text` to at most `room` columns, ending in `…` when cut.
fn fit(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > room {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

/// Keeps the end of `text` (where the user is typing) within `room` columns.
fn fit_tail(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_string();
    }
    let mut kept = Vec::new();
    let mut used = 1;
    for ch in text.chars().rev() {
        let w = ch.width().unwrap_or(0);
        if used + w > room {
            break;
        }
        kept.push(ch);
        used += w;
    }
    kept.push('…');
    kept.into_iter().rev().collect()
}

/// Breaks `text` into pieces of at most `width` columns (commands are not
/// word-wrapped: every character matters, so they are cut anywhere).
fn wrap_width(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let text = text.replace('\t', "    ");
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        line.push(ch);
        used += w;
    }
    lines.push(line);
    lines
}

/// Shows the box and menu and waits for an answer. The caller has paused
/// the turn's key watcher, and stdin and stdout are terminals.
pub fn ask(request: Request) -> io::Result<Decision> {
    let colored = current_theme() != ThemeName::None;
    let mut prompt = Prompt::new(request);
    let mut stdout = io::stdout();
    if !screen::active() {
        writeln!(stdout)?;
    }
    terminal::enable_raw_mode()?;
    let result: io::Result<(Decision, usize)> = (|| {
        let mut drawn = 0_usize;
        loop {
            let cols = terminal::size().map_or(80, |(cols, _)| usize::from(cols));
            let width = cols.max(30);
            let lines = prompt.lines(width, colored);
            let mut frame = String::new();
            if drawn > 0 {
                frame.push_str(&format!("\x1b[{drawn}A"));
            }
            frame.push('\r');
            for line in &lines {
                frame.push_str(&format!("\x1b[2K{line}\r\n"));
            }
            for _ in lines.len()..drawn {
                frame.push_str("\x1b[2K\r\n");
            }
            let extra = drawn.saturating_sub(lines.len());
            if extra > 0 {
                frame.push_str(&format!("\x1b[{extra}A"));
            }
            if drawn == 0 && screen::active() {
                // Full-screen mode draws it in the bottom pane, cursor hidden.
                frame.insert_str(0, "\x1b[?25l");
            }
            screen::write_pane(frame.as_bytes())?;
            drawn = lines.len();
            if let Event::Key(key) = event::read()? {
                if let KeyOutcome::Done(decision) = prompt.handle_key(key) {
                    return Ok((decision, drawn));
                }
            }
        }
    })();
    terminal::disable_raw_mode()?;
    let (decision, drawn) = result?;

    // The prompt goes away: the call and its result say what happened.
    if screen::active() {
        screen::clear_pane();
    } else {
        let mut frame = format!("\x1b[{drawn}A\r");
        for _ in 0..drawn {
            frame.push_str("\x1b[2K\n");
        }
        frame.push_str(&format!("\x1b[{drawn}A\r"));
        stdout.write_all(frame.as_bytes())?;
        stdout.flush()?;
    }
    Ok(decision)
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use unicode_width::UnicodeWidthStr;

    use super::{Decision, KeyOutcome, Prompt, Request};

    fn prompt() -> Prompt {
        Prompt::new(Request {
            title: "Bash command".to_string(),
            description: Some("Install slock".to_string()),
            subject: vec!["sudo emerge -av x11-misc/slock".to_string()],
            note: Some("needs danger-full-access".to_string()),
            deletes: Vec::new(),
            diff: None,
            question: ("Do you want to proceed".to_string(), String::new()),
            always: Some((
                "Yes, for this session: ".to_string(),
                "sudo emerge".to_string(),
            )),
            project: Some((
                "Yes, always in this project: ".to_string(),
                "sudo emerge".to_string(),
            )),
        })
    }

    fn press(prompt: &mut Prompt, code: KeyCode) -> KeyOutcome {
        prompt.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn enter_on_the_first_row_allows_once() {
        let mut p = prompt();
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            KeyOutcome::Done(Decision::Allow)
        );
    }

    #[test]
    fn arrows_and_numbers_pick_rows() {
        let mut p = prompt();
        press(&mut p, KeyCode::Down);
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            KeyOutcome::Done(Decision::AllowForSession)
        );
        let mut p = prompt();
        press(&mut p, KeyCode::Up);
        assert_eq!(p.cursor, 4);
        assert_eq!(
            press(&mut p, KeyCode::Char('2')),
            KeyOutcome::Done(Decision::AllowForSession)
        );
    }

    #[test]
    fn choices_that_do_not_apply_are_left_out() {
        let mut p = prompt();
        p.request.always = None;
        p.request.project = None;
        p.request.deletes = vec!["/srv/data".to_string()];
        let text = p.lines(60, false).join("\n");
        assert!(text.contains("1. Yes, for the rest of this session"));
        assert!(text.contains("3. No") && !text.contains("4."));
        assert!(text.contains("Deletes /srv/data"));
        assert_eq!(press(&mut p, KeyCode::Char('4')), KeyOutcome::Continue);
        assert_eq!(press(&mut p, KeyCode::Char('p')), KeyOutcome::Continue);
        assert_eq!(
            press(&mut p, KeyCode::Char('3')),
            KeyOutcome::Done(Decision::Deny(None))
        );
    }

    #[test]
    fn refusing_can_carry_instructions_for_the_model() {
        let mut p = prompt();
        assert_eq!(press(&mut p, KeyCode::Tab), KeyOutcome::Continue);
        for ch in "use qsearch".chars() {
            press(&mut p, KeyCode::Char(ch));
        }
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            KeyOutcome::Done(Decision::Deny(Some("use qsearch".to_string())))
        );

        let mut p = prompt();
        press(&mut p, KeyCode::Tab);
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            KeyOutcome::Done(Decision::Deny(None))
        );
        let mut p = prompt();
        assert_eq!(
            press(&mut p, KeyCode::Char('5')),
            KeyOutcome::Done(Decision::Deny(None)),
            "a plain No"
        );
    }

    #[test]
    fn esc_refuses_and_esc_while_typing_goes_back() {
        let mut p = prompt();
        press(&mut p, KeyCode::Tab);
        assert_eq!(press(&mut p, KeyCode::Esc), KeyOutcome::Continue);
        assert!(p.feedback.is_none());
        assert_eq!(
            press(&mut p, KeyCode::Esc),
            KeyOutcome::Done(Decision::Deny(None))
        );
    }

    #[test]
    fn ctrl_x_d_denies_from_any_state() {
        let ctrl_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        let mut p = prompt();
        press(&mut p, KeyCode::Tab);
        press(&mut p, KeyCode::Char('h'));
        assert_eq!(p.handle_key(ctrl_x), KeyOutcome::Continue);
        assert_eq!(
            press(&mut p, KeyCode::Char('d')),
            KeyOutcome::Done(Decision::Deny(None))
        );
        // Another key after Ctrl+X only cancels the chord.
        let mut p = prompt();
        p.handle_key(ctrl_x);
        assert_eq!(press(&mut p, KeyCode::Char('q')), KeyOutcome::Continue);
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            KeyOutcome::Done(Decision::Allow)
        );
    }

    #[test]
    fn every_choice_has_a_letter_and_shows_it() {
        for (row, (letter, decision)) in [
            ('y', Decision::Allow),
            ('a', Decision::AllowForSession),
            ('p', Decision::AllowForProject),
            ('O', Decision::Autonomous),
            ('n', Decision::Deny(None)),
        ]
        .into_iter()
        .enumerate()
        {
            let done = KeyOutcome::Done(decision);
            assert_eq!(press(&mut prompt(), KeyCode::Char(letter)), done);
            let digit = char::from(b'1' + u8::try_from(row).unwrap());
            assert_eq!(press(&mut prompt(), KeyCode::Char(digit)), done);
        }
        // Without Shift it does not end all questions.
        assert_eq!(
            press(&mut prompt(), KeyCode::Char('o')),
            KeyOutcome::Continue
        );
    }

    #[test]
    fn rows_stay_on_one_line_in_a_narrow_window() {
        for width in [30, 45, 60, 80] {
            let lines = prompt().lines(width, false);
            assert!(lines.iter().all(|line| line.width() <= width), "{lines:#?}");
            assert!(lines.iter().any(|line| line.ends_with("(shift+o)")));
        }
    }

    #[test]
    fn the_prompt_reads_like_claude_codes_and_fits_the_window() {
        let mut p = prompt();
        p.request.subject.push("x".repeat(200));
        let lines = p.lines(60, false);
        assert_eq!(lines[0], "─".repeat(60));
        assert_eq!(lines[1], " Bash command");
        assert_eq!(lines[2], " Install slock");
        let row = |text: &str| lines.iter().position(|line| line == text);
        let question = row(" Do you want to proceed?").expect("the question");
        assert_eq!(lines[question + 1], " ❯ 1. Yes (y)");
        assert_eq!(
            lines[question + 2],
            "   2. Yes, for this session: sudo emerge (a)"
        );
        assert_eq!(
            lines[question + 3],
            "   3. Yes, always in this project: sudo emerge (p)"
        );
        assert_eq!(
            lines[question + 4],
            "   4. Yes to everything from now on (autonomous) (shift+o)"
        );
        assert_eq!(lines[question + 5], "   5. No (n)");
        assert!(row(" sudo emerge -av x11-misc/slock").is_some());
        assert!(lines.iter().all(|line| line.width() <= 60), "{lines:#?}");
        press(&mut p, KeyCode::Tab);
        press(&mut p, KeyCode::Char('h'));
        assert!(p.lines(60, false).contains(&" ❯ 5. No, h▏".to_string()));
    }

    #[test]
    fn an_edit_shows_its_diff_and_asks_about_the_file() {
        let mut p = prompt();
        p.request.diff = Some((
            crate::diff_view::Hunk {
                old_start: 3,
                new_start: 3,
                lines: vec!["-x = 1".to_string(), "+x = 2".to_string()],
            },
            "main.py".to_string(),
        ));
        p.request.question = (
            "Do you want to make this edit to ".to_string(),
            "main.py".to_string(),
        );
        let lines = p.lines(60, false);
        assert!(lines.iter().any(|line| line.contains("3 ")));
        assert!(lines.contains(&" Do you want to make this edit to main.py?".to_string()));
    }
}
