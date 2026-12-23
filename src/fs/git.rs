//! Project-root detection and bounded git helpers.
//!
//! Git integration shells out to the `git` binary on background workers. When
//! `git` is unavailable every helper degrades to a no-op.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};

/// Marker files/directories that identify a project root.
pub const PROJECT_ROOT_MARKERS: &[&str] = &[
    ".git",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
];

/// Walks up from `start` and returns the nearest directory containing a
/// project-root marker, if any.
pub fn project_root(start: &Path) -> Option<PathBuf> {
    let mut current = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(start)
    };
    loop {
        if PROJECT_ROOT_MARKERS
            .iter()
            .any(|marker| current.join(marker).exists())
        {
            return Some(current);
        }
        let parent = current.parent()?;
        if parent == current {
            return None;
        }
        current = parent.to_path_buf();
    }
}

/// Walks up from `start` looking for a `.git` directory or worktree file.
pub fn git_root(start: &Path) -> Option<PathBuf> {
    let mut current = start.to_path_buf();
    loop {
        if current.join(".git").exists() {
            return Some(current);
        }
        let parent = current.parent()?;
        if parent == current {
            return None;
        }
        current = parent.to_path_buf();
    }
}

/// Compact git status badge shown in listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GitStatus {
    Modified,
    Added,
    Untracked,
    Conflicted,
}

impl GitStatus {
    pub fn symbol(self) -> char {
        match self {
            Self::Modified => 'M',
            Self::Added => 'A',
            Self::Untracked => '?',
            Self::Conflicted => '!',
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::Conflicted => 4,
            Self::Added => 3,
            Self::Modified => 2,
            Self::Untracked => 1,
        }
    }
}

/// Parses `git status --porcelain=v1 -z` output into absolute status paths.
pub fn parse_porcelain_status(output: &[u8], root: &Path) -> HashMap<PathBuf, GitStatus> {
    let mut statuses = HashMap::new();
    let mut fields = output.split(|byte| *byte == 0);
    while let Some(field) = fields.next() {
        if field.len() < 4 || field[2] != b' ' {
            continue;
        }
        let x = field[0];
        let y = field[1];
        // Renames/copies emit the original path as a second field.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = fields.next();
        }
        if x == b'!' && y == b'!' {
            continue;
        }
        let status = if x == b'?' && y == b'?' {
            GitStatus::Untracked
        } else if matches!(
            (x, y),
            (b'D', b'D')
                | (b'A', b'U')
                | (b'U', b'D')
                | (b'U', b'A')
                | (b'D', b'U')
                | (b'A', b'A')
                | (b'U', b'U')
        ) || x == b'U'
            || y == b'U'
        {
            GitStatus::Conflicted
        } else if x == b'A' || y == b'A' {
            GitStatus::Added
        } else {
            GitStatus::Modified
        };
        let mut raw = &field[3..];
        while raw.last() == Some(&b'/') {
            raw = &raw[..raw.len() - 1];
        }
        if raw.is_empty() {
            continue;
        }
        let relative = Path::new(OsStr::from_bytes(raw));
        let absolute = root.join(relative);
        insert_with_ancestors(&mut statuses, absolute, status, root);
    }
    statuses
}

fn insert_with_ancestors(
    statuses: &mut HashMap<PathBuf, GitStatus>,
    path: PathBuf,
    status: GitStatus,
    stop: &Path,
) {
    let mut current = path;
    loop {
        match statuses.get(&current) {
            Some(existing) if existing.priority() >= status.priority() => {}
            _ => {
                statuses.insert(current.clone(), status);
            }
        }
        if current == stop {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if !parent.starts_with(stop) {
            break;
        }
        current = parent.to_path_buf();
    }
}

/// Runs `git status` for `dir`, bounded to `dir` and its repository. Returns
/// an empty map when not in a repository or when `git` is unavailable.
pub fn read_status(dir: &Path) -> HashMap<PathBuf, GitStatus> {
    let Some(root) = git_root(dir) else {
        return HashMap::new();
    };
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--",
            ".",
        ])
        .output();
    let Ok(output) = output else {
        return HashMap::new();
    };
    if !output.status.success() {
        return HashMap::new();
    }
    let mut statuses = parse_porcelain_status(&output.stdout, &root);
    // Keep results scoped to the requested directory so large repositories
    // stay bounded.
    statuses.retain(|path, _| path == dir || path.starts_with(dir));
    statuses
}

/// Compact diff preview for a modified file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDiff {
    pub lines: Vec<String>,
    pub truncated: bool,
}

