//! Background worker for archive listing, entry preview, and extraction.
//!
//! Listing/preview requests are coalesced into a single pending slot with a
//! generation ID (stale results are ignored by the UI). Extraction requests
//! use a small bounded FIFO channel with a cancellation flag polled while
//! streaming so they are never dropped by rapid navigation.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};
use ratatui::layout::Size;
use ratatui_image::picker::Picker;

use crate::fs::FileEntry;
use crate::preview::PreviewContent;
use crate::preview::archive::{self, ArchiveListing, MAX_ARCHIVE_PREVIEW_BYTES};
use crate::preview::image::{self, decode_image_bytes, encode_preview};
use crate::preview::text::{self, MAX_PREVIEW_BYTES};

pub const ARCHIVE_EXTRACT_CAPACITY: usize = 4;
pub const ARCHIVE_RESULT_CAPACITY: usize = 8;

enum ArchiveRequest {
    List {
        generation: u64,
        path: PathBuf,
    },
    Preview {
        generation: u64,
        archive_path: PathBuf,
        entry_path: String,
        image_size: Size,
    },
    Extract {
        generation: u64,
        archive_path: PathBuf,
        entry_path: String,
        dest_dir: PathBuf,
    },
}

/// Messages delivered from the archive worker to the UI thread.
#[derive(Debug)]
pub enum ArchiveResult {
    List {
        generation: u64,
        path: PathBuf,
        result: Result<ArchiveListing, String>,
    },
    Preview {
        generation: u64,
        archive_path: PathBuf,
        entry_path: String,
        result: Result<PreviewContent, String>,
    },
    Extract {
        generation: u64,
        archive_path: PathBuf,
        entry_path: String,
        result: Result<PathBuf, String>,
    },
}

