//! Working-tree snapshots in a private "shadow" git repository.
//!
//! The shadow repo lives under `<config_home>/checkpoints/<hash>.git` and uses
//! the project folder as its work tree, so the project's own `.git` is never
//! touched. Each user request that changes anything gets a before/after commit,
//! which lets `/undo` and `/rewind` revert edits made by any tool (including
//! shell side effects) and survive restarts, and gives `/diff` a session
//! baseline.
//!
//! The repo survives crashes and is shared by sessions: every write holds an
//! OS lock ([`GitSnapshots::lock`]), what a killed git left behind is cleared
//! under it, a damaged repo is mended or set aside ([`GitSnapshots::mend`]),
//! and old history is dropped now and then ([`GitSnapshots::trim`]).
//!
//! Snapshots are disabled for huge folders, the home directory, the filesystem
//! root, when git is not installed, or when `ENE_SNAPSHOTS=0`.
//!
//! Ported from the `GitSnapshots`/`CheckpointManager` pair in `AzureAiHarness`.

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_FILES: usize = 20_000;
const MAX_CHECKPOINTS: usize = 50;
/// Snapshots kept whatever their age: a full undo list, twice over.
const KEEP_SNAPSHOTS: usize = 4 * MAX_CHECKPOINTS;
/// Older snapshots than this are dropped once there are more than that.
const KEEP_DAYS: u64 = 30;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a snapshot waits for another session's.
const LOCK_WAIT: Duration = Duration::from_secs(20);
/// Written last when the repo is made: without it, setup did not finish.
const READY_FILE: &str = "ene-worktree.txt";

/// Directories that are never snapshotted (build output, dependencies, and
/// ene's own session store, which changes on every turn).
const IGNORED_PATTERNS: &[&str] = &[
    ".git/",
    "node_modules/",
    "target/",
    "dist/",
    "coverage/",
    ".build/",
    ".venv/",
    "venv/",
    "__pycache__/",
    ".ene/sessions/",
    "*.tmp",
];

/// Shadow-git snapshot store for one work tree.
#[derive(Debug, Clone)]
pub struct GitSnapshots {
    work_tree: PathBuf,
    git_dir: PathBuf,
    available: bool,
    reason: Option<String>,
}

/// Outcome of a single file during [`GitSnapshots::restore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreAction {
    Restored(String),
    Deleted(String),
    /// The file changed again after the request; it was left alone.
    Skipped(String),
    Failed {
        path: String,
        error: String,
    },
}

impl std::fmt::Display for RestoreAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Restored(path) => write!(f, "restored {path}"),
            Self::Deleted(path) => write!(f, "deleted  {path}"),
            Self::Skipped(path) => write!(f, "skipped  {path} (changed again since; left as is)"),
            Self::Failed { path, error } => write!(f, "FAILED   {path}: {error}"),
        }
    }
}

struct GitOutput {
    code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

impl GitOutput {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

impl GitSnapshots {
    /// Opens (creating if needed) the shadow repo for `work_tree` under the
    /// default config home. Never fails: check [`Self::is_available`].
    #[must_use]
    pub fn open(work_tree: &Path) -> Self {
        Self::open_in(work_tree, &crate::default_config_home())
    }

    /// Like [`Self::open`] but with an explicit config home (used by tests).
    #[must_use]
    pub fn open_in(work_tree: &Path, config_home: &Path) -> Self {
        let work_tree = work_tree
            .canonicalize()
            .unwrap_or_else(|_| work_tree.to_path_buf());
        let git_dir = git_dir_of(&work_tree, &config_home.join("checkpoints"));
        let mut snapshots = Self {
            work_tree,
            git_dir,
            available: false,
            reason: None,
        };
        if let Err(reason) = snapshots.init() {
            snapshots.reason = Some(reason);
        } else {
            snapshots.available = true;
        }
        snapshots
    }

    #[must_use]
    pub fn is_available(&self) -> bool {
        self.available
    }

    /// Why snapshots are unavailable, if they are.
    #[must_use]
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    #[must_use]
    pub fn work_tree(&self) -> &Path {
        &self.work_tree
    }

    #[must_use]
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    fn init(&self) -> Result<(), String> {
        if matches!(
            std::env::var("ENE_SNAPSHOTS").as_deref(),
            Ok("0" | "false" | "off")
        ) {
            return Err("disabled by ENE_SNAPSHOTS".to_string());
        }
        if self.work_tree.parent().is_none() {
            return Err("the working directory is the filesystem root".to_string());
        }
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            let home = home.canonicalize().unwrap_or(home);
            if self.work_tree == home {
                return Err("the working directory is the home folder".to_string());
            }
        }
        if count_files(&self.work_tree, MAX_FILES + 1) > MAX_FILES {
            return Err(format!(
                "more than {MAX_FILES} files in the working directory"
            ));
        }
        if self.git(&["--version"], false, None).code != 0 {
            return Err("git is not installed".to_string());
        }
        if self.git_dir.join(READY_FILE).exists() {
            return Ok(());
        }
        let _lock = self.lock()?;
        self.adopt_renamed();
        self.create()
    }

