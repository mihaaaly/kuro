//! Background preview worker with generation-ID cancellation and an LRU cache.

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use crossbeam_channel::{Receiver, Sender, unbounded};
use lru::LruCache;
use ratatui::layout::Size;

use crate::fs::FileEntry;

use super::{PreviewContent, PreviewContext, PreviewRegistry};

/// Combined budget for cached text and directory previews.
pub const PREVIEW_CACHE_CAPACITY: usize = 32;

/// A completed preview tagged with the generation that requested it.
#[derive(Debug, Clone)]
pub struct PreviewResult {
    pub generation: u64,
    pub content: PreviewContent,
}

struct PreviewRequest {
    generation: u64,
    entry: FileEntry,
    image_size: Size,
}

/// Handle to the preview worker thread.
pub struct PreviewWorker {
    request_tx: Sender<PreviewRequest>,
    result_rx: Receiver<PreviewResult>,
    current_generation: Arc<AtomicU64>,
    cache_epoch: Arc<AtomicU64>,
}

impl PreviewWorker {
    /// Spawns the worker thread with the default preview registry.
    pub fn spawn(registry: PreviewRegistry) -> Self {
        let (request_tx, request_rx) = unbounded();
        let (result_tx, result_rx) = unbounded();
        let current_generation = Arc::new(AtomicU64::new(0));
        let worker_generation = Arc::clone(&current_generation);
        let cache_epoch = Arc::new(AtomicU64::new(0));
        let worker_epoch = Arc::clone(&cache_epoch);
        thread::Builder::new()
            .name("preview-worker".into())
            .spawn(move || {
                worker_loop(
                    registry,
                    request_rx,
                    result_tx,
                    worker_generation,
                    worker_epoch,
                )
            })
            .expect("failed to spawn preview worker thread");
        Self {
            request_tx,
            result_rx,
            current_generation,
            cache_epoch,
        }
    }

