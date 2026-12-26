//! Background preview worker with generation-ID cancellation, coalescing,
//! bounded channels, and an LRU cache.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};
use lru::LruCache;
use ratatui::layout::Size;

use crate::fs::FileEntry;
use crate::open::{Classifier, FileKind};

use super::hex::{self, HexPage, MAX_HEX_SEARCH_BYTES};
use super::image::{ViewerImage, ViewerRenderParams};
use super::pdf::{self, PdfPageContent, PdfRenderer, PdfTools};
use super::text::MAX_PREVIEW_BYTES;
use super::{PreviewContent, PreviewContext, PreviewRegistry};

/// Combined budget for cached text and directory previews.
pub const PREVIEW_CACHE_CAPACITY: usize = 32;
/// Maximum number of completed results buffered before backpressure applies.
pub const PREVIEW_RESULT_CAPACITY: usize = 8;

/// A completed preview tagged with the generation that requested it.
#[derive(Debug, Clone)]
pub struct PreviewResult {
    pub generation: u64,
    pub content: PreviewContent,
    pub kind: FileKind,
    pub mime: Option<String>,
}

/// Bounded cache settings passed to [`PreviewWorker::spawn_with_config`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewWorkerConfig {
    pub preview_cache_entries: usize,
    pub pdf_page_cache_pages: usize,
    pub text_max_bytes: usize,
}

impl Default for PreviewWorkerConfig {
    fn default() -> Self {
        Self {
            preview_cache_entries: PREVIEW_CACHE_CAPACITY,
            pdf_page_cache_pages: pdf::PDF_PAGE_CACHE_CAPACITY,
            text_max_bytes: MAX_PREVIEW_BYTES,
        }
    }
}

/// A completed fullscreen image render.
#[derive(Debug)]
pub struct ViewerRenderResult {
    pub generation: u64,
    pub path: PathBuf,
    pub result: Result<ViewerImage, String>,
}

/// A completed hex page load.
#[derive(Debug)]
pub struct HexLoadResult {
    pub generation: u64,
    pub path: PathBuf,
    pub offset: u64,
    pub result: Result<HexPage, String>,
}

/// A completed hex byte/string search.
#[derive(Debug)]
pub struct HexSearchResult {
    pub generation: u64,
    pub path: PathBuf,
    pub result: Result<Option<u64>, String>,
}

/// A completed PDF page render/text/metadata result.
#[derive(Debug)]
pub struct PdfRenderResult {
    pub generation: u64,
    pub path: PathBuf,
    pub page: u16,
    pub page_count: u32,
    pub result: Result<PdfPageContent, String>,
}

/// Messages delivered from the worker thread to the UI thread.
#[derive(Debug)]
pub enum WorkerResult {
    Preview(PreviewResult),
    Viewer(Box<ViewerRenderResult>),
    Hex(Box<HexLoadResult>),
    HexSearch(Box<HexSearchResult>),
    Pdf(Box<PdfRenderResult>),
}

impl WorkerResult {
    fn generation(&self) -> u64 {
        match self {
            Self::Preview(result) => result.generation,
            Self::Viewer(result) => result.generation,
            Self::Hex(result) => result.generation,
            Self::HexSearch(result) => result.generation,
            Self::Pdf(result) => result.generation,
        }
    }
}

struct PrefetchBatch {
    generation: u64,
    image_size: Size,
    entries: Vec<FileEntry>,
}

enum WorkerRequest {
    Preview {
        generation: u64,
        entry: FileEntry,
        image_size: Size,
        diff: bool,
        pdf_page: u16,
    },
    Viewer {
        generation: u64,
        path: PathBuf,
        params: ViewerRenderParams,
    },
    Hex {
        generation: u64,
        path: PathBuf,
        offset: u64,
        rows: usize,
    },
    HexSearch {
        generation: u64,
        path: PathBuf,
        needle: Vec<u8>,
        start: u64,
        max_scan: u64,
    },
    Pdf {
        generation: u64,
        path: PathBuf,
        page: u16,
        params: ViewerRenderParams,
    },
}

