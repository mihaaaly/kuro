//! Filesystem operations decoupled from the UI, with cancellation, progress
//! callbacks, overwrite support, metadata preservation, and free-space
//! preflight checks.

use std::fs::{self, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

/// Aggregate progress counters for a batch operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OpProgress {
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub entries_done: u64,
    pub entries_total: u64,
}

impl OpProgress {
    pub fn percent(self) -> u8 {
        if let Some(percent) = self
            .bytes_done
            .min(self.bytes_total)
            .checked_mul(100)
            .and_then(|value| value.checked_div(self.bytes_total))
        {
            percent as u8
        } else if let Some(percent) = self
            .entries_done
            .min(self.entries_total)
            .checked_mul(100)
            .and_then(|value| value.checked_div(self.entries_total))
        {
            percent as u8
        } else {
            0
        }
    }
}

/// Error returned when an operation observes its cancellation flag.
pub fn cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "operation cancelled")
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::SeqCst) {
        Err(cancelled_error())
    } else {
        Ok(())
    }
}

/// Error returned when an operation target already exists.
fn already_exists(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{} already exists", path.display()),
    )
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn resolve_for_containment(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let parent_base = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(canon_parent) = fs::canonicalize(parent_base) {
            return canon_parent.join(name);
        }
    }
    super::normalize_path(path)
}

fn reject_into_self(from: &Path, to: &Path, is_dir: bool) -> io::Result<()> {
    let from_resolved = resolve_for_containment(from);
    let to_resolved = resolve_for_containment(to);
    if from == to || from_resolved == to_resolved {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("source and destination are the same: {}", from.display()),
        ));
    }
    if is_dir && (to.starts_with(from) || to_resolved.starts_with(&from_resolved)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("cannot copy or move {} into itself", from.display()),
        ));
    }
    Ok(())
}

fn ensure_dest_absent(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(already_exists(path)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn remove_existing_dest(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn delete_existing(path: &Path) -> io::Result<()> {
    remove_existing_dest(path)
}

/// Recursively measures regular-file bytes and entry count for progress
/// totals. Does not follow symlinks.
pub fn measure_tree(path: &Path) -> io::Result<(u64, u64)> {
    let metadata = fs::symlink_metadata(path)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        Ok((0, 1))
    } else if file_type.is_dir() {
        let mut bytes = 0u64;
        let mut entries = 1u64;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let (child_bytes, child_entries) = measure_tree(&entry.path())?;
            bytes = bytes.saturating_add(child_bytes);
            entries = entries.saturating_add(child_entries);
        }
        Ok((bytes, entries))
    } else if file_type.is_file() {
        Ok((metadata.len(), 1))
    } else {
        Ok((0, 1))
    }
}

/// Available bytes on the filesystem containing `path`.
#[cfg(unix)]
pub fn available_space(path: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(not(unix))]
pub fn available_space(_path: &Path) -> io::Result<u64> {
    Ok(u64::MAX)
}

/// Fails early when `path`'s filesystem cannot hold `required_bytes`.
pub fn ensure_free_space(path: &Path, required_bytes: u64) -> io::Result<()> {
    if required_bytes == 0 {
        return Ok(());
    }
    let available = available_space(path)?;
    if available < required_bytes {
        return Err(io::Error::other(format!(
            "insufficient free space: need {}, available {}",
            super::format_size(required_bytes),
            super::format_size(available)
        )));
    }
    Ok(())
}

/// Creates a new empty file, failing if it already exists.
pub fn create_file(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map(|_| ())
}

/// Creates a new directory, failing if it already exists.
pub fn create_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Atomically renames `from` to `to`, failing if `to` already exists.
///
/// Uses `renameat2(RENAME_NOREPLACE)` on Linux so the existence check and
/// rename cannot race with another process. Falls back to a checked rename
/// where the syscall is unavailable.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_from = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let c_to = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                c_from.as_ptr(),
                libc::AT_FDCWD,
                c_to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EEXIST) => return Err(already_exists(to)),
            Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) => {}
            _ => return Err(err),
        }
    }
    ensure_dest_absent(to)?;
    fs::rename(from, to)
}

/// Renames an entry without overwriting an existing destination.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::symlink_metadata(from)?;
    rename_noreplace(from, to)
}

