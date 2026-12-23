//! Freedesktop-style desktop trash support with reversible move records.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::fs::lexical_normalize;

/// Record of a single file or directory moved into the trash, sufficient for
/// undo/restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashMove {
    pub original: PathBuf,
    pub trashed: PathBuf,
    pub info: PathBuf,
}

/// One valid entry discovered in a trash root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashListing {
    pub original: PathBuf,
    pub trashed: PathBuf,
    pub info: PathBuf,
    pub deletion_date: String,
}

impl TrashListing {
    pub fn as_move(&self) -> TrashMove {
        TrashMove {
            original: self.original.clone(),
            trashed: self.trashed.clone(),
            info: self.info.clone(),
        }
    }
}

pub const MAX_TRASH_LISTINGS: usize = 5000;
const MAX_TRASH_INFO_BYTES: u64 = 64 * 1024;

/// Lists valid entries in a trash root, skipping malformed metadata and
/// entries whose payload is missing. Newest deletion dates sort first.
pub fn list_trash(trash_root: &Path) -> io::Result<Vec<TrashListing>> {
    let info_dir = trash_root.join("info");
    let files_dir = trash_root.join("files");
    let entries = match fs::read_dir(&info_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut listings = Vec::new();
    for entry in entries.flatten() {
        if listings.len() >= MAX_TRASH_LISTINGS {
            break;
        }
        let info = entry.path();
        let Some(name) = info.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(payload_name) = name.strip_suffix(".trashinfo") else {
            continue;
        };
        if payload_name.is_empty() {
            continue;
        }
        let metadata = match fs::symlink_metadata(&info) {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => continue,
        };
        if metadata.len() > MAX_TRASH_INFO_BYTES {
            continue;
        }
        let text = match fs::read_to_string(&info) {
            Ok(text) => text,
            Err(_) => continue,
        };
        let Some((original, deletion_date)) = parse_trash_info(&text) else {
            continue;
        };
        if !original.is_absolute() {
            continue;
        }
        let trashed = files_dir.join(payload_name);
        if fs::symlink_metadata(&trashed).is_err() {
            continue;
        }
        listings.push(TrashListing {
            original: lexical_normalize(&original),
            trashed,
            info,
            deletion_date,
        });
    }
    listings.sort_by(|a, b| {
        b.deletion_date
            .cmp(&a.deletion_date)
            .then_with(|| a.original.cmp(&b.original))
    });
    Ok(listings)
}

fn parse_trash_info(text: &str) -> Option<(PathBuf, String)> {
    let mut in_group = false;
    let mut original = None;
    let mut deletion_date = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[Trash Info]" {
            in_group = true;
            continue;
        }
        if !in_group {
            return None;
        }
        if let Some(value) = line.strip_prefix("Path=") {
            original = Some(PathBuf::from(OsString::from_vec(percent_decode(value)?)));
        } else if let Some(value) = line.strip_prefix("DeletionDate=") {
            deletion_date = value.to_string();
        }
    }
    if !in_group {
        return None;
    }
    let original = original?;
    Some((original, deletion_date))
}

fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let hi = percent_nibble(bytes[index + 1])?;
            let lo = percent_nibble(bytes[index + 2])?;
            out.push((hi << 4) | lo);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    if out.contains(&0) {
        return None;
    }
    Some(out)
}

fn percent_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Resolves the desktop trash root, honoring `KURO_TRASH_DIR` for tests and
/// `$XDG_DATA_HOME` on Linux.
pub fn default_trash_root() -> io::Result<PathBuf> {
    if let Some(custom) = std::env::var_os("KURO_TRASH_DIR")
        && !custom.is_empty()
    {
        return Ok(PathBuf::from(custom));
    }
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("HOME is not set; cannot locate trash"))?;
    #[cfg(target_os = "macos")]
    let root = home.join(".Trash");
    #[cfg(not(target_os = "macos"))]
    let root = {
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        data_home.join("Trash")
    };
    Ok(root)
}

/// Moves `path` into the desktop trash.
#[allow(dead_code)]
pub fn move_to_trash(path: &Path) -> io::Result<TrashMove> {
    let root = default_trash_root()?;
    move_to_trash_in(path, &root)
}

