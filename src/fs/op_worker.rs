//! Worker-threaded file operations with progress events, conflict resolution,
//! cancellation, and an undo/redo journal.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};

use crate::fs::ops::{self, OpProgress};
use crate::fs::trash::{self, TrashMove};

/// Maximum buffered operation events before the worker applies backpressure.
pub const OP_CHANNEL_CAPACITY: usize = 32;
const PROGRESS_REPORT_BYTES: u64 = 256 * 1024;

/// User choice for a copy/move/duplicate destination conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    Skip,
    Overwrite,
    Rename,
    SkipAll,
    OverwriteAll,
    RenameAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Policy {
    Skip,
    Overwrite,
    Rename,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConflictChoiceOutcome {
    Policy(Policy),
    SetAll(Policy),
}

impl ConflictChoice {
    fn split(self) -> ConflictChoiceOutcome {
        match self {
            Self::Skip => ConflictChoiceOutcome::Policy(Policy::Skip),
            Self::Overwrite => ConflictChoiceOutcome::Policy(Policy::Overwrite),
            Self::Rename => ConflictChoiceOutcome::Policy(Policy::Rename),
            Self::SkipAll => ConflictChoiceOutcome::SetAll(Policy::Skip),
            Self::OverwriteAll => ConflictChoiceOutcome::SetAll(Policy::Overwrite),
            Self::RenameAll => ConflictChoiceOutcome::SetAll(Policy::Rename),
        }
    }
}

/// A single reversible filesystem change recorded in the undo journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalEntry {
    Created {
        path: PathBuf,
        is_dir: bool,
        symlink_target: Option<PathBuf>,
    },
    Renamed {
        from: PathBuf,
        to: PathBuf,
    },
    Copied {
        source: PathBuf,
        dest: PathBuf,
    },
    Moved {
        from: PathBuf,
        to: PathBuf,
    },
    Trashed {
        original: PathBuf,
        trashed: PathBuf,
        info: PathBuf,
    },
    Chmod {
        path: PathBuf,
        old_mode: u32,
        new_mode: u32,
    },
    BatchRenamed {
        renames: Vec<(PathBuf, PathBuf)>,
    },
}

/// A user-level operation that can be undone or redone as a unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalOp {
    pub label: String,
    pub entries: Vec<JournalEntry>,
}

/// Operation kinds supported by the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpKind {
    Copy {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
    },
    Move {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
    },
    Trash {
        paths: Vec<PathBuf>,
        trash_root: Option<PathBuf>,
    },
    DeletePermanent {
        paths: Vec<PathBuf>,
    },
    Create {
        path: PathBuf,
        is_dir: bool,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    BatchRename {
        entries: Vec<(PathBuf, PathBuf)>,
    },
    Chmod {
        path: PathBuf,
        mode: u32,
    },
    Symlink {
        target: PathBuf,
        link: PathBuf,
    },
    Touch {
        path: PathBuf,
    },
    Duplicate {
        paths: Vec<PathBuf>,
    },
    RestoreTrash {
        moves: Vec<TrashMove>,
    },
    ApplyJournal {
        entries: Vec<JournalEntry>,
        undo: bool,
    },
}

impl OpKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Copy { .. } => "copy",
            Self::Move { .. } => "move",
            Self::Trash { .. } => "trash",
            Self::DeletePermanent { .. } => "delete",
            Self::Create { is_dir, .. } => {
                if *is_dir {
                    "mkdir"
                } else {
                    "create"
                }
            }
            Self::Rename { .. } => "rename",
            Self::BatchRename { .. } => "batch rename",
            Self::Chmod { .. } => "chmod",
            Self::Symlink { .. } => "symlink",
            Self::Touch { .. } => "touch",
            Self::Duplicate { .. } => "duplicate",
            Self::RestoreTrash { .. } => "restore trash",
            Self::ApplyJournal { undo, .. } => {
                if *undo {
                    "undo"
                } else {
                    "redo"
                }
            }
        }
    }
}

