//! Single and two-phase atomic batch rename executors with rollback.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::fs::ops;

use super::types::{JournalEntry, JournalOp, OpResult};
use super::{Ctx, error_result};

pub(super) fn run_rename(ctx: &mut Ctx, from: &Path, to: &Path) -> OpResult {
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

pub(super) fn run_batch_rename(ctx: &mut Ctx, entries: &[(PathBuf, PathBuf)]) -> OpResult {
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

pub(super) fn apply_rename_batch(
    renames: &[(PathBuf, PathBuf)],
    cancel: &AtomicBool,
) -> io::Result<()> {
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    for (index, (from, to)) in renames.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            rollback_rename_stage(&staged);
            return Err(ops::cancelled_error());
        }
        let parent = from.parent().unwrap_or_else(|| Path::new("."));
        let base = from.file_name().map_or_else(
            || "entry".to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let mut staged_temp = None;
        for attempt in 0..1024 {
            let candidate = parent.join(format!(
                ".{base}.kuro-rename-{}-{index}-{attempt}",
                std::process::id()
            ));
            match ops::rename_noreplace(from, &candidate) {
                Ok(()) => {
                    staged_temp = Some(candidate);
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    rollback_rename_stage(&staged);
                    return Err(io::Error::new(
                        err.kind(),
                        format!("{}: {err}", from.display()),
                    ));
                }
            }
        }
        let Some(temp) = staged_temp else {
            rollback_rename_stage(&staged);
            return Err(io::Error::other("could not allocate temp rename name"));
        };
        staged.push((from.clone(), temp, to.clone()));
    }

    let mut completed: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (from, temp, to) in &staged {
        if cancel.load(Ordering::SeqCst) {
            rollback_rename_all(&staged, &completed);
            return Err(ops::cancelled_error());
        }
        if let Err(err) = ops::rename_noreplace(temp, to) {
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
