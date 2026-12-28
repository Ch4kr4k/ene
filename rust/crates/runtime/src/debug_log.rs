//! An opt-in debug log for diagnosing hangs and other hard-to-reproduce
//! problems. It is off unless the `ENE_LOG` environment variable is set, so it
//! costs nothing and changes nothing in a normal run.
//!
//! - `ENE_LOG=/path/to/file` appends timestamped lines to that file (the usual
//!   choice: it does not disturb the TUI).
//! - `ENE_LOG=stderr` (or `ENE_LOG=2`) writes to stderr instead.
//!
//! Each line carries the seconds since the log opened and the current thread's
//! name, then an area tag and the message, e.g.
//! `[  12.345s   tokio-runtime] mcp: call tools/call -> server rea (id 7)`.
//!
//! Write entries with the [`debug_log!`](crate::debug_log) macro, which
//! formats its arguments only when the log is enabled:
//!
//! ```ignore
//! runtime::debug_log!("mcp", "call {method} -> {server}");
//! ```

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Where enabled log lines go. [`Sink::None`] means logging is off.
enum Sink {
    None,
    Stderr,
    File(Mutex<std::fs::File>),
}

static SINK: OnceLock<Sink> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();

fn sink() -> &'static Sink {
    SINK.get_or_init(|| {
        let _ = START.set(Instant::now());
        match std::env::var("ENE_LOG") {
            Ok(value) if value == "stderr" || value == "2" => Sink::Stderr,
            Ok(value) if !value.is_empty() => OpenOptions::new()
                .create(true)
                .append(true)
                .open(&value)
                .map_or(Sink::None, |file| Sink::File(Mutex::new(file))),
            _ => Sink::None,
        }
    })
}

/// Whether the debug log is on. The [`debug_log!`](crate::debug_log) macro
/// checks this before it formats anything, so a disabled log is free.
#[must_use]
pub fn enabled() -> bool {
    !matches!(sink(), Sink::None)
}

/// Writes one line to the debug log. Prefer the [`debug_log!`](crate::debug_log)
/// macro, which skips formatting when the log is off.
pub fn log(area: &str, args: std::fmt::Arguments) {
    let sink = sink();
    if matches!(sink, Sink::None) {
        return;
    }
    let elapsed = START
        .get()
        .map_or(0.0, |start| start.elapsed().as_secs_f64());
    let thread = std::thread::current().name().unwrap_or("?").to_string();
    let line = format!("[{elapsed:8.3}s {thread:>16}] {area}: {args}\n");
    match sink {
        Sink::Stderr => {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
        Sink::File(file) => {
            if let Ok(mut file) = file.lock() {
                let _ = file.write_all(line.as_bytes());
                let _ = file.flush();
            }
        }
        Sink::None => {}
    }
}

/// Writes one timestamped line to the opt-in debug log (see
/// [`crate::debug_log`]), formatting the arguments only when `ENE_LOG` is set.
/// The first argument is a short area tag; the rest is a `format!` string.
#[macro_export]
macro_rules! debug_log {
    ($area:expr, $($arg:tt)*) => {
        if $crate::debug_log::enabled() {
            $crate::debug_log::log($area, format_args!($($arg)*));
        }
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn disabled_without_env_and_formats_nothing() {
        // In the test process ENE_LOG is normally unset, so the log is off and
        // the macro never evaluates its arguments.
        if std::env::var_os("ENE_LOG").is_none() {
            assert!(!super::enabled());
            let mut touched = false;
            crate::debug_log!("test", "{}", {
                touched = true;
                "x"
            });
            assert!(
                !touched,
                "arguments must not be formatted when logging is off"
            );
        }
    }
}