/// Outcome of an operation, including any partial journal and user-facing
/// status text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpResult {
    /// New journal op for normal operations; updated journal op for redo.
    pub journal: Option<JournalOp>,
    pub error: Option<String>,
    pub cancelled: bool,
    pub message: Option<String>,
    pub select_name: Option<String>,
    pub reload: bool,
}

/// Events streamed from the operation worker to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpEvent {
    Progress {
        op_id: u64,
        label: String,
        progress: OpProgress,
    },
    Conflict {
        op_id: u64,
        source: PathBuf,
        dest: PathBuf,
    },
    Finished {
        op_id: u64,
        result: OpResult,
    },
}

struct OpRequest {
    op_id: u64,
    kind: OpKind,
    cancel: Arc<AtomicBool>,
}

type CancelSlot = Arc<Mutex<Option<(u64, Arc<AtomicBool>)>>>;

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
                worker_loop(wake_rx, thread_slot, results_tx, reply_rx, thread_stop);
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
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = Some(OpRequest {
                op_id,
                kind,
                cancel: Arc::clone(&cancel),
            });
        }
        *self
            .current_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((op_id, cancel));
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
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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
    wake_rx: Receiver<()>,
    slot: Arc<Mutex<Option<OpRequest>>>,
    results_tx: Sender<OpEvent>,
    reply_rx: Receiver<ConflictChoice>,
    stop: Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let request = {
            let mut slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.take()
        };
        if let Some(request) = request {
            let label = request.kind.label().to_string();
            let mut ctx = Ctx {
                op_id: request.op_id,
                label,
                tx: &results_tx,
                reply_rx: &reply_rx,
                cancel: &request.cancel,
                stop: &stop,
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
            let _ = send_event(&results_tx, finished, &stop);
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

    fn resolve_conflict(&mut self, source: &Path, dest: &Path) -> io::Result<Policy> {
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

fn send_event(tx: &Sender<OpEvent>, mut event: OpEvent, stop: &AtomicBool) -> bool {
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

fn copy_one(ctx: &mut Ctx, source: &Path, dest: &Path, overwrite: bool) -> io::Result<()> {
    let cancel = ctx.cancel;
    let stop = ctx.stop;
    let tx = ctx.tx.clone();
    let op_id = ctx.op_id;
    let label = ctx.label.clone();
    let mut progress = ctx.progress;
    let mut last_reported = ctx.last_reported_bytes;
    let result = ops::copy_entry_with(source, dest, overwrite, cancel, &mut |bytes, entries| {
        progress.bytes_done = progress.bytes_done.saturating_add(bytes);
        progress.entries_done = progress.entries_done.saturating_add(entries);
        let done = progress.bytes_total > 0 && progress.bytes_done >= progress.bytes_total;
        if entries > 0
            || progress.bytes_done.saturating_sub(last_reported) >= PROGRESS_REPORT_BYTES
            || done
        {
            last_reported = progress.bytes_done;
            let event = OpEvent::Progress {
                op_id,
                label: label.clone(),
                progress,
            };
            let _ = send_event(&tx, event, stop);
        }
    });
    ctx.progress = progress;
    ctx.last_reported_bytes = last_reported;
    result
}

fn move_one(ctx: &mut Ctx, source: &Path, dest: &Path, overwrite: bool) -> io::Result<()> {
    let cancel = ctx.cancel;
    let stop = ctx.stop;
    let tx = ctx.tx.clone();
    let op_id = ctx.op_id;
    let label = ctx.label.clone();
    let mut progress = ctx.progress;
    let mut last_reported = ctx.last_reported_bytes;
    let result = ops::move_entry_with(source, dest, overwrite, cancel, &mut |bytes, entries| {
        progress.bytes_done = progress.bytes_done.saturating_add(bytes);
        progress.entries_done = progress.entries_done.saturating_add(entries);
        let done = progress.bytes_total > 0 && progress.bytes_done >= progress.bytes_total;
        if entries > 0
            || progress.bytes_done.saturating_sub(last_reported) >= PROGRESS_REPORT_BYTES
            || done
        {
            last_reported = progress.bytes_done;
            let event = OpEvent::Progress {
                op_id,
                label: label.clone(),
                progress,
            };
            let _ = send_event(&tx, event, stop);
        }
    });
    ctx.progress = progress;
    ctx.last_reported_bytes = last_reported;
    result
}

fn delete_one(ctx: &mut Ctx, path: &Path) -> io::Result<()> {
    let cancel = ctx.cancel;
    let stop = ctx.stop;
    let tx = ctx.tx.clone();
    let op_id = ctx.op_id;
    let label = ctx.label.clone();
    let mut progress = ctx.progress;
    let result = ops::delete_with_cancel(path, cancel, &mut |bytes, entries| {
        progress.bytes_done = progress.bytes_done.saturating_add(bytes);
        progress.entries_done = progress.entries_done.saturating_add(entries);
        if entries > 0 {
            let event = OpEvent::Progress {
                op_id,
                label: label.clone(),
                progress,
            };
            let _ = send_event(&tx, event, stop);
        }
    });
    ctx.progress = progress;
    result
}

fn measure_sources(sources: &[PathBuf]) -> io::Result<(u64, u64)> {
    let mut bytes = 0u64;
    let mut entries = 0u64;
    for source in sources {
        let (source_bytes, source_entries) = ops::measure_tree(source)?;
        bytes = bytes.saturating_add(source_bytes);
        entries = entries.saturating_add(source_entries);
    }
    Ok((bytes, entries))
}

fn same_device(source: &Path, dest_dir: &Path) -> io::Result<bool> {
    let dest_meta = fs::metadata(dest_dir)?;
    let parent = source.parent().unwrap_or_else(|| Path::new("."));
    let source_meta = fs::metadata(parent)?;
    Ok(dest_meta.dev() == source_meta.dev())
}

fn validate_dest_dir(dest_dir: &Path) -> io::Result<()> {
    let metadata = fs::metadata(dest_dir)?;
    if metadata.is_dir() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{} is not a directory", dest_dir.display()),
        ))
    }
}

fn run_operation(kind: &OpKind, ctx: &mut Ctx) -> OpResult {
    match kind {
        OpKind::Copy { sources, dest_dir } => run_transfer(ctx, sources, dest_dir, false),
        OpKind::Move { sources, dest_dir } => run_transfer(ctx, sources, dest_dir, true),
        OpKind::Trash { paths, trash_root } => run_trash(ctx, paths, trash_root.as_deref()),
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

fn error_result(error: impl Into<String>) -> OpResult {
    OpResult {
        error: Some(error.into()),
        ..Default::default()
    }
}

fn run_transfer(ctx: &mut Ctx, sources: &[PathBuf], dest_dir: &Path, moving: bool) -> OpResult {
    if sources.is_empty() {
        return error_result("no source entries");
    }
    if let Err(err) = validate_dest_dir(dest_dir) {
        return error_result(format!("{}: {err}", dest_dir.display()));
    }
    let mut bytes_total = 0u64;
    let mut entries_total = 0u64;
    let mut required = 0u64;
    for source in sources {
        let (source_bytes, source_entries) = match ops::measure_tree(source) {
            Ok(totals) => totals,
            Err(err) => return error_result(err.to_string()),
        };
        bytes_total = bytes_total.saturating_add(source_bytes);
        entries_total = entries_total.saturating_add(source_entries);
        if moving {
            match same_device(source, dest_dir) {
                Ok(true) => {}
                Ok(false) => required = required.saturating_add(source_bytes),
                Err(err) => return error_result(err.to_string()),
            }
        } else {
            required = required.saturating_add(source_bytes);
        }
    }
    if let Err(err) = ops::ensure_free_space(dest_dir, required) {
        return error_result(err.to_string());
    }
    ctx.progress.bytes_total = bytes_total;
    ctx.progress.entries_total = entries_total;

    let mut journal = Vec::new();
    let mut errors = Vec::new();
    let mut skipped = 0usize;
    let mut completed = 0usize;
    let mut cancelled = false;
    let mut select_name = None;

    for source in sources {
        if ctx.cancelled() {
            cancelled = true;
            break;
        }
        let Some(name) = source.file_name().map(|name| name.to_os_string()) else {
            errors.push(format!("{}: invalid name", source.display()));
            continue;
        };
        let mut dest = dest_dir.join(&name);
        let mut overwrite = false;
        if fs::symlink_metadata(&dest).is_ok() {
            match ctx.resolve_conflict(source, &dest) {
                Ok(Policy::Skip) => {
                    skipped += 1;
                    continue;
                }
                Ok(Policy::Overwrite) => overwrite = true,
                Ok(Policy::Rename) => dest = ops::unique_destination(&dest),
                Err(_) => {
                    cancelled = true;
                    break;
                }
            }
        }
        let result = if moving {
            move_one(ctx, source, &dest, overwrite)
        } else {
            copy_one(ctx, source, &dest, overwrite)
        };
        match result {
            Ok(()) => {
                completed += 1;
                if select_name.is_none() {
                    select_name = dest
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned());
                }
                journal.push(if moving {
                    JournalEntry::Moved {
                        from: source.clone(),
                        to: dest,
                    }
                } else {
                    JournalEntry::Copied {
                        source: source.clone(),
                        dest,
                    }
                });
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                cancelled = true;
                break;
            }
            Err(err) => errors.push(format!("{}: {err}", source.display())),
        }
    }

    let verb = if moving { "Moved" } else { "Copied" };
    let mut summary = format!("{verb} {completed} item(s)");
    if skipped > 0 {
        summary.push_str(&format!(", {skipped} skipped"));
    }
    if cancelled {
        summary.push_str(" (cancelled)");
    }
    OpResult {
        journal: (!journal.is_empty()).then(|| JournalOp {
            label: if moving { "move" } else { "copy" }.to_string(),
            entries: journal,
        }),
        error: (!errors.is_empty()).then(|| errors.join("; ")),
        cancelled,
        message: Some(summary),
        select_name,
        reload: completed > 0,
    }
}

fn run_trash(ctx: &mut Ctx, paths: &[PathBuf], trash_root: Option<&Path>) -> OpResult {
    if paths.is_empty() {
        return error_result("nothing to delete");
    }
    ctx.progress.entries_total = paths.len() as u64;
    let root = if let Some(root) = trash_root {
        Ok(root.to_path_buf())
    } else {
        trash::default_trash_root()
    };
    let root = match root {
        Ok(root) => root,
        Err(err) => return error_result(err.to_string()),
    };
    let mut journal = Vec::new();
    let mut errors = Vec::new();
    let mut cancelled = false;
    for path in paths {
        if ctx.cancelled() {
            cancelled = true;
            break;
        }
        match trash::move_to_trash_in(path, &root) {
            Ok(record) => {
                ctx.progress.entries_done += 1;
                ctx.report_progress(false);
                journal.push(JournalEntry::Trashed {
                    original: record.original,
                    trashed: record.trashed,
                    info: record.info,
                });
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                cancelled = true;
                break;
            }
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }
    let completed = journal.len();
    let mut summary = format!("Trashed {completed} item(s)");
    if cancelled {
        summary.push_str(" (cancelled)");
    }
    OpResult {
        journal: (!journal.is_empty()).then(|| JournalOp {
            label: "trash".to_string(),
            entries: journal,
        }),
        error: (!errors.is_empty()).then(|| errors.join("; ")),
        cancelled,
        message: Some(summary),
        select_name: None,
        reload: completed > 0 || !errors.is_empty(),
    }
}

fn run_delete(ctx: &mut Ctx, paths: &[PathBuf]) -> OpResult {
    if paths.is_empty() {
        return error_result("nothing to delete");
    }
    let (_bytes_total, entries_total) = match measure_sources(paths) {
        Ok(totals) => totals,
        Err(err) => return error_result(err.to_string()),
    };
    ctx.progress.bytes_total = 0;
    ctx.progress.entries_total = entries_total;
    let mut errors = Vec::new();
    let mut completed = 0usize;
    let mut cancelled = false;
    for path in paths {
        if ctx.cancelled() {
            cancelled = true;
            break;
        }
        match delete_one(ctx, path) {
            Ok(()) => completed += 1,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                cancelled = true;
                break;
            }
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }
    let mut summary = format!("Deleted {completed} item(s)");
    if cancelled {
        summary.push_str(" (cancelled)");
    }
    OpResult {
        journal: None,
        error: (!errors.is_empty()).then(|| errors.join("; ")),
        cancelled,
        message: Some(summary),
        select_name: None,
        reload: completed > 0 || !errors.is_empty(),
    }
}

fn run_create(path: &Path, is_dir: bool) -> OpResult {
    let result = if is_dir {
        ops::create_dir(path)
    } else {
        ops::create_file(path)
    };
    match result {
        Ok(()) => OpResult {
            journal: Some(JournalOp {
                label: if is_dir { "mkdir" } else { "create" }.to_string(),
                entries: vec![JournalEntry::Created {
                    path: path.to_path_buf(),
                    is_dir,
                    symlink_target: None,
                }],
            }),
            message: Some(format!("Created {}", path.display())),
            select_name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            reload: true,
            ..Default::default()
        },
        Err(err) => error_result(format!("{}: {err}", path.display())),
    }
}

fn run_rename(ctx: &mut Ctx, from: &Path, to: &Path) -> OpResult {
    if ctx.cancelled() {
        return OpResult {
            cancelled: true,
            ..Default::default()
        };
    }
    match ops::rename(from, to) {
        Ok(()) => OpResult {
            journal: Some(JournalOp {
                label: "rename".to_string(),
                entries: vec![JournalEntry::Renamed {
                    from: from.to_path_buf(),
                    to: to.to_path_buf(),
                }],
            }),
            message: Some(format!("Renamed to {}", to.display())),
            select_name: to
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            reload: true,
            ..Default::default()
        },
        Err(err) => error_result(format!("{}: {err}", from.display())),
    }
}

fn run_batch_rename(ctx: &mut Ctx, entries: &[(PathBuf, PathBuf)]) -> OpResult {
    if entries.is_empty() {
        return error_result("no renames planned");
    }
    ctx.progress.entries_total = entries.len() as u64;
    match apply_rename_batch(entries, ctx.cancel) {
        Ok(()) => {
            ctx.progress.entries_done = entries.len() as u64;
            ctx.report_progress(false);
            let select_name = entries.last().and_then(|(_, to)| {
                to.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            });
            OpResult {
                journal: Some(JournalOp {
                    label: "batch rename".to_string(),
                    entries: vec![JournalEntry::BatchRenamed {
                        renames: entries.to_vec(),
                    }],
                }),
                message: Some(format!("Renamed {} item(s)", entries.len())),
                select_name,
                reload: true,
                ..Default::default()
            }
        }
        Err(err) => error_result(err.to_string()),
    }
}

fn apply_rename_batch(renames: &[(PathBuf, PathBuf)], cancel: &AtomicBool) -> io::Result<()> {
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    for (index, (from, to)) in renames.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            rollback_rename_stage(&staged);
            return Err(ops::cancelled_error());
        }
        let parent = from.parent().unwrap_or_else(|| Path::new("."));
        let base = from
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "entry".to_string());
        let mut temp = None;
        for attempt in 0..1024 {
            let candidate = parent.join(format!(
                ".{base}.kuro-rename-{}-{index}-{attempt}",
                std::process::id()
            ));
            if fs::symlink_metadata(&candidate).is_err() {
                temp = Some(candidate);
                break;
            }
        }
        let Some(temp) = temp else {
            rollback_rename_stage(&staged);
            return Err(io::Error::other("could not allocate temp rename name"));
        };
        if let Err(err) = fs::rename(from, &temp) {
            rollback_rename_stage(&staged);
            return Err(io::Error::new(
                err.kind(),
                format!("{}: {err}", from.display()),
            ));
        }
        staged.push((from.clone(), temp, to.clone()));
    }

    let mut completed: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (from, temp, to) in &staged {
        if cancel.load(Ordering::SeqCst) {
            rollback_rename_all(&staged, &completed);
            return Err(ops::cancelled_error());
        }
        if fs::symlink_metadata(to).is_ok() {
            rollback_rename_all(&staged, &completed);
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("destination already exists: {}", to.display()),
            ));
        }
        if let Err(err) = fs::rename(temp, to) {
            rollback_rename_all(&staged, &completed);
            return Err(err);
        }
        completed.push((from.clone(), temp.clone()));
    }
    Ok(())
}