fn run_diff(
    parent: &Path,
    name: &OsStr,
    cached: bool,
    rev: Option<&str>,
    max_bytes: usize,
) -> (Vec<u8>, bool) {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(parent)
        .args(["diff", "--no-color", "--no-ext-diff", "--unified=3"]);
    if cached {
        command.arg("--cached");
    }
    if let Some(rev) = rev {
        command.arg(rev);
    }
    command
        .arg("--")
        .arg(name)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return (Vec::new(), false);
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return (Vec::new(), false);
    };
    let limit = max_bytes.saturating_add(1) as u64;
    let mut bytes = Vec::new();
    let read_ok = stdout.take(limit).read_to_end(&mut bytes).is_ok();
    let truncated = bytes.len() > max_bytes;
    if truncated {
        bytes.truncate(max_bytes);
        let _ = child.kill();
        let _ = child.wait();
        return if read_ok {
            (bytes, true)
        } else {
            (Vec::new(), false)
        };
    }
    match child.wait() {
        Ok(status) if read_ok && status.success() => (bytes, false),
        _ => (Vec::new(), false),
    }
}

/// Produces a bounded git diff for `path`. Returns `None` for clean, untracked,
/// or non-git files or when `git` is unavailable.
pub fn diff_for_path(path: &Path, max_bytes: usize) -> Option<GitDiff> {
    let parent = path.parent()?;
    git_root(parent)?;
    let name = path.file_name()?;
    let (mut bytes, mut truncated) = run_diff(parent, name, false, Some("HEAD"), max_bytes);
    if bytes.is_empty() {
        (bytes, truncated) = run_diff(parent, name, true, None, max_bytes);
    }
    if bytes.is_empty() {
        (bytes, truncated) = run_diff(parent, name, false, None, max_bytes);
    }
    if bytes.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<String> = text.lines().map(ToString::to_string).collect();
    if lines.is_empty() {
        None
    } else {
        Some(GitDiff { lines, truncated })
    }
}

/// Result of a background git status scan, keyed by directory generation.
#[derive(Debug, Clone)]
pub struct GitResult {
    pub generation: u64,
    pub dir: PathBuf,
    pub statuses: HashMap<PathBuf, GitStatus>,
}

struct GitRequest {
    generation: u64,
    dir: PathBuf,
}

/// Generation-cancelled background worker for git status badges.
pub struct GitWorker {
    slot: Arc<Mutex<Option<GitRequest>>>,
    wake_tx: Option<Sender<()>>,
    result_rx: Receiver<GitResult>,
    _result_tx_keepalive: Sender<GitResult>,
    current_generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl GitWorker {
    /// Spawns the git status worker thread.
    pub fn spawn() -> Self {
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let (result_tx, result_rx) = bounded::<GitResult>(8);
        let result_tx_keepalive = result_tx.clone();
        let slot = Arc::new(Mutex::new(None));
        let current_generation = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_slot = Arc::clone(&slot);
        let thread_generation = Arc::clone(&current_generation);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("git-worker".into())
            .spawn(move || {
                worker_loop(
                    wake_rx,
                    thread_slot,
                    result_tx,
                    thread_generation,
                    thread_stop,
                )
            })
            .expect("failed to spawn git worker thread");
        Self {
            slot,
            wake_tx: Some(wake_tx),
            result_rx,
            _result_tx_keepalive: result_tx_keepalive,
            current_generation,
            stop,
            handle: Some(handle),
        }
    }

    /// Queues a git status scan for `dir` tagged with `generation`.
    pub fn request(&self, dir: &Path, generation: u64) -> u64 {
        self.current_generation.store(generation, Ordering::SeqCst);
        {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = Some(GitRequest {
                generation,
                dir: dir.to_path_buf(),
            });
        }
        if let Some(wake_tx) = &self.wake_tx {
            let _ = wake_tx.try_send(());
        }
        generation
    }

    /// Receives completed git status scans.
    pub fn results(&self) -> &Receiver<GitResult> {
        &self.result_rx
    }

    /// Stops the worker thread and waits for it to exit.
    pub fn shutdown(&mut self) {
        if self.handle.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        self.current_generation.fetch_add(1, Ordering::SeqCst);
        {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = None;
        }
        self.wake_tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for GitWorker {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.stop.store(true, Ordering::SeqCst);
            self.wake_tx.take();
            self.handle.take();
        } else {
            self.shutdown();
        }
    }
}

fn worker_loop(
    wake_rx: Receiver<()>,
    slot: Arc<Mutex<Option<GitRequest>>>,
    result_tx: Sender<GitResult>,
    current_generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        loop {
            let request = {
                let mut slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                slot.take()
            };
            let Some(request) = request else {
                break;
            };
            if request.generation != current_generation.load(Ordering::SeqCst) {
                continue;
            }
            let statuses = read_status(&request.dir);
            if request.generation != current_generation.load(Ordering::SeqCst) {
                continue;
            }
            let message = GitResult {
                generation: request.generation,
                dir: request.dir,
                statuses,
            };
            if !send_git_result(&result_tx, message, &stop, &current_generation) {
                return;
            }
        }
        if wake_rx.recv().is_err() {
            break;
        }
    }
}