    /// Takes over the repo of the project's old path if it was renamed or
    /// moved, unless it has one under the new path already.
    fn adopt_renamed(&self) {
        let Some(parent) = self.git_dir.parent().filter(|_| !self.git_dir.exists()) else {
            return;
        };
        for old in crate::project_rename::old_paths(&self.work_tree) {
            let from = git_dir_of(&old, parent);
            // A session still running since before the rename keeps its own.
            if !from.is_dir() || try_lock(&from).is_none() {
                continue;
            }
            // `create` then writes the new path into it.
            if fs::rename(&from, &self.git_dir).is_ok() {
                let _ = fs::remove_file(self.git_dir.join(READY_FILE));
                let _ = fs::remove_file(from.with_extension("lock"));
                return;
            }
        }
    }

    /// Makes the repo, or finishes one whose setup was cut short.
    fn create(&self) -> Result<(), String> {
        fs::create_dir_all(&self.git_dir).map_err(|e| e.to_string())?;
        self.clear_git_locks();
        let git_dir = self.git_dir.to_string_lossy().into_owned();
        let init = self.git(&["init", "-q", "--bare", &git_dir], false, None);
        if init.code != 0 {
            return Err(format!("git init failed: {}", init.stderr.trim()));
        }
        for (key, value) in [
            ("core.bare", "false"),
            ("user.name", "ene"),
            ("user.email", "ene@localhost"),
            ("gc.auto", "0"),
        ] {
            let set = self.git(&["config", key, value], true, None);
            if set.code != 0 {
                return Err(format!("git config failed: {}", set.stderr.trim()));
            }
        }
        let info = self.git_dir.join("info");
        fs::create_dir_all(&info).map_err(|e| e.to_string())?;
        fs::write(info.join("exclude"), IGNORED_PATTERNS.join("\n") + "\n")
            .map_err(|e| e.to_string())?;
        fs::write(
            self.git_dir.join(READY_FILE),
            self.work_tree.to_string_lossy().as_bytes(),
        )
        .map_err(|e| e.to_string())
    }