fn rollback_rename_stage(staged: &[(PathBuf, PathBuf, PathBuf)]) {
    for (from, temp, _) in staged.iter().rev() {
        let _ = fs::rename(temp, from);
    }
}

fn rollback_rename_all(staged: &[(PathBuf, PathBuf, PathBuf)], completed: &[(PathBuf, PathBuf)]) {
    // Move completed destinations back to their original locations first,
    // then restore entries that are still at their temporary names.
    for (from, _temp) in completed.iter().rev() {
        let to = staged
            .iter()
            .find(|(staged_from, _, _)| staged_from == from)
            .map(|(_, _, to)| to);
        if let Some(to) = to
            && fs::symlink_metadata(to).is_ok()
        {
            let _ = fs::rename(to, from);
        }
    }
    for (from, temp, to) in staged.iter().rev() {
        let at_temp = fs::symlink_metadata(temp).is_ok();
        if at_temp {
            let _ = fs::rename(temp, from);
        } else if fs::symlink_metadata(from).is_err() && fs::symlink_metadata(to).is_ok() {
            let _ = fs::rename(to, from);
        }
    }
}

fn run_chmod(path: &Path, mode: u32) -> OpResult {
    let old_mode = match ops::mode_of(path) {
        Ok(mode) => mode,
        Err(err) => return error_result(format!("{}: {err}", path.display())),
    };
    match ops::chmod(path, mode) {
        Ok(()) => OpResult {
            journal: Some(JournalOp {
                label: "chmod".to_string(),
                entries: vec![JournalEntry::Chmod {
                    path: path.to_path_buf(),
                    old_mode,
                    new_mode: mode & 0o7777,
                }],
            }),
            message: Some(format!(
                "Permissions {} -> {}",
                super::format_permissions(old_mode),
                super::format_permissions(mode & 0o7777)
            )),
            select_name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            reload: true,
            ..Default::default()
        },
        Err(err) => error_result(format!("{}: {err}", path.display())),
    }
}

