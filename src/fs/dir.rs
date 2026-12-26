//! Generation-cancelled asynchronous directory reader worker.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};

use super::{DirListing, normalize_path, read_dir_detailed_options};

/// Maximum number of results buffered before the worker applies backpressure.
pub const DIR_RESULT_CAPACITY: usize = 8;
/// Number of concurrent directory readers. A second reader lets navigation
/// leave a slow or stalled mount without waiting for the in-flight read.
pub const DIR_WORKER_THREADS: usize = 2;

/// Result of a directory read, tagged with its generation.
#[derive(Debug)]
pub struct DirResult {
    pub generation: u64,
    pub path: PathBuf,
    pub show_hidden: bool,
    pub listing: Result<DirListing, String>,
}

struct DirRequest {
    generation: u64,
    path: PathBuf,
    show_hidden: bool,
}

type DirReader = dyn Fn(&Path, bool) -> Result<DirListing, String> + Send + Sync + 'static;

/// Handle to the directory worker thread.
pub struct DirectoryWorker {
    slot: Arc<Mutex<Option<DirRequest>>>,
    wake_tx: Option<Sender<()>>,
    result_rx: Receiver<DirResult>,
    _result_tx_keepalive: Sender<DirResult>,
    current_generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    handles: Vec<JoinHandle<()>>,
}

impl DirectoryWorker {
    /// Spawns a directory worker using the real filesystem reader.
    #[allow(dead_code)]
    pub fn spawn() -> Self {
        Self::spawn_with_follow_symlinks(true)
    }

    /// Spawns a directory worker that optionally follows symlink metadata.
    pub fn spawn_with_follow_symlinks(follow_symlinks: bool) -> Self {
        let reader: Arc<DirReader> = Arc::new(move |path: &Path, show_hidden: bool| {
            default_reader_options(path, show_hidden, follow_symlinks)
        });
        Self::spawn_with_reader(&reader)
    }

    fn spawn_with_reader(reader: &Arc<DirReader>) -> Self {
        let (wake_tx, wake_rx) = bounded::<()>(DIR_WORKER_THREADS);
        let (result_tx, result_rx) = bounded::<DirResult>(DIR_RESULT_CAPACITY);
        let result_tx_keepalive = result_tx.clone();
        let slot = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let current_generation = Arc::new(AtomicU64::new(0));

        let mut handles = Vec::with_capacity(DIR_WORKER_THREADS);
        for index in 0..DIR_WORKER_THREADS {
            let thread_reader = Arc::clone(reader);
            let thread_wake = wake_rx.clone();
            let thread_slot = Arc::clone(&slot);
            let thread_result = result_tx.clone();
            let thread_stop = Arc::clone(&stop);
            let thread_generation = Arc::clone(&current_generation);
            let handle = thread::Builder::new()
                .name(format!("dir-worker-{index}"))
                .spawn(move || {
                    worker_loop(
                        &thread_reader,
                        &thread_wake,
                        &thread_slot,
                        &thread_result,
                        &thread_generation,
                        &thread_stop,
                    );
                })
                .expect("failed to spawn directory worker thread");
            handles.push(handle);
        }

        Self {
            slot,
            wake_tx: Some(wake_tx),
            result_rx,
            _result_tx_keepalive: result_tx_keepalive,
            current_generation,
            stop,
            handles,
        }
    }

    /// Queues a directory read, superseding any pending request, and returns
    /// its generation ID.
    pub fn request(&self, path: &Path, show_hidden: bool) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(DirRequest {
                generation,
                path: path.to_path_buf(),
                show_hidden,
            });
        }
        if let Some(wake_tx) = &self.wake_tx {
            let _ = wake_tx.try_send(());
        }
        generation
    }

    /// Receives completed snapshots.
    pub fn results(&self) -> &Receiver<DirResult> {
        &self.result_rx
    }

    /// Stops the worker threads and waits for them to exit.
    pub fn shutdown(&mut self) {
        if self.handles.is_empty() {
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
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for DirectoryWorker {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.stop.store(true, Ordering::SeqCst);
            self.wake_tx.take();
            self.handles.clear();
        } else {
            self.shutdown();
        }
    }
}

fn default_reader_options(
    path: &Path,
    show_hidden: bool,
    follow_symlinks: bool,
) -> Result<DirListing, String> {
    let detail = read_dir_detailed_options(path, show_hidden, follow_symlinks)
        .map_err(|err| err.to_string())?;
    let parent_entries = path
        .parent()
        .and_then(|parent| read_dir_detailed_options(parent, show_hidden, follow_symlinks).ok())
        .map(|listing| listing.entries)
        .unwrap_or_default();
    Ok(DirListing {
        entries: detail.entries,
        parent_entries,
        unreadable_entries: detail.unreadable_entries,
        first_error: detail.first_error,
    })
}