    /// Takes the lock every write to the repo holds, waiting for another
    /// session's. The OS drops it when its holder dies, also in a crash.
    fn lock(&self) -> Result<File, String> {
        let path = self.git_dir.with_extension("lock");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err("another ene session is still saving one here".to_string())
                }
                Err(TryLockError::Error(e)) => return Err(e.to_string()),
            }
        }
    }

    /// Removes the lock files of a git that was killed; with one there, every
    /// later git command fails. Only while [`Self::lock`] is held: the git
    /// commands that write hold it too, so none of them is still running.
    fn clear_git_locks(&self) {
        for entry in walkdir::WalkDir::new(&self.git_dir)
            .into_iter()
            // Objects are written under other names, and there are many.
            .filter_entry(|entry| entry.depth() != 1 || entry.file_name() != "objects")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_file())
        {
            if entry.path().extension().is_some_and(|ext| ext == "lock") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Commits the current state of the work tree and returns the commit id,
    /// or why it could not. A damaged repo is mended first.
    pub fn snapshot(&self, message: &str) -> Result<String, String> {
        if !self.available {
            return Err(self.reason.clone().unwrap_or_default());
        }
        let lock = self.lock()?;
        self.clear_git_locks();
        let Err(first) = self.commit(message, &lock) else {
            return self.head();
        };
        self.mend();
        if self.commit(message, &lock).is_ok() {
            return self.head();
        }
        // The repo is fine, something else is wrong (a full disk, say).
        if self.is_readable("HEAD") {
            return Err(first);
        }
        // Beyond mending: keep it for whoever wants to look, start a new one.
        let aside = self.git_dir.with_extension("broken");
        let _ = fs::remove_dir_all(&aside);
        fs::rename(&self.git_dir, &aside).map_err(|e| format!("{first}; {e}"))?;
        self.create()
            .and_then(|()| self.commit(message, &lock))
            .map_err(|_| first)?;
        self.head()
    }

    fn head(&self) -> Result<String, String> {
        let head = self.git(&["rev-parse", "HEAD"], true, None);
        if head.code == 0 {
            Ok(head.text().trim().to_string())
        } else {
            Err(head.stderr.trim().to_string())
        }
    }

    fn commit(&self, message: &str, lock: &File) -> Result<(), String> {
        let failed = |out: &GitOutput| {
            let text = out.stderr.trim();
            text.lines().next().unwrap_or("git failed").to_string()
        };
        let add = self.git_locked(&["add", "-A", "--ignore-errors", "--", "."], lock);
        // 1: some file could not be read; the others are in.
        if add.code != 0 && add.code != 1 {
            return Err(failed(&add));
        }
        let message: String = message
            .replace(['\r', '\n'], " ")
            .chars()
            .take(200)
            .collect();
        let commit = self.git_locked(
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "-m",
                &message,
            ],
            lock,
        );
        if commit.code != 0 {
            return Err(failed(&commit));
        }
        Ok(())
    }

    /// Repairs what a power cut leaves: files that exist but are empty or cut
    /// short. The index and empty objects are made again by the next
    /// `git add`; the branch goes back to the newest commit that can be read,
    /// so the older checkpoints stay usable.
    fn mend(&self) {
        for entry in walkdir::WalkDir::new(self.git_dir.join("objects"))
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_file())
        {
            if entry.metadata().is_ok_and(|meta| meta.len() == 0) {
                let _ = fs::remove_file(entry.path());
            }
        }
        let _ = fs::remove_file(self.git_dir.join("index"));
        let head = fs::read_to_string(self.git_dir.join("HEAD")).unwrap_or_default();
        let Some(branch) = head.trim().strip_prefix("ref: ") else {
            return;
        };
        if self.is_readable("HEAD") {
            return;
        }
        // Each line of the log: "<old id> <new id> <who and when>\t<what>".
        let log = fs::read(self.git_dir.join("logs/HEAD")).unwrap_or_default();
        let good = String::from_utf8_lossy(&log)
            .lines()
            .rev()
            .filter_map(|line| line.split(' ').nth(1).map(str::to_string))
            .filter(|id| id.len() >= 40 && id.chars().all(|c| c.is_ascii_hexdigit()))
            .find(|id| self.is_readable(id));
        let branch = self.git_dir.join(branch);
        let _ = match good {
            Some(id) => fs::write(branch, id + "\n"),
            None => fs::remove_file(branch),
        };
    }

    /// Whether the snapshot `commit` is still there.
    #[must_use]
    pub fn has(&self, commit: &str) -> bool {
        self.is_readable(commit)
    }

    /// Whether `commit` and the folders it records can be read.
    fn is_readable(&self, commit: &str) -> bool {
        self.git(&["ls-tree", "-r", "-t", "--name-only", commit], true, None)
            .code
            == 0
    }

    /// Drops snapshots older than [`KEEP_DAYS`] beyond the newest
    /// [`KEEP_SNAPSHOTS`], and packs the rest. At most once a day, and not
    /// while another session is saving one. The commits kept keep their ids.
    pub fn trim(&self) {
        self.trim_to(KEEP_SNAPSHOTS, KEEP_DAYS * DAY.as_secs());
    }

    fn trim_to(&self, keep: usize, max_age_secs: u64) {
        let stamp = self.git_dir.join("ene-trimmed");
        let recent = |path: &Path| {
            let modified = fs::metadata(path).and_then(|meta| meta.modified());
            modified.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < DAY))
        };
        if !self.available || recent(&stamp) {
            return;
        }
        let Ok(lock) = self.lock() else { return };
        if recent(&stamp) || fs::write(&stamp, "").is_err() {
            return;
        }
        if let Some(checkpoints) = self.git_dir.parent() {
            remove_abandoned(checkpoints, Duration::from_secs(KEEP_DAYS * DAY.as_secs()));
        }
        let log = self.git(&["log", "--format=%H %ct"], true, None);
        if log.code != 0 {
            return;
        }
        let now = now_ms() / 1000;
        let text = log.text();
        let oldest_kept = text
            .lines()
            .enumerate()
            .take_while(|(index, line)| {
                let at = line.split(' ').nth(1).and_then(|at| at.parse().ok());
                *index < keep || at.is_some_and(|at: u64| now.saturating_sub(at) < max_age_secs)
            })
            .filter_map(|(_, line)| line.split(' ').next())
            .last();
        let Some(oldest_kept) = oldest_kept else {
            return;
        };
        if text
            .lines()
            .last()
            .is_some_and(|last| !last.starts_with(oldest_kept))
        {
            // git takes a commit listed here for the first one.
            let shallow = self.git_dir.join("shallow");
            if fs::write(&shallow, format!("{oldest_kept}\n")).is_err() {
                return;
            }
        }
        self.git_locked(&["reflog", "expire", "--expire=30.days", "--all"], &lock);
        self.git_locked(&["gc", "-q", "--prune=now"], &lock);
    }

    /// True when two commits record the same tree (nothing changed between them).
    #[must_use]
    pub fn same_tree(&self, a: &str, b: &str) -> bool {
        let tree = |commit: &str| {
            let out = self.git(&["rev-parse", &format!("{commit}^{{tree}}")], true, None);
            (out.code == 0).then(|| out.text().trim().to_string())
        };
        matches!((tree(a), tree(b)), (Some(x), Some(y)) if x == y)
    }

    /// Paths changed between two commits, with their git status letter.
    #[must_use]
    pub fn changed_files(&self, before: &str, after: &str) -> Vec<(char, String)> {
        let out = self.git(
            &["diff", "--name-status", "--no-renames", "-z", before, after],
            true,
            None,
        );
        if out.code != 0 {
            return Vec::new();
        }
        let text = out.text();
        let parts: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
        parts
            .chunks(2)
            .filter(|pair| pair.len() == 2)
            .filter_map(|pair| pair[0].chars().next().map(|c| (c, pair[1].to_string())))
            .collect()
    }

    /// Reverts the changes made between `before` and `after`, but only for
    /// files whose current content still equals the `after` state. Anything
    /// edited since is left alone.
    #[must_use]
    pub fn restore(&self, before: &str, after: &str) -> Vec<RestoreAction> {
        let changes = self.changed_files(before, after);
        if changes.is_empty() {
            return Vec::new();
        }
        let after_tree = self.tree(after);
        let paths: Vec<String> = changes.iter().map(|(_, p)| p.clone()).collect();
        let current = self.hash_work_tree(&paths);
        let mut log = Vec::new();
        for (status, rel) in changes {
            let full = self.work_tree.join(&rel);
            if after_tree.get(&rel) != current.get(&rel) {
                log.push(RestoreAction::Skipped(rel));
                continue;
            }
            if status == 'A' {
                match fs::remove_file(&full) {
                    Ok(()) => log.push(RestoreAction::Deleted(rel)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        log.push(RestoreAction::Deleted(rel));
                    }
                    Err(e) => log.push(RestoreAction::Failed {
                        path: rel,
                        error: e.to_string(),
                    }),
                }
                continue;
            }
            let blob = self.git(
                &["cat-file", "--filters", &format!("{before}:{rel}")],
                true,
                None,
            );
            if blob.code != 0 {
                log.push(RestoreAction::Failed {
                    path: rel,
                    error: "could not read the earlier version".to_string(),
                });
                continue;
            }
            let write = full
                .parent()
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::write(&full, &blob.stdout));
            match write {
                Ok(()) => log.push(RestoreAction::Restored(rel)),
                Err(e) => log.push(RestoreAction::Failed {
                    path: rel,
                    error: e.to_string(),
                }),
            }
        }
        log
    }

    /// Unified diff (with stat header) between `from` and `to`, or between
    /// `from` and the current work tree when `to` is `None`.
    #[must_use]
    pub fn diff(&self, from: &str, to: Option<&str>) -> Option<String> {
        let to = match to {
            Some(to) => to.to_string(),
            None => self.snapshot("diff").ok()?,
        };
        let stat = self.git(
            &["-c", "color.ui=never", "diff", "--stat", from, &to],
            true,
            None,
        );
        let diff = self.git(
            &["-c", "color.ui=never", "diff", "--no-ext-diff", from, &to],
            true,
            None,
        );
        Some(
            format!("{}\n\n{}", stat.text().trim_end(), diff.text())
                .trim()
                .to_string(),
        )
    }

    fn tree(&self, commit: &str) -> BTreeMap<String, String> {
        let out = self.git(&["ls-tree", "-r", "-z", "--full-tree", commit], true, None);
        let mut map = BTreeMap::new();
        for entry in out.text().split('\0').filter(|s| !s.is_empty()) {
            // "<mode> blob <sha>\t<path>"
            if let Some((meta, path)) = entry.split_once('\t') {
                if let Some(sha) = meta.split(' ').nth(2) {
                    map.insert(path.to_string(), sha.to_string());
                }
            }
        }
        map
    }

    fn hash_work_tree(&self, paths: &[String]) -> BTreeMap<String, String> {
        let existing: Vec<&String> = paths
            .iter()
            .filter(|p| self.work_tree.join(p).is_file())
            .collect();
        let mut map = BTreeMap::new();
        if existing.is_empty() {
            return map;
        }
        let stdin = existing
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let out = self.git(&["hash-object", "--stdin-paths"], true, Some(&stdin));
        for (path, hash) in existing.iter().zip(out.text().lines()) {
            map.insert((*path).clone(), hash.trim().to_string());
        }
        map
    }

    /// A git command that writes to the repo. It gets the lock as its stdin,
    /// so the lock is held until git itself ends, also when ene is killed.
    fn git_locked(&self, args: &[&str], lock: &File) -> GitOutput {
        match lock.try_clone() {
            Ok(lock) => self.run_git(args, true, Stdio::from(lock), None),
            Err(e) => GitOutput {
                code: -1,
                stdout: Vec::new(),
                stderr: e.to_string(),
            },
        }
    }

    fn git(&self, args: &[&str], use_repo: bool, input: Option<&str>) -> GitOutput {
        let stdin = if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        self.run_git(args, use_repo, stdin, input)
    }

    fn run_git(
        &self,
        args: &[&str],
        use_repo: bool,
        stdin: Stdio,
        input: Option<&str>,
    ) -> GitOutput {
        let git_dir = format!("--git-dir={}", self.git_dir.display());
        let work_tree = format!("--work-tree={}", self.work_tree.display());
        let mut all = Vec::new();
        if use_repo {
            all.extend([git_dir.as_str(), work_tree.as_str()]);
            for config in [
                "core.autocrlf=false",
                "core.quotepath=false",
                "commit.gpgsign=false",
                "maintenance.auto=false",
            ] {
                all.extend(["-c", config]);
            }
        }
        all.extend(args);
        let mut command = crate::git_command(&self.work_tree, &all);
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                return GitOutput {
                    code: -1,
                    stdout: Vec::new(),
                    stderr: e.to_string(),
                }
            }
        };
        let mut child = child;
        if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
            let _ = pipe.write_all(input.as_bytes());
        }
        match child.wait_with_output() {
            Ok(out) => GitOutput {
                code: out.status.code().unwrap_or(-1),
                stdout: out.stdout,
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            },
            Err(e) => GitOutput {
                code: -1,
                stdout: Vec::new(),
                stderr: e.to_string(),
            },
        }
    }
}

