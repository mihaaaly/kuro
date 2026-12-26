//! Worker-threaded file operations with progress events, conflict resolution,
//! cancellation, and an undo/redo journal.

mod journal_apply;
mod rename;
mod transfer;
mod types;

pub use types::{
    ConflictChoice, JournalEntry, JournalOp, OP_CHANNEL_CAPACITY, OpEvent, OpKind, OpResult,
};

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};

use crate::fs::ops::{self, OpProgress};
use journal_apply::run_journal;
use rename::{run_batch_rename, run_rename};
use transfer::{
    run_chmod, run_create, run_delete, run_duplicate, run_restore_trash, run_symlink, run_touch,
    run_transfer, run_trash,
};
use types::{CancelSlot, ConflictChoiceOutcome, OpRequest, Policy};

pub(super) const PROGRESS_REPORT_BYTES: u64 = 256 * 1024;

/// Handle to the background file-operation worker thread.
pub struct OperationWorker {
    slot: Arc<Mutex<Option<OpRequest>>>,
    wake_tx: Option<Sender<()>>,
    results_rx: Receiver<OpEvent>,
    _results_tx_keepalive: Sender<OpEvent>,
    reply_tx: Sender<ConflictChoice>,
    current_cancel: CancelSlot,
    current_id: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl OperationWorker {
    pub fn spawn() -> Self {
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let (results_tx, results_rx) = bounded::<OpEvent>(OP_CHANNEL_CAPACITY);
        let keepalive = results_tx.clone();
        let (reply_tx, reply_rx) = bounded::<ConflictChoice>(1);
        let slot = Arc::new(Mutex::new(None));
        let current_cancel = Arc::new(Mutex::new(None));
        let current_id = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_slot = Arc::clone(&slot);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("op-worker".into())
            .spawn(move || {
                worker_loop(&wake_rx, &thread_slot, &results_tx, &reply_rx, &thread_stop);
            })
            .expect("failed to spawn operation worker thread");

        Self {
            slot,
            wake_tx: Some(wake_tx),
            results_rx,
            _results_tx_keepalive: keepalive,
            reply_tx,
            current_cancel,
            current_id,
            stop,
            handle: Some(handle),
        }
    }

    /// Queues an operation and returns its operation ID.
    pub fn request(&self, kind: OpKind) -> u64 {
        let op_id = self.current_id.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(OpRequest {
                op_id,
                kind,
                cancel: Arc::clone(&cancel),
            });
        }
        *self
            .current_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((op_id, cancel));
        if let Some(wake_tx) = &self.wake_tx {
            let _ = wake_tx.try_send(());
        }
        op_id
    }

    /// Requests cancellation of the currently running operation.
    pub fn cancel_current(&self) {
        let guard = self
            .current_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, cancel)) = guard.as_ref() {
            cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Answers a pending conflict prompt.
    pub fn resolve_conflict(&self, choice: ConflictChoice) {
        let _ = self.reply_tx.try_send(choice);
    }

    pub fn results(&self) -> &Receiver<OpEvent> {
        &self.results_rx
    }

    pub fn shutdown(&mut self) {
        if self.handle.is_none() {
            return;
        }
        self.cancel_current();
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

impl Drop for OperationWorker {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.cancel_current();
            self.stop.store(true, Ordering::SeqCst);
            self.wake_tx.take();
            self.handle.take();
        } else {
            self.shutdown();
        }
    }
}

fn worker_loop(
    wake_rx: &Receiver<()>,
    slot: &Arc<Mutex<Option<OpRequest>>>,
    results_tx: &Sender<OpEvent>,
    reply_rx: &Receiver<ConflictChoice>,
    stop: &Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let request = {
            let mut slot = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.take()
        };
        if let Some(request) = request {
            let label = request.kind.label().to_string();
            let mut ctx = Ctx {
                op_id: request.op_id,
                label,
                tx: results_tx,
                reply_rx,
                cancel: &request.cancel,
                stop,
                progress: OpProgress::default(),
                last_reported_bytes: 0,
                policy_all: None,
            };
            let result = run_operation(&request.kind, &mut ctx);
            ctx.report_progress(true);
            let finished = OpEvent::Finished {
                op_id: request.op_id,
                result,
            };
            let _ = send_event(results_tx, finished, stop);
            continue;
        }
        if wake_rx.recv().is_err() {
            break;
        }
    }
}

