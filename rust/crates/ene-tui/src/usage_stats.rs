//! The Stats tab of the settings screen: every model call and session there
//! is a record of, as a calendar, a chart of tokens per day, and totals.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};

use chrono::{Datelike, Days, NaiveDate};
use runtime::TokenUsage;
use serde_json::Value;

use crate::settings_screen::{paint, ACCENT, BOLD, DIM, HEAT};
use crate::usage_graph::{calls_in, day_of, model_name, tokens};
use crate::usage_log::{self, Call};

/// Rows of the chart above its zero line.
const CHART_ROWS: usize = 8;
const CHART_COLS: usize = 60;
/// Models drawn in the chart; the list under it has all of them.
const CHARTED: usize = 3;
const SERIES: [&str; CHARTED] = [ACCENT, "\x1b[38;2;78;170;98m", "\x1b[38;2;229;170;20m"];
/// Tokens in The Hobbit, about.
const HOBBIT: u64 = 124_000;

/// The days the figures cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Range {
    All,
    Week,
    Month,
}

impl Range {
    const EVERY: [(Self, &'static str); 3] = [
        (Self::All, "All time"),
        (Self::Week, "Last 7 days"),
        (Self::Month, "Last 30 days"),
    ];

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::All => Self::Week,
            Self::Week => Self::Month,
            Self::Month => Self::All,
        }
    }

    fn first_day(self, today: NaiveDate) -> NaiveDate {
        let back = match self {
            Self::All => return NaiveDate::MIN,
            Self::Week => 6,
            Self::Month => 29,
        };
        today - Days::new(back)
    }

    fn line(self, color: bool) -> String {
        Self::EVERY
            .iter()
            .map(|(range, name)| match (*range == self, color) {
                (true, true) => paint(true, HEAT[3], &paint(true, BOLD, name)),
                (true, false) => format!("[{name}]"),
                (false, _) => (*name).to_string(),
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// Everything recorded: the usage log, and for the time before it began the
/// saved sessions.
#[derive(Debug, Default)]
pub(crate) struct History {
    pub(crate) calls: Vec<Call>,
    /// When each saved session began and was last saved (ms since 1970).
    sessions: Vec<(i64, i64)>,
}

impl History {
    /// Reads every saved session, so not for the thread that draws.
    pub(crate) fn load() -> Self {
        let mut calls = usage_log::read();
        let began = calls.first().map_or(i64::MAX, |call| call.at);
        let mut sessions = Vec::new();
        for (_, path) in tools::session_files(None) {
            let Ok(file) = std::fs::File::open(path) else {
                continue;
            };
            let records = BufReader::new(file)
                .lines()
                .map_while(Result::ok)
                .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
                .collect::<Vec<_>>();
            sessions.extend(session_span(&records));
            let saved = calls_in(records.into_iter());
            calls.extend(saved.into_iter().filter(|call| call.at < began));
        }
        calls.retain(|call| call.at > 0);
        calls.sort_by_key(|call| call.at);
        Self { calls, sessions }
    }
}

/// When a session began and was last saved; `None` when nothing was said.
fn session_span(records: &[Value]) -> Option<(i64, i64)> {
    if !records.iter().any(|record| record["type"] == "message") {
        return None;
    }
    let meta = records
        .iter()
        .rfind(|record| record["type"] == "session_meta")?;
    let from = meta["created_at_ms"].as_i64()?;
    Some((from, meta["updated_at_ms"].as_i64().unwrap_or(from)))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Sum {
    input: u64,
    output: u64,
    read: u64,
    write: u64,
}

impl Sum {
    fn add(&mut self, usage: TokenUsage) {
        self.input += u64::from(usage.input_tokens);
        self.output += u64::from(usage.output_tokens);
        self.read += u64::from(usage.cache_read_input_tokens);
        self.write += u64::from(usage.cache_creation_input_tokens);
    }

    const fn total(self) -> u64 {
        self.input + self.output + self.read + self.write
    }
}

/// The calls of `range`, with the day of each.
fn within(history: &History, range: Range, today: NaiveDate) -> Vec<(NaiveDate, &Call)> {
    let first = range.first_day(today);
    history
        .calls
        .iter()
        .filter_map(|call| Some((day_of(call.at)?, call)))
        .filter(|(day, _)| (first..=today).contains(day))
        .collect()
}

/// The models of `calls`, the most used first.
fn by_model(calls: &[(NaiveDate, &Call)]) -> Vec<(String, Sum)> {
    let mut models = BTreeMap::<String, Sum>::new();
    for (_, call) in calls {
        models
            .entry(model_name(&call.model))
            .or_default()
            .add(call.usage);
    }
    let mut models = models.into_iter().collect::<Vec<_>>();
    models.retain(|(_, used)| used.total() > 0);
    models.sort_by_key(|(_, used)| std::cmp::Reverse(used.total()));
    models
}

pub(crate) fn overview(
    history: &History,
    range: Range,
    today: NaiveDate,
    width: usize,
    color: bool,
) -> Vec<String> {
    let calls = within(history, range, today);
    let mut lines = calendar(history, today, width, color);
    lines.extend([String::new(), range.line(color), String::new()]);
    if calls.is_empty() {
        lines.push("No model calls recorded in this time.".to_string());
        return lines;
    }
    let mut total = Sum::default();
    let mut days = BTreeMap::<NaiveDate, u64>::new();
    for (day, call) in &calls {
        total.add(call.usage);
        let mut one = Sum::default();
        one.add(call.usage);
        *days.entry(*day).or_default() += one.total();
    }
    let first = range.first_day(today).max(calls[0].0);
    let span = match range {
        Range::All => (today - first).num_days() + 1,
        Range::Week => 7,
        Range::Month => 30,
    };
    let sessions = history
        .sessions
        .iter()
        .filter(|(_, to)| day_of(*to).is_some_and(|day| day >= range.first_day(today)))
        .collect::<Vec<_>>();
    let longest = sessions.iter().map(|(from, to)| to - from).max();
    let busiest = days.iter().max_by_key(|(_, used)| **used);
    let (streak, current) = streaks(&days.keys().copied().collect(), today);
    let value = |text: &str| paint(color, HEAT[3], text);
    let model = by_model(&calls)
        .first()
        .map_or_else(String::new, |(name, _)| name.clone());
    let day_count = |days: u64| {
        let unit = if days == 1 { "day" } else { "days" };
        format!("{} {unit}", value(&days.to_string()))
    };
    let pairs = [
        (
            format!("Favorite model: {}", value(&model)),
            format!("Total tokens: {}", value(&tokens(total.total()))),
        ),
        (String::new(), String::new()),
        (
            format!("Sessions: {}", value(&sessions.len().to_string())),
            format!(
                "Longest session: {}",
                value(&longest.map_or_else(|| "–".to_string(), duration))
            ),
        ),
        (
            format!("Active days: {}/{span}", value(&days.len().to_string())),
            format!("Longest streak: {}", day_count(streak)),
        ),
        (
            format!(
                "Most active day: {}",
                value(&busiest.map_or_else(String::new, |(day, _)| short_day(*day)))
            ),
            format!("Current streak: {}", day_count(current)),
        ),
    ];
    let column = pairs
        .iter()
        .map(|(left, _)| crate::settings_screen::shown_width(left))
        .max()
        .unwrap_or(0)
        .max(28)
        + 4;
    for (left, right) in pairs {
        if width >= column + 28 {
            let pad = column - crate::settings_screen::shown_width(&left);
            lines.push(format!("{left}{}{right}", " ".repeat(pad)));
        } else {
            lines.extend([left, right].into_iter().filter(|text| !text.is_empty()));
        }
    }
    lines.push(format!(
        "Input {} · Output {} · Cache read {} · Cache write {}",
        tokens(total.input),
        tokens(total.output),
        tokens(total.read),
        tokens(total.write)
    ));
    let books = (total.input + total.output) / HOBBIT;
    if books > 0 {
        lines.push(String::new());
        lines.push(paint(
            color,
            ACCENT,
            &format!("Your input and output are ~{books}x the tokens in The Hobbit"),
        ));
    }
    lines
}

/// A square per day of the last year, a column per week from Sunday down.
fn calendar(history: &History, today: NaiveDate, width: usize, color: bool) -> Vec<String> {
    let mut used = BTreeMap::<NaiveDate, u64>::new();
    for (day, call) in within(history, Range::All, today) {
        let mut one = Sum::default();
        one.add(call.usage);
        *used.entry(day).or_default() += one.total();
    }
    let weeks = width.saturating_sub(6).clamp(4, 52);
    let this_week = today - Days::new(u64::from(today.weekday().num_days_from_sunday()));
    let start = this_week - Days::new(7 * (weeks as u64 - 1));
    let mut amounts = used
        .range(start..)
        .map(|(_, used)| *used)
        .collect::<Vec<_>>();
    amounts.sort_unstable();
    // Quarters of the active days, so one huge day does not hide the rest.
    let level = |amount: u64| {
        let at_most = amounts.partition_point(|other| *other <= amount);
        (at_most * 4).div_ceil(amounts.len().max(1)).clamp(1, 4) - 1
    };
    let cell = |level: usize| {
        if color {
            paint(true, HEAT[level], "█")
        } else {
            ["░", "▒", "▓", "█"][level].to_string()
        }
    };
    let mut months = String::new();
    let mut month = None;
    for week in 0..weeks {
        // A month is named over the first week that starts in it.
        let day = start + Days::new(7 * week as u64);
        if month != Some(day.month()) && months.chars().count() <= week {
            if month.is_some() || day.day() <= 7 {
                months.push_str(&" ".repeat(week - months.chars().count()));
                months.push_str(&day.format("%b ").to_string());
            }
            month = Some(day.month());
        }
    }
    let mut lines = vec![format!("     {}", months.trim_end())];
    for weekday in 0..7_u64 {
        let name = match weekday {
            1 => "Mon",
            3 => "Wed",
            5 => "Fri",
            _ => "",
        };
        let mut line = format!("{name:<4} ");
        for week in 0..weeks {
            let day = start + Days::new(7 * week as u64 + weekday);
            if day > today {
                break;
            }
            match used.get(&day) {
                Some(amount) if *amount > 0 => line.push_str(&cell(level(*amount))),
                _ => line.push_str(&paint(color, DIM, "·")),
            }
        }
        lines.push(line);
    }
    lines.push(String::new());
    let scale = (0..4).map(cell).collect::<Vec<_>>().join(" ");
    lines.push(format!("     Less {scale} More"));
    lines
}

/// The longest run of days, and the one that still goes on (today may be yet
/// to come).
fn streaks(days: &BTreeSet<NaiveDate>, today: NaiveDate) -> (u64, u64) {
    let (mut longest, mut run, mut last) = (0, 0, None::<NaiveDate>);
    for day in days {
        run = if last.and_then(|last| last.succ_opt()) == Some(*day) {
            run + 1
        } else {
            1
        };
        longest = longest.max(run);
        last = Some(*day);
    }
    let goes_on = last.is_some_and(|last| (today - last).num_days() <= 1);
    (longest, if goes_on { run } else { 0 })
}

pub(crate) fn models(
    history: &History,
    range: Range,
    today: NaiveDate,
    width: usize,
    color: bool,
) -> Vec<String> {
    let calls = within(history, range, today);
    let models = by_model(&calls);
    let mut lines = Vec::new();
    if !models.is_empty() {
        lines = chart(&calls, &models, range, today, width, color);
        lines.push(String::new());
    }
    lines.extend([range.line(color), String::new()]);
    if models.is_empty() {
        lines.push("No model calls recorded in this time.".to_string());
        return lines;
    }
    let total = models.iter().map(|(_, used)| used.total()).sum::<u64>();
    let cards = models
        .iter()
        .enumerate()
        .map(|(index, (name, used))| {
            let share = used.total() * 1000 / total;
            let share = if share < 1 {
                "<0.1%".to_string()
            } else if share < 10 {
                format!("0.{share}%")
            } else {
                format!("{}%", share / 10)
            };
            let dot = paint(color, SERIES.get(index).copied().unwrap_or(DIM), "●");
            [
                format!("{dot} {} ({share})", paint(color, BOLD, name)),
                format!(
                    "  In: {} · Out: {}",
                    tokens(used.input),
                    tokens(used.output)
                ),
                format!(
                    "  Cache: {} read · {} write",
                    tokens(used.read),
                    tokens(used.write)
                ),
            ]
        })
        .collect::<Vec<_>>();
    let column = cards
        .iter()
        .flatten()
        .map(|line| crate::settings_screen::shown_width(line))
        .max()
        .unwrap_or(0)
        + 4;
    let across = if width >= 2 * column { 2 } else { 1 };
    for row in cards.chunks(across) {
        for line in 0..3 {
            let mut text = String::new();
            for (index, card) in row.iter().enumerate() {
                let taken = crate::settings_screen::shown_width(&text);
                text.push_str(&" ".repeat(index * column - taken.min(index * column)));
                text.push_str(&card[line]);
            }
            lines.push(text);
        }
    }
    lines
}

/// A line per model over the days of `range`.
fn chart(
    calls: &[(NaiveDate, &Call)],
    models: &[(String, Sum)],
    range: Range,
    today: NaiveDate,
    width: usize,
    color: bool,
) -> Vec<String> {
    let room = width.saturating_sub(10).clamp(10, CHART_COLS);
    let span = match range {
        Range::Week => 7,
        Range::Month => 30,
        Range::All => usize::try_from((today - calls[0].0).num_days() + 1).unwrap_or(room),
    }
    .clamp(7, room);
    let first = today - Days::new(span as u64 - 1);
    let stretch = (room / span).max(1);
    let charted = &models[..models.len().min(CHARTED)];
    let mut series = vec![vec![0_u64; span]; charted.len()];
    for (day, call) in calls {
        let name = model_name(&call.model);
        let which = charted.iter().position(|(model, _)| *model == name);
        let at = usize::try_from((*day - first).num_days());
        if let (Some(which), Ok(at)) = (which, at) {
            let mut one = Sum::default();
            one.add(call.usage);
            series[which][at] += one.total();
        }
    }
    let top = series.iter().flatten().copied().max().unwrap_or(0).max(1);
    let mut grid = vec![vec![None::<(char, usize)>; span * stretch]; CHART_ROWS + 1];
    // The most used model goes on top of the others.
    for (which, days) in series.iter().enumerate().rev() {
        let height = |day: usize| {
            let rows = CHART_ROWS as u64;
            usize::try_from((days[day] * rows + top / 2) / top).unwrap_or(CHART_ROWS)
        };
        let mut before = height(0);
        for col in 0..span * stretch {
            let now = height(col / stretch);
            if now == before {
                grid[now][col] = Some(('─', which));
            } else {
                let (low, high) = (now.min(before), now.max(before));
                for row in &mut grid[low + 1..high] {
                    row[col] = Some(('│', which));
                }
                let up = now > before;
                grid[now][col] = Some((if up { '╭' } else { '╰' }, which));
                grid[before][col] = Some((if up { '╯' } else { '╮' }, which));
            }
            before = now;
        }
    }
    let mut lines = vec![paint(color, BOLD, "Tokens per day")];
    for (row, cells) in grid.iter().enumerate().rev() {
        let label = tokens(top * row as u64 / CHART_ROWS as u64);
        let mut line = format!("{label:>7} ┤");
        for cell in cells {
            match cell {
                Some((glyph, which)) => {
                    line.push_str(&paint(color, SERIES[*which], &glyph.to_string()));
                }
                None => line.push(' '),
            }
        }
        lines.push(line.trim_end().to_string());
    }
    let mut dates = String::new();
    let step = 12_usize.div_ceil(stretch);
    for day in (0..span).step_by(step) {
        let label = short_day(first + Days::new(day as u64));
        if day * stretch + label.len() <= span * stretch {
            dates.push_str(&" ".repeat((day * stretch).saturating_sub(dates.len())));
            dates.push_str(&label);
        }
    }
    lines.push(format!("{:9}{dates}", ""));
    lines.push(
        charted
            .iter()
            .enumerate()
            .map(|(index, (name, _))| format!("{} {name}", paint(color, SERIES[index], "●")))
            .collect::<Vec<_>>()
            .join(" · "),
    );
    lines
}

fn short_day(day: NaiveDate) -> String {
    day.format("%b %-d").to_string()
}

/// `9h 16m 31s`, `2d 4h 0m`.
fn duration(ms: i64) -> String {
    let seconds = ms.max(0) / 1000;
    let (days, hours) = (seconds / 86_400, seconds / 3600 % 24);
    let (minutes, rest) = (seconds / 60 % 60, seconds % 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{rest}s"),
        (0, 0, _) => format!("{minutes}m {rest}s"),
        (0, _, _) => format!("{hours}h {minutes}m {rest}s"),
        _ => format!("{days}d {hours}h {minutes}m"),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Local, TimeZone};
    use serde_json::json;

    use super::*;

    fn date(month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, month, day).unwrap()
    }

    fn call(day: NaiveDate, model: &str, input_tokens: u32) -> Call {
        let noon = day.and_hms_opt(12, 0, 0).unwrap();
        Call {
            at: Local.from_local_datetime(&noon).unwrap().timestamp_millis(),
            model: model.to_string(),
            usage: TokenUsage {
                input_tokens,
                ..TokenUsage::default()
            },
        }
    }

    fn history() -> History {
        let noon = call(date(12, 24), "", 0).at;
        History {
            calls: vec![
                call(date(11, 2), "a/old", 100),
                call(date(12, 23), "a/one", 4000),
                call(date(12, 24), "a/one", 8000),
                call(date(12, 25), "b/two", 1000),
            ],
            sessions: vec![(noon, noon + 3_723_000)],
        }
    }

    #[test]
    fn overview_sums_the_range() {
        let text = |range| overview(&history(), range, date(12, 26), 100, false).join("\n");
        let all = text(Range::All);
        for part in [
            "[All time] · Last 7 days",
            "Favorite model: a/one",
            "Total tokens: 13.1k",
            "Sessions: 1",
            "Longest session: 1h 2m 3s",
            "Active days: 4/55",
            "Longest streak: 3 days",
            "Current streak: 3 days",
            "Most active day: Dec 24",
        ] {
            assert!(all.contains(part), "{part}\n{all}");
        }
        assert!(text(Range::Week).contains("Active days: 3/7"));
        let none = overview(&History::default(), Range::All, date(12, 26), 80, false);
        assert!(none.last().unwrap().starts_with("No model calls"));
    }

    #[test]
    fn calendar_ends_today_and_fits() {
        // 26 December 2026 is a Saturday: the last column is full.
        let lines = calendar(&history(), date(12, 26), 30, false);
        assert!(lines[0].contains("Dec"), "{lines:?}");
        assert!(lines[4].starts_with("Wed  "));
        assert!(lines[4].ends_with('▓'), "{lines:?}");
        assert!(lines[5].ends_with('█'));
        assert!(lines[7].ends_with('·'));
        assert!(lines.iter().all(|line| line.chars().count() <= 30));
        let sunday = calendar(&history(), date(12, 27), 30, false);
        assert_eq!(sunday[1].chars().count(), sunday[2].chars().count() + 1);
    }

    #[test]
    fn models_chart_and_list_every_model() {
        let lines = models(&history(), Range::Week, date(12, 26), 100, false);
        assert_eq!(lines[0], "Tokens per day");
        assert!(lines[1].trim_start().starts_with("8k ┤"), "{lines:?}");
        assert!(lines[1].contains('╭') && lines[1].contains('╮'));
        let text = lines.join("\n");
        assert!(text.contains("● a/one (92%)"), "{text}");
        assert!(text.contains("● b/two (7%)"), "{text}");
        assert!(!text.contains("a/old"));
        assert!(models(&history(), Range::All, date(12, 26), 60, false)
            .iter()
            .all(|line| line.chars().count() <= 60));
    }

    #[test]
    fn streaks_end_when_a_day_is_missed() {
        let days = BTreeSet::from([date(12, 1), date(12, 2), date(12, 20)]);
        assert_eq!(streaks(&days, date(12, 21)), (2, 1));
        assert_eq!(streaks(&days, date(12, 22)), (2, 0));
        assert_eq!(streaks(&BTreeSet::new(), date(12, 22)), (0, 0));
    }

    #[test]
    fn empty_sessions_do_not_count() {
        let meta = json!({"type": "session_meta", "created_at_ms": 5, "updated_at_ms": 9});
        assert_eq!(session_span(std::slice::from_ref(&meta)), None);
        assert_eq!(
            session_span(&[meta, json!({"type": "message"})]),
            Some((5, 9))
        );
    }
}
