//! Versioned, bounded, atomically persisted directory bookmarks (`a-z`, `0-9`).

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const BOOKMARKS_VERSION: u32 = 1;
pub const MAX_BOOKMARKS: usize = 36;
pub const MAX_BOOKMARKS_BYTES: usize = 64 * 1024;

/// Returns true when `c` is a valid bookmark slot (`a-z` or `0-9`).
pub fn is_valid_key(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct BookmarksFile {
    version: u32,
    bookmarks: BTreeMap<String, PathBuf>,
}

impl Default for BookmarksFile {
    fn default() -> Self {
        Self {
            version: BOOKMARKS_VERSION,
            bookmarks: BTreeMap::new(),
        }
    }
}

/// In-memory directory bookmarks table (at most 36 slots: `a-z`, `0-9`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookmarkStore {
    entries: BTreeMap<char, PathBuf>,
}

impl BookmarkStore {
    pub fn get(&self, key: char) -> Option<&PathBuf> {
        self.entries.get(&key)
    }

    pub fn set(&mut self, key: char, path: PathBuf) -> Result<(), String> {
        if !is_valid_key(key) {
            return Err(format!(
                "invalid bookmark key '{key}' (expected a-z or 0-9)"
            ));
        }
        if !path.is_absolute() {
            return Err("bookmark path must be absolute".to_string());
        }
        self.entries.insert(key, path);
        Ok(())
    }

    pub fn remove(&mut self, key: char) -> Option<PathBuf> {
        self.entries.remove(&key)
    }

    pub fn list(&self) -> Vec<(char, PathBuf)> {
        self.entries
            .iter()
            .map(|(&key, path)| (key, path.clone()))
            .collect()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Parses and validates a bookmarks TOML document.
pub fn parse_bookmarks(text: &str) -> Result<BookmarkStore, String> {
    if text.len() > MAX_BOOKMARKS_BYTES {
        return Err("bookmarks file exceeds size limit".to_string());
    }
    let file: BookmarksFile =
        toml::from_str(text).map_err(|err| format!("invalid bookmarks TOML: {err}"))?;
    if file.version != BOOKMARKS_VERSION {
        return Err(format!(
            "unsupported bookmarks version {} (expected {BOOKMARKS_VERSION})",
            file.version
        ));
    }
    if file.bookmarks.len() > MAX_BOOKMARKS {
        return Err(format!("bookmarks exceed {MAX_BOOKMARKS} slots"));
    }
    let mut store = BookmarkStore::default();
    for (raw_key, path) in file.bookmarks {
        let mut chars = raw_key.chars();
        let (Some(key), None) = (chars.next(), chars.next()) else {
            return Err(format!("invalid bookmark key '{raw_key}'"));
        };
        store.set(key, path)?;
    }
    Ok(store)
}

/// Encodes `store` as versioned TOML.
pub fn encode_bookmarks(store: &BookmarkStore) -> Result<String, String> {
    let mut bookmarks = BTreeMap::new();
    for (key, path) in store.list() {
        bookmarks.insert(key.to_string(), path);
    }
    let file = BookmarksFile {
        version: BOOKMARKS_VERSION,
        bookmarks,
    };
    toml::to_string_pretty(&file).map_err(|err| format!("encode bookmarks: {err}"))
}

/// Loads bookmarks from `path`; returns an empty store if the file does not exist.
pub fn load_bookmarks(path: &Path) -> Result<BookmarkStore, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BookmarkStore::default()),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    let mut text = String::new();
    file.take(MAX_BOOKMARKS_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    parse_bookmarks(&text)
}

/// Writes `store` atomically to `path` with mode `0600`.
pub fn save_bookmarks(path: &Path, store: &BookmarkStore) -> Result<(), String> {
    let encoded = encode_bookmarks(store)?;
    write_atomic_0600(path, encoded.as_bytes()).map_err(|err| format!("{}: {err}", path.display()))
}

pub(crate) fn write_atomic_0600(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map_or_else(|| "state".to_string(), |n| n.to_string_lossy().into_owned());
    let temp = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    if let Err(err) = file.write_all(data).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    drop(file);
    fs::rename(&temp, path).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn round_trip_and_atomic_persistence() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("bookmarks.toml");
        assert!(load_bookmarks(&path).unwrap().is_empty());

        let mut store = BookmarkStore::default();
        store
            .set('a', PathBuf::from("/home/user/projects"))
            .unwrap();
        store.set('0', PathBuf::from("/var/log")).unwrap();
        save_bookmarks(&path, &store).unwrap();

        let loaded = load_bookmarks(&path).unwrap();
        assert_eq!(loaded, store);
        assert_eq!(loaded.len(), 2);
    }

    #[test]
    fn rejects_invalid_keys_relative_paths_and_corrupt_toml() {
        let mut store = BookmarkStore::default();
        assert!(store.set('A', PathBuf::from("/tmp")).is_err());
        assert!(store.set('!', PathBuf::from("/tmp")).is_err());
        assert!(store.set('a', PathBuf::from("relative/path")).is_err());

        assert!(parse_bookmarks("not = [valid toml").is_err());
        assert!(parse_bookmarks("version = 99\n").is_err());
        assert!(parse_bookmarks("version = 1\n[bookmarks]\nab = \"/tmp\"\n").is_err());
    }
}
