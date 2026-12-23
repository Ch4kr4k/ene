//! Learning reviews that still have to be done, kept on disk.
//!
//! A review runs in the background after a turn, and used to be lost when
//! the model was down, answered with something unreadable, or ene was closed
//! while it ran. Those were often the long sessions with the most to learn.
//! So a review's conversation is written to `~/.ene/learning/queue/` when it
//! starts and removed when it is done; what is left there is tried again
//! after a later turn, in any project ([`take_next`]).
//!
//! Two files per review: `<id>.json` (where, why, how often tried) and
//! `<id>.jsonl` (the conversation, as a session file). While a review runs,
//! its `.json` is `<id>.<pid>.running`, so two ene processes never do the
//! same one, and one whose process is gone is free again.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::learning::TurnSignals;
use crate::session::{ConversationMessage, Session};

/// Reviews kept, at most; the oldest go first.
const MAX_QUEUED: usize = 8;
/// How often one review is tried.
const MAX_ATTEMPTS: u32 = 4;
/// Older ones are dropped: what they would teach has gone stale.
const MAX_AGE_SECS: u64 = 14 * 24 * 60 * 60;

/// What a queued review is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewJob {
    /// The project the conversation was in.
    pub cwd: PathBuf,
    pub signals: TurnSignals,
    /// Untrusted sources in the conversation (see `memory_provenance`).
    #[serde(default)]
    pub untrusted: Vec<String>,
    /// Times it was tried and failed.
    #[serde(default)]
    pub attempts: u32,
    /// When it was first queued (seconds since 1970).
    #[serde(default)]
    pub queued_at: u64,
}

/// A review this process is doing. Finish it with [`Claim::done`] or
/// [`Claim::failed`]; dropped without either (ene was closed), it is tried
/// again later.
#[derive(Debug)]
pub struct Claim {
    dir: PathBuf,
    id: String,
    pub job: ReviewJob,
}

impl Claim {
    fn running(&self) -> PathBuf {
        self.dir
            .join(format!("{}.{}.running", self.id, std::process::id()))
    }

    /// The review is over: nothing of it is kept.
    pub fn done(self) {
        let _ = fs::remove_file(self.running());
        let _ = fs::remove_file(self.dir.join(format!("{}.jsonl", self.id)));
    }

    /// The review failed: it goes back in the queue. False when it has been
    /// tried too often and was dropped.
    #[must_use]
    pub fn failed(mut self) -> bool {
        self.job.attempts += 1;
        if self.job.attempts >= MAX_ATTEMPTS {
            self.done();
            return false;
        }
        self.release()
    }

    /// Puts the review back without counting a try (it was cancelled).
    #[must_use]
    pub fn release(self) -> bool {
        let Ok(text) = serde_json::to_string(&self.job) else {
            return false;
        };
        let running = self.running();
        fs::write(&running, text).is_ok()
            && fs::rename(&running, self.dir.join(format!("{}.json", self.id))).is_ok()
    }
}

fn queue_dir() -> PathBuf {
    crate::config::default_config_home()
        .join("learning")
        .join("queue")
}

/// Writes the review of `conversation` to the queue, claimed by this
/// process. `None` when it cannot be written (the review can still run).
#[must_use]
pub fn start(job: ReviewJob, conversation: &[ConversationMessage]) -> Option<Claim> {
    start_in(&queue_dir(), job, conversation)
}

fn start_in(dir: &Path, mut job: ReviewJob, conversation: &[ConversationMessage]) -> Option<Claim> {
    fs::create_dir_all(dir).ok()?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    job.queued_at = now();
    let claim = Claim {
        dir: dir.to_path_buf(),
        id: format!("review-{nanos}"),
        job,
    };
    let mut session = Session::new();
    session.messages = conversation.to_vec();
    session
        .save_to_path(dir.join(format!("{}.jsonl", claim.id)))
        .ok()?;
    fs::write(claim.running(), serde_json::to_string(&claim.job).ok()?).ok()?;
    Some(claim)
}