/// Copies a file, symlink, or directory tree without overwriting an existing
/// destination. Partially created destinations are removed on failure.
pub fn copy(from: &Path, to: &Path) -> io::Result<()> {
    copy_entry_with(from, to, false, &AtomicBool::new(false), &mut |_, _| {})
}

/// Copies an entry with overwrite, cancellation, and progress delta support.
/// Progress callback arguments are `(bytes_done_delta, entries_done_delta)`.
pub fn copy_entry_with(
    from: &Path,
    to: &Path,
    overwrite: bool,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    reject_into_self(from, to, metadata.file_type().is_dir())?;
    if !overwrite {
        ensure_dest_absent(to)?;
    }
    check_cancel(cancel)?;
    copy_inner(from, to, overwrite, cancel, on_progress, &metadata)
}

fn copy_inner(
    from: &Path,
    to: &Path,
    overwrite: bool,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
    metadata: &fs::Metadata,
) -> io::Result<()> {
    check_cancel(cancel)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        if exists(to) {
            if !overwrite {
                return Err(already_exists(to));
            }
            remove_existing_dest(to)?;
        }
        let target = fs::read_link(from)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, to)?;
        }
        #[cfg(not(unix))]
        {
            let _ = target;
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "symlink copy is not supported on this platform",
            ));
        }
        on_progress(0, 1);
        Ok(())
    } else if file_type.is_dir() {
        if exists(to) {
            if !overwrite {
                return Err(already_exists(to));
            }
            remove_existing_dest(to)?;
        }
        fs::create_dir(to)?;
        on_progress(0, 1);
        let dir_result = (|| -> io::Result<()> {
            for entry in fs::read_dir(from)? {
                check_cancel(cancel)?;
                let entry = entry?;
                let child_from = entry.path();
                let child_to = to.join(entry.file_name());
                let child_meta = fs::symlink_metadata(&child_from)?;
                copy_inner(
                    &child_from,
                    &child_to,
                    false,
                    cancel,
                    on_progress,
                    &child_meta,
                )?;
            }
            let _ = fs::set_permissions(to, metadata.permissions());
            preserve_times(to, metadata);
            Ok(())
        })();
        if dir_result.is_err() {
            let _ = delete_existing(to);
        }
        dir_result
    } else if file_type.is_file() {
        if exists(to) && !overwrite {
            return Err(already_exists(to));
        }
        copy_file_atomic(from, to, metadata, cancel, on_progress)
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("unsupported file type: {}", from.display()),
        ))
    }
}

fn copy_file_atomic(
    from: &Path,
    to: &Path,
    metadata: &fs::Metadata,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    let (temp_path, mut output) = create_temp_destination(to)?;
    let result = (|| -> io::Result<()> {
        let mut input = fs::File::open(from)?;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            check_cancel(cancel)?;
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read])?;
            on_progress(read as u64, 0);
        }
        output.flush()?;
        drop(output);
        let _ = fs::set_permissions(&temp_path, metadata.permissions());
        preserve_times(&temp_path, metadata);
        check_cancel(cancel)?;
        if exists(to)
            && fs::symlink_metadata(to)
                .map(|meta| meta.file_type().is_dir())
                .unwrap_or(false)
        {
            remove_existing_dest(to)?;
        }
        fs::rename(&temp_path, to)?;
        on_progress(0, 1);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn create_temp_destination(to: &Path) -> io::Result<(PathBuf, fs::File)> {
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = to.parent().unwrap_or_else(|| Path::new("."));
    let base = to
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| "kuro".into());
    for _ in 0..1024 {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let mut name = base.clone();
        name.push(format!(".kuro-tmp-{}-{counter}", std::process::id()));
        let temp = parent.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other(
        "could not create a temporary destination file",
    ))
}

fn preserve_times(path: &Path, metadata: &fs::Metadata) {
    let (Ok(accessed), Ok(modified)) = (metadata.accessed(), metadata.modified()) else {
        return;
    };
    let times = FileTimes::new()
        .set_accessed(accessed)
        .set_modified(modified);
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .or_else(|_| fs::File::open(path));
    if let Ok(file) = file {
        let _ = file.set_times(times);
    }
}

/// Moves an entry without overwriting an existing destination.
#[cfg_attr(not(test), allow(dead_code))]
pub fn move_entry(from: &Path, to: &Path) -> io::Result<()> {
    move_entry_with(from, to, false, &AtomicBool::new(false), &mut |_, _| {})
}

