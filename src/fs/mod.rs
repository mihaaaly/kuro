//! Directory reading, sorting, filtering, and file entry model.

pub mod content_search;
pub mod dir;
pub mod dir_size;
pub mod git;
pub mod journal;
pub mod mounts;
pub mod op_worker;
pub mod ops;
pub mod rename;
pub mod search;
pub mod trash;
pub mod watcher;

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Maximum number of symlink hops followed while collecting entry metadata.
/// Keeps metadata traversal bounded on hostile or cyclic symlink trees.
pub const MAX_SYMLINK_HOPS: usize = 16;

/// A single entry in a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    /// Modification time in seconds since the Unix epoch (0 when unknown).
    pub mtime: i64,
    /// Unix permission bits (mode & 0o7777).
    pub mode: u32,
    /// True when the directory entry itself is a symbolic link.
    pub is_symlink: bool,
    /// True for FIFOs, sockets, and device nodes (or symlinks resolving to
    /// one). Content previews must be skipped for these.
    pub is_special: bool,
}

impl FileEntry {
    /// Formats the permission bits like `rwxr-xr-x`.
    pub fn permissions_string(&self) -> String {
        format_permissions(self.mode)
    }
}

/// Result of reading a directory, including non-fatal per-entry errors.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirListing {
    pub entries: Vec<FileEntry>,
    /// Entries of the parent directory, populated by directory snapshots.
    pub parent_entries: Vec<FileEntry>,
    /// Number of entries or iterator items that could not be read.
    pub unreadable_entries: usize,
    /// First error message encountered while reading individual entries.
    pub first_error: Option<String>,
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

/// Builds a `FileEntry` for a single path, following symlinks with the same
/// bounded traversal rules used for directory listings.
pub fn entry_for_path(path: &Path) -> io::Result<FileEntry> {
    let lmeta = fs::symlink_metadata(path)?;
    let is_symlink = lmeta.file_type().is_symlink();
    let (is_dir, size, mode, is_special, mtime) = match resolve_metadata(path, &lmeta) {
        Ok(meta) => {
            let is_dir = meta.is_dir();
            let file_type = meta.file_type();
            let is_special = !file_type.is_file() && !file_type.is_dir();
            (
                is_dir,
                if is_dir { 0 } else { meta.len() },
                meta.permissions().mode() & 0o7777,
                is_special,
                mtime_secs(&meta),
            )
        }
        Err(_) => (
            false,
            lmeta.len(),
            lmeta.permissions().mode() & 0o7777,
            false,
            mtime_secs(&lmeta),
        ),
    };
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    Ok(FileEntry {
        name,
        path: path.to_path_buf(),
        is_dir,
        size,
        mtime,
        mode,
        is_symlink,
        is_special,
    })
}

/// Resolves `path` to an absolute canonical path when possible, falling back
/// to an absolute lexical path. May perform filesystem IO and is intended for
/// worker threads and tests.
pub fn normalize_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            lexical_normalize(path)
        } else {
            std::env::current_dir().map_or_else(
                |_| path.to_path_buf(),
                |cwd| lexical_normalize(&cwd.join(path)),
            )
        }
    })
}

/// Purely lexical path normalization (`.` and `..` components only, no IO).
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) | None => {
                    if !path.is_absolute() {
                        out.push(Component::ParentDir.as_os_str());
                    }
                }
                _ => out.push(Component::ParentDir.as_os_str()),
            },
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Reads `path`, filters hidden entries unless `show_hidden` is set, and sorts
/// the result with directories first, then case-insensitive alphabetical.
pub fn read_dir(path: &Path, show_hidden: bool) -> io::Result<Vec<FileEntry>> {
    read_dir_detailed(path, show_hidden).map(|listing| listing.entries)
}

/// Reads `path` like [`read_dir`], collecting per-entry errors instead of
/// aborting the whole listing. Opening the directory itself still fails with
/// an error.
pub fn read_dir_detailed(path: &Path, show_hidden: bool) -> io::Result<DirListing> {
    read_dir_detailed_options(path, show_hidden, true)
}