/// The oldest review waiting to be tried again, claimed by this process,
/// with its conversation.
#[must_use]
pub fn take_next() -> Option<(Claim, Vec<ConversationMessage>)> {
    take_next_in(&queue_dir())
}

fn take_next_in(dir: &Path) -> Option<(Claim, Vec<ConversationMessage>)> {
    let waiting = waiting_in(dir);
    let drop_first = waiting.len().saturating_sub(MAX_QUEUED);
    for (index, (id, path)) in waiting.into_iter().enumerate() {
        let conversation = dir.join(format!("{id}.jsonl"));
        let claimed = dir.join(format!("{id}.{}.running", std::process::id()));
        // Whoever renames it first has it.
        if fs::rename(&path, &claimed).is_err() {
            continue;
        }
        let job = fs::read_to_string(&claimed)
            .ok()
            .and_then(|text| serde_json::from_str::<ReviewJob>(&text).ok())
            .filter(|job| {
                index >= drop_first && now().saturating_sub(job.queued_at) < MAX_AGE_SECS
            });
        let session = Session::load_from_path(&conversation).ok();
        if let (Some(job), Some(session)) = (job, session) {
            let claim = Claim {
                dir: dir.to_path_buf(),
                id,
                job,
            };
            return Some((claim, session.messages));
        }
        // Unreadable, too old or too many.
        let _ = fs::remove_file(&claimed);
        let _ = fs::remove_file(&conversation);
    }
    None
}

/// How many reviews wait to be tried again.
#[must_use]
pub fn waiting() -> usize {
    waiting_in(&queue_dir()).len()
}

/// The reviews nobody is doing, oldest first: (id, its file).
fn waiting_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(id) = name.strip_suffix(".json") {
                return Some((id.to_string(), entry.path()));
            }
            let (id, pid) = name.strip_suffix(".running")?.rsplit_once('.')?;
            let pid = pid.parse::<u32>().ok()?;
            (!is_running(pid)).then(|| (id.to_string(), entry.path()))
        })
        .collect();
    found.sort();
    found
}

fn is_running(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    // Without /proc nobody can tell: leave it to its process.
    !Path::new("/proc/self").exists() || Path::new(&format!("/proc/{pid}")).exists()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> ReviewJob {
        ReviewJob {
            cwd: PathBuf::from("/work"),
            signals: TurnSignals {
                tool_calls: 124,
                ..TurnSignals::default()
            },
            untrusted: vec!["WebFetch".to_string()],
            attempts: 0,
            queued_at: 0,
        }
    }

    #[test]
    fn a_failed_review_is_tried_again_and_dropped_after_a_few_times() {
        let dir = tempfile::tempdir().unwrap();
        let talk = [ConversationMessage::user_text("find the bug")];
        let claim = start_in(dir.path(), job(), &talk).expect("queued");
        // Running: nobody else gets it.
        assert!(take_next_in(dir.path()).is_none());
        assert!(claim.failed());
        for attempt in 1..MAX_ATTEMPTS {
            let (claim, messages) = take_next_in(dir.path()).expect("waiting");
            assert_eq!(messages, talk);
            assert_eq!(claim.job.attempts, attempt);
            assert_eq!(claim.job.signals.tool_calls, 124);
            assert_eq!(claim.failed(), attempt + 1 < MAX_ATTEMPTS);
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_review_cut_off_with_its_process_is_free_again() {
        let dir = tempfile::tempdir().unwrap();
        let claim = start_in(dir.path(), job(), &[]).expect("queued");
        // No process has this id (over the kernel's limit).
        let orphan = dir.path().join(format!("{}.4194999.running", claim.id));
        fs::rename(claim.running(), orphan).unwrap();
        let (claim, _) = take_next_in(dir.path()).expect("free");
        claim.done();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn old_reviews_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut claim = start_in(dir.path(), job(), &[]).expect("queued");
        claim.job.queued_at = 1;
        assert!(claim.release());
        assert!(take_next_in(dir.path()).is_none());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