fn git_dir_of(work_tree: &Path, checkpoints: &Path) -> PathBuf {
    let digest = Sha256::digest(work_tree.to_string_lossy().as_bytes());
    let hash: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    checkpoints.join(format!("{hash}.git"))
}

/// The lock of the repo `git_dir`, if no session holds it.
fn try_lock(git_dir: &Path) -> Option<File> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(git_dir.with_extension("lock"))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Where removable and network drives are mounted: a project missing there
/// may only be on a drive that is not connected.
const MOUNT_FOLDERS: &[&str] = &["/media", "/mnt", "/run/media", "/net", "/Volumes"];

/// Removes the repos of projects whose folder is gone, once they were not
/// used for `idle`: until then it may have been renamed, and its next session
/// takes the repo along ([`GitSnapshots::adopt_renamed`]).
fn remove_abandoned(checkpoints: &Path, idle: Duration) {
    let Ok(entries) = fs::read_dir(checkpoints) else {
        return;
    };
    for git_dir in entries.flatten().map(|entry| entry.path()) {
        if git_dir.extension().is_none_or(|ext| ext != "git") {
            continue;
        }
        // The second name is from when ene was called claw.
        let Some(project) = [READY_FILE, "claw-worktree.txt"]
            .iter()
            .find_map(|name| fs::read_to_string(git_dir.join(name)).ok())
            .map(|text| PathBuf::from(text.trim_end_matches('\n')))
        else {
            continue;
        };
        let gone = project.is_absolute()
            && matches!(project.try_exists(), Ok(false))
            && !MOUNT_FOLDERS.iter().any(|dir| project.starts_with(dir));
        // Every snapshot writes these.
        let last_used = ["", "index", "logs/HEAD", "COMMIT_EDITMSG"]
            .iter()
            .filter_map(|name| fs::metadata(git_dir.join(name)).ok()?.modified().ok())
            .max();
        let unused = last_used.is_some_and(|at| at.elapsed().is_ok_and(|age| age >= idle));
        if !gone || !unused {
            continue;
        }
        let Some(_lock) = try_lock(&git_dir) else {
            continue;
        };
        if fs::remove_dir_all(&git_dir).is_ok() {
            let _ = fs::remove_dir_all(git_dir.with_extension("broken"));
            let _ = fs::remove_file(git_dir.with_extension("lock"));
        }
    }
}