/// Like [`read_dir_detailed`], optionally following symlinks for metadata.
pub fn read_dir_detailed_options(
    path: &Path,
    show_hidden: bool,
    follow_symlinks: bool,
) -> io::Result<DirListing> {
    let mut listing = DirListing::default();
    for dir_entry in fs::read_dir(path)? {
        let dir_entry = match dir_entry {
            Ok(entry) => entry,
            Err(err) => {
                listing.unreadable_entries += 1;
                listing.first_error.get_or_insert_with(|| err.to_string());
                continue;
            }
        };
        let name = dir_entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let entry_path = dir_entry.path();
        let lmeta = match fs::symlink_metadata(&entry_path) {
            Ok(meta) => meta,
            Err(err) => {
                listing.unreadable_entries += 1;
                listing.first_error.get_or_insert_with(|| err.to_string());
                listing.entries.push(FileEntry {
                    name,
                    path: entry_path,
                    is_dir: false,
                    size: 0,
                    mtime: 0,
                    mode: 0,
                    is_symlink: false,
                    is_special: false,
                });
                continue;
            }
        };
        let is_symlink = lmeta.file_type().is_symlink();
        let (is_dir, size, mode, is_special, mtime) = if is_symlink && !follow_symlinks {
            (
                false,
                lmeta.len(),
                lmeta.permissions().mode() & 0o7777,
                false,
                mtime_secs(&lmeta),
            )
        } else {
            match resolve_metadata(&entry_path, &lmeta) {
                Ok(meta) => {
                    let is_dir = meta.is_dir();
                    let file_type = meta.file_type();
                    let is_special = !file_type.is_file() && !file_type.is_dir();
                    (
                        is_dir,
                        if is_dir { 0 } else { meta.len() },
                        meta.permissions().mode() & 0o7777,
                        is_special,
                        mtime_secs(&meta),
                    )
                }
                // Broken symlinks and symlink cycles fall back to the link's
                // own metadata and are never treated as special content sources.
                Err(_) => (
                    false,
                    0,
                    lmeta.permissions().mode() & 0o7777,
                    false,
                    mtime_secs(&lmeta),
                ),
            }
        };
        listing.entries.push(FileEntry {
            name,
            path: entry_path,
            is_dir,
            size,
            mtime,
            mode,
            is_symlink,
            is_special,
        });
    }
    sort_entries(&mut listing.entries);
    Ok(listing)
}

/// Resolves entry metadata, following symlinks with a bounded hop count and
/// cycle detection. Non-symlinks return their metadata unchanged.
fn resolve_metadata(path: &Path, lmeta: &fs::Metadata) -> io::Result<fs::Metadata> {
    if !lmeta.file_type().is_symlink() {
        return Ok(lmeta.clone());
    }
    let mut current = lexical_normalize(path);
    let mut visited = HashSet::new();
    for _ in 0..=MAX_SYMLINK_HOPS {
        let meta = fs::symlink_metadata(&current)?;
        if !meta.file_type().is_symlink() {
            return Ok(meta);
        }
        if !visited.insert(current.clone()) {
            return Err(io::Error::other("symlink cycle detected"));
        }
        let target = fs::read_link(&current)?;
        let next = if target.is_absolute() {
            target
        } else {
            current
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .join(target)
        };
        current = lexical_normalize(&next);
    }
    Err(io::Error::other(format!(
        "too many symlink hops (max {MAX_SYMLINK_HOPS})"
    )))
}

fn mtime_secs(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| {
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Field used to order directory listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Size,
    Mtime,
    Extension,
}

impl SortKey {
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Size => "size",
            Self::Mtime => "mtime",
            Self::Extension => "ext",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Name => Self::Size,
            Self::Size => Self::Mtime,
            Self::Mtime => Self::Extension,
            Self::Extension => Self::Name,
        }
    }
}

/// Session sort configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortConfig {
    pub key: SortKey,
    pub reverse: bool,
    pub dirs_first: bool,
}

impl Default for SortConfig {
    fn default() -> Self {
        Self {
            key: SortKey::Name,
            reverse: false,
            dirs_first: true,
        }
    }
}

impl SortConfig {
    pub fn cycle_key(&mut self) {
        self.key = self.key.next();
    }

    pub fn toggle_reverse(&mut self) {
        self.reverse = !self.reverse;
    }

    pub fn toggle_dirs_first(&mut self) {
        self.dirs_first = !self.dirs_first;
    }

