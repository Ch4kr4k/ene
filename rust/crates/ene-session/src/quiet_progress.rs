//! What a turn nothing is drawn of (`-p`) is waiting for, said on stderr when
//! a step takes long: a run that hangs, or a model that thinks for minutes,
//! must not look the same as one that is dead.

use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ene_engine::{AgentEvent, EngineEvent, ToolActivity};

use crate::front;

/// How long one step may take before it is mentioned, and how often after.
const EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Starting,
    /// The model was asked and has sent nothing yet.
    Asked,
    /// It is thinking or writing; characters so far.
    Thinking(usize),
    Writing(usize),
    /// Tools at work, by name.
    Tools(Vec<String>),
}

#[derive(Debug)]
struct State {
    step: Step,
    since: Instant,
}

impl State {
    fn set(&mut self, step: Step) {
        self.step = step;
        self.since = Instant::now();
    }

    fn note(&mut self, event: &EngineEvent) {
        match event {
            EngineEvent::Agent {
                root: true, event, ..
            } => match event {
                AgentEvent::CompletionStarted => self.set(Step::Asked),
                AgentEvent::ThinkingChunk { text } => match &mut self.step {
                    Step::Thinking(sent) => *sent += text.chars().count(),
                    _ => self.set(Step::Thinking(text.chars().count())),
                },
                AgentEvent::TextChunk { text } => match &mut self.step {
                    Step::Writing(sent) => *sent += text.chars().count(),
                    _ => self.set(Step::Writing(text.chars().count())),
                },
                _ => {}
            },
            EngineEvent::Tool(ToolActivity::Started { name, .. }) => match &mut self.step {
                Step::Tools(names) if !names.is_empty() => names.push(name.clone()),
                _ => self.set(Step::Tools(vec![name.clone()])),
            },
            EngineEvent::Tool(ToolActivity::Finished { name, .. }) => {
                if let Step::Tools(names) = &mut self.step {
                    if let Some(at) = names.iter().position(|running| running == name) {
                        names.remove(at);
                    }
                }
            }
            _ => {}
        }
    }

    fn line(&self, now: Instant) -> String {
        let secs = now.duration_since(self.since).as_secs();
        let what = match &self.step {
            Step::Starting => "starting".to_string(),
            Step::Asked => "waiting for the model, which has sent nothing yet".to_string(),
            Step::Thinking(sent) => format!("the model is thinking ({sent} characters so far)"),
            Step::Writing(sent) => format!("the model is replying ({sent} characters so far)"),
            Step::Tools(names) if names.is_empty() => "between steps".to_string(),
            Step::Tools(names) => format!("running {}", names.join(", ")),
        };
        format!("ene: {secs}s: {what}")
    }
}

/// Watches one engine run until it is dropped.
pub(crate) struct QuietProgress {
    state: Arc<Mutex<State>>,
    /// Dropped with this: the thread ends.
    _running: mpsc::Sender<()>,
}

impl QuietProgress {
    pub(crate) fn start() -> Self {
        let state = Arc::new(Mutex::new(State {
            step: Step::Starting,
            since: Instant::now(),
        }));
        let (running, ended) = mpsc::channel::<()>();
        let watched = Arc::clone(&state);
        std::thread::spawn(move || {
            let mut said = Instant::now();
            while ended.recv_timeout(Duration::from_secs(1)) == Err(mpsc::RecvTimeoutError::Timeout)
            {
                let now = Instant::now();
                let line = {
                    let state = watched.lock().unwrap_or_else(PoisonError::into_inner);
                    (now.duration_since(state.since.max(said)) >= EVERY).then(|| state.line(now))
                };
                if let Some(line) = line {
                    said = now;
                    front().log(&line);
                }
            }
        });
        Self {
            state,
            _running: running,
        }
    }

    pub(crate) fn note(&self, event: &EngineEvent) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .note(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(event: AgentEvent) -> EngineEvent {
        EngineEvent::Agent {
            thread: "t".to_string(),
            root: true,
            event,
        }
    }

    #[test]
    fn the_line_says_what_the_step_is() {
        let mut state = State {
            step: Step::Starting,
            since: Instant::now(),
        };
        let line = |state: &State| state.line(state.since + Duration::from_secs(61));
        state.note(&agent(AgentEvent::CompletionStarted));
        assert_eq!(
            line(&state),
            "ene: 61s: waiting for the model, which has sent nothing yet"
        );
        for _ in 0..2 {
            state.note(&agent(AgentEvent::ThinkingChunk {
                text: "hmm".to_string(),
            }));
        }
        assert_eq!(
            line(&state),
            "ene: 61s: the model is thinking (6 characters so far)"
        );
        for name in ["bash", "read_file"] {
            state.note(&EngineEvent::Tool(ToolActivity::Started {
                thread: "t".to_string(),
                name: name.to_string(),
            }));
        }
        state.note(&EngineEvent::Tool(ToolActivity::Finished {
            thread: "t".to_string(),
            name: "read_file".to_string(),
            input: String::new(),
            output: String::new(),
            is_error: false,
        }));
        assert_eq!(line(&state), "ene: 61s: running bash");
    }
}
