//! Registry for long-running shell commands started with
//! `bash(run_in_background=true)`: dev servers, watchers, long builds.
//!
//! Output from stdout and stderr is captured into a bounded buffer so the
//! model can read it incrementally (`BashOutput`) and stop the job
//! (`KillShell`). When a job exits on its own, a notice is queued so the next
//! turn can tell the model about it.
//!
//! Ported from `BackgroundJobs` in `AzureAiHarness`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const MAX_BUFFER_BYTES: usize = 1_000_000;
/// How long a job must print nothing before waiting for its output ends.
const OUTPUT_SETTLED: Duration = Duration::from_secs(3);
/// How often a monitor's new output is turned into a notice.
const MONITOR_POLL: Duration = Duration::from_millis(250);
/// Lines of one batch shown in its notice (the latest ones).
const MONITOR_MAX_LINES_PER_NOTICE: usize = 40;
/// A monitor printing more than this is stopped: it would flood the agent.
pub const MONITOR_MAX_LINES_PER_MINUTE: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Running,
    Exited(Option<i32>),
    Killed,
}

impl std::fmt::Display for JobState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running => f.write_str("running"),
            Self::Exited(Some(code)) => write!(f, "exited with code {code}"),
            Self::Exited(None) => f.write_str("exited (killed by signal)"),
            Self::Killed => f.write_str("killed"),
        }
    }
}

#[derive(Debug, Default)]
struct OutputBuffer {
    text: String,
    read_offset: usize,
    dropped: usize,
}

impl OutputBuffer {
    fn append(&mut self, line: &str) {
        self.text.push_str(line);
        self.text.push('\n');
        if self.text.len() > MAX_BUFFER_BYTES {
            let mut cut = self.text.len() - MAX_BUFFER_BYTES / 2;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
            self.dropped += cut;
            self.read_offset = self.read_offset.saturating_sub(cut);
        }
    }
}

/// The program behind a job.
#[derive(Debug)]
enum Process {
    /// Started and waited for here.
    Child(Child),
    /// A foreground command moved here while it ran; whoever moved it waits
    /// for it and reports through [`AdoptedJob`].
    Adopted { pid: u32, ended: bool },
}

impl Process {
    fn id(&self) -> u32 {
        match self {
            Self::Child(child) => child.id(),
            Self::Adopted { pid, .. } => *pid,
        }
    }

    fn has_ended(&mut self) -> bool {
        match self {
            Self::Child(child) => child.try_wait().ok().flatten().is_some(),
            Self::Adopted { ended, .. } => *ended,
        }
    }

    fn kill(&mut self) {
        match self {
            Self::Child(child) => kill_tree(child),
            Self::Adopted { ended: true, .. } => {}
            Self::Adopted { pid, .. } => {
                crate::bash::signal_group(Some(*pid), false);
                thread::sleep(Duration::from_millis(200));
                crate::bash::signal_group(Some(*pid), true);
            }
        }
    }
}

/// The reporting end of a job made with [`BackgroundJobs::adopt`].
#[derive(Debug)]
pub(crate) struct AdoptedJob {
    job: Arc<Job>,
    notices: Arc<Mutex<Vec<String>>>,
    /// The unfinished last line of stdout and of stderr.
    partial: [Vec<u8>; 2],
}

impl AdoptedJob {
    pub(crate) fn id(&self) -> &str {
        &self.job.id
    }

    /// New output of `stream` (0: stdout, 1: stderr); kept back until its
    /// line is complete.
    pub(crate) fn append(&mut self, stream: usize, bytes: &[u8]) {
        let partial = &mut self.partial[stream];
        partial.extend_from_slice(bytes);
        let Some(end) = partial.iter().rposition(|byte| *byte == b'\n') else {
            return;
        };
        let lines: Vec<u8> = partial.drain(..=end).collect();
        append_text(&self.job, &lines);
    }

    /// The command exited with `code` (`None`: by a signal).
    pub(crate) fn finish(self, code: Option<i32>) {
        for rest in self.partial.iter().filter(|rest| !rest.is_empty()) {
            append_text(&self.job, rest);
        }
        if let Process::Adopted { ended, .. } =
            &mut *self.job.process.lock().unwrap_or_else(|e| e.into_inner())
        {
            *ended = true;
        }
        report_exit(&self.job, code, &self.notices);
    }
}