    pub fn label(self) -> String {
        format!(
            "{} {}{}",
            self.key.label(),
            if self.reverse { "desc" } else { "asc" },
            if self.dirs_first {
                " dirs-first"
            } else {
                " mixed"
            }
        )
    }

    /// Sorts entries according to this configuration. Directory grouping is
    /// applied independently of `reverse`, so reversing never mixes
    /// directories into the files group when `dirs_first` is enabled.
    pub fn apply(self, entries: &mut [FileEntry]) {
        self.apply_with_sizes(entries, |_| None);
    }

    /// Like [`Self::apply`], using `dir_size(entry)` when `key == SortKey::Size`
    /// and a computed directory size is available (falling back to `entry.size`).
    pub fn apply_with_sizes<F>(self, entries: &mut [FileEntry], dir_size: F)
    where
        F: Fn(&FileEntry) -> Option<u64>,
    {
        entries.sort_by(|a, b| {
            let group = if self.dirs_first {
                b.is_dir.cmp(&a.is_dir)
            } else {
                Ordering::Equal
            };
            let ordering = match self.key {
                SortKey::Size => {
                    let a_size = if a.is_dir {
                        dir_size(a).unwrap_or(a.size)
                    } else {
                        a.size
                    };
                    let b_size = if b.is_dir {
                        dir_size(b).unwrap_or(b.size)
                    } else {
                        b.size
                    };
                    a_size.cmp(&b_size)
                }
                key => compare_key(a, b, key),
            };
            let ordering = if self.reverse {
                ordering.reverse()
            } else {
                ordering
            };
            group
                .then(ordering)
                .then_with(|| cmp_ignore_case(&a.name, &b.name))
                .then_with(|| a.name.cmp(&b.name))
        });
    }
}

fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

fn compare_key(a: &FileEntry, b: &FileEntry, key: SortKey) -> Ordering {
    match key {
        SortKey::Name => cmp_ignore_case(&a.name, &b.name).then_with(|| a.name.cmp(&b.name)),
        SortKey::Size => a.size.cmp(&b.size),
        SortKey::Mtime => a.mtime.cmp(&b.mtime),
        SortKey::Extension => {
            let ext_a = extension_of(&a.name);
            let ext_b = extension_of(&b.name);
            cmp_ignore_case(ext_a, ext_b)
                .then_with(|| cmp_ignore_case(&a.name, &b.name))
                .then_with(|| a.name.cmp(&b.name))
        }
    }
}

fn extension_of(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext,
        _ => "",
    }
}

/// Sorts entries in place: directories first, then case-insensitive
/// alphabetical by name, with a case-sensitive tie-breaker.
pub fn sort_entries(entries: &mut [FileEntry]) {
    SortConfig::default().apply(entries);
}

