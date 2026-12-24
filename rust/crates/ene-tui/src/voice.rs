//! Voice dictation (`/voice`): speech into the input box. Space records
//! while it is held, or from one tap to the next, as in Claude Code.
//!
//! The recording is made by the sound system's own recorder in a private
//! temporary file, removed once it is transcribed. It is sent only to the
//! speech recognition the user set up (`tools::transcribe`).

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// A second Space within this long means the key is held: the longest usual
/// delay before a key repeats.
const REPEAT_DELAY: Duration = Duration::from_millis(700);
/// With no repeat for this long, a held key was let go.
const RELEASED: Duration = Duration::from_millis(300);
const LONGEST: Duration = Duration::from_secs(10 * 60);

/// Recorders and their arguments before the file's name.
const RECORDERS: &[(&str, &[&str])] = &[
    (
        "pw-record",
        &["--rate", "16000", "--channels", "1", "--format", "s16"],
    ),
    (
        "parecord",
        &[
            "--rate=16000",
            "--channels=1",
            "--format=s16le",
            "--file-format=wav",
        ],
    ),
    ("arecord", &["-q", "-f", "S16_LE", "-r", "16000", "-c", "1"]),
];

pub(crate) fn enabled() -> bool {
    runtime::read_user_setting("voice").as_deref() == Some("on")
}

fn recorder() -> Option<(&'static str, &'static [&'static str])> {
    let paths = std::env::var_os("PATH")?;
    RECORDERS.iter().copied().find(|(program, _)| {
        std::env::split_paths(&paths).any(|folder| folder.join(program).is_file())
    })
}

/// `/voice [on|off]`.
pub(crate) fn run_command(mode: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let on = match mode.map(str::trim) {
        None | Some("") => !enabled(),
        Some("on") => true,
        Some("off") => false,
        Some(_) => {
            println!("usage: /voice [on|off]");
            return Ok(());
        }
    };
    if on {
        if recorder().is_none() {
            println!("Voice needs a recorder: pw-record (PipeWire), parecord (PulseAudio) or arecord (ALSA).");
            return Ok(());
        }
        if let Err(missing) = tools::speech_backend() {
            println!("{missing}");
            return Ok(());
        }
    }
    runtime::save_user_setting("voice", on.then_some("on"))?;
    if on {
        println!(
            "Voice on (saved). Hold Space and speak, or tap it to start and again to finish. Transcribed by {}.",
            tools::speech_backend().unwrap_or_default()
        );
    } else {
        println!("Voice off (saved).");
    }
    Ok(())
}

/// A dictation under way.
#[derive(Debug)]
pub(crate) enum Dictation {
    Recording(Recording),
    Transcribing(Receiver<Result<String, String>>),
}

#[derive(Debug)]
pub(crate) struct Recording {
    child: Child,
    file: PathBuf,
    started: Instant,
    keys: Keys,
}

/// Tells a held Space from a tapped one by its repeats.
#[derive(Debug)]
struct Keys {
    pressed: Instant,
    last: Instant,
    held: bool,
}

impl Keys {
    fn new(now: Instant) -> Self {
        Self {
            pressed: now,
            last: now,
            held: false,
        }
    }

    /// Another Space arrived; true when it ends the recording.
    fn space(&mut self, now: Instant) -> bool {
        if !self.held && now - self.pressed > REPEAT_DELAY {
            return true;
        }
        self.held = true;
        self.last = now;
        false
    }

    fn let_go(&self, now: Instant) -> bool {
        self.held && now - self.last > RELEASED
    }
}

pub(crate) fn start() -> Result<Dictation, String> {
    let (program, args) = recorder().ok_or("no recorder found")?;
    let folder = runtime::default_config_home().join("voice");
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let file = folder.join(format!("{}.wav", std::process::id()));
    // Only the user may read it; the recorder writes into this file.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&file).map_err(|error| error.to_string())?;
    let child = Command::new(program)
        .args(args)
        .arg(&file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    let now = Instant::now();
    Ok(Dictation::Recording(Recording {
        child,
        file,
        started: now,
        keys: Keys::new(now),
    }))
}

impl Drop for Recording {
    /// The microphone never stays on, whatever ended the dictation.
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_file(&self.file);
    }
}

impl Recording {
    /// Ends the recorder the way Ctrl+C does, so that it completes the file.
    fn stop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = Command::new("kill")
            .args(["-INT", &self.child.id().to_string()])
            .stderr(Stdio::null())
            .status();
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_secs(1) {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What the input box does after a step of the dictation.
#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    Wait,
    Insert(String),
    Failed(String),
}

impl Dictation {
    /// A Space during the dictation.
    pub(crate) fn space(&mut self) {
        if let Self::Recording(recording) = self {
            if recording.keys.space(Instant::now()) {
                self.finish();
            }
        }
    }

    /// Stops recording and has the speech transcribed.
    pub(crate) fn finish(&mut self) {
        if !matches!(self, Self::Recording(_)) {
            return;
        }
        let (send, receive) = std::sync::mpsc::channel();
        let Self::Recording(mut recording) = std::mem::replace(self, Self::Transcribing(receive))
        else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("ene-voice".to_string())
            .spawn(move || {
                recording.stop();
                let _ = send.send(tools::transcribe(&recording.file));
            });
    }

    pub(crate) fn step(&mut self) -> Step {
        match self {
            Self::Recording(recording) => {
                if matches!(recording.child.try_wait(), Ok(Some(_))) {
                    return Step::Failed(
                        "the recorder stopped; is there a microphone?".to_string(),
                    );
                }
                let now = Instant::now();
                if recording.keys.let_go(now) || now - recording.started > LONGEST {
                    self.finish();
                }
                Step::Wait
            }
            Self::Transcribing(result) => match result.try_recv() {
                Ok(Ok(text)) => Step::Insert(text),
                Ok(Err(error)) => Step::Failed(error),
                Err(TryRecvError::Empty) => Step::Wait,
                Err(TryRecvError::Disconnected) => {
                    Step::Failed("the transcription ended early".to_string())
                }
            },
        }
    }

    /// The line under the input box.
    pub(crate) fn hint(&self) -> String {
        match self {
            Self::Recording(recording) => {
                let seconds = recording.started.elapsed().as_secs();
                let how = if recording.keys.held {
                    "let go of space to finish"
                } else {
                    "space to finish"
                };
                format!(
                    "● Listening {}:{:02} · {how} · esc to cancel",
                    seconds / 60,
                    seconds % 60
                )
            }
            Self::Transcribing(_) => "Transcribing… · esc to cancel".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_space_ends_when_let_go_and_a_tapped_one_at_the_next_tap() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut held = Keys::new(start);
        assert!(!held.space(at(400)));
        assert!(!held.space(at(440)));
        assert!(!held.space(at(1_500)), "still held after a long time");
        assert!(!held.let_go(at(1_600)));
        assert!(held.let_go(at(1_900)));

        let mut tapped = Keys::new(start);
        assert!(!tapped.let_go(at(5_000)));
        assert!(tapped.space(at(5_000)));
    }
}
