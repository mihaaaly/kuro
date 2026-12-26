//! Incremental filter helpers and the generation-cancelled recursive
//! filename search worker.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};

/// Maximum number of matches collected by one search.
pub const SEARCH_RESULT_CAP: usize = 1000;
/// Number of matches streamed per update.
pub const SEARCH_BATCH_SIZE: usize = 32;
/// Maximum buffered search updates before the worker applies backpressure.
pub const SEARCH_CHANNEL_CAPACITY: usize = 8;

/// A single recursive-search match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

/// Streaming update produced by the search worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchUpdate {
    pub generation: u64,
    pub matches: Vec<SearchMatch>,
    pub done: bool,
    pub truncated: bool,
    pub error: Option<String>,
}

struct SearchRequest {
    generation: u64,
    root: PathBuf,
    query: String,
}

type Walk = dyn Fn(&Path, &str, u64, &AtomicU64, &AtomicBool, &Sender<SearchUpdate>) -> Result<(), String>
    + Send
    + Sync
    + 'static;

/// Handle to the background recursive-search worker.
pub struct SearchWorker {
    slot: Arc<Mutex<Option<SearchRequest>>>,
    wake_tx: Option<Sender<()>>,
    results_rx: Receiver<SearchUpdate>,
    _results_tx_keepalive: Sender<SearchUpdate>,
    current_generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl SearchWorker {
    /// Spawns a search worker using the real filesystem walker.
    pub fn spawn() -> Self {
        Self::spawn_with_walker(Arc::new(default_walk))
    }

    fn spawn_with_walker(walk: Arc<Walk>) -> Self {
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let (results_tx, results_rx) = bounded::<SearchUpdate>(SEARCH_CHANNEL_CAPACITY);
        let keepalive = results_tx.clone();
        let slot = Arc::new(Mutex::new(None));
        let current_generation = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_slot = Arc::clone(&slot);
        let thread_generation = Arc::clone(&current_generation);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("search-worker".into())
            .spawn(move || {
                worker_loop(
                    &walk,
                    &wake_rx,
                    &thread_slot,
                    &results_tx,
                    &thread_generation,
                    &thread_stop,
                );
            })
            .expect("failed to spawn search worker thread");

        Self {
            slot,
            wake_tx: Some(wake_tx),
            results_rx,
            _results_tx_keepalive: keepalive,
            current_generation,
            stop,
            handle: Some(handle),
        }
    }

    /// Starts a new search, cancelling any in-flight or pending search, and
    /// returns its generation ID.
    pub fn request(&self, root: &Path, query: &str) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(SearchRequest {
                generation,
                root: root.to_path_buf(),
                query: query.to_string(),
            });
        }
        if let Some(wake_tx) = &self.wake_tx {
            let _ = wake_tx.try_send(());
        }
        generation
    }

    /// Cancels any pending or in-flight search without starting a new one.
    pub fn cancel(&self) {
        self.current_generation.fetch_add(1, Ordering::SeqCst);
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = None;
    }

    /// Channel on which streaming search updates arrive.
    pub fn results(&self) -> &Receiver<SearchUpdate> {
        &self.results_rx
    }

    /// Stops the worker thread and waits for it to exit.
    pub fn shutdown(&mut self) {
        if self.handle.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = None;
        }
        self.wake_tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SearchWorker {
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
    walk: &Arc<Walk>,
    wake_rx: &Receiver<()>,
    slot: &Arc<Mutex<Option<SearchRequest>>>,
    results_tx: &Sender<SearchUpdate>,
    current_generation: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let request = {
                let mut slot = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.take()
            };
            let Some(request) = request else {
                break;
            };
            if request.generation != current_generation.load(Ordering::SeqCst) {
                continue;
            }
            let result = walk(
                &request.root,
                &request.query,
                request.generation,
                current_generation,
                stop,
                results_tx,
            );
            if let Err(error) = result
                && request.generation == current_generation.load(Ordering::SeqCst)
            {
                let _ = send_search_update(
                    results_tx,
                    SearchUpdate {
                        generation: request.generation,
                        matches: Vec::new(),
                        done: true,
                        truncated: false,
                        error: Some(error),
                    },
                    current_generation,
                    stop,
                );
            }
        }
        if wake_rx.recv().is_err() {
            break;
        }
    }
}