fn count_files(root: &Path, limit: usize) -> usize {
    let skip = |name: &str| {
        matches!(
            name,
            ".git"
                | "node_modules"
                | "target"
                | "dist"
                | "coverage"
                | ".build"
                | ".venv"
                | "venv"
                | "__pycache__"
        )
    };
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|entry| entry.depth() == 0 || !entry.file_name().to_str().is_some_and(skip))
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .take(limit)
        .count()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// One checkpoint per user request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRecord {
    pub id: String,
    /// First line of the user's prompt, truncated.
    pub label: String,
    pub created_at_ms: u64,
    /// Number of session messages before the user message was added.
    pub message_index: usize,
    /// Session compaction count when the request started; rewinding the
    /// conversation is only possible while this is unchanged.
    pub compaction_generation: u32,
    /// Shadow-git commit before the request. Empty when none could be made:
    /// the request is listed all the same, so that `/undo` does not take the
    /// one before it for the last.
    pub before: String,
    /// Shadow-git commit after the request.
    pub after: Option<String>,
    /// Files changed by the request (filled in when it finishes).
    #[serde(default)]
    pub changed_files: Vec<String>,
}

/// Persisted undo stack for one session, stored next to the session file
/// as `<session>.checkpoints.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointStack {
    pub checkpoints: Vec<CheckpointRecord>,
}

