//! Shared request, event, and journal types for the operation worker.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use crate::config::CrossDeviceTrash;
use crate::fs::ops::OpProgress;
use crate::fs::trash::TrashMove;

/// Maximum buffered operation events before the worker applies backpressure.
pub const OP_CHANNEL_CAPACITY: usize = 32;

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
pub(super) enum Policy {
    Skip,
    Overwrite,
    Rename,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ConflictChoiceOutcome {
    Policy(Policy),
    SetAll(Policy),
}

impl ConflictChoice {
    pub(super) fn split(self) -> ConflictChoiceOutcome {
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
        cross_device_trash: CrossDeviceTrash,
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

pub(super) struct OpRequest {
    pub(super) op_id: u64,
    pub(super) kind: OpKind,
    pub(super) cancel: Arc<AtomicBool>,
}

pub(super) type CancelSlot = Arc<Mutex<Option<(u64, Arc<AtomicBool>)>>>;
