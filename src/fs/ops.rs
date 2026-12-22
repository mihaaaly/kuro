//! Filesystem operations decoupled from the UI.

use std::fs;
use std::io;
use std::path::Path;

/// Error returned when an operation target already exists.
fn already_exists(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{} already exists", path.display()),
    )
}

fn reject_into_self(from: &Path, to: &Path, is_dir: bool) -> io::Result<()> {
    if is_dir && to.starts_with(from) {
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

/// Creates a new empty file, failing if it already exists.
pub fn create_file(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map(|_| ())
}

/// Creates a new directory, failing if it already exists.
pub fn create_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Renames an entry without overwriting an existing destination.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::symlink_metadata(from)?;
    ensure_dest_absent(to)?;
    fs::rename(from, to)
}

/// Copies a file, symlink, or directory tree without overwriting an existing
/// destination. Partially created destinations are removed on failure.
pub fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    reject_into_self(from, to, metadata.file_type().is_dir())?;
    ensure_dest_absent(to)?;
    let result = copy_inner(from, to);
    if result.is_err() {
        let _ = delete(to);
    }
    result
}

fn copy_inner(from: &Path, to: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        let target = fs::read_link(from)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, to)
        }
        #[cfg(not(unix))]
        {
            let _ = target;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "symlink copy is not supported on this platform",
            ))
        }
    } else if file_type.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_inner(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(from, to).map(|_| ())
    }
}

/// Moves an entry without overwriting an existing destination.
pub fn move_entry(from: &Path, to: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    reject_into_self(from, to, metadata.file_type().is_dir())?;
    ensure_dest_absent(to)?;
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        // Cross-device moves fall back to copy + delete.
        Err(err) if err.raw_os_error() == Some(18) => {
            copy(from, to)?;
            if let Err(delete_err) = delete(from) {
                let _ = delete(to);
                return Err(delete_err);
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Deletes a file, symlink, or directory tree recursively.
pub fn delete(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    let file_type = metadata.file_type();
    if file_type.is_dir() && !file_type.is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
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
    fn copy_preserves_symlinks() {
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
}