impl CheckpointStack {
    /// Path of the sidecar file for a session file.
    #[must_use]
    pub fn sidecar_path(session_path: &Path) -> PathBuf {
        let mut name = session_path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(".checkpoints.json");
        session_path.with_file_name(name)
    }

    /// Loads the stack for a session; a missing or unreadable file is empty.
    #[must_use]
    pub fn load(session_path: &Path) -> Self {
        fs::read_to_string(Self::sidecar_path(session_path))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, session_path: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        crate::write_atomically(&Self::sidecar_path(session_path), &text)
    }

    /// Starts a checkpoint for a new request.
    pub fn begin(
        &mut self,
        label: &str,
        before: String,
        message_index: usize,
        compaction_generation: u32,
    ) {
        let now = now_ms();
        let label: String = label
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(60)
            .collect();
        self.checkpoints.push(CheckpointRecord {
            id: format!("cp-{now:x}-{}", self.checkpoints.len()),
            label,
            created_at_ms: now,
            message_index,
            compaction_generation,
            before,
            after: None,
            changed_files: Vec::new(),
        });
        if self.checkpoints.len() > MAX_CHECKPOINTS {
            self.checkpoints.remove(0);
        }
    }

    /// Completes the most recent checkpoint.
    pub fn finish(&mut self, after: String, changed_files: Vec<String>) {
        if let Some(last) = self.checkpoints.last_mut() {
            last.after = Some(after);
            last.changed_files = changed_files;
        }
    }

    pub fn pop(&mut self) -> Option<CheckpointRecord> {
        self.checkpoints.pop()
    }

    #[must_use]
    pub fn last(&self) -> Option<&CheckpointRecord> {
        self.checkpoints.last()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.checkpoints.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.checkpoints.is_empty()
    }