fn default_walk(
    root: &Path,
    query: &str,
    generation: u64,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
    results_tx: &Sender<SearchUpdate>,
) -> Result<(), String> {
    let query_lower = query.to_lowercase();
    let skip_git = !query_lower.contains(".git");
    let mut queue = VecDeque::from([root.to_path_buf()]);
    let mut batch = Vec::new();
    let mut total = 0usize;
    let mut truncated = false;

    while let Some(dir) = queue.pop_front() {
        if cancelled(generation, current_generation, stop) {
            return Ok(());
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                if dir == root {
                    return Err(err.to_string());
                }
                continue;
            }
        };
        for entry in entries {
            if cancelled(generation, current_generation, stop) {
                return Ok(());
            }
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = file_type.is_dir();
            if is_dir && skip_git && name == ".git" {
                continue;
            }
            if is_dir || file_type.is_file() || file_type.is_symlink() {
                let path = entry.path();
                if name.to_lowercase().contains(&query_lower) {
                    batch.push(SearchMatch {
                        path: path.clone(),
                        name,
                        is_dir,
                    });
                    total += 1;
                    if total >= SEARCH_RESULT_CAP {
                        truncated = true;
                        break;
                    }
                }
                if is_dir {
                    queue.push_back(path);
                }
            }
            if batch.len() >= SEARCH_BATCH_SIZE {
                let update = SearchUpdate {
                    generation,
                    matches: std::mem::take(&mut batch),
                    done: false,
                    truncated: false,
                    error: None,
                };
                if !send_search_update(results_tx, update, current_generation, stop) {
                    return Ok(());
                }
            }
        }
        if truncated {
            break;
        }
    }

    let update = SearchUpdate {
        generation,
        matches: batch,
        done: true,
        truncated,
        error: None,
    };
    let _ = send_search_update(results_tx, update, current_generation, stop);
    Ok(())
}

fn cancelled(generation: u64, current_generation: &AtomicU64, stop: &AtomicBool) -> bool {
    stop.load(Ordering::SeqCst) || generation != current_generation.load(Ordering::SeqCst)
}

fn send_search_update(
    tx: &Sender<SearchUpdate>,
    mut update: SearchUpdate,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
) -> bool {
    loop {
        if cancelled(update.generation, current_generation, stop) {
            return false;
        }
        match tx.send_timeout(update, Duration::from_millis(25)) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(returned)) => update = returned,
            Err(SendTimeoutError::Disconnected(_)) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    use tempfile::TempDir;

    fn recv_until_done(worker: &SearchWorker, generation: u64) -> Vec<SearchMatch> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut matches = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let update = worker
                .results()
                .recv_timeout(remaining)
                .expect("search update should arrive");
            if update.generation != generation {
                continue;
            }
            assert!(update.error.is_none());
            matches.extend(update.matches);
            if update.done {
                return matches;
            }
        }
    }

    #[test]
    fn finds_nested_matches_and_streams_done() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("alpha/inner")).unwrap();
        fs::write(tmp.path().join("beta.txt"), b"x").unwrap();
        fs::write(tmp.path().join("alpha/needle_a.txt"), b"x").unwrap();
        fs::write(tmp.path().join("alpha/inner/NEEDLE_b.rs"), b"x").unwrap();

        let worker = SearchWorker::spawn();
        let generation = worker.request(tmp.path(), "needle");
        let mut matches = recv_until_done(&worker, generation);
        matches.sort_by(|a, b| a.path.cmp(&b.path));
        let names: Vec<&str> = matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["NEEDLE_b.rs", "needle_a.txt"]);
    }

    #[test]
    fn bfs_surfaces_shallow_matches_and_skips_git_dir() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join(".git/objects")).unwrap();
        fs::write(tmp.path().join(".git/objects/needle_git.txt"), b"x").unwrap();
        fs::create_dir_all(tmp.path().join("deep/sub")).unwrap();
        fs::write(tmp.path().join("deep/sub/needle_deep.txt"), b"x").unwrap();
        fs::write(tmp.path().join("needle_root.txt"), b"x").unwrap();

        let worker = SearchWorker::spawn();
        let generation = worker.request(tmp.path(), "needle");
        let matches = recv_until_done(&worker, generation);
        let names: Vec<&str> = matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["needle_root.txt", "needle_deep.txt"]);
    }

    #[test]
    fn missing_root_reports_error() {
        let tmp = TempDir::new().unwrap();
        let worker = SearchWorker::spawn();
        let generation = worker.request(&tmp.path().join("missing"), "x");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let update = worker
                .results()
                .recv_timeout(remaining)
                .expect("error update should arrive");
            if update.generation == generation {
                assert!(update.done);
                assert!(update.error.is_some());
                break;
            }
        }
    }

    #[test]
    fn cancelling_drops_in_flight_updates() {
        let walk = Arc::new(
            |_root: &Path,
             _query: &str,
             generation: u64,
             current: &AtomicU64,
             stop: &AtomicBool,
             tx: &Sender<SearchUpdate>| {
                for index in 0..100 {
                    if cancelled(generation, current, stop) {
                        return Ok(());
                    }
                    let update = SearchUpdate {
                        generation,
                        matches: vec![SearchMatch {
                            path: PathBuf::from(format!("/tmp/{index}")),
                            name: format!("{index}"),
                            is_dir: false,
                        }],
                        done: false,
                        truncated: false,
                        error: None,
                    };
                    if !send_search_update(tx, update, current, stop) {
                        return Ok(());
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            },
        );
        let worker = SearchWorker::spawn_with_walker(walk);
        let first = worker.request(Path::new("/tmp"), "x");
        let second = worker.request(Path::new("/tmp"), "y");
        assert!(second > first);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let update = worker
                .results()
                .recv_timeout(remaining)
                .expect("update should arrive");
            assert_ne!(
                update.generation, first,
                "stale search updates must be dropped"
            );
            if update.generation == second {
                break;
            }
        }
    }
}