impl WorkerRequest {
    fn generation(&self) -> u64 {
        match self {
            Self::Preview { generation, .. }
            | Self::Viewer { generation, .. }
            | Self::Hex { generation, .. }
            | Self::HexSearch { generation, .. }
            | Self::Pdf { generation, .. } => *generation,
        }
    }
}

/// Handle to the preview worker thread.
pub struct PreviewWorker {
    request_slot: Arc<Mutex<Option<WorkerRequest>>>,
    prefetch_slot: Arc<Mutex<Option<PrefetchBatch>>>,
    wake_tx: Option<Sender<()>>,
    result_rx: Receiver<WorkerResult>,
    _result_tx_keepalive: Sender<WorkerResult>,
    current_generation: Arc<AtomicU64>,
    cache_epoch: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl PreviewWorker {
    /// Spawns the worker thread with the supplied preview registry and
    /// default cache capacities.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn spawn(registry: PreviewRegistry) -> Self {
        Self::spawn_with_config(registry, PreviewWorkerConfig::default())
    }

    /// Spawns the worker thread with configured bounded cache capacities.
    pub fn spawn_with_config(registry: PreviewRegistry, config: PreviewWorkerConfig) -> Self {
        let preview_cache_entries = config.preview_cache_entries.clamp(1, 256);
        let pdf_page_cache_pages = config.pdf_page_cache_pages.clamp(1, 32);
        let text_max_bytes = config
            .text_max_bytes
            .clamp(1, crate::config::MAX_PREVIEW_TEXT_BYTES);
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let (result_tx, result_rx) = bounded::<WorkerResult>(PREVIEW_RESULT_CAPACITY);
        let result_tx_keepalive = result_tx.clone();
        let request_slot = Arc::new(Mutex::new(None));
        let prefetch_slot = Arc::new(Mutex::new(None));
        let current_generation = Arc::new(AtomicU64::new(0));
        let cache_epoch = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_slot = Arc::clone(&request_slot);
        let thread_prefetch = Arc::clone(&prefetch_slot);
        let worker_generation = Arc::clone(&current_generation);
        let worker_epoch = Arc::clone(&cache_epoch);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("preview-worker".into())
            .spawn(move || {
                worker_loop(
                    &registry,
                    &wake_rx,
                    &thread_slot,
                    &thread_prefetch,
                    &result_tx,
                    &worker_generation,
                    &worker_epoch,
                    &thread_stop,
                    preview_cache_entries,
                    pdf_page_cache_pages,
                    text_max_bytes,
                )
            })
            .expect("failed to spawn preview worker thread");
        Self {
            request_slot,
            prefetch_slot,
            wake_tx: Some(wake_tx),
            result_rx,
            _result_tx_keepalive: result_tx_keepalive,
            current_generation,
            cache_epoch,
            stop,
            handle: Some(handle),
        }
    }