/// Moves an entry with overwrite, cancellation, and progress support.
/// Cross-device moves fall back to copy + delete with rollback on failure.
pub fn move_entry_with(
    from: &Path,
    to: &Path,
    overwrite: bool,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    reject_into_self(from, to, metadata.file_type().is_dir())?;
    check_cancel(cancel)?;
    if !overwrite {
        match rename_noreplace(from, to) {
            Ok(()) => {
                on_progress(0, 1);
                return Ok(());
            }
            Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
                copy_entry_with(from, to, false, cancel, on_progress)?;
                if check_cancel(cancel).is_err() {
                    let _ = delete_existing(to);
                    return Err(cancelled_error());
                }
                if let Err(delete_err) = delete_with_cancel(from, cancel, &mut |_, _| {}) {
                    let _ = delete_existing(to);
                    return Err(delete_err);
                }
                return Ok(());
            }
            Err(err) => return Err(err),
        }
    }
    let dest_exists = exists(to);
    match fs::rename(from, to) {
        Ok(()) => {
            on_progress(0, 1);
            Ok(())
        }
        Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
            copy_entry_with(from, to, overwrite, cancel, on_progress)?;
            if check_cancel(cancel).is_err() {
                let _ = delete_existing(to);
                return Err(cancelled_error());
            }
            if let Err(delete_err) = delete_with_cancel(from, cancel, &mut |_, _| {}) {
                let _ = delete_existing(to);
                return Err(delete_err);
            }
            Ok(())
        }
        Err(err)
            if overwrite
                && dest_exists
                && matches!(
                    err.raw_os_error(),
                    Some(libc::EISDIR | libc::ENOTDIR | libc::ENOTEMPTY | libc::EEXIST)
                ) =>
        {
            remove_existing_dest(to)?;
            fs::rename(from, to)?;
            on_progress(0, 1);
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Deletes a file, symlink, or directory tree recursively.
pub fn delete(path: &Path) -> io::Result<()> {
    delete_with_cancel(path, &AtomicBool::new(false), &mut |_, _| {})
}

/// Deletes a file, symlink, or directory tree with cancellation/progress.
pub fn delete_with_cancel(
    path: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    check_cancel(cancel)?;
    let metadata = fs::symlink_metadata(path)?;
    let file_type = metadata.file_type();
    if file_type.is_dir() && !file_type.is_symlink() {
        for entry in fs::read_dir(path)? {
            check_cancel(cancel)?;
            let entry = entry?;
            delete_with_cancel(&entry.path(), cancel, on_progress)?;
        }
        fs::remove_dir(path)?;
        on_progress(0, 1);
        Ok(())
    } else {
        fs::remove_file(path)?;
        on_progress(0, 1);
        Ok(())
    }
}

/// Changes permission bits.
pub fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777))
}

/// Returns the current permission bits for an entry.
pub fn mode_of(path: &Path) -> io::Result<u32> {
    use std::os::unix::fs::PermissionsExt;
    Ok(fs::symlink_metadata(path)?.permissions().mode() & 0o7777)
}

/// Creates a symbolic link at `link` pointing to `target`.
pub fn create_symlink(target: &Path, link: &Path) -> io::Result<()> {
    ensure_dest_absent(link)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(not(unix))]
    {
        let _ = target;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symlink creation is not supported on this platform",
        ))
    }
}

/// Updates an entry's modification time, creating an empty file if missing.
pub fn touch(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            let file = if metadata.file_type().is_dir() {
                fs::File::open(path)?
            } else {
                OpenOptions::new().write(true).open(path)?
            };
            file.set_times(FileTimes::new().set_modified(SystemTime::now()))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => create_file(path),
        Err(err) => Err(err),
    }
}