    /// Queues a preview request using the default preview pane size.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn request(&self, entry: &FileEntry) -> u64 {
        self.request_with_size(entry, PreviewContext::default().image_size)
    }

    /// Queues a preview request with the current preview pane cell size and
    /// returns its generation ID. Any previously outstanding generation
    /// becomes stale.
    pub fn request_with_size(&self, entry: &FileEntry, image_size: Size) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.request_tx.send(PreviewRequest {
            generation,
            entry: entry.clone(),
            image_size,
        });
        generation
    }

    /// Invalidates all outstanding work and returns the new generation ID.
    pub fn cancel_pending(&self) -> u64 {
        self.current_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Drops all cached previews on the next request, used after filesystem
    /// mutations or external edits.
    pub fn invalidate_all(&self) {
        self.cache_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Channel on which completed, current-generation previews arrive.
    pub fn results(&self) -> &Receiver<PreviewResult> {
        &self.result_rx
    }
}

fn worker_loop(
    registry: PreviewRegistry,
    request_rx: Receiver<PreviewRequest>,
    result_tx: Sender<PreviewResult>,
    current_generation: Arc<AtomicU64>,
    cache_epoch: Arc<AtomicU64>,
) {
    let mut cache: LruCache<PathBuf, PreviewContent> =
        LruCache::new(NonZeroUsize::new(PREVIEW_CACHE_CAPACITY).expect("non-zero capacity"));
    let mut seen_epoch = cache_epoch.load(Ordering::SeqCst);

    while let Ok(first) = request_rx.recv() {
        // Collapse queued requests to the newest one so fast navigation does
        // not work through obsolete selections.
        let mut request = first;
        while let Ok(newer) = request_rx.try_recv() {
            request = newer;
        }
        let generation = request.generation;
        if generation != current_generation.load(Ordering::SeqCst) {
            continue;
        }

        let epoch = cache_epoch.load(Ordering::SeqCst);
        if epoch != seen_epoch {
            cache.clear();
            seen_epoch = epoch;
        }

        let key = request.entry.path.clone();
        let content = match cache.get(&key) {
            Some(cached) => cached.clone(),
            None => {
                let ctx = PreviewContext {
                    image_size: request.image_size,
                };
                let content = registry.preview_with_context(&request.entry, &ctx);
                // Drop the in-flight result if a newer request arrived while
                // it was being computed.
                if generation != current_generation.load(Ordering::SeqCst) {
                    continue;
                }
                if content.is_cacheable() {
                    cache.put(key, content.clone());
                }
                content
            }
        };

        if generation != current_generation.load(Ordering::SeqCst) {
            continue;
        }
        if result_tx
            .send(PreviewResult {
                generation,
                content,
            })
            .is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use crossbeam_channel::bounded;

    use crate::preview::Previewer;

    fn entry(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: Path::new("/tmp/kuro-test").join(name),
            is_dir: false,
            size: 0,
            mode: 0o644,
        }
    }

    /// Blocks on `gate_path` until released, to make in-flight cancellation
    /// deterministic.
    struct GatedPreviewer {
        gate_path: PathBuf,
        entered: Sender<()>,
        release: Receiver<()>,
    }

    impl Previewer for GatedPreviewer {
        fn can_handle(&self, _entry: &FileEntry) -> bool {
            true
        }

        fn preview(&self, entry: &FileEntry) -> PreviewContent {
            if entry.path == self.gate_path {
                let _ = self.entered.send(());
                let _ = self.release.recv();
            }
            PreviewContent::Error(entry.name.clone())
        }
    }

    struct CountingPreviewer {
        calls: Arc<AtomicUsize>,
    }

    impl Previewer for CountingPreviewer {
        fn can_handle(&self, _entry: &FileEntry) -> bool {
            true
        }

        fn preview(&self, entry: &FileEntry) -> PreviewContent {
            self.calls.fetch_add(1, Ordering::SeqCst);
            PreviewContent::Error(entry.name.clone())
        }
    }

    fn registry_with(previewer: Box<dyn Previewer>) -> PreviewRegistry {
        let mut registry = PreviewRegistry::new();
        registry.register(previewer);
        registry
    }

    fn content_message(result: &PreviewResult) -> &str {
        match &result.content {
            PreviewContent::Error(message) => message,
            other => panic!("unexpected content: {other:?}"),
        }
    }

    #[test]
    fn stale_in_flight_and_queued_results_are_dropped() {
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let gated = entry("gated");
        let previewer = GatedPreviewer {
            gate_path: gated.path.clone(),
            entered: entered_tx,
            release: release_rx,
        };
        let worker = PreviewWorker::spawn(registry_with(Box::new(previewer)));

        // First request starts computing and blocks inside the previewer.
        let stale_gen = worker.request(&gated);
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker should start the gated preview");

        // Newer requests arrive while the first is still in flight.
        let queued_gen = worker.request(&entry("queued"));
        let latest_gen = worker.request(&entry("latest"));
        assert!(stale_gen < queued_gen && queued_gen < latest_gen);

        // Let the gated preview finish; its result must be discarded.
        release_tx.send(()).unwrap();

        let result = worker
            .results()
            .recv_timeout(Duration::from_secs(5))
            .expect("latest result should arrive");
        assert_eq!(result.generation, latest_gen);
        assert_eq!(content_message(&result), "latest");
        // The queued (superseded) request was collapsed; nothing else arrives.
        assert!(worker.results().try_recv().is_err());
    }

    #[test]
    fn cache_prevents_recomputing_same_path() {
        let calls = Arc::new(AtomicUsize::new(0));
        let worker = PreviewWorker::spawn(registry_with(Box::new(CountingPreviewer {
            calls: Arc::clone(&calls),
        })));

        let file = entry("cached");
        let gen1 = worker.request(&file);
        let first = worker
            .results()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert_eq!(first.generation, gen1);

        let gen2 = worker.request(&file);
        let second = worker
            .results()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert_eq!(second.generation, gen2);
        assert_eq!(content_message(&second), "cached");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancel_pending_suppresses_in_flight_result() {
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let gated = entry("gated");
        let previewer = GatedPreviewer {
            gate_path: gated.path.clone(),
            entered: entered_tx,
            release: release_rx,
        };
        let worker = PreviewWorker::spawn(registry_with(Box::new(previewer)));

        worker.request(&gated);
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker should start the gated preview");
        let new_generation = worker.cancel_pending();
        assert!(new_generation > 0);
        release_tx.send(()).unwrap();

        assert!(
            worker
                .results()
                .recv_timeout(Duration::from_millis(200))
                .is_err(),
            "cancelled preview must not be delivered"
        );
    }
}