fn append_text(job: &Job, bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    job.output
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .append(text.trim_end_matches(['\n', '\r']));
}

#[derive(Debug)]
struct Job {
    id: String,
    command: String,
    started: Instant,
    process: Mutex<Process>,
    output: Mutex<OutputBuffer>,
    state: Mutex<JobState>,
    /// Queue the usual "job exited" notice (monitors send their own).
    announce_exit: bool,
}

/// Snapshot of a job for listings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSummary {
    pub id: String,
    pub command: String,
    pub state: JobState,
    pub pid: u32,
    pub elapsed_secs: u64,
}

/// Result of reading a job's new output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRead {
    pub id: String,
    pub state: JobState,
    pub output: String,
    /// Bytes discarded from the buffer because the job produced too much output.
    pub dropped_bytes: usize,
}

#[derive(Debug, Default)]
pub struct BackgroundJobs {
    jobs: Mutex<BTreeMap<String, Arc<Job>>>,
    notices: Arc<Mutex<Vec<String>>>,
    next: Mutex<u64>,
}

/// Process-wide job registry shared by the bash tool, `BashOutput`,
/// `KillShell`, and the `/tasks` command.
pub fn global_background_jobs() -> &'static BackgroundJobs {
    static JOBS: OnceLock<BackgroundJobs> = OnceLock::new();
    JOBS.get_or_init(BackgroundJobs::default)
}

impl BackgroundJobs {
    /// Spawns `command` with piped output and registers it. Returns the job id.
    pub fn start(&self, command: Command, display: &str) -> std::io::Result<String> {
        self.start_job(command, display, true, false)
            .map(|(id, _)| id)
    }

    /// Like [`Self::start`], for the `Monitor` tool: each batch of new output
    /// lines is queued as a notice (so the agent can react to it, even while
    /// the prompt is idle), as is the exit. It is stopped after `timeout`, or
    /// when it prints more than [`MONITOR_MAX_LINES_PER_MINUTE`] lines a
    /// minute.
    pub fn start_monitor(
        &'static self,
        command: Command,
        display: &str,
        description: &str,
        timeout: Duration,
    ) -> std::io::Result<String> {
        let (id, _) = self.start_job(command, display, false, false)?;
        let poll_id = id.clone();
        let description = description.to_string();
        thread::spawn(move || self.watch_monitor(&poll_id, &description, timeout, true));
        Ok(id)
    }

    /// A monitor fed by the caller instead of a command: each line written
    /// to the returned stdin is an event (a `cat` job relays them, so
    /// TaskStop, the timeout, the flood limit and `/tasks` work as for any
    /// monitor). Used for `Monitor`'s WebSocket source. When the job is
    /// stopped, writes to the stdin fail; the feeder should then stop.
    pub fn start_monitor_feed(
        &'static self,
        display: &str,
        description: &str,
        timeout: Duration,
    ) -> std::io::Result<(String, ChildStdin)> {
        let (id, stdin) = self.start_job(Command::new("cat"), display, false, true)?;
        let stdin = stdin.ok_or_else(|| std::io::Error::other("no stdin for the monitor feed"))?;
        let poll_id = id.clone();
        let description = description.to_string();
        thread::spawn(move || self.watch_monitor(&poll_id, &description, timeout, true));
        Ok((id, stdin))
    }

    /// Watches the new output of an already running job (a
    /// `bash(run_in_background)` shell) as monitor notices. The job is not
    /// owned: at the timeout or the flood limit only the watching stops, and
    /// its exit is announced by the job itself. Shares the read position
    /// with `BashOutput`.
    pub fn attach_monitor(
        &'static self,
        id: &str,
        description: &str,
        timeout: Duration,
    ) -> Result<(), String> {
        let job = self
            .get(id)
            .ok_or_else(|| format!("no background shell with id {id}"))?;
        let state = *job.state.lock().unwrap_or_else(|e| e.into_inner());
        if state != JobState::Running {
            return Err(format!("background shell {id} is not running ({state})"));
        }
        let poll_id = id.to_string();
        let description = description.to_string();
        thread::spawn(move || self.watch_monitor(&poll_id, &description, timeout, false));
        Ok(())
    }