/// Moves `path` into a specific trash root (used by tests and custom config).
pub fn move_to_trash_in(path: &Path, trash_root: &Path) -> io::Result<TrashMove> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() && path.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to trash a filesystem root",
        ));
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let original = lexical_normalize(&absolute);
    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    fs::create_dir_all(&files_dir)?;
    fs::create_dir_all(&info_dir)?;

    let name = original
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"))?
        .to_os_string();

    let content = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_path(&original),
        utc_timestamp(SystemTime::now())
    );
    let mut last_collision = None;
    for _ in 0..1000 {
        let (_unique_name, trashed, info) = reserve_unique(&files_dir, &info_dir, &name)?;
        match write_info_file(&info, &content) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
        match move_across_devices_noreplace(&original, &trashed) {
            Ok(()) => {
                return Ok(TrashMove {
                    original,
                    trashed,
                    info,
                });
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&info);
                last_collision = Some(err);
            }
            Err(err) => {
                let _ = fs::remove_file(&info);
                return Err(err);
            }
        }
    }
    Err(last_collision.unwrap_or_else(|| io::Error::other("could not find a free name in trash")))
}

/// Restores a trashed entry to its original path, failing if the original
/// path already exists.
pub fn restore_from_trash(record: &TrashMove) -> io::Result<()> {
    if fs::symlink_metadata(&record.original).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", record.original.display()),
        ));
    }
    if fs::symlink_metadata(&record.trashed).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is missing from trash", record.trashed.display()),
        ));
    }
    if let Some(parent) = record.original.parent() {
        fs::create_dir_all(parent)?;
    }
    move_across_devices_noreplace(&record.trashed, &record.original)?;
    let _ = fs::remove_file(&record.info);
    Ok(())
}

fn write_info_file(path: &Path, content: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(content.as_bytes())?;
    Ok(())
}

fn reserve_unique(
    files_dir: &Path,
    info_dir: &Path,
    name: &OsString,
) -> io::Result<(OsString, PathBuf, PathBuf)> {
    for counter in 0u64..100_000 {
        let candidate = if counter == 0 {
            name.clone()
        } else {
            let mut value = name.clone();
            value.push(format!(".{counter}"));
            value
        };
        let trashed = files_dir.join(&candidate);
        let mut info_name = candidate.clone();
        info_name.push(".trashinfo");
        let info = info_dir.join(&info_name);
        if fs::symlink_metadata(&trashed).is_err() && fs::symlink_metadata(&info).is_err() {
            return Ok((candidate, trashed, info));
        }
    }
    Err(io::Error::other("could not find a free name in trash"))
}