    /// Queues a preview request using the default preview pane size.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn request(&self, entry: &FileEntry) -> u64 {
        self.request_with_size(entry, PreviewContext::default().image_size)
    }

    /// Queues a preview request with the current preview pane cell size and
    /// returns its generation ID. Any previously outstanding generation
    /// becomes stale and queued superseded requests are coalesced.
    pub fn request_with_size(&self, entry: &FileEntry, image_size: Size) -> u64 {
        self.request_with_size_diff(entry, image_size, false)
    }

    /// Queues a preview request, optionally preferring a git diff for the
    /// selected file. Falls back to the normal preview when no diff exists.
    pub fn request_with_size_diff(&self, entry: &FileEntry, image_size: Size, diff: bool) -> u64 {
        self.request_with_size_diff_page(entry, image_size, diff, 0)
    }

    /// Queues a preview request with an explicit PDF preview page.
    pub fn request_with_size_diff_page(
        &self,
        entry: &FileEntry,
        image_size: Size,
        diff: bool,
        pdf_page: u16,
    ) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.queue_request(WorkerRequest::Preview {
            generation,
            entry: entry.clone(),
            image_size,
            diff,
            pdf_page,
        });
        generation
    }

    /// Queues low-priority neighbor prefetches. They fill the preview cache
    /// without producing results and are only processed when no foreground
    /// request is pending and the generation has not advanced.
    pub fn prefetch(&self, entries: &[FileEntry], image_size: Size) {
        if entries.is_empty() {
            return;
        }
        let generation = self.current_generation.load(Ordering::SeqCst);
        {
            let mut slot = self
                .prefetch_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(PrefetchBatch {
                generation,
                image_size,
                entries: entries.to_vec(),
            });
        }
        if let Some(wake_tx) = &self.wake_tx {
            let _ = wake_tx.try_send(());
        }
    }

    /// Queues a fullscreen viewer render and returns its generation ID.
    pub fn request_viewer(&self, path: &Path, params: ViewerRenderParams) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.queue_request(WorkerRequest::Viewer {
            generation,
            path: path.to_path_buf(),
            params,
        });
        generation
    }

    /// Queues a hex viewer page load and returns its generation ID.
    pub fn request_hex_page(&self, path: &Path, offset: u64, rows: usize) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.queue_request(WorkerRequest::Hex {
            generation,
            path: path.to_path_buf(),
            offset,
            rows,
        });
        generation
    }

    /// Queues a hex byte/string search and returns its generation ID.
    pub fn request_hex_search(&self, path: &Path, needle: &[u8], start: u64) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.queue_request(WorkerRequest::HexSearch {
            generation,
            path: path.to_path_buf(),
            needle: needle.to_vec(),
            start,
            max_scan: MAX_HEX_SEARCH_BYTES,
        });
        generation
    }

    /// Queues a PDF page render and returns its generation ID.
    pub fn request_pdf_page(&self, path: &Path, page: u16, params: ViewerRenderParams) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.queue_request(WorkerRequest::Pdf {
            generation,
            path: path.to_path_buf(),
            page,
            params,
        });
        generation
    }

    fn queue_request(&self, request: WorkerRequest) {
        {
            let mut slot = self
                .request_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(request);
        }
        if let Some(wake_tx) = &self.wake_tx {
            let _ = wake_tx.try_send(());
        }
    }

    /// Invalidates all outstanding work and returns the new generation ID.
    pub fn cancel_pending(&self) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut slot = self
                .request_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = None;
        }
        {
            let mut slot = self
                .prefetch_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = None;
        }
        generation
    }

    /// Drops all cached previews on the next request, used after filesystem
    /// mutations or external edits.
    pub fn invalidate_all(&self) {
        self.cache_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Channel on which completed, current-generation results arrive.
    pub fn results(&self) -> &Receiver<WorkerResult> {
        &self.result_rx
    }

    /// Stops the worker thread and waits for it to exit.
    pub fn shutdown(&mut self) {
        if self.handle.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        {
            let mut slot = self
                .request_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = None;
        }
        {
            let mut slot = self
                .prefetch_slot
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

impl Drop for PreviewWorker {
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

#[allow(clippy::too_many_arguments)]
fn worker_loop(
    registry: &PreviewRegistry,
    wake_rx: &Receiver<()>,
    request_slot: &Arc<Mutex<Option<WorkerRequest>>>,
    prefetch_slot: &Arc<Mutex<Option<PrefetchBatch>>>,
    result_tx: &Sender<WorkerResult>,
    current_generation: &Arc<AtomicU64>,
    cache_epoch: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
    preview_cache_entries: usize,
    pdf_page_cache_pages: usize,
    text_max_bytes: usize,
) {
    let image_previewer = registry.image_previewer();
    let pdf_previewer = registry.pdf_previewer();
    let classifier = Classifier::new();
    let pdf_renderer = PdfRenderer::with_page_capacity(PdfTools::detect(), pdf_page_cache_pages);
    let mut cache: LruCache<(PathBuf, u16), PreviewContent> =
        LruCache::new(NonZeroUsize::new(preview_cache_entries).expect("non-zero capacity"));
    let mut seen_epoch = cache_epoch.load(Ordering::SeqCst);

    while wake_rx.recv().is_ok() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        loop {
            let request = {
                let mut slot = request_slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.take()
            };
            let Some(request) = request else {
                let prefetch = {
                    let mut slot = prefetch_slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match slot.as_mut() {
                        Some(batch) if !batch.entries.is_empty() => {
                            let entry = batch.entries.remove(0);
                            Some((batch.generation, batch.image_size, entry))
                        }
                        _ => {
                            *slot = None;
                            None
                        }
                    }
                };
                let Some((prefetch_generation, image_size, entry)) = prefetch else {
                    break;
                };
                if prefetch_generation != current_generation.load(Ordering::SeqCst) {
                    continue;
                }
                let epoch = cache_epoch.load(Ordering::SeqCst);
                if epoch != seen_epoch {
                    cache.clear();
                    classifier.clear();
                    image_previewer.clear_decoded();
                    pdf_previewer.clear_caches();
                    pdf_renderer.clear_caches();
                    seen_epoch = epoch;
                }
                let key = (entry.path.clone(), 0);
                if cache.peek(&key).is_some() {
                    continue;
                }
                let cancelled = || {
                    stop.load(Ordering::SeqCst)
                        || prefetch_generation != current_generation.load(Ordering::SeqCst)
                        || cache_epoch.load(Ordering::SeqCst) != epoch
                };
                if cancelled() {
                    continue;
                }
                let ctx = PreviewContext {
                    image_size,
                    pdf_page: 0,
                };
                let content = registry.preview_with_context_cancellable(&entry, &ctx, &cancelled);
                if cancelled() {
                    continue;
                }
                if content.is_cacheable() {
                    cache.put(key, content);
                }
                continue;
            };
            let generation = request.generation();
            if generation != current_generation.load(Ordering::SeqCst) {
                continue;
            }

            let epoch = cache_epoch.load(Ordering::SeqCst);
            if epoch != seen_epoch {
                cache.clear();
                classifier.clear();
                image_previewer.clear_decoded();
                pdf_previewer.clear_caches();
                pdf_renderer.clear_caches();
                seen_epoch = epoch;
            }

            match request {
                WorkerRequest::Preview {
                    generation,
                    entry,
                    image_size,
                    diff,
                    pdf_page,
                } => {
                    let key = (entry.path.clone(), pdf_page);
                    let (kind, mime) = classifier.classify_with_mime(&entry);
                    let cancelled = || {
                        stop.load(Ordering::SeqCst)
                            || generation != current_generation.load(Ordering::SeqCst)
                            || cache_epoch.load(Ordering::SeqCst) != epoch
                    };
                    let diff_content = if diff {
                        crate::fs::git::diff_for_path(&entry.path, text_max_bytes).map(|git_diff| {
                            PreviewContent::Diff {
                                lines: git_diff.lines,
                                truncated: git_diff.truncated,
                            }
                        })
                    } else {
                        None
                    };
                    if cancelled() {
                        continue;
                    }
                    let content = match diff_content {
                        Some(diff_preview) => diff_preview,
                        None => match cache.get(&key) {
                            Some(cached) => cached.clone(),
                            None => {
                                let ctx = PreviewContext {
                                    image_size,
                                    pdf_page,
                                };
                                let content = registry
                                    .preview_with_context_cancellable(&entry, &ctx, &cancelled);
                                // Drop the in-flight result if a newer request
                                // arrived or the cache was invalidated.
                                if generation != current_generation.load(Ordering::SeqCst)
                                    || cache_epoch.load(Ordering::SeqCst) != epoch
                                {
                                    continue;
                                }
                                if content.is_cacheable() {
                                    cache.put(key, content.clone());
                                }
                                content
                            }
                        },
                    };

                    if generation != current_generation.load(Ordering::SeqCst) {
                        continue;
                    }
                    let result = WorkerResult::Preview(PreviewResult {
                        generation,
                        content,
                        kind,
                        mime,
                    });
                    if !send_worker_result(result_tx, result, stop, current_generation) {
                        return;
                    }
                }
                WorkerRequest::Viewer {
                    generation,
                    path,
                    params,
                } => {
                    let result = image_previewer.render_viewer(&path, &params);
                    if generation != current_generation.load(Ordering::SeqCst) {
                        continue;
                    }
                    let result = WorkerResult::Viewer(Box::new(ViewerRenderResult {
                        generation,
                        path,
                        result,
                    }));
                    if !send_worker_result(result_tx, result, stop, current_generation) {
                        return;
                    }
                }
                WorkerRequest::Hex {
                    generation,
                    path,
                    offset,
                    rows,
                } => {
                    let result =
                        hex::read_hex_page(&path, offset, rows).map_err(|err| err.to_string());
                    if generation != current_generation.load(Ordering::SeqCst) {
                        continue;
                    }
                    let result = WorkerResult::Hex(Box::new(HexLoadResult {
                        generation,
                        path,
                        offset,
                        result,
                    }));
                    if !send_worker_result(result_tx, result, stop, current_generation) {
                        return;
                    }
                }
                WorkerRequest::HexSearch {
                    generation,
                    path,
                    needle,
                    start,
                    max_scan,
                } => {
                    let result = hex::find_bytes(&path, &needle, start, max_scan, || {
                        stop.load(Ordering::SeqCst)
                            || generation != current_generation.load(Ordering::SeqCst)
                    })
                    .map_err(|err| err.to_string());
                    if generation != current_generation.load(Ordering::SeqCst) {
                        continue;
                    }
                    let result = WorkerResult::HexSearch(Box::new(HexSearchResult {
                        generation,
                        path,
                        result,
                    }));
                    if !send_worker_result(result_tx, result, stop, current_generation) {
                        return;
                    }
                }
                WorkerRequest::Pdf {
                    generation,
                    path,
                    page,
                    params,
                } => {
                    let cancelled = || {
                        stop.load(Ordering::SeqCst)
                            || generation != current_generation.load(Ordering::SeqCst)
                    };
                    let page_count = pdf_renderer.page_count_cancellable(&path, &cancelled);
                    if cancelled() {
                        continue;
                    }
                    let result = render_pdf_page(
                        &pdf_renderer,
                        &image_previewer,
                        &path,
                        page,
                        page_count,
                        &params,
                        &cancelled,
                    );
                    if generation != current_generation.load(Ordering::SeqCst) {
                        continue;
                    }
                    let result = WorkerResult::Pdf(Box::new(PdfRenderResult {
                        generation,
                        path,
                        page,
                        page_count,
                        result,
                    }));
                    if !send_worker_result(result_tx, result, stop, current_generation) {
                        return;
                    }
                }
            }
        }
    }
}

fn render_pdf_page(
    pdf_renderer: &PdfRenderer,
    image_previewer: &super::image::ImagePreviewer,
    path: &Path,
    page: u16,
    page_count: u32,
    params: &ViewerRenderParams,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<PdfPageContent, String> {
    let tools = pdf_renderer.tools();
    if tools.has_renderer() {
        match pdf_renderer.render_page_cancellable(image_previewer, path, page, params, cancelled) {
            Ok(image) => return Ok(PdfPageContent::Image(Box::new(image))),
            Err(render_error) => {
                if cancelled() {
                    return Err(render_error);
                }
                if let Some((lines, truncated)) = pdf_renderer.extract_page_text_cancellable(
                    path,
                    page,
                    MAX_PREVIEW_BYTES,
                    cancelled,
                ) {
                    return Ok(PdfPageContent::Text {
                        lines: lines.into_iter().map(ratatui::text::Line::raw).collect(),
                        truncated,
                    });
                }
                return Ok(PdfPageContent::Metadata {
                    lines: pdf_fallback_lines(
                        path,
                        page,
                        page_count,
                        &format!("page rendering failed: {render_error}"),
                    ),
                });
            }
        }
    }
    if let Some((lines, truncated)) =
        pdf_renderer.extract_page_text_cancellable(path, page, MAX_PREVIEW_BYTES, cancelled)
    {
        return Ok(PdfPageContent::Text {
            lines: lines.into_iter().map(ratatui::text::Line::raw).collect(),
            truncated,
        });
    }
    Ok(PdfPageContent::Metadata {
        lines: pdf_fallback_lines(
            path,
            page,
            page_count,
            "page rendering unavailable (pdftoppm/pdftotext not found)",
        ),
    })
}

fn pdf_fallback_lines(path: &Path, page: u16, page_count: u32, note: &str) -> Vec<String> {
    let size = std::fs::metadata(path).map_or_else(
        |_| "?".to_string(),
        |meta| crate::fs::format_size(meta.len()),
    );
    vec![
        format!("PDF: {}", path.display()),
        format!("Size: {size}"),
        format!("Page {}/{}", page.saturating_add(1), page_count.max(1)),
        String::new(),
        note.to_string(),
        "Install poppler-utils (pdftoppm/pdftotext) for page rendering/text fallback.".to_string(),
    ]
}

fn send_worker_result(
    result_tx: &Sender<WorkerResult>,
    mut message: WorkerResult,
    stop: &AtomicBool,
    current_generation: &AtomicU64,
) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        if message.generation() != current_generation.load(Ordering::SeqCst) {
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
    use std::path::Path;

    use crate::preview::Previewer;
    use crate::test_support::{FakePreviewer, WorkerGate};

    fn entry(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: Path::new("/tmp/kuro-test").join(name),
            is_dir: false,
            size: 0,
            mode: 0o644,
            is_symlink: false,
            is_special: false,
            mtime: 0,
        }
    }

    fn registry_with(previewer: Box<dyn Previewer>) -> PreviewRegistry {
        let mut registry = PreviewRegistry::new();
        registry.register(previewer);
        registry
    }

    fn preview_result(result: WorkerResult) -> PreviewResult {
        match result {
            WorkerResult::Preview(preview) => preview,
            other => panic!("expected preview result, got {other:?}"),
        }
    }

    fn content_message(result: &PreviewResult) -> &str {
        match &result.content {
            PreviewContent::Error(message) => message,
            other => panic!("unexpected content: {other:?}"),
        }
    }

    #[test]
    fn stale_in_flight_and_queued_results_are_dropped() {
        let gate = Arc::new(WorkerGate::new());
        let gated = entry("gated");
        let previewer = FakePreviewer::with_gate_for("fake", Arc::clone(&gate), gated.path.clone());
        let worker = PreviewWorker::spawn(registry_with(Box::new(previewer)));

        // First request starts computing and blocks inside the previewer.
        let stale_gen = worker.request(&gated);
        assert!(
            gate.wait_until_entered(),
            "worker should start the gated preview"
        );

        // Newer requests arrive while the first is still in flight.
        let queued_gen = worker.request(&entry("queued"));
        let latest_gen = worker.request(&entry("latest"));
        assert!(stale_gen < queued_gen && queued_gen < latest_gen);

        // Let the gated preview finish; its result must be discarded.
        gate.release();

        let result = preview_result(
            worker
                .results()
                .recv_timeout(Duration::from_secs(5))
                .expect("latest result should arrive"),
        );
        assert_eq!(result.generation, latest_gen);
        assert_eq!(content_message(&result), "fake:latest");
        // The queued (superseded) request was collapsed; nothing else arrives.
        assert!(worker.results().try_recv().is_err());
    }

    #[test]
    fn diff_preview_delivers_git_diff_and_falls_back_for_clean_files() {
        if !crate::fs::git::git_available() {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let run_git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .is_ok_and(|output| output.status.success())
        };
        assert!(run_git(&["init", "-q"]));
        assert!(run_git(&["config", "user.email", "test@example.com"]));
        assert!(run_git(&["config", "user.name", "Test"]));
        let path = root.join("notes.txt");
        let clean = root.join("clean.txt");
        std::fs::write(&path, "alpha\nbeta\n").unwrap();
        std::fs::write(&clean, "clean\n").unwrap();
        assert!(run_git(&["add", "notes.txt", "clean.txt"]));
        assert!(run_git(&["commit", "-qm", "initial"]));
        std::fs::write(&path, "alpha\nchanged\n").unwrap();

        let previewer = FakePreviewer::new("text");
        let calls = previewer.calls();
        let entry = crate::fs::entry_for_path(&path).unwrap();
        let worker = PreviewWorker::spawn(registry_with(Box::new(previewer)));
        let generation = worker.request_with_size_diff(&entry, Size::new(40, 10), true);
        let result = preview_result(
            worker
                .results()
                .recv_timeout(Duration::from_secs(5))
                .expect("diff preview should arrive"),
        );
        assert_eq!(result.generation, generation);
        match result.content {
            PreviewContent::Diff { lines, .. } => {
                assert!(lines.iter().any(|line| line == "-beta"));
                assert!(lines.iter().any(|line| line == "+changed"));
            }
            other => panic!("expected diff preview, got {other:?}"),
        }

        let clean_entry = crate::fs::entry_for_path(&clean).unwrap();
        let generation = worker.request_with_size_diff(&clean_entry, Size::new(40, 10), true);
        let result = preview_result(
            worker
                .results()
                .recv_timeout(Duration::from_secs(5))
                .expect("fallback preview should arrive"),
        );
        assert_eq!(result.generation, generation);
        assert_eq!(content_message(&result), "text:clean.txt");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Second diff-enabled request on the same clean file should reuse the preview cache.
        let generation = worker.request_with_size_diff(&clean_entry, Size::new(40, 10), true);
        let result = preview_result(
            worker
                .results()
                .recv_timeout(Duration::from_secs(5))
                .expect("cached fallback preview should arrive"),
        );
        assert_eq!(result.generation, generation);
        assert_eq!(content_message(&result), "text:clean.txt");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cache_prevents_recomputing_same_path() {
        let previewer = FakePreviewer::new("fake");
        let calls = previewer.calls();
        let worker = PreviewWorker::spawn(registry_with(Box::new(previewer)));

        let file = entry("cached");
        let gen1 = worker.request(&file);
        let first = preview_result(
            worker
                .results()
                .recv_timeout(Duration::from_secs(5))
                .unwrap(),
        );
        assert_eq!(first.generation, gen1);

        let gen2 = worker.request(&file);
        let second = preview_result(
            worker
                .results()
                .recv_timeout(Duration::from_secs(5))
                .unwrap(),
        );
        assert_eq!(second.generation, gen2);
        assert_eq!(content_message(&second), "fake:cached");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancel_pending_suppresses_in_flight_result() {
        let gate = Arc::new(WorkerGate::new());
        let gated = entry("gated");
        let previewer = FakePreviewer::with_gate_for("fake", Arc::clone(&gate), gated.path.clone());
        let worker = PreviewWorker::spawn(registry_with(Box::new(previewer)));

        worker.request(&gated);
        assert!(
            gate.wait_until_entered(),
            "worker should start the gated preview"
        );
        let new_generation = worker.cancel_pending();
        assert!(new_generation > 0);
        gate.release();

        assert!(
            worker
                .results()
                .recv_timeout(Duration::from_millis(200))
                .is_err(),
            "cancelled preview must not be delivered"
        );
    }

    #[test]
    fn viewer_render_delivers_rotated_image() {
        use super::super::image::ZoomMode;

        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("wide.png");
        let image = image::RgbaImage::from_pixel(8, 4, image::Rgba([0, 255, 0, 255]));
        image::DynamicImage::ImageRgba8(image).save(&path).unwrap();

        let worker = PreviewWorker::spawn(PreviewRegistry::new());
        let generation = worker.request_viewer(
            &path,
            ViewerRenderParams {
                viewport: Size::new(20, 10),
                rotation: 1,
                zoom: ZoomMode::Fit,
                pan: (0, 0),
                frame: 0,
            },
        );
        match worker
            .results()
            .recv_timeout(Duration::from_secs(5))
            .expect("viewer result should arrive")
        {
            WorkerResult::Viewer(result) => {
                let result = *result;
                assert_eq!(result.generation, generation);
                assert_eq!(result.path, path);
                let image = result.result.expect("viewer render should succeed");
                assert_eq!(image.image_size, (4, 8));
            }
            other => panic!("expected viewer result, got {other:?}"),
        }
    }
}