    /// `owned`: the monitor started the job, so it is killed at the timeout
    /// or flood limit and its exit is announced here.
    fn watch_monitor(&self, id: &str, description: &str, timeout: Duration, owned: bool) {
        let started = Instant::now();
        let mut window = (Instant::now(), 0_usize);
        loop {
            thread::sleep(MONITOR_POLL);
            let Ok(read) = self.read_new(id, Duration::ZERO) else {
                return;
            };
            let lines: Vec<&str> = read
                .output
                .lines()
                .filter(|l| !l.trim().is_empty())
                .collect();
            if !lines.is_empty() {
                if window.0.elapsed() > Duration::from_secs(60) {
                    window = (Instant::now(), 0);
                }
                window.1 += lines.len();
                let shown = lines.len().min(MONITOR_MAX_LINES_PER_NOTICE);
                let mut notice = format!(
                    "Monitor {id} ({description}):\n{}",
                    lines[lines.len() - shown..].join("\n")
                );
                if shown < lines.len() {
                    notice.push_str(&format!(
                        "\n[{} earlier lines left out]",
                        lines.len() - shown
                    ));
                }
                self.push_notice(notice);
                if window.1 > MONITOR_MAX_LINES_PER_MINUTE && !owned {
                    self.push_notice(format!(
                        "Stopped watching {id} ({description}): more than {MONITOR_MAX_LINES_PER_MINUTE} lines a minute. The shell keeps running; read it with BashOutput."
                    ));
                    return;
                }
                if window.1 > MONITOR_MAX_LINES_PER_MINUTE {
                    let _ = self.kill(id);
                    self.push_notice(format!(
                        "Monitor {id} ({description}) was stopped: more than {MONITOR_MAX_LINES_PER_MINUTE} lines a minute. Start it again with a tighter filter (grep --line-buffered …)."
                    ));
                    return;
                }
            }
            match read.state {
                JobState::Running if started.elapsed() >= timeout && !owned => {
                    self.push_notice(format!(
                        "Stopped watching {id} ({description}) after {}s; the shell keeps running.",
                        timeout.as_secs()
                    ));
                    return;
                }
                JobState::Running if started.elapsed() >= timeout => {
                    let _ = self.kill(id);
                    self.push_notice(format!(
                        "Monitor {id} ({description}) timed out after {}s and was stopped; start it again to keep watching.",
                        timeout.as_secs()
                    ));
                    return;
                }
                JobState::Running => {}
                JobState::Killed => return,
                // The shell announces its own exit.
                JobState::Exited(_) if !owned => return,
                JobState::Exited(_) => {
                    self.push_notice(format!(
                        "Monitor {id} ({description}) ended: {}.",
                        read.state
                    ));
                    return;
                }
            }
        }
    }