fn move_across_devices_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    match crate::fs::ops::rename_noreplace(from, to) {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
            crate::fs::ops::copy(from, to)?;
            if let Err(delete_err) = crate::fs::ops::delete(from) {
                let _ = crate::fs::ops::delete(to);
                return Err(delete_err);
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn percent_encode_path(path: &Path) -> String {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn utc_timestamp(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        day_secs / 3600,
        (day_secs % 3600) / 60,
        day_secs % 60
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn trashes_file_with_freedesktop_metadata_and_restores() {
        let tmp = TempDir::new().unwrap();
        let trash_root = tmp.path().join("Trash");
        let original = tmp.path().join("my file.txt");
        fs::write(&original, b"data").unwrap();

        let record = move_to_trash_in(&original, &trash_root).unwrap();
        assert!(!original.exists());
        assert_eq!(fs::read(&record.trashed).unwrap(), b"data");
        assert!(record.trashed.starts_with(trash_root.join("files")));
        assert!(record.info.starts_with(trash_root.join("info")));
        let info = fs::read_to_string(&record.info).unwrap();
        assert!(info.starts_with("[Trash Info]\n"));
        assert!(info.contains("Path="));
        assert!(info.contains("my%20file.txt"));
        assert!(info.contains("DeletionDate="));

        restore_from_trash(&record).unwrap();
        assert_eq!(fs::read(&original).unwrap(), b"data");
        assert!(!record.trashed.exists());
        assert!(!record.info.exists());
    }

    #[test]
    fn trashing_collisions_picks_unique_names() {
        let tmp = TempDir::new().unwrap();
        let trash_root = tmp.path().join("Trash");
        let first = tmp.path().join("dup.txt");
        fs::write(&first, b"1").unwrap();
        let one = move_to_trash_in(&first, &trash_root).unwrap();
        fs::write(&first, b"2").unwrap();
        let two = move_to_trash_in(&first, &trash_root).unwrap();
        assert_ne!(one.trashed, two.trashed);
        assert_eq!(fs::read(&two.trashed).unwrap(), b"2");
        assert_eq!(fs::read(&one.trashed).unwrap(), b"1");
    }

    #[test]
    fn trashing_never_clobbers_preexisting_trash_entries() {
        let tmp = TempDir::new().unwrap();
        let trash_root = tmp.path().join("Trash");
        fs::create_dir_all(trash_root.join("files")).unwrap();
        fs::create_dir_all(trash_root.join("info")).unwrap();
        // A stale files/ entry and a stale info/*.trashinfo entry must both be
        // treated as collisions rather than overwritten.
        fs::write(trash_root.join("files/dup.txt"), b"keep-files").unwrap();
        fs::write(trash_root.join("info/dup.txt.trashinfo"), b"keep-info").unwrap();
        let original = tmp.path().join("dup.txt");
        fs::write(&original, b"payload").unwrap();
        let record = move_to_trash_in(&original, &trash_root).unwrap();
        assert_ne!(record.trashed, trash_root.join("files/dup.txt"));
        assert_ne!(record.info, trash_root.join("info/dup.txt.trashinfo"));
        assert_eq!(
            fs::read(trash_root.join("files/dup.txt")).unwrap(),
            b"keep-files"
        );
        assert_eq!(
            fs::read(trash_root.join("info/dup.txt.trashinfo")).unwrap(),
            b"keep-info"
        );
        assert_eq!(fs::read(&record.trashed).unwrap(), b"payload");
    }

    #[test]
    fn restore_never_overwrites_a_target_created_after_check() {
        let tmp = TempDir::new().unwrap();
        let trash_root = tmp.path().join("Trash");
        let original = tmp.path().join("item.txt");
        fs::write(&original, b"original").unwrap();
        let record = move_to_trash_in(&original, &trash_root).unwrap();
        // Simulate a concurrent writer creating the destination before restore.
        fs::write(&original, b"concurrent").unwrap();
        let err = restore_from_trash(&record).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&original).unwrap(), b"concurrent");
        assert!(record.trashed.exists());
    }

    #[test]
    fn restore_refuses_to_overwrite_original() {
        let tmp = TempDir::new().unwrap();
        let trash_root = tmp.path().join("Trash");
        let original = tmp.path().join("item");
        fs::write(&original, b"old").unwrap();
        let record = move_to_trash_in(&original, &trash_root).unwrap();
        fs::write(&original, b"new").unwrap();
        let err = restore_from_trash(&record).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&original).unwrap(), b"new");
        assert!(record.trashed.exists());
    }

    #[test]
    fn trashes_directories_recursively() {
        let tmp = TempDir::new().unwrap();
        let trash_root = tmp.path().join("Trash");
        let dir = tmp.path().join("tree");
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested").join("child.txt"), b"x").unwrap();
        let record = move_to_trash_in(&dir, &trash_root).unwrap();
        assert!(!dir.exists());
        assert!(record.trashed.join("nested/child.txt").exists());
    }

    #[test]
    fn lists_trash_entries_and_skips_malformed_or_missing_payloads() {
        let tmp = TempDir::new().unwrap();
        let trash_root = tmp.path().join("Trash");
        let a = tmp.path().join("alpha file.txt");
        let b = tmp.path().join("beta.txt");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();
        let first = move_to_trash_in(&a, &trash_root).unwrap();
        let second = move_to_trash_in(&b, &trash_root).unwrap();
        fs::create_dir_all(trash_root.join("info")).unwrap();
        fs::write(
            trash_root.join("info/bad.trashinfo"),
            b"[Trash Info]\nPath=%2Ftmp%2Fbad\nDeletionDate=2024-01-01T00:00:00\n",
        )
        .unwrap();
        fs::write(
            trash_root.join("info/garbage.trashinfo"),
            b"not a trash info file",
        )
        .unwrap();
        let mut listings = list_trash(&trash_root).unwrap();
        listings.sort_by(|x, y| x.original.cmp(&y.original));
        assert_eq!(listings.len(), 2);
        assert_eq!(listings[0].original, a);
        assert_eq!(listings[0].trashed, first.trashed);
        assert_eq!(listings[0].as_move().info, first.info);
        assert_eq!(listings[1].original, b);
        assert_eq!(listings[1].trashed, second.trashed);
        assert!(!listings[0].deletion_date.is_empty());
    }

    #[test]
    fn list_trash_missing_root_is_empty() {
        let tmp = TempDir::new().unwrap();
        assert!(list_trash(&tmp.path().join("missing")).unwrap().is_empty());
    }

    #[test]
    fn timestamp_format_is_utc_rfc3339_like() {
        let stamp = utc_timestamp(UNIX_EPOCH + std::time::Duration::from_secs(0));
        assert_eq!(stamp, "1970-01-01T00:00:00");
        let stamp = utc_timestamp(UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000));
        assert_eq!(stamp, "2023-11-14T22:13:20");
    }
}