fn run_symlink(target: &Path, link: &Path) -> OpResult {
    match ops::create_symlink(target, link) {
        Ok(()) => OpResult {
            journal: Some(JournalOp {
                label: "symlink".to_string(),
                entries: vec![JournalEntry::Created {
                    path: link.to_path_buf(),
                    is_dir: false,
                    symlink_target: Some(target.to_path_buf()),
                }],
            }),
            message: Some(format!("Created symlink {}", link.display())),
            select_name: link
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            reload: true,
            ..Default::default()
        },
        Err(err) => error_result(format!("{}: {err}", link.display())),
    }
}

fn run_touch(path: &Path) -> OpResult {
    match ops::touch(path) {
        Ok(()) => OpResult {
            journal: None,
            message: Some(format!("Touched {}", path.display())),
            select_name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            reload: true,
            ..Default::default()
        },
        Err(err) => error_result(format!("{}: {err}", path.display())),
    }
}

fn run_duplicate(ctx: &mut Ctx, paths: &[PathBuf]) -> OpResult {
    if paths.is_empty() {
        return error_result("nothing to duplicate");
    }
    let (bytes_total, entries_total) = match measure_sources(paths) {
        Ok(totals) => totals,
        Err(err) => return error_result(err.to_string()),
    };
    let parent = paths[0]
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if let Err(err) = ops::ensure_free_space(&parent, bytes_total) {
        return error_result(err.to_string());
    }
    ctx.progress.bytes_total = bytes_total;
    ctx.progress.entries_total = entries_total;
    let mut journal = Vec::new();
    let mut errors = Vec::new();
    let mut cancelled = false;
    let mut select_name = None;
    for source in paths {
        if ctx.cancelled() {
            cancelled = true;
            break;
        }
        let dest = ops::unique_destination(source);
        match copy_one(ctx, source, &dest, false) {
            Ok(()) => {
                if select_name.is_none() {
                    select_name = dest
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned());
                }
                journal.push(JournalEntry::Copied {
                    source: source.clone(),
                    dest,
                });
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                cancelled = true;
                break;
            }
            Err(err) => errors.push(format!("{}: {err}", source.display())),
        }
    }
    let completed = journal.len();
    let mut summary = format!("Duplicated {completed} item(s)");
    if cancelled {
        summary.push_str(" (cancelled)");
    }
    OpResult {
        journal: (!journal.is_empty()).then(|| JournalOp {
            label: "duplicate".to_string(),
            entries: journal,
        }),
        error: (!errors.is_empty()).then(|| errors.join("; ")),
        cancelled,
        message: Some(summary),
        select_name,
        reload: completed > 0 || !errors.is_empty(),
    }
}