/// Handle to the archive worker thread.
pub struct ArchiveWorker {
    pending_slot: Arc<Mutex<Option<ArchiveRequest>>>,
    wake_tx: Option<Sender<()>>,
    extract_tx: Option<Sender<ArchiveRequest>>,
    result_rx: Receiver<ArchiveResult>,
    _result_tx_keepalive: Sender<ArchiveResult>,
    cancel_extract: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ArchiveWorker {
    pub fn spawn(picker: Picker) -> Self {
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let (extract_tx, extract_rx) = bounded::<ArchiveRequest>(ARCHIVE_EXTRACT_CAPACITY);
        let (result_tx, result_rx) = bounded::<ArchiveResult>(ARCHIVE_RESULT_CAPACITY);
        let result_tx_keepalive = result_tx.clone();
        let pending_slot = Arc::new(Mutex::new(None));
        let cancel_extract = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_slot = Arc::clone(&pending_slot);
        let worker_cancel = Arc::clone(&cancel_extract);
        let worker_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("archive-worker".into())
            .spawn(move || {
                worker_loop(
                    &picker,
                    &wake_rx,
                    &worker_slot,
                    &extract_rx,
                    &result_tx,
                    &worker_cancel,
                    &worker_stop,
                )
            })
            .expect("failed to spawn archive worker thread");
        Self {
            pending_slot,
            wake_tx: Some(wake_tx),
            extract_tx: Some(extract_tx),
            result_rx,
            _result_tx_keepalive: result_tx_keepalive,
            cancel_extract,
            stop,
            handle: Some(handle),
        }
    }

    pub fn request_list(&self, path: &Path) -> u64 {
        let generation = next_generation();
        self.queue_coalesced(ArchiveRequest::List {
            generation,
            path: path.to_path_buf(),
        });
        generation
    }

    pub fn request_preview(&self, archive_path: &Path, entry_path: &str, image_size: Size) -> u64 {
        let generation = next_generation();
        self.queue_coalesced(ArchiveRequest::Preview {
            generation,
            archive_path: archive_path.to_path_buf(),
            entry_path: entry_path.to_string(),
            image_size,
        });
        generation
    }

    pub fn request_extract(&self, archive_path: &Path, entry_path: &str, dest_dir: &Path) -> u64 {
        self.cancel_extract.store(false, Ordering::SeqCst);
        let generation = next_generation();
        let request = ArchiveRequest::Extract {
            generation,
            archive_path: archive_path.to_path_buf(),
            entry_path: entry_path.to_string(),
            dest_dir: dest_dir.to_path_buf(),
        };
        if let Some(tx) = &self.extract_tx {
            let _ = tx.try_send(request);
        }
        generation
    }

    pub fn cancel_extraction(&self) {
        self.cancel_extract.store(true, Ordering::SeqCst);
    }

    pub fn invalidate_all(&self) {
        // Archive listings/previews are not cached across requests; clearing
        // the pending slot prevents work for a stale filesystem epoch.
        let mut slot = self
            .pending_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = None;
    }

    fn queue_coalesced(&self, request: ArchiveRequest) {
        {
            let mut slot = self
                .pending_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(request);
        }
        if let Some(tx) = &self.wake_tx {
            let _ = tx.try_send(());
        }
    }

    pub fn results(&self) -> &Receiver<ArchiveResult> {
        &self.result_rx
    }

    pub fn close(&mut self) {
        if self.handle.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        self.cancel_extract.store(true, Ordering::SeqCst);
        self.wake_tx.take();
        self.extract_tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn next_generation() -> u64 {
    use std::sync::atomic::AtomicU64;
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

impl Drop for ArchiveWorker {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.stop.store(true, Ordering::SeqCst);
            self.cancel_extract.store(true, Ordering::SeqCst);
            self.wake_tx.take();
            self.extract_tx.take();
            if let Some(handle) = self.handle.take() {
                drop(handle);
            }
        } else {
            self.close();
        }
    }
}

fn worker_loop(
    picker: &Picker,
    wake_rx: &Receiver<()>,
    pending_slot: &Arc<Mutex<Option<ArchiveRequest>>>,
    extract_rx: &Receiver<ArchiveRequest>,
    result_tx: &Sender<ArchiveResult>,
    cancel_extract: &Arc<AtomicBool>,
    stop: &Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        crossbeam_channel::select! {
            recv(wake_rx) -> message => {
                if message.is_err() {
                    break;
                }
                let request = {
                    let mut slot = pending_slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    slot.take()
                };
                if let Some(request) = request
                    && !process_request(
                        picker,
                        request,
                        result_tx,
                        cancel_extract,
                        stop,
                    )
                {
                    return;
                }
            },
            recv(extract_rx) -> message => {
                let Ok(request) = message else {
                    break;
                };
                if !process_request(picker, request, result_tx, cancel_extract, stop) {
                    return;
                }
            },
        }
    }
}

fn process_request(
    picker: &Picker,
    request: ArchiveRequest,
    result_tx: &Sender<ArchiveResult>,
    cancel_extract: &Arc<AtomicBool>,
    stop: &AtomicBool,
) -> bool {
    if stop.load(Ordering::SeqCst) {
        return false;
    }
    let message = match request {
        ArchiveRequest::List { generation, path } => {
            let result = archive::list_archive(&path);
            ArchiveResult::List {
                generation,
                path,
                result,
            }
        }
        ArchiveRequest::Preview {
            generation,
            archive_path,
            entry_path,
            image_size,
        } => {
            let result = preview_entry(picker, &archive_path, &entry_path, image_size);
            ArchiveResult::Preview {
                generation,
                archive_path,
                entry_path,
                result,
            }
        }
        ArchiveRequest::Extract {
            generation,
            archive_path,
            entry_path,
            dest_dir,
        } => {
            let cancel = Arc::clone(cancel_extract);
            let result = archive::extract_entry(&archive_path, &entry_path, &dest_dir, || {
                cancel.load(Ordering::SeqCst)
            });
            ArchiveResult::Extract {
                generation,
                archive_path,
                entry_path,
                result,
            }
        }
    };
    send_result(result_tx, message, stop)
}

fn send_result(
    result_tx: &Sender<ArchiveResult>,
    mut message: ArchiveResult,
    stop: &AtomicBool,
) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match result_tx.send_timeout(message, Duration::from_millis(25)) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(returned)) => message = returned,
            Err(SendTimeoutError::Disconnected(_)) => return false,
        }
    }
}

