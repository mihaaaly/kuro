//! Directory previewer: lists the contents of a selected directory.

use crate::fs::{self, FileEntry};

use super::{MAX_DIR_PREVIEW_ENTRIES, PreviewContent, Previewer};

pub struct DirPreviewer;

impl Previewer for DirPreviewer {
    fn can_handle(&self, entry: &FileEntry) -> bool {
        entry.is_dir
    }

    fn preview(&self, entry: &FileEntry) -> PreviewContent {
        match fs::read_dir(&entry.path, false) {
            Ok(entries) => {
                let truncated = entries.len() > MAX_DIR_PREVIEW_ENTRIES;
                let entries = entries.into_iter().take(MAX_DIR_PREVIEW_ENTRIES).collect();
                PreviewContent::Directory { entries, truncated }
            }
            Err(err) => PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn entry_for(path: &std::path::Path) -> FileEntry {
        let meta = fs::metadata(path).unwrap();
        FileEntry {
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path: path.to_path_buf(),
            is_dir: meta.is_dir(),
            size: meta.len(),
            mode: meta.permissions().mode() & 0o7777,
            is_symlink: meta.file_type().is_symlink(),
            is_special: false,
            mtime: 0,
        }
    }

    #[test]
    fn lists_directory_contents_sorted() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("b.txt"), b"b").unwrap();
        fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        fs::write(tmp.path().join(".hidden"), b"h").unwrap();

        let preview = DirPreviewer.preview(&entry_for(tmp.path()));
        match preview {
            PreviewContent::Directory {
                entries, truncated, ..
            } => {
                assert!(!truncated);
                let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
                assert_eq!(names, vec!["sub", "a.txt", "b.txt"]);
            }
            other => panic!("unexpected preview: {other:?}"),
        }
    }

    #[test]
    fn caps_large_directories() {
        let tmp = TempDir::new().unwrap();
        for i in 0..(MAX_DIR_PREVIEW_ENTRIES + 5) {
            fs::write(tmp.path().join(format!("file_{i:04}")), b"").unwrap();
        }
        let preview = DirPreviewer.preview(&entry_for(tmp.path()));
        match preview {
            PreviewContent::Directory {
                entries, truncated, ..
            } => {
                assert!(truncated);
                assert_eq!(entries.len(), MAX_DIR_PREVIEW_ENTRIES);
            }
            other => panic!("unexpected preview: {other:?}"),
        }
    }

    #[test]
    fn reports_missing_directory_as_error() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("missing");
        let entry = FileEntry {
            name: "missing".to_string(),
            path: missing,
            is_dir: true,
            size: 0,
            mode: 0o755,
            is_symlink: false,
            is_special: false,
            mtime: 0,
        };
        assert!(matches!(
            DirPreviewer.preview(&entry),
            PreviewContent::Error(_)
        ));
    }
}