fn run_restore_trash(ctx: &mut Ctx, moves: &[TrashMove]) -> OpResult {
    if moves.is_empty() {
        return error_result("nothing to restore");
    }
    ctx.progress.entries_total = moves.len() as u64;
    let mut completed = 0usize;
    let mut skipped = 0usize;
    let mut renamed = 0usize;
    let mut errors = Vec::new();
    let mut cancelled = false;
    for entry in moves {
        if ctx.cancelled() {
            cancelled = true;
            break;
        }
        let mut record = entry.clone();
        if fs::symlink_metadata(&record.original).is_ok() {
            match ctx.resolve_conflict(&record.trashed, &record.original) {
                Ok(Policy::Skip) => {
                    skipped += 1;
                    ctx.progress.entries_done += 1;
                    ctx.report_progress(false);
                    continue;
                }
                Ok(Policy::Overwrite) => {
                    if let Err(err) = ops::delete(&record.original) {
                        errors.push(format!("{}: {err}", record.original.display()));
                        continue;
                    }
                }
                Ok(Policy::Rename) => {
                    record.original = ops::unique_destination(&record.original);
                    renamed += 1;
                }
                Err(_) => {
                    cancelled = true;
                    break;
                }
            }
        }
        match trash::restore_from_trash(&record) {
            Ok(()) => {
                completed += 1;
                ctx.progress.entries_done += 1;
                ctx.report_progress(false);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                cancelled = true;
                break;
            }
            Err(err) => errors.push(format!("{}: {err}", record.original.display())),
        }
    }
    let mut summary = format!("Restored {completed} item(s)");
    if renamed > 0 {
        summary.push_str(&format!(", {renamed} renamed"));
    }
    if skipped > 0 {
        summary.push_str(&format!(", {skipped} skipped"));
    }
    if cancelled {
        summary.push_str(" (cancelled)");
    }
    OpResult {
        journal: None,
        error: (!errors.is_empty()).then(|| errors.join("; ")),
        cancelled,
        message: Some(summary),
        select_name: None,
        reload: completed > 0 || skipped > 0 || !errors.is_empty(),
    }
}