/// Finds a non-colliding sibling destination name (`name_1.ext`).
pub fn unique_destination(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "entry".to_string());
    let (stem, extension) = if let Some((stem, ext)) = name.rsplit_once('.')
        && !stem.is_empty()
    {
        (stem.to_string(), Some(ext.to_string()))
    } else {
        (name, None)
    };
    for counter in 1u64..100_000 {
        let candidate = match &extension {
            Some(ext) => format!("{stem}_{counter}.{ext}"),
            None => format!("{stem}_{counter}"),
        };
        let path = parent.join(candidate);
        if !exists(&path) {
            return path;
        }
    }
    parent.join(format!("{stem}_{}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn create_file_and_dir_handle_collisions() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("new.txt");
        create_file(&file).unwrap();
        assert!(file.is_file());
        let err = create_file(&file).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);

        let dir = tmp.path().join("newdir");
        create_dir(&dir).unwrap();
        assert!(dir.is_dir());
        let err = create_dir(&dir).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        let err = create_file(&dir).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn create_reports_missing_parent() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("nope").join("file.txt");
        let err = create_file(&missing).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn rename_moves_without_overwriting() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        let c = tmp.path().join("c.txt");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();

        let err = rename(&a, &b).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(a.exists());

        rename(&a, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read(&c).unwrap(), b"a");

        let missing = tmp.path().join("missing.txt");
        let err = rename(&missing, &tmp.path().join("out.txt")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn copy_recurses_and_detects_collisions() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::create_dir(src.join("nested")).unwrap();
        fs::write(src.join("top.txt"), b"top").unwrap();
        fs::write(src.join("nested").join("deep.txt"), b"deep").unwrap();

        let dest = tmp.path().join("dest");
        copy(&src, &dest).unwrap();
        assert_eq!(fs::read(dest.join("top.txt")).unwrap(), b"top");
        assert_eq!(
            fs::read(dest.join("nested").join("deep.txt")).unwrap(),
            b"deep"
        );

        let err = copy(&src, &dest).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);

        let missing = tmp.path().join("missing");
        let err = copy(&missing, &tmp.path().join("out")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let err = copy(&src, &src.join("nested-copy")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn copy_preserves_symlinks_and_mode() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("target.txt");
        fs::write(&target, b"data").unwrap();
        let link = tmp.path().join("link.txt");
        symlink(&target, &link).unwrap();

        let dest = tmp.path().join("copied-link.txt");
        copy(&link, &dest).unwrap();
        assert!(
            fs::symlink_metadata(&dest)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&dest).unwrap(), target);

        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let old_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        fs::OpenOptions::new()
            .write(true)
            .open(&target)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old_time))
            .unwrap();
        let copied = tmp.path().join("copied.txt");
        copy(&target, &copied).unwrap();
        assert_eq!(
            fs::symlink_metadata(&copied).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(fs::metadata(&copied).unwrap().modified().unwrap(), old_time);
    }

    #[test]
    fn copy_overwrite_replaces_file_and_directory() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src.txt");
        fs::write(&src, b"new").unwrap();
        let dest = tmp.path().join("dest.txt");
        fs::write(&dest, b"old").unwrap();

        copy_entry_with(&src, &dest, true, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");

        let dir_src = tmp.path().join("dirsrc");
        fs::create_dir(&dir_src).unwrap();
        fs::write(dir_src.join("inside.txt"), b"x").unwrap();
        let dir_dest = tmp.path().join("dirdest");
        fs::create_dir_all(dir_dest.join("old")).unwrap();
        fs::write(dir_dest.join("old/stale.txt"), b"y").unwrap();
        copy_entry_with(
            &dir_src,
            &dir_dest,
            true,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert!(dir_dest.join("inside.txt").is_file());
        assert!(!dir_dest.join("old").exists());
    }

    #[test]
    fn copy_reports_progress_and_cancel_cleans_partial() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("big.bin");
        fs::write(&src, vec![1u8; 200_000]).unwrap();
        let dest = tmp.path().join("big-copy.bin");
        let mut bytes = 0u64;
        let mut entries = 0u64;
        copy_entry_with(&src, &dest, false, &AtomicBool::new(false), &mut |b, e| {
            bytes += b;
            entries += e;
        })
        .unwrap();
        assert_eq!(bytes, 200_000);
        assert_eq!(entries, 1);
        assert_eq!(fs::read(&dest).unwrap().len(), 200_000);

        let cancel = AtomicBool::new(true);
        let dest2 = tmp.path().join("cancelled.bin");
        let err = copy_entry_with(&src, &dest2, false, &cancel, &mut |_, _| {}).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!dest2.exists());

        // Cancelling mid-file removes the partial temp/destination and leaves
        // no stray temporary files behind.
        let cancel = AtomicBool::new(false);
        let dest3 = tmp.path().join("cancelled-mid.bin");
        let mut signed_once = false;
        let err = copy_entry_with(&src, &dest3, false, &cancel, &mut |bytes, _| {
            if bytes > 0 && !signed_once {
                signed_once = true;
                cancel.store(true, Ordering::SeqCst);
            }
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!dest3.exists());
        let leftovers: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".kuro-tmp-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn move_entry_moves_and_detects_collisions() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();
        let err = move_entry(&a, &b).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);

        let c = tmp.path().join("c.txt");
        move_entry(&a, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read(&c).unwrap(), b"a");

        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("inner.txt"), b"inner").unwrap();
        let moved_dir = tmp.path().join("moved_dir");
        move_entry(&dir, &moved_dir).unwrap();
        assert!(!dir.exists());
        assert_eq!(fs::read(moved_dir.join("inner.txt")).unwrap(), b"inner");

        let missing = tmp.path().join("missing");
        let err = move_entry(&missing, &tmp.path().join("out")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn move_overwrite_replaces_existing() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        fs::write(&a, b"new").unwrap();
        fs::write(&b, b"old").unwrap();
        move_entry_with(&a, &b, true, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read(&b).unwrap(), b"new");
    }

    #[test]
    fn delete_removes_files_dirs_symlinks_and_reports_missing() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("file.txt");
        fs::write(&file, b"x").unwrap();
        delete(&file).unwrap();
        assert!(!file.exists());

        let dir = tmp.path().join("tree");
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested").join("child.txt"), b"child").unwrap();
        delete(&dir).unwrap();
        assert!(!dir.exists());

        let target = tmp.path().join("target.txt");
        fs::write(&target, b"keep").unwrap();
        let link = tmp.path().join("link.txt");
        symlink(&target, &link).unwrap();
        delete(&link).unwrap();
        assert!(!fs::symlink_metadata(&link).is_ok());
        assert!(target.exists());

        let err = delete(&tmp.path().join("missing")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn delete_is_cancellable() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("tree");
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested/file.txt"), b"x").unwrap();
        let cancel = AtomicBool::new(true);
        let err = delete_with_cancel(&dir, &cancel, &mut |_, _| {}).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(dir.exists());
    }

    #[test]
    fn unique_destination_finds_free_sibling() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("file.txt");
        fs::write(&file, b"x").unwrap();
        assert_eq!(unique_destination(&file), tmp.path().join("file_1.txt"));
        fs::write(tmp.path().join("file_1.txt"), b"y").unwrap();
        assert_eq!(unique_destination(&file), tmp.path().join("file_2.txt"));
    }

    #[test]
    fn symlink_touch_chmod_and_measure_work() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("target.txt");
        fs::write(&target, b"12345").unwrap();
        let link = tmp.path().join("link");
        create_symlink(&target, &link).unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&link).unwrap(), target);

        chmod(&target, 0o600).unwrap();
        assert_eq!(
            fs::symlink_metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(mode_of(&target).unwrap() & 0o777, 0o600);

        touch(&target).unwrap();
        let touched = tmp.path().join("touched.txt");
        touch(&touched).unwrap();
        assert!(touched.is_file());
        assert!(available_space(tmp.path()).unwrap() > 0);

        let (bytes, entries) = measure_tree(tmp.path()).unwrap();
        assert!(bytes >= 5);
        assert!(entries >= 4);

        let err = ensure_free_space(tmp.path(), u64::MAX).unwrap_err();
        assert!(err.to_string().contains("insufficient free space"));
        ensure_free_space(tmp.path(), 1).unwrap();
    }

    #[test]
    fn progress_percent_uses_bytes_or_entries() {
        let by_bytes = OpProgress {
            bytes_done: 50,
            bytes_total: 100,
            entries_done: 0,
            entries_total: 4,
        };
        assert_eq!(by_bytes.percent(), 50);
        let by_entries = OpProgress {
            bytes_done: 0,
            bytes_total: 0,
            entries_done: 1,
            entries_total: 4,
        };
        assert_eq!(by_entries.percent(), 25);
    }

    #[test]
    fn recursive_delete_never_follows_directory_symlinks() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"keep").unwrap();
        let tree = tmp.path().join("tree");
        fs::create_dir(&tree).unwrap();
        symlink(&outside, tree.join("link-to-outside")).unwrap();
        fs::write(tree.join("own.txt"), b"own").unwrap();

        delete(&tree).unwrap();
        assert!(!tree.exists());
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
    }

    #[test]
    fn copy_preserves_symlink_cycles_without_recursing() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir(&src).unwrap();
        symlink(&src, src.join("self")).unwrap();
        symlink("missing-target", src.join("broken")).unwrap();
        fs::write(src.join("file.txt"), b"x").unwrap();

        let dest = tmp.path().join("dest");
        copy(&src, &dest).unwrap();
        assert!(
            fs::symlink_metadata(dest.join("self"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link(dest.join("broken")).unwrap(),
            PathBuf::from("missing-target")
        );
        assert_eq!(fs::read(dest.join("file.txt")).unwrap(), b"x");
    }

    #[test]
    fn same_source_and_destination_is_rejected() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("same.txt");
        fs::write(&file, b"x").unwrap();
        assert_eq!(
            copy(&file, &file).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            move_entry(&file, &file).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        assert_eq!(
            copy(&dir, &dir.join("inner")).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(file.exists());
    }

    #[test]
    fn overwrite_replaces_symlink_without_touching_target() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("target.txt");
        fs::write(&target, b"keep").unwrap();
        let dest_link = tmp.path().join("dest.txt");
        symlink(&target, &dest_link).unwrap();
        let src = tmp.path().join("src.txt");
        fs::write(&src, b"new").unwrap();

        copy_entry_with(
            &src,
            &dest_link,
            true,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert!(
            !fs::symlink_metadata(&dest_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&dest_link).unwrap(), b"new");
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn handles_invalid_utf8_newline_names_and_sparse_files() {
        use std::os::unix::fs::FileExt;

        let tmp = TempDir::new().unwrap();
        let newline = tmp.path().join("bad-name\nline.txt");
        fs::write(&newline, b"data").unwrap();
        let copied_newline = tmp.path().join("copy-newline.bin");
        copy(&newline, &copied_newline).unwrap();
        assert_eq!(fs::read(&copied_newline).unwrap(), b"data");

        #[cfg(not(target_os = "macos"))]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let odd_name = OsStr::from_bytes(b"bad-\xff-name\nline.txt");
            let odd = tmp.path().join(odd_name);
            fs::write(&odd, b"data").unwrap();
            let copied = tmp.path().join("copy.bin");
            copy(&odd, &copied).unwrap();
            assert_eq!(fs::read(&copied).unwrap(), b"data");
        }

        let sparse = tmp.path().join("sparse.bin");
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&sparse)
            .unwrap();
        file.write_at(&[0x42], 4 * 1024 * 1024).unwrap();
        file.sync_all().unwrap();
        let sparse_copy = tmp.path().join("sparse-copy.bin");
        copy(&sparse, &sparse_copy).unwrap();
        assert_eq!(
            fs::metadata(&sparse_copy).unwrap().len(),
            4 * 1024 * 1024 + 1
        );
        let copied_file = fs::File::open(&sparse_copy).unwrap();
        let mut tail = [0u8; 1];
        copied_file
            .read_exact_at(&mut tail, 4 * 1024 * 1024)
            .unwrap();
        assert_eq!(tail, [0x42]);
    }

    #[test]
    fn overlong_paths_fail_without_panicking_or_leaving_temp_files() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src.txt");
        fs::write(&src, b"x").unwrap();
        let long_name = "a".repeat(5000);
        let dest = tmp.path().join(long_name);
        let err = copy(&src, &dest).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENAMETOOLONG));
        let leftovers: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".kuro-tmp-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn cancelled_overwrite_copy_preserves_existing_destination() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src.bin");
        let dst = tmp.path().join("dst.bin");
        fs::write(&src, vec![b'n'; 256 * 1024]).unwrap();
        fs::write(&dst, b"precious original").unwrap();

        let cancel = AtomicBool::new(false);
        let err = copy_entry_with(&src, &dst, true, &cancel, &mut |bytes, _| {
            if bytes > 0 {
                cancel.store(true, Ordering::SeqCst);
            }
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read(&dst).unwrap(), b"precious original");
    }

    #[test]
    fn reject_into_self_catches_symlink_escape() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        let link = tmp.path().join("alias");
        symlink(&dir, &link).unwrap();

        let err = copy(&dir, &link.join("nested")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