    fn start_job(
        &self,
        mut command: Command,
        display: &str,
        announce_exit: bool,
        piped_stdin: bool,
    ) -> std::io::Result<(String, Option<ChildStdin>)> {
        command
            .stdin(if piped_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // New process group so KillShell can stop the whole tree.
            command.process_group(0);
        }
        let mut child = crate::spawner::spawn_lasting(move || command.spawn())?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let id = self.next_id();
        let job = Arc::new(Job {
            id: id.clone(),
            command: display.to_string(),
            started: Instant::now(),
            process: Mutex::new(Process::Child(child)),
            output: Mutex::new(OutputBuffer::default()),
            state: Mutex::new(JobState::Running),
            announce_exit,
        });
        let mut readers = Vec::new();
        if let Some(stdout) = stdout {
            readers.push(spawn_reader(Arc::clone(&job), stdout));
        }
        if let Some(stderr) = stderr {
            readers.push(spawn_reader(Arc::clone(&job), stderr));
        }
        spawn_waiter(Arc::clone(&job), readers, Arc::clone(&self.notices));
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), job);
        Ok((id, stdin))
    }

    fn next_id(&self) -> String {
        let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
        *next += 1;
        format!("bg{next}")
    }

    /// Takes over a foreground command that is already running as the leader
    /// of process group `pid`. The caller keeps reading and waiting for it.
    pub(crate) fn adopt(&self, pid: u32, display: &str, started: Instant) -> AdoptedJob {
        let id = self.next_id();
        let job = Arc::new(Job {
            id: id.clone(),
            command: display.to_string(),
            started,
            process: Mutex::new(Process::Adopted { pid, ended: false }),
            output: Mutex::new(OutputBuffer::default()),
            state: Mutex::new(JobState::Running),
            announce_exit: true,
        });
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::clone(&job));
        AdoptedJob {
            job,
            notices: Arc::clone(&self.notices),
            partial: [Vec::new(), Vec::new()],
        }
    }

    fn get(&self, id: &str) -> Option<Arc<Job>> {
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    #[must_use]
    pub fn list(&self) -> Vec<JobSummary> {
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|job| summarize(job))
            .collect()
    }

    /// Ids of all jobs that are still running.
    #[must_use]
    pub fn running_ids(&self) -> Vec<String> {
        self.list()
            .into_iter()
            .filter(|job| job.state == JobState::Running)
            .map(|job| job.id)
            .collect()
    }

    /// Returns output produced since the last read, waiting up to `wait` for
    /// the job to exit or, once it has printed something new, to go quiet for
    /// [`OUTPUT_SETTLED`]: a job that prints a line a second is read once, not
    /// line by line, and a server's "listening" line still comes soon.
    pub fn read_new(&self, id: &str, wait: Duration) -> Result<JobRead, String> {
        let job = self.get(id).ok_or_else(|| self.unknown_job(id))?;
        let deadline = Instant::now() + wait;
        let mut seen = (0, Instant::now());
        while Instant::now() < deadline
            && current_state(&job) == JobState::Running
            && !crate::bash::turn_aborted()
        {
            let (size, has_new) = {
                let buffer = job.output.lock().unwrap_or_else(|e| e.into_inner());
                (
                    buffer.dropped + buffer.text.len(),
                    buffer.text.len() > buffer.read_offset,
                )
            };
            if size != seen.0 {
                seen = (size, Instant::now());
            }
            if has_new && seen.1.elapsed() >= OUTPUT_SETTLED {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(take_new(&job))
    }

    /// The job and up to the last `max_bytes` of its output, without
    /// marking anything read (the model's `BashOutput` reads are separate).
    #[must_use]
    pub fn peek(&self, id: &str, max_bytes: usize) -> Option<(JobSummary, String)> {
        let job = self.get(id)?;
        let buffer = job.output.lock().unwrap_or_else(|e| e.into_inner());
        let mut start = buffer.text.len().saturating_sub(max_bytes);
        while !buffer.text.is_char_boundary(start) {
            start += 1;
        }
        let output = buffer.text[start..].to_string();
        drop(buffer);
        Some((summarize(&job), output))
    }

    /// Kills a job (and its process group) and returns its final output.
    pub fn kill(&self, id: &str) -> Result<JobRead, String> {
        let job = self.get(id).ok_or_else(|| self.unknown_job(id))?;
        if current_state(&job) == JobState::Running {
            *job.state.lock().unwrap_or_else(|e| e.into_inner()) = JobState::Killed;
            job.process.lock().unwrap_or_else(|e| e.into_inner()).kill();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline
            && !job
                .process
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .has_ended()
        {
            thread::sleep(Duration::from_millis(50));
        }
        Ok(take_new(&job))
    }

    /// Kills every running job (used on exit).
    pub fn kill_all(&self) {
        for id in self.running_ids() {
            let _ = self.kill(&id);
        }
    }

    /// Queues a notice for the agent, e.g. when a background sub-agent finishes.
    pub fn push_notice(&self, notice: String) {
        self.notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(notice);
    }

    /// Whether notices are waiting to be delivered to the agent.
    #[must_use]
    pub fn has_notices(&self) -> bool {
        !self
            .notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Returns and clears notices about jobs that exited since the last call.
    pub fn drain_notices(&self) -> Vec<String> {
        std::mem::take(&mut *self.notices.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn unknown_job(&self, id: &str) -> String {
        let ids: Vec<String> = self.list().into_iter().map(|job| job.id).collect();
        if ids.is_empty() {
            format!(
                "no background job `{id}`: no background jobs are running in this ene process. \
                 Jobs end when ene exits, so a job started in an earlier run or before the \
                 session was resumed is gone, and so is its result: it did not fail, it was cut \
                 off. Do not poll it again. If what the user asked for now needs its result, \
                 start the command again (run_in_background), wait for it, and finish the \
                 request; do not stop to ask first, unless running it twice could do harm."
            )
        } else {
            format!(
                "no background job `{id}`; running jobs: {}. A job from an earlier run of ene \
                 is gone with its result; if the user's request needs that, start the command \
                 again without asking first, unless running it twice could do harm.",
                ids.join(", ")
            )
        }
    }
}

fn current_state(job: &Job) -> JobState {
    *job.state.lock().unwrap_or_else(|e| e.into_inner())
}

fn summarize(job: &Job) -> JobSummary {
    JobSummary {
        id: job.id.clone(),
        command: job.command.clone(),
        state: current_state(job),
        pid: job.process.lock().unwrap_or_else(|e| e.into_inner()).id(),
        elapsed_secs: job.started.elapsed().as_secs(),
    }
}

fn take_new(job: &Job) -> JobRead {
    let mut buffer = job.output.lock().unwrap_or_else(|e| e.into_inner());
    let output = strip_ansi(&buffer.text[buffer.read_offset..]);
    buffer.read_offset = buffer.text.len();
    JobRead {
        id: job.id.clone(),
        state: current_state(job),
        output,
        dropped_bytes: buffer.dropped,
    }
}

fn spawn_reader<R: Read + Send + 'static>(job: Arc<Job>, stream: R) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&line);
                    job.output
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .append(text.trim_end_matches(['\n', '\r']));
                }
            }
        }
    })
}

