//! Generation-cancelled background worker for recursive apparent directory sizes.
//!
//! Walks directory trees on one filesystem (`st_dev`), does not follow symlinks,
//! counts hard links once per walk by `(dev, ino)`, and caps each walk by entry
//! count and wall-clock duration so huge trees never stall or spin the CPU.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};

/// Default maximum entries visited per directory walk.
pub const DEFAULT_MAX_ENTRIES: usize = 200_000;
/// Default wall-clock budget per directory walk.
pub const DEFAULT_MAX_DURATION: Duration = Duration::from_secs(2);
/// Maximum cached `(path, mtime)` directory size entries.
pub const DIR_SIZE_CACHE_CAPACITY: usize = 512;
/// Bounded result channel capacity.
pub const DIR_SIZE_CHANNEL_CAPACITY: usize = 32;

/// Entry-count and wall-clock bounds for one directory walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirSizeBounds {
    pub max_entries: usize,
    pub max_duration: Duration,
}

impl Default for DirSizeBounds {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_duration: DEFAULT_MAX_DURATION,
        }
    }
}

/// Computed apparent size for a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirSizeValue {
    pub bytes: u64,
    /// True when the walk hit `max_entries` or `max_duration`.
    pub partial: bool,
}

/// Streaming result produced by [`DirSizeWorker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirSizeUpdate {
    pub generation: u64,
    pub path: PathBuf,
    pub mtime: i64,
    pub value: DirSizeValue,
}

struct DirSizeRequest {
    generation: u64,
    targets: Vec<(PathBuf, i64)>,
}

/// Formats a byte count compactly for the list size column (e.g. `512B`, `1.2K`,
/// `1.2G+` when `partial` is true).
#[allow(clippy::cast_precision_loss)]
pub fn format_compact_size(bytes: u64, partial: bool) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let suffix = if partial { "+" } else { "" };
    if bytes < 1024 {
        return format!("{bytes}B{suffix}");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0}{}{suffix}", UNITS[unit])
    } else {
        format!("{value:.1}{}{suffix}", UNITS[unit])
    }
}

/// Handle to the background directory-size worker.
pub struct DirSizeWorker {
    slot: Arc<Mutex<Option<DirSizeRequest>>>,
    wake_tx: Option<Sender<()>>,
    results_rx: Receiver<DirSizeUpdate>,
    _results_tx_keepalive: Sender<DirSizeUpdate>,
    current_generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl DirSizeWorker {
    /// Spawns a directory-size worker with the default bounds (200k entries, 2 s).
    pub fn spawn() -> Self {
        Self::spawn_with_bounds(DirSizeBounds::default())
    }

    /// Spawns a directory-size worker with explicit per-directory bounds.
    pub fn spawn_with_bounds(bounds: DirSizeBounds) -> Self {
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let (results_tx, results_rx) = bounded::<DirSizeUpdate>(DIR_SIZE_CHANNEL_CAPACITY);
        let keepalive = results_tx.clone();
        let slot = Arc::new(Mutex::new(None));
        let current_generation = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_slot = Arc::clone(&slot);
        let thread_generation = Arc::clone(&current_generation);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("dir-size-worker".into())
            .spawn(move || {
                worker_loop(
                    bounds,
                    &wake_rx,
                    &thread_slot,
                    &results_tx,
                    &thread_generation,
                    &thread_stop,
                );
            })
            .expect("failed to spawn dir-size worker thread");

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

    /// Schedules a new batch of `(path, mtime)` directories to measure,
    /// cancelling any in-flight work.
    pub fn request(&self, targets: Vec<(PathBuf, i64)>) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(DirSizeRequest {
                generation,
                targets,
            });
        }
        if let Some(wake_tx) = &self.wake_tx {
            let _ = wake_tx.try_send(());
        }
        generation
    }

    /// Cancels any pending or in-flight measurement without starting a new one.
    pub fn cancel(&self) {
        self.current_generation.fetch_add(1, Ordering::SeqCst);
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = None;
    }

