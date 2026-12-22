//! Directory reading, sorting, and file entry model.

pub mod ops;

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// A single entry in a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    /// Unix permission bits (mode & 0o7777).
    pub mode: u32,
}

impl FileEntry {
    /// Formats the permission bits like `rwxr-xr-x`.
    pub fn permissions_string(&self) -> String {
        format_permissions(self.mode)
    }
}

/// Formats the low Unix permission bits as a 9-character `rwxrwxrwx` string.
pub fn format_permissions(mode: u32) -> String {
    let mut out = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 0o7;
        out.push(if bits & 0o4 != 0 { 'r' } else { '-' });
        out.push(if bits & 0o2 != 0 { 'w' } else { '-' });
        out.push(if bits & 0o1 != 0 { 'x' } else { '-' });
    }
    out
}

/// Formats a byte count in a compact human-readable form.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Reads `path`, filters hidden entries unless `show_hidden` is set, and sorts
/// the result with directories first, then case-insensitive alphabetical.
pub fn read_dir(path: &Path, show_hidden: bool) -> io::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    for dir_entry in fs::read_dir(path)? {
        let dir_entry = match dir_entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let name = dir_entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let entry_path = dir_entry.path();
        // Follow symlinks so links to directories are navigable; fall back to
        // the symlink's own metadata if the target is unreachable.
        let metadata = fs::metadata(&entry_path)
            .or_else(|_| dir_entry.metadata())
            .ok();
        let (is_dir, size, mode) = match metadata {
            Some(meta) => (
                meta.is_dir(),
                if meta.is_dir() { 0 } else { meta.len() },
                meta.permissions().mode() & 0o7777,
            ),
            None => (false, 0, 0),
        };
        entries.push(FileEntry {
            name,
            path: entry_path,
            is_dir,
            size,
            mode,
        });
    }
    sort_entries(&mut entries);
    Ok(entries)
}

/// Sorts entries in place: directories first, then case-insensitive
/// alphabetical by name, with a case-sensitive tie-breaker.
pub fn sort_entries(entries: &mut [FileEntry]) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn entry(name: &str, is_dir: bool) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(name),
            is_dir,
            size: 0,
            mode: 0o644,
        }
    }

    #[test]
    fn sorts_directories_first_then_case_insensitive() {
        let mut entries = vec![
            entry("zeta", false),
            entry("Beta", true),
            entry("alpha", true),
            entry("apple", false),
            entry("Alpha.txt", false),
        ];
        sort_entries(&mut entries);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "Beta", "Alpha.txt", "apple", "zeta"]);
    }

    #[test]
    fn reads_and_filters_hidden_entries() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("dir_b")).unwrap();
        fs::create_dir(tmp.path().join("dir_a")).unwrap();
        fs::write(tmp.path().join("file.txt"), b"hello").unwrap();
        fs::write(tmp.path().join(".hidden"), b"secret").unwrap();

        let visible = read_dir(tmp.path(), false).unwrap();
        let names: Vec<&str> = visible.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["dir_a", "dir_b", "file.txt"]);
        assert!(visible[0].is_dir);
        assert!(!visible[2].is_dir);
        assert_eq!(visible[2].size, 5);

        let all = read_dir(tmp.path(), true).unwrap();
        let names: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["dir_a", "dir_b", ".hidden", "file.txt"]);
    }

    #[test]
    fn read_dir_propagates_open_errors() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("does-not-exist");
        assert!(read_dir(&missing, false).is_err());
    }

    #[test]
    fn formats_permissions_and_sizes() {
        assert_eq!(format_permissions(0o755), "rwxr-xr-x");
        assert_eq!(format_permissions(0o644), "rw-r--r--");
        assert_eq!(format_permissions(0o000), "---------");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
    }
}