fn preview_entry(
    picker: &Picker,
    archive_path: &Path,
    entry_path: &str,
    image_size: Size,
) -> Result<PreviewContent, String> {
    let entry_lower = entry_path.to_ascii_lowercase();
    let is_image = image::is_supported_image_path(Path::new(&entry_lower));
    let limit = if is_image {
        image::MAX_IMAGE_BYTES.min(MAX_ARCHIVE_PREVIEW_BYTES)
    } else {
        MAX_PREVIEW_BYTES
    };
    let (bytes, truncated) = archive::read_entry_bounded(archive_path, entry_path, limit)?;
    if is_image {
        let image = decode_image_bytes(&bytes)?;
        let area = if image_size.width == 0 || image_size.height == 0 {
            Size::new(80, 24)
        } else {
            image_size
        };
        return encode_preview(picker, PathBuf::from(entry_path), image, area)
            .map(PreviewContent::Image);
    }
    if let Some(content) = text::preview_text_bytes(Path::new(entry_path), &bytes, truncated) {
        return Ok(content);
    }
    let entry = FileEntry {
        name: entry_path
            .rsplit('/')
            .next()
            .unwrap_or(entry_path)
            .to_string(),
        path: PathBuf::from(entry_path),
        is_dir: false,
        size: bytes.len() as u64,
        mtime: 0,
        mode: 0o644,
        is_symlink: false,
        is_special: false,
    };
    Ok(PreviewContent::Metadata(
        crate::preview::MetadataInfo::from_entry(&entry, "Binary entry"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::time::Duration;
    use tempfile::TempDir;

    fn make_zip(path: &Path) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file("hello.txt", options).unwrap();
        writer.write_all(b"hello archive").unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn lists_previews_and_extracts_via_worker() {
        let tmp = TempDir::new().unwrap();
        let archive_path = tmp.path().join("sample.zip");
        make_zip(&archive_path);
        let dest = tmp.path().join("out");
        std::fs::create_dir(&dest).unwrap();

        let worker = ArchiveWorker::spawn(Picker::halfblocks());
        let generation_id = worker.request_list(&archive_path);
        match worker
            .results()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
        {
            ArchiveResult::List {
                generation, result, ..
            } => {
                assert_eq!(generation, generation_id);
                let listing = result.unwrap();
                assert_eq!(listing.entries[0].path, "hello.txt");
            }
            other => panic!("unexpected result: {other:?}"),
        }

        worker.request_preview(&archive_path, "hello.txt", Size::new(20, 10));
        match worker
            .results()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
        {
            ArchiveResult::Preview { result, .. } => match result.unwrap() {
                PreviewContent::Text { lines, .. } => {
                    let text: String = lines
                        .iter()
                        .flat_map(|line| line.spans.iter())
                        .map(|span| span.content.as_ref())
                        .collect();
                    assert_eq!(text, "hello archive");
                }
                other => panic!("expected text preview, got {other:?}"),
            },
            other => panic!("unexpected result: {other:?}"),
        }

        worker.request_extract(&archive_path, "hello.txt", &dest);
        match worker
            .results()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
        {
            ArchiveResult::Extract { result, .. } => {
                let target = result.unwrap();
                assert_eq!(std::fs::read(target).unwrap(), b"hello archive");
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn rapid_previews_coalesce_and_do_not_drop_extraction() {
        let tmp = TempDir::new().unwrap();
        let archive_path = tmp.path().join("sample.zip");
        make_zip(&archive_path);
        let dest = tmp.path().join("out");
        std::fs::create_dir(&dest).unwrap();

        let worker = ArchiveWorker::spawn(Picker::halfblocks());
        for _ in 0..32 {
            worker.request_preview(&archive_path, "hello.txt", Size::new(20, 10));
        }
        worker.request_extract(&archive_path, "hello.txt", &dest);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            match worker.results().recv_timeout(remaining).unwrap() {
                ArchiveResult::Extract { result, .. } => {
                    assert!(result.is_ok());
                    break;
                }
                ArchiveResult::Preview { .. } => {}
                other => panic!("unexpected result: {other:?}"),
            }
        }
    }
}