struct Ctx<'a> {
    op_id: u64,
    label: String,
    tx: &'a Sender<OpEvent>,
    reply_rx: &'a Receiver<ConflictChoice>,
    cancel: &'a AtomicBool,
    stop: &'a AtomicBool,
    progress: OpProgress,
    last_reported_bytes: u64,
    policy_all: Option<Policy>,
}

impl Ctx<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst) || self.stop.load(Ordering::SeqCst)
    }

    fn report_progress(&mut self, force: bool) {
        let bytes_since = self
            .progress
            .bytes_done
            .saturating_sub(self.last_reported_bytes);
        let done =
            self.progress.bytes_total > 0 && self.progress.bytes_done >= self.progress.bytes_total;
        if force || bytes_since >= PROGRESS_REPORT_BYTES || done {
            self.last_reported_bytes = self.progress.bytes_done;
            let event = OpEvent::Progress {
                op_id: self.op_id,
                label: self.label.clone(),
                progress: self.progress,
            };
            let _ = send_event(self.tx, event, self.stop);
        }
    }

    fn resolve_conflict(&mut self, source: &Path, dest: &Path) -> std::io::Result<Policy> {
        if let Some(policy) = self.policy_all {
            return Ok(policy);
        }
        let event = OpEvent::Conflict {
            op_id: self.op_id,
            source: source.to_path_buf(),
            dest: dest.to_path_buf(),
        };
        if !send_event(self.tx, event, self.stop) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "operation channel closed",
            ));
        }
        loop {
            if self.cancelled() {
                return Err(ops::cancelled_error());
            }
            match self.reply_rx.recv_timeout(Duration::from_millis(25)) {
                Ok(choice) => match choice.split() {
                    ConflictChoiceOutcome::Policy(policy) => return Ok(policy),
                    ConflictChoiceOutcome::SetAll(policy) => {
                        self.policy_all = Some(policy);
                        return Ok(policy);
                    }
                },
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    return Err(ops::cancelled_error());
                }
            }
        }
    }
}

pub(super) fn send_event(tx: &Sender<OpEvent>, mut event: OpEvent, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match tx.send_timeout(event, Duration::from_millis(25)) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(returned)) => event = returned,
            Err(SendTimeoutError::Disconnected(_)) => return false,
        }
    }
}

fn run_operation(kind: &OpKind, ctx: &mut Ctx) -> OpResult {
    match kind {
        OpKind::Copy { sources, dest_dir } => run_transfer(ctx, sources, dest_dir, false),
        OpKind::Move { sources, dest_dir } => run_transfer(ctx, sources, dest_dir, true),
        OpKind::Trash {
            paths,
            trash_root,
            cross_device_trash,
        } => run_trash(ctx, paths, trash_root.as_deref(), *cross_device_trash),
        OpKind::DeletePermanent { paths } => run_delete(ctx, paths),
        OpKind::Create { path, is_dir } => run_create(path, *is_dir),
        OpKind::Rename { from, to } => run_rename(ctx, from, to),
        OpKind::BatchRename { entries } => run_batch_rename(ctx, entries),
        OpKind::Chmod { path, mode } => run_chmod(path, *mode),
        OpKind::Symlink { target, link } => run_symlink(target, link),
        OpKind::Touch { path } => run_touch(path),
        OpKind::Duplicate { paths } => run_duplicate(ctx, paths),
        OpKind::RestoreTrash { moves } => run_restore_trash(ctx, moves),
        OpKind::ApplyJournal { entries, undo } => run_journal(ctx, entries, *undo),
    }
}