fn run_journal(ctx: &mut Ctx, entries: &[JournalEntry], undo: bool) -> OpResult {
    ctx.progress.entries_total = entries.len() as u64;
    let mut applied: Vec<JournalEntry> = Vec::new();
    let result = if undo {
        let mut error = None;
        let no_cancel = AtomicBool::new(false);
        for entry in entries.iter().rev() {
            if ctx.cancelled() {
                error = Some("cancelled".to_string());
                break;
            }
            match apply_entry(entry, true, ctx.cancelled_flag()) {
                Ok(Some(updated)) => {
                    applied.push(updated);
                    ctx.progress.entries_done += 1;
                }
                Ok(None) => {
                    applied.push(entry.clone());
                }
                Err(err) => {
                    error = Some(err.to_string());
                    break;
                }
            }
        }
        if let Some(message) = error {
            // Roll back applied inverse operations by redoing them in reverse.
            for entry in applied.iter().rev() {
                let _ = apply_entry(entry, false, &no_cancel);
            }
            Err(message)
        } else {
            Ok(None)
        }
    } else {
        let no_cancel = AtomicBool::new(false);
        let mut updated_entries = Vec::with_capacity(entries.len());
        let mut error = None;
        for entry in entries {
            if ctx.cancelled() {
                error = Some("cancelled".to_string());
                break;
            }
            match apply_entry(entry, false, ctx.cancelled_flag()) {
                Ok(updated) => {
                    let updated = updated.unwrap_or_else(|| entry.clone());
                    applied.push(updated.clone());
                    updated_entries.push(updated);
                    ctx.progress.entries_done += 1;
                }
                Err(err) => {
                    error = Some(err.to_string());
                    break;
                }
            }
        }
        if let Some(message) = error {
            for entry in applied.iter().rev() {
                let _ = apply_entry(entry, true, &no_cancel);
            }
            Err(message)
        } else {
            Ok(Some(JournalOp {
                label: String::new(),
                entries: updated_entries,
            }))
        }
    };

    match result {
        Ok(journal) => OpResult {
            journal,
            message: Some(if undo {
                "Undone".to_string()
            } else {
                "Redone".to_string()
            }),
            reload: true,
            ..Default::default()
        },
        Err(message) => {
            let cancelled = ctx.cancelled() || message == "cancelled";
            OpResult {
                cancelled,
                error: if cancelled { None } else { Some(message) },
                reload: !applied.is_empty(),
                message: cancelled.then(|| "Cancelled".to_string()),
                ..Default::default()
            }
        }
    }
}