    /// Channel on which computed directory sizes arrive.
    pub fn results(&self) -> &Receiver<DirSizeUpdate> {
        &self.results_rx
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
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = None;
        }
        self.wake_tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for DirSizeWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn is_cancelled(generation: u64, current_generation: &AtomicU64, stop: &AtomicBool) -> bool {
    stop.load(Ordering::Relaxed) || current_generation.load(Ordering::Relaxed) != generation
}

fn send_update(
    tx: &Sender<DirSizeUpdate>,
    mut update: DirSizeUpdate,
    generation: u64,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
) -> bool {
    loop {
        if is_cancelled(generation, current_generation, stop) {
            return false;
        }
        match tx.send_timeout(update, Duration::from_millis(50)) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(returned)) => update = returned,
            Err(SendTimeoutError::Disconnected(_)) => return false,
        }
    }
}

fn worker_loop(
    bounds: DirSizeBounds,
    wake_rx: &Receiver<()>,
    slot: &Mutex<Option<DirSizeRequest>>,
    results_tx: &Sender<DirSizeUpdate>,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
) {
    while wake_rx.recv().is_ok() {
        loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let request = {
                let mut guard = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.take()
            };
            let Some(request) = request else {
                break;
            };
            if is_cancelled(request.generation, current_generation, stop) {
                continue;
            }
            for (path, mtime) in request.targets {
                if is_cancelled(request.generation, current_generation, stop) {
                    break;
                }
                let Some(value) = measure_dir_apparent_size(
                    &path,
                    bounds,
                    request.generation,
                    current_generation,
                    stop,
                ) else {
                    break;
                };
                let update = DirSizeUpdate {
                    generation: request.generation,
                    path,
                    mtime,
                    value,
                };
                if !send_update(
                    results_tx,
                    update,
                    request.generation,
                    current_generation,
                    stop,
                ) {
                    break;
                }
            }
        }
    }
}

