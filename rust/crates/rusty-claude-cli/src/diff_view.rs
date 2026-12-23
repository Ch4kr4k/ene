//! Diffs drawn like Claude Code's: line numbers, removed lines on red and
//! added lines on green across the whole row, syntax colours, and long
//! lines wrapped with their `+`/`-` marker. Used for edits in the
//! conversation and by the diff panel.

use std::sync::OnceLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use unicode_width::UnicodeWidthChar;

use crate::render::{current_theme, ThemeName};

const RESET: &str = "\x1b[0m";
const DIM: &str = "\x1b[38;5;248m";

/// A hunk of a unified diff: where it starts in the old and new file
/// (1-based) and its lines, each starting with `' '`, `'-'` or `'+'`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hunk {
    pub old_start: usize,
    pub new_start: usize,
    pub lines: Vec<String>,
}

impl Hunk {
    /// Hunks from a tool's `structuredPatch` JSON.
    pub(crate) fn from_structured_patch(patch: &serde_json::Value) -> Vec<Self> {
        let number = |hunk: &serde_json::Value, key: &str| {
            hunk.get(key)
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or(1)
        };
        patch
            .as_array()
            .map(|hunks| {
                hunks
                    .iter()
                    .map(|hunk| Self {
                        old_start: number(hunk, "oldStart"),
                        new_start: number(hunk, "newStart"),
                        lines: hunk
                            .get("lines")
                            .and_then(serde_json::Value::as_array)
                            .map(|lines| {
                                lines
                                    .iter()
                                    .filter_map(serde_json::Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// `hunks` as plain unified-diff text for `path` (no colors), at most
/// `max_lines` diff lines: what the desktop app shows for an edit.
pub(crate) fn unified_text(path: &str, hunks: &[Hunk], max_lines: usize) -> String {
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    let mut shown = 0;
    for hunk in hunks {
        if shown >= max_lines {
            out.push_str("… (diff cut for display)\n");
            break;
        }
        let old = hunk
            .lines
            .iter()
            .filter(|line| !line.starts_with('+'))
            .count();
        let new = hunk
            .lines
            .iter()
            .filter(|line| !line.starts_with('-'))
            .count();
        out.push_str(&format!(
            "@@ -{},{old} +{},{new} @@\n",
            hunk.old_start, hunk.new_start
        ));
        for line in hunk.lines.iter().take(max_lines - shown) {
            out.push_str(line);
            out.push('\n');
            shown += 1;
        }
    }
    out
}

/// Lines added and removed in `hunks`.
pub(crate) fn line_counts(hunks: &[Hunk]) -> (usize, usize) {
    hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .fold((0, 0), |(added, removed), line| match line.chars().next() {
            Some('+') => (added + 1, removed),
            Some('-') => (added, removed + 1),
            _ => (added, removed),
        })
}

/// `1 line`, `3 lines`.
pub(crate) fn line_count(count: usize) -> String {
    if count == 1 {
        "1 line".to_string()
    } else {
        format!("{count} lines")
    }
}

/// `Added 3 lines, removed 1 line`, as Claude Code words it.
pub(crate) fn change_summary(added: usize, removed: usize) -> String {
    let lines = line_count;
    match (added, removed) {
        (0, 0) => "No changes".to_string(),
        (added, 0) => format!("Added {}", lines(added)),
        (0, removed) => format!("Removed {}", lines(removed)),
        (added, removed) => format!("Added {}, removed {}", lines(added), lines(removed)),
    }
}

/// How a diff is drawn.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Layout<'a> {
    /// Width of each row, in columns, including `indent`.
    pub width: usize,
    /// Columns left blank before the line numbers.
    pub indent: usize,
    /// The file, for its syntax colours (by extension).
    pub path: &'a str,
    /// Rows drawn at most; the rest is counted in a last dim row.
    pub max_rows: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Context,
    Added,
    Removed,
}

/// The diff as terminal rows, each exactly `layout.width` columns wide.
pub(crate) fn render(hunks: &[Hunk], layout: Layout<'_>) -> Vec<String> {
    let colors = Colors::current();
    let number_width = hunks
        .iter()
        .map(|hunk| {
            let (added, removed) = line_counts(std::slice::from_ref(hunk));
            (hunk.old_start + removed).max(hunk.new_start + added)
        })
        .max()
        .unwrap_or(1)
        .to_string()
        .len();
    let indent = " ".repeat(layout.indent);
    let mut highlighter = Highlighter::for_path(layout.path);
    let mut rows = Vec::new();
    // Rows past the limit are only counted, not drawn.
    let limit = layout.max_rows.unwrap_or(usize::MAX);
    let mut hidden = 0;
    for (index, hunk) in hunks.iter().enumerate() {
        if index > 0 {
            rows.push(pad(
                &format!("{indent}{DIM}{:>number_width$}{RESET}", "⋮"),
                layout.width,
            ));
        }
        let (mut old_number, mut new_number) = (hunk.old_start, hunk.new_start);
        let changed = changed_words(&hunk.lines);
        for (line, changed) in hunk.lines.iter().zip(&changed) {
            let (kind, text) = match line.chars().next() {
                Some('+') => (Kind::Added, &line[1..]),
                Some('-') => (Kind::Removed, &line[1..]),
                Some(' ') => (Kind::Context, &line[1..]),
                _ => (Kind::Context, line.as_str()),
            };
            let number = match kind {
                Kind::Removed => {
                    old_number += 1;
                    old_number - 1
                }
                Kind::Added => {
                    new_number += 1;
                    new_number - 1
                }
                Kind::Context => {
                    old_number += 1;
                    new_number += 1;
                    new_number - 1
                }
            };
            if rows.len() >= limit {
                hidden += 1;
                continue;
            }
            let cells = highlighter.cells(&expand_tabs(text));
            rows.extend(line_rows(
                kind,
                number,
                &cells,
                changed,
                &indent,
                number_width,
                layout.width,
                &colors,
            ));
        }
    }
    if rows.len() > limit || hidden > 0 {
        let cut = rows.len().saturating_sub(limit.saturating_sub(1));
        rows.truncate(limit.saturating_sub(1));
        rows.push(pad(
            &format!("{indent}{DIM}… +{} more lines{RESET}", hidden + cut),
            layout.width,
        ));
    }
    rows
}

/// A file's text as numbered rows `width` columns wide, each with the line
/// it belongs to; line `marked` stands out.
pub(crate) fn file_rows(
    text: &str,
    path: &str,
    width: usize,
    marked: Option<usize>,
) -> Vec<(usize, String)> {
    let colors = Colors::current();
    let number_width = text.lines().count().max(1).to_string().len();
    let mut highlighter = Highlighter::for_path(path);
    let mut rows = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let cells = highlighter.cells(&expand_tabs(line));
        let drawn = line_rows(
            Kind::Context,
            number,
            &cells,
            &[],
            " ",
            number_width,
            width,
            &colors,
        );
        for row in drawn {
            let row = if marked == Some(number) {
                format!("{}{row}", colors.marked)
            } else {
                row
            };
            rows.push((number, row));
        }
    }
    rows
}

/// One diff line as one or more rows: the number and marker, then the code;
/// what does not fit continues on rows that start with the marker. The
/// characters `changed` marks get a stronger background.
#[allow(clippy::too_many_arguments)]
fn line_rows(
    kind: Kind,
    number: usize,
    cells: &[(Option<[u8; 3]>, char)],
    changed: &[bool],
    indent: &str,
    number_width: usize,
    width: usize,
    colors: &Colors,
) -> Vec<String> {
    let (marker, background, marker_color, word_background) = match kind {
        Kind::Added => (
            '+',
            colors.added_background,
            colors.added_marker,
            colors.added_word,
        ),
        Kind::Removed => (
            '-',
            colors.removed_background,
            colors.removed_marker,
            colors.removed_word,
        ),
        Kind::Context => (' ', None, None, None),
    };
    let start_row = |prefix: String| {
        let mut row = String::new();
        if let Some(background) = background {
            row.push_str(background);
        }
        row.push_str(&prefix);
        row
    };
    let number_style = if kind == Kind::Context { DIM } else { "" };
    let marker_text = |marker: char| match marker_color {
        Some(color) => format!("{color}{marker}{}", colors.default_foreground),
        None => marker.to_string(),
    };
    let first_prefix_width = indent.len() + number_width + 2;
    let mut rows = Vec::new();
    let mut row = start_row(format!(
        "{indent}{number_style}{number:>number_width$}{} {}",
        if number_style.is_empty() {
            ""
        } else {
            colors.default_foreground
        },
        marker_text(marker)
    ));
    let mut used = first_prefix_width;
    let mut current: Option<[u8; 3]> = None;
    let mut in_word = false;
    for (index, &(color, ch)) in cells.iter().enumerate() {
        let ch_width = ch.width().unwrap_or(0);
        if used + ch_width > width && used > indent.len() + 1 {
            rows.push(finish_row(row, used, width));
            row = start_row(format!("{indent}{}", marker_text(marker)));
            used = indent.len() + 1;
            current = None;
            in_word = false;
        }
        let word = changed.get(index).copied().unwrap_or(false);
        if let (true, Some(strong), Some(plain)) = (word != in_word, word_background, background) {
            row.push_str(if word { strong } else { plain });
        }
        in_word = word;
        if color != current {
            match color {
                Some([r, g, b]) => row.push_str(&format!("\x1b[38;2;{r};{g};{b}m")),
                None => row.push_str(colors.default_foreground),
            }
            current = color;
        }
        row.push(ch);
        used += ch_width;
    }
    if let (true, Some(background)) = (in_word, background) {
        row.push_str(background);
    }
    rows.push(finish_row(row, used, width));
    rows
}

/// For each line of a hunk, which characters (tabs expanded, marker left
/// out) differ from the line it replaces: the first removed line is compared
/// with the first added one after it, and so on. Empty for lines with no
/// counterpart or little in common with it.
fn changed_words(lines: &[String]) -> Vec<Vec<bool>> {
    let mut changed = vec![Vec::new(); lines.len()];
    let run = |from: usize, marker: char| {
        lines[from..]
            .iter()
            .take_while(|line| line.starts_with(marker))
            .count()
    };
    let mut at = 0;
    while at < lines.len() {
        let removed = run(at, '-');
        let added = run(at + removed, '+');
        for index in 0..removed.min(added) {
            let (old, new) = (at + index, at + removed + index);
            if let Some((old_marks, new_marks)) = word_changes(
                &expand_tabs(&lines[old][1..]),
                &expand_tabs(&lines[new][1..]),
            ) {
                changed[old] = old_marks;
                changed[new] = new_marks;
            }
        }
        at += (removed + added).max(1);
    }
    changed
}

/// The characters of `old` and of `new` that are not in the other; `None`
/// when so much differs that marking it would not help.
fn word_changes(old: &str, new: &str) -> Option<(Vec<bool>, Vec<bool>)> {
    const MOST_WORDS: usize = 400;
    let (old_words, new_words) = (words(old), words(new));
    if old_words.len() > MOST_WORDS || new_words.len() > MOST_WORDS {
        return None;
    }
    // Longest common subsequence, from the ends.
    let columns = new_words.len() + 1;
    let mut common = vec![0_u16; (old_words.len() + 1) * columns];
    for i in (0..old_words.len()).rev() {
        for j in (0..new_words.len()).rev() {
            common[i * columns + j] = if old_words[i] == new_words[j] {
                common[(i + 1) * columns + j + 1] + 1
            } else {
                common[(i + 1) * columns + j].max(common[i * columns + j + 1])
            };
        }
    }
    let (mut old_marks, mut new_marks) = (Vec::new(), Vec::new());
    let mark = |marks: &mut Vec<bool>, word: &str, differs: bool| {
        marks.extend(word.chars().map(|_| differs));
    };
    let (mut i, mut j) = (0, 0);
    while i < old_words.len() || j < new_words.len() {
        if i < old_words.len() && j < new_words.len() && old_words[i] == new_words[j] {
            mark(&mut old_marks, old_words[i], false);
            mark(&mut new_marks, new_words[j], false);
            i += 1;
            j += 1;
        } else if j == new_words.len()
            || (i < old_words.len() && common[(i + 1) * columns + j] >= common[i * columns + j + 1])
        {
            mark(&mut old_marks, old_words[i], true);
            i += 1;
        } else {
            mark(&mut new_marks, new_words[j], true);
            j += 1;
        }
    }
    let differing = old_marks
        .iter()
        .chain(&new_marks)
        .filter(|mark| **mark)
        .count();
    // More than two fifths changed: it reads as another line.
    (differing * 5 <= (old_marks.len() + new_marks.len()) * 2).then_some((old_marks, new_marks))
}

/// `text` in words, runs of spaces and single other characters.
fn words(text: &str) -> Vec<&str> {
    let kind = |ch: char| match ch {
        ch if ch.is_alphanumeric() || ch == '_' => 0,
        ch if ch.is_whitespace() => 1,
        _ => 2,
    };
    let mut words = Vec::new();
    let mut start = 0;
    let mut last = None;
    for (at, ch) in text.char_indices() {
        let now = kind(ch);
        if last.is_some_and(|last| last != now || now == 2) {
            words.push(&text[start..at]);
            start = at;
        }
        last = Some(now);
    }
    if start < text.len() {
        words.push(&text[start..]);
    }
    words
}

/// Pads a row out to `width` (keeping its background) and resets.
fn finish_row(mut row: String, used: usize, width: usize) -> String {
    row.push_str(&" ".repeat(width.saturating_sub(used)));
    row.push_str(RESET);
    row
}

/// `text` (already styled) padded with spaces to `width` columns.
fn pad(text: &str, width: usize) -> String {
    let shown = visible_width(text);
    format!("{text}{}{RESET}", " ".repeat(width.saturating_sub(shown)))
}

/// Columns `text` takes on screen, escape sequences left out.
pub(crate) fn visible_width(text: &str) -> usize {
    let mut width = 0;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        width += ch.width().unwrap_or(0);
    }
    width
}

fn expand_tabs(text: &str) -> String {
    text.replace('\t', "    ")
}

/// Row colours for the current theme.
struct Colors {
    added_background: Option<&'static str>,
    removed_background: Option<&'static str>,
    /// Behind the words that changed.
    added_word: Option<&'static str>,
    removed_word: Option<&'static str>,
    added_marker: Option<&'static str>,
    removed_marker: Option<&'static str>,
    /// Foreground for text the highlighter leaves uncoloured.
    default_foreground: &'static str,
    /// Background of a line that was asked for.
    marked: &'static str,
    highlight: bool,
}

impl Colors {
    fn current() -> Self {
        match current_theme() {
            ThemeName::None => Self {
                added_background: None,
                removed_background: None,
                added_word: None,
                removed_word: None,
                added_marker: None,
                removed_marker: None,
                default_foreground: "",
                marked: "\x1b[7m",
                highlight: false,
            },
            ThemeName::Light | ThemeName::SolarizedLight => Self {
                added_background: Some("\x1b[48;2;214;245;214m"),
                removed_background: Some("\x1b[48;2;250;218;218m"),
                added_word: Some("\x1b[48;2;168;230;168m"),
                removed_word: Some("\x1b[48;2;245;176;176m"),
                added_marker: Some("\x1b[38;2;30;120;30m"),
                removed_marker: Some("\x1b[38;2;170;30;30m"),
                default_foreground: "\x1b[39m",
                marked: "\x1b[48;2;228;228;238m",
                highlight: true,
            },
            ThemeName::Dark | ThemeName::Solarized | ThemeName::TokyoNight => Self {
                added_background: Some("\x1b[48;2;2;40;0m"),
                removed_background: Some("\x1b[48;2;61;1;0m"),
                added_word: Some("\x1b[48;2;4;71;0m"),
                removed_word: Some("\x1b[48;2;92;2;0m"),
                added_marker: Some("\x1b[38;2;120;225;120m"),
                removed_marker: Some("\x1b[38;2;225;115;115m"),
                default_foreground: "\x1b[39m",
                marked: "\x1b[48;2;55;55;75m",
                highlight: true,
            },
        }
    }
}

fn syntax_set() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn theme_set() -> &'static ThemeSet {
    static SET: OnceLock<ThemeSet> = OnceLock::new();
    SET.get_or_init(ThemeSet::load_defaults)
}

/// Colours code line by line, keeping state across the lines of one file.
struct Highlighter {
    inner: Option<HighlightLines<'static>>,
}

impl Highlighter {
    fn for_path(path: &str) -> Self {
        if !Colors::current().highlight {
            return Self { inner: None };
        }
        let syntaxes = syntax_set();
        let extension = std::path::Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("");
        let file_name = std::path::Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let syntax = syntaxes
            .find_syntax_by_extension(extension)
            .or_else(|| syntaxes.find_syntax_by_extension(file_name));
        let theme = if current_theme() == ThemeName::Dark {
            Some(crate::syntax_themes::monokai())
        } else {
            theme_set()
                .themes
                .get(current_theme().syntax_theme_name())
                .or_else(|| theme_set().themes.get("base16-ocean.dark"))
        };
        let inner = syntax
            .zip(theme)
            .map(|(syntax, theme)| HighlightLines::new(syntax, theme));
        Self { inner }
    }

    /// The characters of `text` with their foreground colour (`None`: the
    /// terminal's).
    fn cells(&mut self, text: &str) -> Vec<(Option<[u8; 3]>, char)> {
        let Some(inner) = self.inner.as_mut() else {
            return text.chars().map(|ch| (None, ch)).collect();
        };
        let line = format!("{text}\n");
        match inner.highlight_line(&line, syntax_set()) {
            Ok(ranges) => ranges
                .into_iter()
                .flat_map(|(style, piece)| {
                    let color = [style.foreground.r, style.foreground.g, style.foreground.b];
                    piece
                        .chars()
                        .filter(|ch| *ch != '\n')
                        .map(move |ch| (Some(color), ch))
                })
                .collect(),
            Err(_) => text.chars().map(|ch| (None, ch)).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{change_summary, line_counts, render, visible_width, Hunk, Layout};

    fn hunk() -> Hunk {
        Hunk {
            old_start: 9,
            new_start: 9,
            lines: vec![
                " keep".to_string(),
                "-old line".to_string(),
                "+new line".to_string(),
                "+another".to_string(),
                " tail".to_string(),
            ],
        }
    }

    fn plain(row: &str) -> String {
        let mut out = String::new();
        let mut chars = row.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
                continue;
            }
            out.push(ch);
        }
        out
    }

    #[test]
    fn summary_is_worded_like_claude_code() {
        assert_eq!(change_summary(27, 0), "Added 27 lines");
        assert_eq!(change_summary(10, 7), "Added 10 lines, removed 7 lines");
        assert_eq!(change_summary(0, 1), "Removed 1 line");
        assert_eq!(line_counts(&[hunk()]), (2, 1));
    }

    #[test]
    fn rows_are_numbered_marked_and_full_width() {
        let rows = render(
            &[hunk()],
            Layout {
                width: 30,
                indent: 2,
                path: "a.txt",
                max_rows: None,
            },
        );
        let text: Vec<String> = rows.iter().map(|row| plain(row)).collect();
        assert_eq!(text[0].trim_end(), "   9  keep");
        assert_eq!(text[1].trim_end(), "  10 -old line");
        assert_eq!(text[2].trim_end(), "  10 +new line");
        assert_eq!(text[3].trim_end(), "  11 +another");
        assert_eq!(text[4].trim_end(), "  12  tail");
        assert!(rows.iter().all(|row| visible_width(row) == 30));
    }

    #[test]
    fn long_lines_wrap_with_their_marker() {
        let long = Hunk {
            old_start: 1,
            new_start: 1,
            lines: vec![format!("+{}", "x".repeat(30))],
        };
        let rows = render(
            &[long],
            Layout {
                width: 20,
                indent: 0,
                path: "a.txt",
                max_rows: None,
            },
        );
        let text: Vec<String> = rows.iter().map(|row| plain(row)).collect();
        // 17 characters after "1 +", the other 13 after the "+" that
        // starts the continuation row.
        assert_eq!(text.len(), 2);
        assert_eq!(text[0], format!("1 +{}", "x".repeat(17)));
        assert_eq!(text[1].trim_end(), format!("+{}", "x".repeat(13)));
        assert!(rows.iter().all(|row| visible_width(row) == 20));
    }

    #[test]
    fn max_rows_counts_what_is_left_out() {
        let rows = render(
            &[hunk()],
            Layout {
                width: 30,
                indent: 0,
                path: "a.txt",
                max_rows: Some(3),
            },
        );
        assert_eq!(rows.len(), 3);
        assert!(plain(&rows[2]).contains("+3 more lines"));
    }

    #[test]
    fn only_the_words_that_changed_are_marked() {
        let marked = |line: &str, marks: &[bool]| -> String {
            line.chars()
                .zip(marks)
                .filter_map(|(ch, mark)| mark.then_some(ch))
                .collect()
        };
        let (old, new) = ("let total = count(a, b);", "let total = sum(a, b);");
        let (old_marks, new_marks) = super::word_changes(old, new).expect("alike");
        assert_eq!(marked(old, &old_marks), "count");
        assert_eq!(marked(new, &new_marks), "sum");
        assert_eq!(super::word_changes("one thing", "другое совсем"), None);

        let lines = ["-x = 1", "+x = 2", "+y = 3", " z"].map(str::to_string);
        let changed = super::changed_words(&lines);
        assert_eq!(changed[0], [false, false, false, false, true]);
        assert_eq!(changed[1], changed[0]);
        assert!(changed[2].is_empty() && changed[3].is_empty());
    }
}