impl Ctx<'_> {
    fn cancelled_flag(&self) -> &AtomicBool {
        self.cancel
    }
}

fn apply_entry(
    entry: &JournalEntry,
    undo: bool,
    cancel: &AtomicBool,
) -> io::Result<Option<JournalEntry>> {
    if cancel.load(Ordering::SeqCst) {
        return Err(ops::cancelled_error());
    }
    match entry {
        JournalEntry::Created {
            path,
            is_dir,
            symlink_target,
        } => {
            if undo {
                if fs::symlink_metadata(path).is_ok() {
                    ops::delete(path)?;
                }
                Ok(Some(entry.clone()))
            } else {
                if let Some(target) = symlink_target {
                    ops::create_symlink(target, path)?;
                } else if *is_dir {
                    ops::create_dir(path)?;
                } else {
                    ops::create_file(path)?;
                }
                Ok(Some(entry.clone()))
            }
        }
        JournalEntry::Renamed { from, to } | JournalEntry::Moved { from, to } => {
            let (source, dest) = if undo { (to, from) } else { (from, to) };
            if fs::symlink_metadata(dest).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} already exists", dest.display()),
                ));
            }
            ops::move_entry_with(source, dest, false, cancel, &mut |_, _| {})?;
            Ok(Some(entry.clone()))
        }
        JournalEntry::Copied { source, dest } => {
            if undo {
                if fs::symlink_metadata(dest).is_err() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("{} is missing", dest.display()),
                    ));
                }
                ops::delete(dest)?;
                Ok(Some(entry.clone()))
            } else {
                ops::copy_entry_with(source, dest, false, cancel, &mut |_, _| {})?;
                Ok(Some(entry.clone()))
            }
        }
        JournalEntry::Trashed {
            original,
            trashed,
            info,
        } => {
            if undo {
                let record = TrashMove {
                    original: original.clone(),
                    trashed: trashed.clone(),
                    info: info.clone(),
                };
                trash::restore_from_trash(&record)?;
                Ok(Some(entry.clone()))
            } else {
                let trash_root = info
                    .parent()
                    .and_then(Path::parent)
                    .ok_or_else(|| io::Error::other("invalid trash info path"))?;
                let record = trash::move_to_trash_in(original, trash_root)?;
                Ok(Some(JournalEntry::Trashed {
                    original: record.original,
                    trashed: record.trashed,
                    info: record.info,
                }))
            }
        }
        JournalEntry::BatchRenamed { renames } => {
            let pairs: Vec<(PathBuf, PathBuf)> = if undo {
                renames
                    .iter()
                    .map(|(from, to)| (to.clone(), from.clone()))
                    .collect()
            } else {
                renames.clone()
            };
            apply_rename_batch(&pairs, cancel)?;
            Ok(Some(entry.clone()))
        }
        JournalEntry::Chmod {
            path,
            old_mode,
            new_mode,
        } => {
            ops::chmod(path, if undo { *old_mode } else { *new_mode })?;
            Ok(Some(entry.clone()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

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
}
