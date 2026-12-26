//! Copy, move, delete, trash, create, chmod, symlink, touch, duplicate, and
//! trash-restore operation executors.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::CrossDeviceTrash;
use crate::fs::mounts;
use crate::fs::ops;
use crate::fs::trash::{self, TrashMove};

use super::types::{JournalEntry, JournalOp, OpEvent, OpResult, Policy};
use super::{Ctx, PROGRESS_REPORT_BYTES, error_result, send_event};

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

pub(super) fn run_transfer(
    ctx: &mut Ctx,
    sources: &[PathBuf],
    dest_dir: &Path,
    moving: bool,
) -> OpResult {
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
            match mounts::same_device(source, dest_dir) {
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
        let Some(name) = source.file_name().map(std::ffi::OsStr::to_os_string) else {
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
        let _ = std::fmt::Write::write_fmt(&mut summary, format_args!(", {skipped} skipped"));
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

pub(super) fn run_trash(
    ctx: &mut Ctx,
    paths: &[PathBuf],
    trash_root: Option<&Path>,
    cross_device_trash: CrossDeviceTrash,
) -> OpResult {
    if paths.is_empty() {
        return error_result("nothing to delete");
    }
    ctx.progress.entries_total = paths.len() as u64;
    let mut journal = Vec::new();
    let mut errors = Vec::new();
    let mut cancelled = false;
    for path in paths {
        if ctx.cancelled() {
            cancelled = true;
            break;
        }
        let outcome = if let Some(root) = trash_root {
            trash::move_to_trash_in(path, root)
        } else {
            trash::move_to_trash_with_policy(path, cross_device_trash)
        };
        match outcome {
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

pub(super) fn run_delete(ctx: &mut Ctx, paths: &[PathBuf]) -> OpResult {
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

pub(super) fn run_create(path: &Path, is_dir: bool) -> OpResult {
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

pub(super) fn run_chmod(path: &Path, mode: u32) -> OpResult {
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
                crate::fs::format_permissions(old_mode),
                crate::fs::format_permissions(mode & 0o7777)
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

pub(super) fn run_symlink(target: &Path, link: &Path) -> OpResult {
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

pub(super) fn run_touch(path: &Path) -> OpResult {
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

pub(super) fn run_duplicate(ctx: &mut Ctx, paths: &[PathBuf]) -> OpResult {
    if paths.is_empty() {
        return error_result("nothing to duplicate");
    }
    let (bytes_total, entries_total) = match measure_sources(paths) {
        Ok(totals) => totals,
        Err(err) => return error_result(err.to_string()),
    };
    let parent = paths[0]
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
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

pub(super) fn run_restore_trash(ctx: &mut Ctx, moves: &[TrashMove]) -> OpResult {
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
        let _ = std::fmt::Write::write_fmt(&mut summary, format_args!(", {renamed} renamed"));
    }
    if skipped > 0 {
        let _ = std::fmt::Write::write_fmt(&mut summary, format_args!(", {skipped} skipped"));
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