fn send_git_result(
    result_tx: &Sender<GitResult>,
    mut message: GitResult,
    stop: &AtomicBool,
    current_generation: &AtomicU64,
) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        if message.generation != current_generation.load(Ordering::SeqCst) {
            return true;
        }
        match result_tx.send_timeout(message, Duration::from_millis(25)) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(returned)) => message = returned,
            Err(SendTimeoutError::Disconnected(_)) => return false,
        }
    }
}

/// True when a usable `git` binary is available on `PATH`.
#[cfg(test)]
pub fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn project_root_finds_nearest_marker_and_none_when_absent() {
        let tmp = TempDir::new().unwrap();
        let nested = tmp.path().join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(project_root(&nested), None);

        std::fs::write(tmp.path().join("Cargo.toml"), b"[package]\n").unwrap();
        assert_eq!(project_root(&nested), Some(tmp.path().to_path_buf()));

        let inner = tmp.path().join("a");
        std::fs::write(inner.join("package.json"), b"{}").unwrap();
        assert_eq!(project_root(&nested), Some(inner));
    }

    #[test]
    fn parses_porcelain_status_codes_and_renames() {
        let root = Path::new("/repo");
        let output = b" M src/lib.rs\0?? new file.txt\0A  staged.txt\0UU conflict.txt\0R  renamed.txt\0old.txt\0!! ignored.log\0";
        let statuses = parse_porcelain_status(output, root);
        assert_eq!(
            statuses.get(Path::new("/repo/src/lib.rs")),
            Some(&GitStatus::Modified)
        );
        assert_eq!(
            statuses.get(Path::new("/repo/src")),
            Some(&GitStatus::Modified)
        );
        assert_eq!(
            statuses.get(Path::new("/repo/new file.txt")),
            Some(&GitStatus::Untracked)
        );
        assert_eq!(
            statuses.get(Path::new("/repo/staged.txt")),
            Some(&GitStatus::Added)
        );
        assert_eq!(
            statuses.get(Path::new("/repo/conflict.txt")),
            Some(&GitStatus::Conflicted)
        );
        assert_eq!(
            statuses.get(Path::new("/repo/renamed.txt")),
            Some(&GitStatus::Modified)
        );
        assert!(!statuses.contains_key(Path::new("/repo/ignored.log")));
        assert!(!statuses.contains_key(Path::new("/repo/old.txt")));
    }

    fn run_git(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .is_ok_and(|output| output.status.success())
    }

    #[test]
    fn status_and_diff_work_in_temporary_repo() {
        if !git_available() {
            return;
        }
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        assert!(run_git(&root, &["init", "-q"]));
        assert!(run_git(
            &root,
            &["config", "user.email", "test@example.com"]
        ));
        assert!(run_git(&root, &["config", "user.name", "Test"]));
        std::fs::write(root.join("tracked.txt"), "one\ntwo\n").unwrap();
        assert!(run_git(&root, &["add", "tracked.txt"]));
        assert!(run_git(&root, &["commit", "-qm", "initial"]));

        std::fs::write(root.join("tracked.txt"), "one\nchanged\n").unwrap();
        std::fs::write(root.join("untracked.txt"), "new\n").unwrap();
        let statuses = read_status(&root);
        assert_eq!(
            statuses.get(&root.join("tracked.txt")),
            Some(&GitStatus::Modified)
        );
        assert_eq!(
            statuses.get(&root.join("untracked.txt")),
            Some(&GitStatus::Untracked)
        );

        let diff = diff_for_path(&root.join("tracked.txt"), 4096).expect("diff");
        assert!(diff.lines.iter().any(|line| line == "-two"));
        assert!(diff.lines.iter().any(|line| line == "+changed"));
        assert!(!diff.truncated);
        let bounded = diff_for_path(&root.join("tracked.txt"), 32).expect("bounded diff");
        assert!(bounded.truncated);
        assert!(diff_for_path(&root.join("untracked.txt"), 4096).is_none());
    }

    #[test]
    fn worker_cancels_stale_generation_and_cleans_up() {
        if !git_available() {
            return;
        }
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        assert!(run_git(&root, &["init", "-q"]));
        assert!(run_git(
            &root,
            &["config", "user.email", "test@example.com"]
        ));
        assert!(run_git(&root, &["config", "user.name", "Test"]));
        std::fs::write(root.join("a.txt"), "hello\n").unwrap();
        let mut worker = GitWorker::spawn();
        worker.request(&root, 7);
        let result = worker
            .results()
            .recv_timeout(Duration::from_secs(5))
            .expect("git result");
        assert_eq!(result.generation, 7);
        assert_eq!(
            result.statuses.get(&root.join("a.txt")),
            Some(&GitStatus::Untracked)
        );
        worker.shutdown();
    }
}