/// Computes the recursive apparent size (sum of `st_size`) of `root` on its own
/// filesystem without following symlinks and counting hard links once per walk
/// by `(dev, ino)`. Returns `None` if cancelled mid-walk.
pub fn measure_dir_apparent_size(
    root: &Path,
    bounds: DirSizeBounds,
    generation: u64,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
) -> Option<DirSizeValue> {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return Some(DirSizeValue {
            bytes: 0,
            partial: false,
        });
    };
    if !root_meta.file_type().is_dir() {
        return Some(DirSizeValue {
            bytes: root_meta.len(),
            partial: false,
        });
    }
    let root_dev = root_meta.dev();
    let started = Instant::now();
    let mut stack = vec![root.to_path_buf()];
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
    let mut total: u64 = 0;
    let mut entries_seen: usize = 0;
    let mut partial = false;

    while let Some(dir) = stack.pop() {
        if is_cancelled(generation, current_generation, stop) {
            return None;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read_dir {
            if entries_seen.is_multiple_of(64) {
                if is_cancelled(generation, current_generation, stop) {
                    return None;
                }
                if started.elapsed() >= bounds.max_duration {
                    partial = true;
                    break;
                }
            }
            if entries_seen >= bounds.max_entries {
                partial = true;
                break;
            }
            let Ok(entry) = item else {
                continue;
            };
            entries_seen += 1;
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.dev() != root_dev {
                continue;
            }
            let ft = meta.file_type();
            if ft.is_symlink() {
                total = total.saturating_add(meta.len());
            } else if ft.is_dir() {
                stack.push(path);
            } else if meta.nlink() <= 1 || seen_inodes.insert((meta.dev(), meta.ino())) {
                total = total.saturating_add(meta.len());
            }
        }
        if partial {
            break;
        }
    }

    Some(DirSizeValue {
        bytes: total,
        partial,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    fn measure_uncancelled(path: &Path, bounds: DirSizeBounds) -> DirSizeValue {
        let generation = AtomicU64::new(1);
        let stop = AtomicBool::new(false);
        measure_dir_apparent_size(path, bounds, 1, &generation, &stop).unwrap()
    }

    #[test]
    fn nested_tree_totals_apparent_bytes() {
        let tmp = TempDir::new().unwrap();
        let sub = tmp.path().join("a").join("b");
        fs::create_dir_all(&sub).unwrap();
        fs::write(tmp.path().join("root.bin"), vec![0u8; 100]).unwrap();
        fs::write(tmp.path().join("a").join("mid.bin"), vec![0u8; 250]).unwrap();
        fs::write(sub.join("leaf.bin"), vec![0u8; 50]).unwrap();

        let value = measure_uncancelled(tmp.path(), DirSizeBounds::default());
        assert_eq!(
            value,
            DirSizeValue {
                bytes: 400,
                partial: false
            }
        );
    }

    #[test]
    fn symlinks_are_not_followed() {
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("huge.bin"), vec![0u8; 100_000]).unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("small.bin"), vec![0u8; 10]).unwrap();
        let link = dir.join("ext_link");
        symlink(outside.path(), &link).unwrap();
        let link_len = fs::symlink_metadata(&link).unwrap().len();

        let value = measure_uncancelled(&dir, DirSizeBounds::default());
        assert_eq!(value.bytes, 10 + link_len);
        assert!(!value.partial);
    }

    #[test]
    fn hard_links_are_counted_once_per_walk() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        fs::write(&a, vec![0u8; 4096]).unwrap();
        fs::hard_link(&a, &b).unwrap();

        let value = measure_uncancelled(&dir, DirSizeBounds::default());
        assert_eq!(
            value,
            DirSizeValue {
                bytes: 4096,
                partial: false
            }
        );
    }

    #[test]
    fn hitting_entry_bound_marks_result_partial() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("many");
        fs::create_dir(&dir).unwrap();
        for i in 0..20 {
            fs::write(dir.join(format!("f{i}.txt")), vec![0u8; 10]).unwrap();
        }
        let bounds = DirSizeBounds {
            max_entries: 5,
            max_duration: Duration::from_secs(5),
        };
        let value = measure_uncancelled(&dir, bounds);
        assert!(value.partial);
        assert_eq!(value.bytes, 50);
    }

    #[test]
    fn worker_cancels_stale_generation_on_new_request() {
        let tmp = TempDir::new().unwrap();
        let d1 = tmp.path().join("d1");
        let d2 = tmp.path().join("d2");
        fs::create_dir(&d1).unwrap();
        fs::create_dir(&d2).unwrap();
        fs::write(d1.join("a.bin"), vec![0u8; 123]).unwrap();
        fs::write(d2.join("b.bin"), vec![0u8; 456]).unwrap();

        let mut worker = DirSizeWorker::spawn();
        let _gen1 = worker.request(vec![(d1.clone(), 1)]);
        let gen2 = worker.request(vec![(d2.clone(), 2)]);

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_gen2 = None;
        while Instant::now() < deadline {
            if let Ok(update) = worker.results().recv_timeout(Duration::from_millis(50))
                && update.generation == gen2
            {
                saw_gen2 = Some(update);
                break;
            }
        }
        let update = saw_gen2.expect("expected gen2 dir size update");
        assert_eq!(update.path, d2);
        assert_eq!(update.value.bytes, 456);
        assert!(!update.value.partial);
        worker.shutdown();
    }

    #[test]
    fn compact_size_formats_units_and_partial_suffix() {
        assert_eq!(format_compact_size(0, false), "0B");
        assert_eq!(format_compact_size(512, false), "512B");
        assert_eq!(format_compact_size(1536, false), "1.5K");
        assert_eq!(format_compact_size(1536, true), "1.5K+");
        assert_eq!(format_compact_size(2 * 1024 * 1024, false), "2.0M");
    }
}