    /// The earliest "before" snapshot of the session (baseline for `/diff`).
    #[must_use]
    pub fn session_baseline(&self) -> Option<&str> {
        self.checkpoints
            .iter()
            .map(|c| c.before.as_str())
            .find(|before| !before.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn setup() -> (tempfile::TempDir, tempfile::TempDir, GitSnapshots) {
        let work = tempfile::tempdir().expect("work dir");
        let home = tempfile::tempdir().expect("home dir");
        fs::write(work.path().join("a.txt"), "one\n").expect("write a");
        let snapshots = GitSnapshots::open_in(work.path(), home.path());
        (work, home, snapshots)
    }

    #[test]
    fn restore_reverts_edits_and_deletes_added_files() {
        if !git_available() {
            return;
        }
        let (work, _home, snapshots) = setup();
        assert!(
            snapshots.is_available(),
            "{:?}",
            snapshots.unavailable_reason()
        );
        let before = snapshots.snapshot("before").expect("before");
        fs::write(work.path().join("a.txt"), "two\n").expect("edit a");
        fs::write(work.path().join("b.txt"), "new\n").expect("add b");
        let after = snapshots.snapshot("after").expect("after");
        assert!(!snapshots.same_tree(&before, &after));

        let log = snapshots.restore(&before, &after);
        assert!(log.contains(&RestoreAction::Restored("a.txt".to_string())));
        assert!(log.contains(&RestoreAction::Deleted("b.txt".to_string())));
        assert_eq!(
            fs::read_to_string(work.path().join("a.txt")).unwrap(),
            "one\n"
        );
        assert!(!work.path().join("b.txt").exists());
    }

    #[test]
    fn a_renamed_project_can_still_undo() {
        if !git_available() {
            return;
        }
        let base = tempfile::tempdir().expect("base");
        let base = base.path().canonicalize().unwrap();
        let (old, new, home) = (base.join("old"), base.join("new"), base.join("home"));
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("a.txt"), "one\n").unwrap();
        let snapshots = GitSnapshots::open_in(&old, &home);
        let before = snapshots.snapshot("before").expect("before");
        fs::write(old.join("a.txt"), "two\n").unwrap();
        let after = snapshots.snapshot("after").expect("after");
        crate::project_rename::tests::save_session_of(&old, &old);
        fs::rename(&old, &new).unwrap();

        let renamed = GitSnapshots::open_in(&new, &home);
        assert!(!snapshots.git_dir().exists());
        assert_eq!(
            fs::read_to_string(renamed.git_dir().join(READY_FILE)).unwrap(),
            new.to_string_lossy()
        );
        renamed.snapshot("later").expect("still works");
        let log = renamed.restore(&before, &after);
        assert_eq!(log, vec![RestoreAction::Restored("a.txt".to_string())]);
        assert_eq!(fs::read_to_string(new.join("a.txt")).unwrap(), "one\n");
    }

    #[test]
    fn repos_of_deleted_projects_go_once_unused() {
        if !git_available() {
            return;
        }
        let (work, home, kept) = setup();
        let gone = tempfile::tempdir().expect("project");
        let deleted = GitSnapshots::open_in(gone.path(), home.path());
        deleted.snapshot("x").expect("snapshot");
        drop(gone);
        let checkpoints = home.path().join("checkpoints");
        remove_abandoned(&checkpoints, DAY);
        assert!(deleted.git_dir().exists(), "used today");
        let held = deleted.lock().expect("lock");
        remove_abandoned(&checkpoints, Duration::ZERO);
        assert!(deleted.git_dir().exists(), "in use");
        drop(held);
        // A program another test starts just now can hold the lock file open
        // for a moment.
        for _ in 0..40 {
            remove_abandoned(&checkpoints, Duration::ZERO);
            if !deleted.git_dir().exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!deleted.git_dir().exists());
        assert!(!deleted.git_dir().with_extension("lock").exists());
        assert!(kept.git_dir().exists() && work.path().exists());
    }

    #[test]
    fn restore_skips_files_changed_again_after_the_request() {
        if !git_available() {
            return;
        }
        let (work, _home, snapshots) = setup();
        let before = snapshots.snapshot("before").expect("before");
        fs::write(work.path().join("a.txt"), "two\n").expect("edit a");
        let after = snapshots.snapshot("after").expect("after");
        fs::write(work.path().join("a.txt"), "user edit\n").expect("edit again");

        let log = snapshots.restore(&before, &after);
        assert_eq!(log, vec![RestoreAction::Skipped("a.txt".to_string())]);
        assert_eq!(
            fs::read_to_string(work.path().join("a.txt")).unwrap(),
            "user edit\n"
        );
    }

    #[test]
    fn unchanged_tree_is_detected_and_sessions_are_ignored() {
        if !git_available() {
            return;
        }
        let (work, _home, snapshots) = setup();
        let before = snapshots.snapshot("before").expect("before");
        fs::create_dir_all(work.path().join(".ene/sessions")).unwrap();
        fs::write(work.path().join(".ene/sessions/s.jsonl"), "{}").unwrap();
        let after = snapshots.snapshot("after").expect("after");
        assert!(snapshots.same_tree(&before, &after));
    }

    #[test]
    fn diff_includes_new_files() {
        if !git_available() {
            return;
        }
        let (work, _home, snapshots) = setup();
        let before = snapshots.snapshot("before").expect("before");
        fs::write(work.path().join("c.txt"), "hello\n").unwrap();
        let diff = snapshots.diff(&before, None).expect("diff");
        assert!(diff.contains("c.txt"));
        assert!(diff.contains("+hello"));
    }

    /// Every kind of damage a crash can leave: the next snapshots work, and
    /// what was saved before can still be undone.
    #[test]
    fn a_crash_does_not_stop_snapshots() {
        if !git_available() {
            return;
        }
        for damage in [
            "index.lock",
            "HEAD.lock",
            "refs/heads/BRANCH.lock",
            "empty index",
            "cut index",
            "empty commit",
            "empty branch",
            "empty blob",
            "no ready file",
            "no HEAD",
        ] {
            let (work, home, snapshots) = setup();
            let first = snapshots.snapshot("1").expect("first");
            fs::write(work.path().join("a.txt"), "two\n").unwrap();
            let second = snapshots.snapshot("2").expect("second");
            fs::write(work.path().join("a.txt"), "three\n").unwrap();
            let third = snapshots.snapshot("3").expect("third");
            let dir = snapshots.git_dir().to_path_buf();
            let head = fs::read_to_string(dir.join("HEAD")).unwrap();
            let branch = dir.join(head.trim().strip_prefix("ref: ").unwrap());
            let object = |id: &str| dir.join("objects").join(&id[..2]).join(&id[2..]);
            let empty = |path: PathBuf| {
                let _ = fs::remove_file(&path);
                fs::write(path, "").unwrap();
            };
            match damage {
                "empty index" => empty(dir.join("index")),
                "cut index" => {
                    let index = fs::read(dir.join("index")).unwrap();
                    fs::write(dir.join("index"), &index[..index.len() / 2]).unwrap();
                }
                "empty commit" => empty(object(&third)),
                "empty branch" => empty(branch),
                "empty blob" => empty(object(&snapshots.tree(&third)["a.txt"])),
                "no ready file" => fs::remove_file(dir.join(READY_FILE)).unwrap(),
                "no HEAD" => fs::remove_file(dir.join("HEAD")).unwrap(),
                "refs/heads/BRANCH.lock" => {
                    empty(PathBuf::from(format!("{}.lock", branch.display())))
                }
                lock => empty(dir.join(lock)),
            }
            let again = GitSnapshots::open_in(work.path(), home.path());
            fs::write(work.path().join("a.txt"), "four\n").unwrap();
            let fourth = again
                .snapshot("4")
                .unwrap_or_else(|e| panic!("{damage}: {e}"));
            fs::write(work.path().join("a.txt"), "five\n").unwrap();
            let fifth = again
                .snapshot("5")
                .unwrap_or_else(|e| panic!("{damage}: {e}"));
            assert_eq!(again.changed_files(&fourth, &fifth).len(), 1, "{damage}");
            assert_eq!(again.tree(&fifth).len(), 1, "{damage}");
            if damage != "no HEAD" {
                assert_eq!(again.changed_files(&first, &second).len(), 1, "{damage}");
            }
        }
    }

    #[test]
    fn a_repo_that_cannot_be_mended_is_set_aside() {
        if !git_available() {
            return;
        }
        let (_work, _home, snapshots) = setup();
        snapshots.snapshot("1").expect("first");
        let dir = snapshots.git_dir();
        fs::write(dir.join("config"), "[core\n").unwrap();
        snapshots.snapshot("2").expect("a new repo");
        assert!(dir.with_extension("broken").join("config").exists());
    }

    #[test]
    #[cfg(unix)]
    fn a_healthy_repo_is_kept_when_a_snapshot_fails() {
        use std::os::unix::fs::PermissionsExt;
        if !git_available() {
            return;
        }
        let (work, _home, snapshots) = setup();
        let first = snapshots.snapshot("1").expect("first");
        let objects = snapshots.git_dir().join("objects");
        let allow = |mode| {
            for entry in walkdir::WalkDir::new(&objects).contents_first(true) {
                let entry = entry.unwrap();
                if entry.file_type().is_dir() {
                    fs::set_permissions(entry.path(), fs::Permissions::from_mode(mode)).unwrap();
                }
            }
        };
        allow(0o555);
        fs::write(work.path().join("a.txt"), "two\n").unwrap();
        let failed = snapshots.snapshot("2");
        allow(0o755);
        // Root writes anyway.
        if failed.is_err() {
            assert!(!snapshots.git_dir().with_extension("broken").exists());
        }
        assert!(snapshots.has(&first));
        snapshots.snapshot("3").expect("works again");
    }

    #[test]
    fn sessions_sharing_a_project_wait_for_each_other() {
        if !git_available() {
            return;
        }
        let (_work, _home, snapshots) = setup();
        let sessions = (0..4).map(|_| {
            let snapshots = snapshots.clone();
            std::thread::spawn(move || (0..5).all(|_| snapshots.snapshot("x").is_ok()))
        });
        let sessions = sessions.collect::<Vec<_>>();
        assert!(sessions.into_iter().all(|session| session.join().unwrap()));
    }

    #[test]
    fn old_snapshots_are_dropped_and_newer_ones_still_undo() {
        if !git_available() {
            return;
        }
        let (work, _home, snapshots) = setup();
        let ids = (0..6)
            .map(|n| {
                fs::write(work.path().join("a.txt"), format!("{n}\n")).unwrap();
                snapshots.snapshot("x").expect("snapshot")
            })
            .collect::<Vec<_>>();
        // Young enough: all stay.
        snapshots.trim_to(3, 3600);
        assert!(snapshots.is_readable(&ids[0]));
        fs::remove_file(snapshots.git_dir().join("ene-trimmed")).unwrap();
        let _ = fs::remove_dir_all(snapshots.git_dir().join("logs"));
        snapshots.trim_to(3, 0);
        assert!(!snapshots.is_readable(&ids[2]));
        assert_eq!(snapshots.changed_files(&ids[3], &ids[5]).len(), 1);
        assert_eq!(snapshots.restore(&ids[3], &ids[5]).len(), 1);
        assert_eq!(
            fs::read_to_string(work.path().join("a.txt")).unwrap(),
            "3\n"
        );
        snapshots.snapshot("after").expect("still works");
    }

    #[test]
    fn checkpoint_stack_round_trips_through_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("session.jsonl");
        let mut stack = CheckpointStack::default();
        stack.begin("fix the bug\nmore", "abc".to_string(), 3, 0);
        stack.finish("def".to_string(), vec!["a.rs".to_string()]);
        stack.save(&session).unwrap();

        let loaded = CheckpointStack::load(&session);
        assert_eq!(loaded, stack);
        assert_eq!(loaded.last().unwrap().label, "fix the bug");
        assert_eq!(loaded.session_baseline(), Some("abc"));
        assert!(CheckpointStack::sidecar_path(&session)
            .to_string_lossy()
            .ends_with("session.jsonl.checkpoints.json"));
    }
}
