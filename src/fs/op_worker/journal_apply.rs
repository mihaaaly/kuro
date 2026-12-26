//! Undo/redo journal replay on the operation worker.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::fs::ops;
use crate::fs::trash::{self, TrashMove};

use super::Ctx;
use super::rename::apply_rename_batch;
use super::types::{JournalEntry, JournalOp, OpResult};

pub(super) fn run_journal(ctx: &mut Ctx, entries: &[JournalEntry], undo: bool) -> OpResult {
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
                if fs::symlink_metadata(trash_root).is_err() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "trash root is unavailable (stale): {}",
                            trash_root.display()
                        ),
                    ));
                }
                let topdir = trash::infer_topdir_for_trash_root(trash_root);
                let record =
                    trash::move_to_trash_with_topdir(original, trash_root, topdir.as_deref())?;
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
