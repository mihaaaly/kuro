//! Debounced filesystem watcher running off the UI thread.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Select, Sender, bounded};
use notify::{Config, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

/// Quiet period after the last raw event before a refresh is emitted.
pub const DEBOUNCE_DELAY: Duration = Duration::from_millis(80);

/// Debounced notification that the watched directories or their contents
/// changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsChange;

/// Pure time-based trailing debouncer, unit-testable with injected instants.
#[derive(Debug, Clone)]
pub struct Debouncer {
    delay: Duration,
    deadline: Option<Instant>,
}

impl Debouncer {
    pub fn new(delay: Duration) -> Self {
        Self {
            delay,
            deadline: None,
        }
    }

    /// Records an event at `now`, pushing the deadline out by the delay.
    pub fn note(&mut self, now: Instant) {
        self.deadline = Some(now + self.delay);
    }

    /// Deadline at which a quiet period will complete, if an event is pending.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Returns true exactly once when the pending quiet period has elapsed.
    pub fn take_if_due(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.deadline = None;
            true
        } else {
            false
        }
    }
}

struct WatchRoots {
    current: PathBuf,
    parent: Option<PathBuf>,
    ack: Option<Sender<()>>,
}

/// Handle to the background filesystem watcher thread.
pub struct FsWatcher {
    roots_slot: Arc<Mutex<Option<WatchRoots>>>,
    wake_tx: Option<Sender<()>>,
    updates_rx: Receiver<FsChange>,
    _updates_tx_keepalive: Sender<FsChange>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FsWatcher {
    /// Spawns the watcher thread. Watch registration failures are non-fatal:
    /// the application simply will not receive automatic refresh events.
    pub fn spawn() -> Self {
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let (updates_tx, updates_rx) = bounded::<FsChange>(4);
        let _updates_tx_keepalive = updates_tx.clone();
        let roots_slot = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_slot = Arc::clone(&roots_slot);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("fs-watcher".into())
            .spawn(move || watcher_loop(&thread_slot, &wake_rx, &updates_tx, &thread_stop))
            .ok();

        Self {
            roots_slot,
            wake_tx: Some(wake_tx),
            updates_rx,
            _updates_tx_keepalive,
            stop,
            handle,
        }
    }

    /// Updates the watched directories (current listing and its parent).
    pub fn set_roots(&self, current: &Path, parent: Option<&Path>) {
        self.send_roots(current, parent, None);
    }

    /// Channel on which debounced change notifications arrive.
    pub fn updates(&self) -> &Receiver<FsChange> {
        &self.updates_rx
    }

    fn send_roots(&self, current: &Path, parent: Option<&Path>, ack: Option<Sender<()>>) {
        {
            let mut slot = self
                .roots_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(WatchRoots {
                current: current.to_path_buf(),
                parent: parent.map(Path::to_path_buf),
                ack,
            });
        }
        if let Some(wake_tx) = &self.wake_tx {
            let _ = wake_tx.try_send(());
        }
    }

    #[cfg(test)]
    fn set_roots_sync(&self, current: &Path, parent: Option<&Path>) {
        let (ack_tx, ack_rx) = bounded(1);
        self.send_roots(current, parent, Some(ack_tx));
        ack_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("watcher should acknowledge root update");
    }

    /// Stops the watcher thread and waits for it to exit.
    pub fn shutdown(&mut self) {
        if self.handle.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        {
            let mut slot = self
                .roots_slot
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

impl Drop for FsWatcher {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.stop.store(true, Ordering::SeqCst);
            self.wake_tx.take();
            if let Some(handle) = self.handle.take() {
                drop(handle);
            }
        } else {
            self.shutdown();
        }
    }
}

fn watcher_loop(
    roots_slot: &Arc<Mutex<Option<WatchRoots>>>,
    wake_rx: &Receiver<()>,
    updates_tx: &Sender<FsChange>,
    stop: &Arc<AtomicBool>,
) {
    let (raw_tx, raw_rx) = bounded::<()>(64);
    // Only content/name/attribute changes matter; access events (triggered by
    // kuro's own preview reads) would otherwise cause an endless refresh loop.
    // Watcher errors (e.g. queue overflows) still request a refresh.
    let callback = move |result: notify::Result<Event>| {
        if let Ok(event) = &result
            && matches!(event.kind, EventKind::Access(_))
        {
            return;
        }
        let _ = raw_tx.try_send(());
    };
    let config = Config::default().with_event_kinds(EventKindMask::CORE);
    let mut watcher: Option<RecommendedWatcher> = RecommendedWatcher::new(callback, config).ok();
    let mut watched: Vec<PathBuf> = Vec::new();
    let mut debouncer = Debouncer::new(DEBOUNCE_DELAY);
    let mut raw_connected = true;

    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }

        let roots = {
            let mut slot = roots_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.take()
        };
        if let Some(roots) = roots {
            update_watches(&mut watcher, &mut watched, &roots);
        }

        let now = Instant::now();
        if debouncer.take_if_due(now) && updates_tx.try_send(FsChange).is_err() {
            // Receiver dropped or full (a change notification is already
            // queued); either way there is nothing more to do for this batch.
        }

        let mut selector = Select::new();
        let wake_index = selector.recv(wake_rx);
        let raw_index = raw_connected.then(|| selector.recv(&raw_rx));

        let selected = match debouncer.deadline() {
            Some(deadline) if deadline <= Instant::now() => continue,
            Some(deadline) => selector.select_deadline(deadline).ok(),
            None => Some(selector.select()),
        };

        let Some(operation) = selected else {
            continue;
        };
        if operation.index() == wake_index {
            if operation.recv(wake_rx).is_err() {
                break;
            }
            continue;
        }
        if raw_index == Some(operation.index()) {
            match operation.recv(&raw_rx) {
                Ok(()) => debouncer.note(Instant::now()),
                Err(_) => raw_connected = false,
            }
        }
    }
}