/// Case-insensitive substring filter used by incremental directory filtering.
pub fn matches_filter(name: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    name.to_lowercase().contains(&query.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;
    use tempfile::TempDir;

    fn entry(name: &str, is_dir: bool) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(name),
            is_dir,
            size: 0,
            mtime: 0,
            mode: 0o644,
            is_symlink: false,
            is_special: false,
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
        assert!(!visible[2].is_symlink);
        assert!(!visible[2].is_special);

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

    #[test]
    fn lexical_normalize_resolves_dots_without_touching_disk() {
        assert_eq!(
            lexical_normalize(Path::new("/a/b/../c")),
            PathBuf::from("/a/c")
        );
        assert_eq!(lexical_normalize(Path::new("/../a")), PathBuf::from("/a"));
        assert_eq!(lexical_normalize(Path::new("a/./b/..")), PathBuf::from("a"));
        assert_eq!(lexical_normalize(Path::new("..")), PathBuf::from(".."));
    }

    #[test]
    fn detects_sockets_as_special_files() {
        let tmp = TempDir::new().unwrap();
        let socket_path = tmp.path().join("sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let listing = read_dir_detailed(tmp.path(), false).unwrap();
        assert_eq!(listing.entries.len(), 1);
        let sock = &listing.entries[0];
        assert_eq!(sock.name, "sock");
        assert!(sock.is_special);
        assert!(!sock.is_dir);
    }

    #[test]
    fn broken_symlinks_and_cycles_are_listed_safely() {
        let tmp = TempDir::new().unwrap();
        symlink("missing-target", tmp.path().join("broken")).unwrap();
        symlink("cycle_b", tmp.path().join("cycle_a")).unwrap();
        symlink("cycle_a", tmp.path().join("cycle_b")).unwrap();
        symlink(
            std::iter::repeat_n("hop/", MAX_SYMLINK_HOPS + 4)
                .collect::<String>()
                .trim_end_matches('/'),
            tmp.path().join("long_chain"),
        )
        .unwrap();

        let listing = read_dir_detailed(tmp.path(), false).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["broken", "cycle_a", "cycle_b", "long_chain"]);
        for entry in &listing.entries {
            assert!(entry.is_symlink);
            assert!(!entry.is_dir);
            assert!(!entry.is_special);
        }
        assert_eq!(listing.unreadable_entries, 0);
    }

    #[test]
    fn symlink_to_directory_is_navigable() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("real")).unwrap();
        symlink(tmp.path().join("real"), tmp.path().join("link")).unwrap();
        let listing = read_dir_detailed(tmp.path(), false).unwrap();
        let link = listing.entries.iter().find(|e| e.name == "link").unwrap();
        assert!(link.is_dir);
        assert!(link.is_symlink);
    }

    #[test]
    fn symlink_metadata_traversal_is_capped() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("real.txt"), b"data").unwrap();
        let total = MAX_SYMLINK_HOPS + 2;
        for index in (0..total).rev() {
            let target = if index + 1 == total {
                "real.txt".to_string()
            } else {
                format!("link_{:03}", index + 1)
            };
            symlink(&target, tmp.path().join(format!("link_{index:03}"))).unwrap();
        }

        let longest = tmp.path().join("link_000");
        let lmeta = fs::symlink_metadata(&longest).unwrap();
        assert!(resolve_metadata(&longest, &lmeta).is_err());

        let short = tmp.path().join(format!("link_{:03}", total - 1));
        let smeta = fs::symlink_metadata(&short).unwrap();
        assert!(resolve_metadata(&short, &smeta).unwrap().is_file());

        let listing = read_dir_detailed(tmp.path(), false).unwrap();
        assert_eq!(listing.entries.len(), total + 1);
        assert!(listing.entries.iter().all(|entry| !entry.is_dir));
    }

    fn entry_with(name: &str, is_dir: bool, size: u64, mtime: i64) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(name),
            is_dir,
            size,
            mtime,
            mode: 0o644,
            is_symlink: false,
            is_special: false,
        }
    }

    fn names(entries: &[FileEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn sort_config_supports_all_keys_and_reverse() {
        let mut entries = vec![
            entry_with("beta.txt", false, 10, 300),
            entry_with("alpha.rs", false, 30, 100),
            entry_with("gamma.zip", false, 20, 200),
            entry_with("folder", true, 0, 50),
        ];

        let mut sort = SortConfig::default();
        sort.apply(&mut entries);
        assert_eq!(
            names(&entries),
            vec!["folder", "alpha.rs", "beta.txt", "gamma.zip"]
        );
        // Directories stay grouped even when reverse is on.
        sort.reverse = true;
        sort.apply(&mut entries);
        assert_eq!(
            names(&entries),
            vec!["folder", "gamma.zip", "beta.txt", "alpha.rs"]
        );
        // Disabling dirs-first mixes directories with files.
        sort.dirs_first = false;
        sort.apply(&mut entries);
        assert_eq!(
            names(&entries),
            vec!["gamma.zip", "folder", "beta.txt", "alpha.rs"]
        );

        let mut size_entries = entries.clone();
        SortConfig {
            key: SortKey::Size,
            reverse: false,
            dirs_first: true,
        }
        .apply(&mut size_entries);
        assert_eq!(
            names(&size_entries),
            vec!["folder", "beta.txt", "gamma.zip", "alpha.rs"]
        );

        let mut mtime_entries = entries.clone();
        SortConfig {
            key: SortKey::Mtime,
            reverse: false,
            dirs_first: true,
        }
        .apply(&mut mtime_entries);
        assert_eq!(
            names(&mtime_entries),
            vec!["folder", "alpha.rs", "gamma.zip", "beta.txt"]
        );

        let mut ext_entries = entries.clone();
        SortConfig {
            key: SortKey::Extension,
            reverse: false,
            dirs_first: true,
        }
        .apply(&mut ext_entries);
        assert_eq!(
            names(&ext_entries),
            vec!["folder", "alpha.rs", "beta.txt", "gamma.zip"]
        );
    }

    #[test]
    fn filter_matches_case_insensitively() {
        assert!(matches_filter("Report.PDF", "report"));
        assert!(matches_filter("Report.PDF", "pdf"));
        assert!(matches_filter("Report.PDF", ""));
        assert!(!matches_filter("Report.PDF", "txt"));
    }
    #[test]
    fn follow_symlinks_option_controls_symlink_metadata() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("target")).unwrap();
        symlink(tmp.path().join("target"), tmp.path().join("link")).unwrap();

        let followed = read_dir_detailed_options(tmp.path(), false, true).unwrap();
        let link = followed
            .entries
            .iter()
            .find(|entry| entry.name == "link")
            .unwrap();
        assert!(link.is_symlink);
        assert!(link.is_dir);

        let unfollowed = read_dir_detailed_options(tmp.path(), false, false).unwrap();
        let link = unfollowed
            .entries
            .iter()
            .find(|entry| entry.name == "link")
            .unwrap();
        assert!(link.is_symlink);
        assert!(!link.is_dir);
        assert!(!link.is_special);
    }

    #[test]
    fn handles_broken_symlinks_and_symlink_cycles_without_hanging() {
        let tmp = TempDir::new().unwrap();
        symlink("does-not-exist", tmp.path().join("broken")).unwrap();
        symlink("cycle-b", tmp.path().join("cycle-a")).unwrap();
        symlink("cycle-a", tmp.path().join("cycle-b")).unwrap();

        let listing = read_dir_detailed_options(tmp.path(), false, true).unwrap();
        let broken = listing.entries.iter().find(|e| e.name == "broken").unwrap();
        assert!(broken.is_symlink);
        assert!(!broken.is_dir);
        assert!(!broken.is_special);
        let cycle = listing
            .entries
            .iter()
            .find(|e| e.name == "cycle-a")
            .unwrap();
        assert!(cycle.is_symlink);
        assert!(!cycle.is_dir);
        assert_eq!(listing.unreadable_entries, 0);
    }

    #[test]
    fn preserves_unicode_invalid_utf8_newline_and_escape_names() {
        let tmp = TempDir::new().unwrap();
        let newline = tmp.path().join("line\nbreak.txt");
        let escape = tmp.path().join("esc\x1b[31m.txt");
        let unicode = tmp.path().join("résumé 日本語.txt");
        #[cfg(not(target_os = "macos"))]
        let invalid = {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            Some(tmp.path().join(OsStr::from_bytes(b"bad-\xff-name.txt")))
        };
        #[cfg(target_os = "macos")]
        let invalid: Option<std::path::PathBuf> = None;
        let mut paths = vec![newline.clone(), escape.clone(), unicode.clone()];
        if let Some(path) = &invalid {
            paths.push(path.clone());
        }
        for path in &paths {
            fs::write(path, b"x").unwrap();
        }
        let listing = read_dir_detailed(tmp.path(), false).unwrap();
        assert_eq!(listing.entries.len(), paths.len());
        assert_eq!(listing.unreadable_entries, 0);
        if let Some(invalid) = &invalid {
            assert!(listing.entries.iter().any(|e| e.path == *invalid));
        }
        assert!(listing.entries.iter().any(|e| e.path == newline));
        assert!(listing.entries.iter().any(|e| e.path == escape));
        assert!(listing.entries.iter().any(|e| e.path == unicode));
        // Lossy display names stay valid UTF-8 and keep sorting deterministic.
        let sorted = read_dir(tmp.path(), false).unwrap();
        assert_eq!(sorted.len(), paths.len());
    }

    #[test]
    fn reports_permission_denied_directory_listing() {
        use std::os::unix::fs::PermissionsExt;

        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tmp = TempDir::new().unwrap();
        let secret = tmp.path().join("secret");
        fs::create_dir(&secret).unwrap();
        fs::write(secret.join("hidden.txt"), b"x").unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        let result = read_dir_detailed(&secret, false);
        // Restore permissions before asserting so TempDir cleanup always works.
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o755)).unwrap();
        let err = result.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(secret.join("hidden.txt").is_file());
    }
}