fn worker_loop(
    reader: &Arc<DirReader>,
    wake_rx: &Receiver<()>,
    slot: &Arc<Mutex<Option<DirRequest>>>,
    result_tx: &Sender<DirResult>,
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
            let path = normalize_path(&request.path);
            if request.generation != current_generation.load(Ordering::SeqCst) {
                continue;
            }
            let listing = reader(&path, request.show_hidden);
            if request.generation != current_generation.load(Ordering::SeqCst) {
                continue;
            }
            let message = DirResult {
                generation: request.generation,
                path,
                show_hidden: request.show_hidden,
                listing,
            };
            if !send_dir_result(result_tx, message, stop, current_generation) {
                return;
            }
        }
        if wake_rx.recv().is_err() {
            break;
        }
    }
}

fn send_dir_result(
    result_tx: &Sender<DirResult>,
    mut message: DirResult,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::sync::atomic::AtomicUsize;

    use crate::fs::FileEntry;

    fn listing_with(name: &str) -> DirListing {
        DirListing {
            entries: vec![FileEntry {
                name: name.to_string(),
                path: PathBuf::from("/tmp/kuro-test").join(name),
                is_dir: false,
                size: 0,
                mode: 0o644,
                is_symlink: false,
                is_special: false,
                mtime: 0,
            }],
            parent_entries: Vec::new(),
            unreadable_entries: 0,
            first_error: None,
        }
    }

    #[test]
    fn stale_in_flight_and_queued_results_are_dropped() {
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let reader: Arc<DirReader> = Arc::new(move |path: &Path, _show_hidden: bool| {
            let name = path
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or("unknown");
            if name == "gated" {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            }
            Ok(listing_with(name))
        });
        let worker = DirectoryWorker::spawn_with_reader(&reader);

        let stale_gen = worker.request(Path::new("/tmp/kuro-test/gated"), false);
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker should start the gated read");

        let queued_gen = worker.request(Path::new("/tmp/kuro-test/queued"), false);
        let latest_gen = worker.request(Path::new("/tmp/kuro-test/latest"), false);
        assert!(stale_gen < queued_gen && queued_gen < latest_gen);

        release_tx.send(()).unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut seen_latest = false;
        while !seen_latest {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let result = worker
                .results()
                .recv_timeout(remaining)
                .expect("latest result should arrive");
            assert_ne!(result.generation, stale_gen, "stale read must be dropped");
            if result.generation == latest_gen {
                assert_eq!(result.path, PathBuf::from("/tmp/kuro-test/latest"));
                assert!(matches!(
                    &result.listing,
                    Ok(listing) if listing.entries[0].name == "latest"
                ));
                seen_latest = true;
            }
        }
        while let Ok(result) = worker.results().recv_timeout(Duration::from_millis(100)) {
            assert_ne!(result.generation, stale_gen);
        }
    }

    #[test]
    fn newer_request_is_served_while_slow_read_is_stuck() {
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let reader: Arc<DirReader> = Arc::new(move |path: &Path, _show_hidden: bool| {
            let name = path
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or("unknown");
            if name == "slow" {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            }
            Ok(listing_with(name))
        });
        let worker = DirectoryWorker::spawn_with_reader(&reader);

        worker.request(Path::new("/tmp/kuro-test/slow"), false);
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker should start the slow read");

        let fast_gen = worker.request(Path::new("/tmp/kuro-test/fast"), false);
        let received = worker.results().recv_timeout(Duration::from_secs(2));
        release_tx.send(()).unwrap();
        let result = received.expect("newer request must not wait for the stuck read");
        assert_eq!(result.generation, fast_gen);
        assert!(matches!(
            &result.listing,
            Ok(listing) if listing.entries[0].name == "fast"
        ));
    }

    #[test]
    fn errors_are_delivered_as_results() {
        let reader: Arc<DirReader> =
            Arc::new(|_path: &Path, _show_hidden: bool| Err("permission denied".to_string()));
        let worker = DirectoryWorker::spawn_with_reader(&reader);
        let generation = worker.request(Path::new("/tmp/kuro-test"), true);
        let result = worker
            .results()
            .recv_timeout(Duration::from_secs(5))
            .expect("error result should arrive");
        assert_eq!(result.generation, generation);
        assert!(result.show_hidden);
        assert_eq!(result.listing.unwrap_err(), "permission denied");
    }

    #[test]
    fn rapid_requests_coalesce_to_latest() {
        let calls = Arc::new(AtomicUsize::new(0));
        let reader_calls = Arc::clone(&calls);
        let reader: Arc<DirReader> = Arc::new(move |path: &Path, _show_hidden: bool| {
            reader_calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            let name = path
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or("unknown");
            Ok(listing_with(name))
        });
        let worker = DirectoryWorker::spawn_with_reader(&reader);
        let mut latest = 0;
        for index in 0..50 {
            latest = worker.request(
                &PathBuf::from("/tmp/kuro-test").join(format!("dir_{index}")),
                false,
            );
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let result = worker
                .results()
                .recv_timeout(remaining)
                .expect("latest result should arrive");
            if result.generation == latest {
                break;
            }
        }
        assert!(calls.load(Ordering::SeqCst) < 50);
    }
}