fn update_watches(
    watcher: &mut Option<RecommendedWatcher>,
    watched: &mut Vec<PathBuf>,
    roots: &WatchRoots,
) {
    if let Some(watcher) = watcher.as_mut() {
        for path in watched.drain(..) {
            let _ = watcher.unwatch(&path);
        }
        let mut candidates = vec![roots.current.clone()];
        if let Some(parent) = &roots.parent
            && parent != &roots.current
        {
            candidates.push(parent.clone());
        }
        for path in candidates {
            if watcher.watch(&path, RecursiveMode::NonRecursive).is_ok() {
                watched.push(path);
            }
        }
    }
    if let Some(ack) = &roots.ack {
        let _ = ack.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn debouncer_fires_once_after_quiet_period() {
        let start = Instant::now();
        let mut debouncer = Debouncer::new(Duration::from_millis(100));
        assert_eq!(debouncer.deadline(), None);
        assert!(!debouncer.take_if_due(start));

        debouncer.note(start);
        assert_eq!(
            debouncer.deadline(),
            Some(start + Duration::from_millis(100))
        );
        assert!(!debouncer.take_if_due(start + Duration::from_millis(99)));

        debouncer.note(start + Duration::from_millis(50));
        assert_eq!(
            debouncer.deadline(),
            Some(start + Duration::from_millis(150))
        );
        assert!(!debouncer.take_if_due(start + Duration::from_millis(149)));
        assert!(debouncer.take_if_due(start + Duration::from_millis(150)));
        assert!(!debouncer.take_if_due(start + Duration::from_millis(1000)));
        assert_eq!(debouncer.deadline(), None);
    }

    #[test]
    fn debouncer_coalesces_synthetic_event_burst() {
        let start = Instant::now();
        let mut debouncer = Debouncer::new(DEBOUNCE_DELAY);
        for index in 0..200 {
            debouncer.note(start + Duration::from_millis(index));
        }
        let expected = start + Duration::from_millis(199) + DEBOUNCE_DELAY;
        assert_eq!(debouncer.deadline(), Some(expected));
        assert!(!debouncer.take_if_due(expected - Duration::from_millis(1)));
        assert!(debouncer.take_if_due(expected));
        assert!(!debouncer.take_if_due(expected + Duration::from_millis(500)));
        assert_eq!(debouncer.deadline(), None);
    }

    #[test]
    fn watcher_ignores_read_access_events() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("read.txt");
        fs::write(&file, b"content").unwrap();
        let watcher = FsWatcher::spawn();
        let updates = watcher.updates().clone();
        watcher.set_roots_sync(tmp.path(), None);
        // Drain any backend startup/historical events (e.g. FSEvents on macOS)
        // until the channel has been quiet for a full debounce interval.
        let drain_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < drain_deadline && updates.recv_timeout(DEBOUNCE_DELAY * 2).is_ok() {}

        // Reading the directory and file (as previews do) must not refresh.
        let _ = fs::read_dir(tmp.path()).unwrap().count();
        let _ = fs::read(&file).unwrap();
        assert!(
            updates.recv_timeout(Duration::from_millis(500)).is_err(),
            "read access should not emit a change notification"
        );

        // Real mutations still notify.
        fs::write(&file, b"changed").unwrap();
        updates
            .recv_timeout(Duration::from_secs(3))
            .expect("watcher should report the modified file");
    }

    #[test]
    fn watcher_emits_debounced_change_for_new_file() {
        let tmp = TempDir::new().unwrap();
        let watcher = FsWatcher::spawn();
        let updates = watcher.updates().clone();
        watcher.set_roots_sync(tmp.path(), None);

        fs::write(tmp.path().join("created.txt"), b"hello").unwrap();

        let change = updates
            .recv_timeout(Duration::from_secs(3))
            .expect("watcher should report the new file");
        assert_eq!(change, FsChange);
    }
}