fn spawn_waiter(
    job: Arc<Job>,
    readers: Vec<thread::JoinHandle<()>>,
    notices: Arc<Mutex<Vec<String>>>,
) {
    thread::spawn(move || {
        let status = loop {
            let polled = match &mut *job.process.lock().unwrap_or_else(|e| e.into_inner()) {
                Process::Child(child) => child.try_wait(),
                Process::Adopted { .. } => return,
            };
            match polled {
                Ok(Some(status)) => break Some(status),
                Ok(None) => thread::sleep(Duration::from_millis(200)),
                Err(_) => break None,
            }
        };
        for reader in readers {
            let _ = reader.join();
        }
        report_exit(&job, status.and_then(|s| s.code()), &notices);
    });
}

fn report_exit(job: &Job, code: Option<i32>, notices: &Mutex<Vec<String>>) {
    let mut state = job.state.lock().unwrap_or_else(|e| e.into_inner());
    if *state == JobState::Killed {
        return; // stopped on purpose; nothing to report
    }
    *state = JobState::Exited(code);
    if !job.announce_exit {
        return;
    }
    let shown: String = job.command.chars().take(80).collect();
    notices
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(format!(
            "Background job {} (`{shown}`) {}. Use BashOutput(bash_id=\"{}\") to read its remaining output.",
            job.id, *state, job.id
        ));
}

fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        if let Ok(pid) = i32::try_from(child.id()) {
            // Negative pid signals the whole process group created in `start`.
            let _ = Command::new("kill")
                .args(["-TERM", &format!("-{pid}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            thread::sleep(Duration::from_millis(200));
            if child.try_wait().ok().flatten().is_none() {
                let _ = Command::new("kill")
                    .args(["-KILL", &format!("-{pid}")])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
    let _ = child.kill();
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.arg("-c").arg(script);
        command
    }

    #[test]
    fn captures_output_incrementally_and_reports_exit() {
        let jobs = BackgroundJobs::default();
        let id = jobs
            .start(
                sh("echo first; echo err >&2; sleep 0.3; echo second"),
                "demo",
            )
            .expect("start");
        let first = jobs.read_new(&id, Duration::from_secs(5)).expect("read");
        assert!(first.output.contains("first"), "{first:?}");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut all = first.output;
        let mut state = first.state;
        while state == JobState::Running && Instant::now() < deadline {
            let read = jobs.read_new(&id, Duration::from_millis(500)).unwrap();
            all.push_str(&read.output);
            state = read.state;
        }
        all.push_str(&jobs.read_new(&id, Duration::ZERO).unwrap().output);
        assert!(all.contains("second") && all.contains("err"), "{all}");
        assert_eq!(state, JobState::Exited(Some(0)));
        let notices = jobs.drain_notices();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains(&id));
        assert!(jobs.drain_notices().is_empty());
    }

    #[test]
    fn a_job_that_keeps_printing_is_read_once() {
        let jobs = BackgroundJobs::default();
        let id = jobs
            .start(sh("for i in 1 2 3 4; do echo $i; sleep 0.4; done"), "ticks")
            .expect("start");
        let read = jobs.read_new(&id, Duration::from_secs(20)).expect("read");
        assert_eq!(read.output.trim(), "1\n2\n3\n4");
        assert_eq!(read.state, JobState::Exited(Some(0)));
        // A server says it is up and goes on running.
        let id = jobs
            .start(sh("echo listening; exec sleep 30"), "server")
            .expect("start");
        let started = Instant::now();
        let read = jobs.read_new(&id, Duration::from_secs(20)).expect("read");
        let _ = jobs.kill(&id);
        assert_eq!(read.output.trim(), "listening");
        assert_eq!(read.state, JobState::Running);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn kill_stops_job_without_notice() {
        let jobs = BackgroundJobs::default();
        let id = jobs.start(sh("sleep 30"), "sleeper").expect("start");
        assert_eq!(jobs.running_ids(), vec![id.clone()]);
        let read = jobs.kill(&id).expect("kill");
        assert_eq!(read.state, JobState::Killed);
        thread::sleep(Duration::from_millis(400));
        assert!(jobs.running_ids().is_empty());
        assert!(jobs.drain_notices().is_empty());
    }

    #[test]
    fn unknown_job_lists_known_ids() {
        let jobs = BackgroundJobs::default();
        let err = jobs.read_new("bg9", Duration::ZERO).unwrap_err();
        assert!(err.contains("no background jobs are running in this ene process"));
    }

    #[test]
    fn buffer_is_bounded() {
        let mut buffer = OutputBuffer::default();
        let line = "x".repeat(1000);
        for _ in 0..2000 {
            buffer.append(&line);
        }
        assert!(buffer.text.len() <= MAX_BUFFER_BYTES);
        assert!(buffer.dropped > 0);
    }

    /// Notices of `jobs` until one contains `needle` (or 5 seconds pass).
    fn wait_notice(jobs: &BackgroundJobs, needle: &str, seen: &mut Vec<String>) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            seen.extend(jobs.drain_notices());
            if seen.iter().any(|notice| notice.contains(needle)) {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn a_fed_monitor_turns_written_lines_into_notices_and_stops_cleanly() {
        use std::io::Write as _;
        let jobs: &'static BackgroundJobs = Box::leak(Box::default());
        let (id, mut feed) = jobs
            .start_monitor_feed("ws://demo", "demo socket", Duration::from_secs(30))
            .expect("start feed");
        writeln!(feed, "event one").expect("write");
        writeln!(feed, "event two").expect("write");
        let mut seen = Vec::new();
        assert!(wait_notice(jobs, "event two", &mut seen), "{seen:?}");
        assert!(seen
            .iter()
            .any(|n| n.contains(&format!("Monitor {id} (demo socket)"))));

        jobs.kill(&id).expect("stop");
        // The feeder learns the monitor is gone from a failed write.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut failed = false;
        while Instant::now() < deadline && !failed {
            failed = writeln!(feed, "late").and_then(|()| feed.flush()).is_err();
            thread::sleep(Duration::from_millis(50));
        }
        assert!(failed, "writes should fail once the monitor is stopped");
    }

    #[test]
    fn an_attached_monitor_stops_watching_at_timeout_but_leaves_the_shell_running() {
        let jobs: &'static BackgroundJobs = Box::leak(Box::default());
        let id = jobs
            .start(sh("echo tick1; sleep 0.3; echo tick2; sleep 30"), "ticker")
            .expect("start");
        jobs.attach_monitor(&id, "ticker", Duration::from_secs(1))
            .expect("attach");
        let mut seen = Vec::new();
        assert!(wait_notice(jobs, "tick2", &mut seen), "{seen:?}");
        assert!(wait_notice(jobs, "Stopped watching", &mut seen), "{seen:?}");
        assert!(
            jobs.running_ids().contains(&id),
            "the shell must keep running"
        );
        assert!(jobs
            .attach_monitor("bg-nope", "x", Duration::from_secs(1))
            .is_err());
        jobs.kill(&id).expect("kill");
        assert!(jobs
            .attach_monitor(&id, "again", Duration::from_secs(1))
            .is_err_and(|error| error.contains("not running")));
    }

    #[test]
    fn strips_ansi_sequences() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m plain"), "red plain");
    }
}