pub(super) fn error_result(error: impl Into<String>) -> OpResult {
    OpResult {
        error: Some(error.into()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    use super::rename::apply_rename_batch;
    use crate::config::CrossDeviceTrash;
    use crate::fs::trash;

    use tempfile::TempDir;

    fn finish_next(worker: &OperationWorker, op_id: u64) -> OpResult {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match worker.results().recv_timeout(remaining).unwrap() {
                OpEvent::Progress { .. } => {}
                OpEvent::Conflict {
                    op_id: conflict_id, ..
                } => {
                    assert_eq!(conflict_id, op_id);
                    worker.resolve_conflict(ConflictChoice::Skip);
                }
                OpEvent::Finished {
                    op_id: finished_id,
                    result,
                } => {
                    assert_eq!(finished_id, op_id);
                    return result;
                }
            }
        }
    }

    #[test]
    fn copy_conflict_skip_overwrite_and_rename() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.txt"), b"new").unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("a.txt"), b"old").unwrap();

        let worker = OperationWorker::spawn();
        // Skip.
        let id = worker.request(OpKind::Copy {
            sources: vec![src.join("a.txt")],
            dest_dir: dest.clone(),
        });
        let result = finish_next(&worker, id);
        assert!(result.error.is_none());
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"old");

        // Overwrite all through explicit reply.
        let id = worker.request(OpKind::Copy {
            sources: vec![src.join("a.txt")],
            dest_dir: dest.clone(),
        });
        // Wait for conflict and reply overwrite.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match worker
                .results()
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                OpEvent::Conflict { op_id, .. } if op_id == id => {
                    worker.resolve_conflict(ConflictChoice::Overwrite);
                }
                OpEvent::Finished { op_id, result } if op_id == id => {
                    assert!(result.error.is_none());
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"new");
    }

    #[test]
    fn conflict_rename_creates_unique_destination() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("a.txt");
        fs::write(&src, b"new").unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("a.txt"), b"old").unwrap();
        let worker = OperationWorker::spawn();
        let id = worker.request(OpKind::Copy {
            sources: vec![src],
            dest_dir: dest.clone(),
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = loop {
            match worker
                .results()
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                OpEvent::Conflict { op_id, .. } if op_id == id => {
                    worker.resolve_conflict(ConflictChoice::Rename);
                }
                OpEvent::Finished { op_id, result } if op_id == id => break result,
                _ => {}
            }
        };
        assert!(result.error.is_none());
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"old");
        assert_eq!(fs::read(dest.join("a_1.txt")).unwrap(), b"new");
    }

    #[test]
    fn batch_rename_swap_and_journal_undo_redo() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        fs::write(&a, b"A").unwrap();
        fs::write(&b, b"B").unwrap();
        let worker = OperationWorker::spawn();
        let id = worker.request(OpKind::BatchRename {
            entries: vec![(a.clone(), b.clone()), (b.clone(), a.clone())],
        });
        let result = finish_next(&worker, id);
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(fs::read(&a).unwrap(), b"B");
        assert_eq!(fs::read(&b).unwrap(), b"A");
        let journal = result.journal.unwrap();

        let id = worker.request(OpKind::ApplyJournal {
            entries: journal.entries.clone(),
            undo: true,
        });
        let result = finish_next(&worker, id);
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(fs::read(&a).unwrap(), b"A");
        assert_eq!(fs::read(&b).unwrap(), b"B");

        let id = worker.request(OpKind::ApplyJournal {
            entries: journal.entries,
            undo: false,
        });
        let result = finish_next(&worker, id);
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(fs::read(&a).unwrap(), b"B");
        assert_eq!(fs::read(&b).unwrap(), b"A");
    }

    #[test]
    fn trash_and_journal_restore_round_trip() {
        let tmp = TempDir::new().unwrap();
        let trash_root = tmp.path().join("Trash");
        let file = tmp.path().join("gone.txt");
        fs::write(&file, b"data").unwrap();
        let worker = OperationWorker::spawn();
        let id = worker.request(OpKind::Trash {
            paths: vec![file.clone()],
            trash_root: Some(trash_root.clone()),
            cross_device_trash: CrossDeviceTrash::Home,
        });
        let result = finish_next(&worker, id);
        assert!(!file.exists());
        let journal = result.journal.unwrap();
        assert!(matches!(journal.entries[0], JournalEntry::Trashed { .. }));

        let id = worker.request(OpKind::ApplyJournal {
            entries: journal.entries.clone(),
            undo: true,
        });
        let result = finish_next(&worker, id);
        assert!(result.error.is_none());
        assert_eq!(fs::read(&file).unwrap(), b"data");

        let id = worker.request(OpKind::ApplyJournal {
            entries: journal.entries,
            undo: false,
        });
        let result = finish_next(&worker, id);
        assert!(!file.exists());
        assert!(result.journal.is_some());
    }

    #[test]
    fn copy_streams_progress_events() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("big.bin");
        fs::write(&src, vec![7u8; 400_000]).unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let worker = OperationWorker::spawn();
        let id = worker.request(OpKind::Copy {
            sources: vec![src],
            dest_dir: dest,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_progress = false;
        loop {
            match worker
                .results()
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                OpEvent::Progress {
                    op_id, progress, ..
                } if op_id == id => {
                    if progress.bytes_done > 0 || progress.entries_done > 0 {
                        saw_progress = true;
                    }
                }
                OpEvent::Finished { op_id, result } if op_id == id => {
                    assert!(result.error.is_none());
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_progress);
        assert!(tmp.path().join("dest/big.bin").is_file());
    }

    #[test]
    fn copy_allows_symlinked_destination_directory() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("note.txt");
        fs::write(&src, b"hello").unwrap();
        let real_dest = tmp.path().join("real_dest");
        fs::create_dir(&real_dest).unwrap();
        let link_dest = tmp.path().join("link_dest");
        std::os::unix::fs::symlink(&real_dest, &link_dest).unwrap();

        let worker = OperationWorker::spawn();
        let id = worker.request(OpKind::Copy {
            sources: vec![src],
            dest_dir: link_dest,
        });
        let result = finish_next(&worker, id);
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(fs::read(real_dest.join("note.txt")).unwrap(), b"hello");
    }

    #[test]
    fn batch_rename_aborts_and_rolls_back_on_concurrent_destination_collision() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        let a_dst = tmp.path().join("a_new.txt");
        let b_dst = tmp.path().join("b_new.txt");
        fs::write(&a, b"alpha").unwrap();
        fs::write(&b, b"beta").unwrap();
        // Simulate a file appearing at `b_dst` between planning and phase 2 execution.
        fs::write(&b_dst, b"concurrent-writer").unwrap();

        let err = apply_rename_batch(
            &[(a.clone(), a_dst.clone()), (b.clone(), b_dst.clone())],
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        // Both originals are restored and the concurrent file at `b_dst` is untouched.
        assert_eq!(fs::read(&a).unwrap(), b"alpha");
        assert_eq!(fs::read(&b).unwrap(), b"beta");
        assert!(!a_dst.exists());
        assert_eq!(fs::read(&b_dst).unwrap(), b"concurrent-writer");
    }

    #[test]
    fn per_mount_trash_journal_undo_redo_and_stale_mount_detection() {
        let tmp = TempDir::new().unwrap();
        let mount = tmp.path().join("usb");
        fs::create_dir_all(&mount).unwrap();
        let trash_root = mount.join(".Trash-1000");
        let file = mount.join("photo.jpg");
        fs::write(&file, b"img").unwrap();

        let record = trash::move_to_trash_with_topdir(&file, &trash_root, Some(&mount)).unwrap();
        let entry = JournalEntry::Trashed {
            original: record.original.clone(),
            trashed: record.trashed.clone(),
            info: record.info.clone(),
        };

        let worker = OperationWorker::spawn();
        // Undo restores the file from the per-mount trash root.
        let id = worker.request(OpKind::ApplyJournal {
            entries: vec![entry.clone()],
            undo: true,
        });
        let result = finish_next(&worker, id);
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(fs::read(&file).unwrap(), b"img");

        // Redo puts it back into the same per-mount trash root with relative Path=.
        let id = worker.request(OpKind::ApplyJournal {
            entries: vec![entry.clone()],
            undo: false,
        });
        let result = finish_next(&worker, id);
        assert!(result.error.is_none(), "{:?}", result.error);
        assert!(!file.exists());
        let redo_entry = &result.journal.unwrap().entries[0];
        let JournalEntry::Trashed { info, .. } = redo_entry else {
            panic!("expected Trashed journal entry");
        };
        assert!(
            fs::read_to_string(info)
                .unwrap()
                .contains("Path=photo.jpg\n")
        );

        // Undo again, then remove the per-mount trash root to simulate an unmounted drive.
        let id = worker.request(OpKind::ApplyJournal {
            entries: vec![redo_entry.clone()],
            undo: true,
        });
        assert!(finish_next(&worker, id).error.is_none());
        fs::remove_dir_all(&trash_root).unwrap();

        // Redo must fail as stale and must NOT re-create the missing trash root.
        let id = worker.request(OpKind::ApplyJournal {
            entries: vec![redo_entry.clone()],
            undo: false,
        });
        let result = finish_next(&worker, id);
        assert!(result.error.is_some());
        assert!(!trash_root.exists());
    }
}
