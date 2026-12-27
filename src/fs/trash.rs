//! Freedesktop-style desktop trash support with reversible move records.

#[cfg(target_os = "linux")]
use std::collections::HashSet;
use std::ffi::OsString;
#[cfg(not(target_os = "macos"))]
use std::fs::DirBuilder;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStringExt;
#[cfg(not(target_os = "macos"))]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::CrossDeviceTrash;
use crate::fs::lexical_normalize;
#[cfg(not(target_os = "macos"))]
use crate::fs::mounts;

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

    /// Returns the trash root directory (`<root>` from `<root>/info/<name>.trashinfo`).
    pub fn trash_root(&self) -> Option<&Path> {
        self.info.parent().and_then(Path::parent)
    }
}

/// A resolved desktop trash root and its optional mount top-directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTrashRoot {
    /// Directory containing `files/` and `info/`.
    pub root: PathBuf,
    /// Mount top-directory for per-mount trash roots, used to encode/resolve
    /// relative `Path=` entries in `.trashinfo`. `None` for the home trash.
    pub topdir: Option<PathBuf>,
}

pub const MAX_TRASH_LISTINGS: usize = 5000;
const MAX_TRASH_INFO_BYTES: u64 = 64 * 1024;
#[cfg(not(target_os = "macos"))]
const STICKY_BIT: u32 = 0o1000;

/// Infers the mount top-directory from a standard per-mount trash root path
/// (`$topdir/.Trash-$uid` or `$topdir/.Trash/$uid`). Returns `None` for the
/// home trash or arbitrary custom directories.
pub fn infer_topdir_for_trash_root(trash_root: &Path) -> Option<PathBuf> {
    let name = trash_root.file_name()?.to_str()?;
    if let Some(uid_str) = name.strip_prefix(".Trash-")
        && !uid_str.is_empty()
        && uid_str.bytes().all(|b| b.is_ascii_digit())
    {
        return trash_root.parent().map(Path::to_path_buf);
    }
    if !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_digit())
        && let Some(parent) = trash_root.parent()
        && parent.file_name() == Some(std::ffi::OsStr::new(".Trash"))
    {
        return parent.parent().map(Path::to_path_buf);
    }
    None
}

/// Lists valid entries in a trash root, skipping malformed metadata and
/// entries whose payload is missing. Newest deletion dates sort first.
#[cfg_attr(not(test), allow(dead_code))]
pub fn list_trash(trash_root: &Path) -> io::Result<Vec<TrashListing>> {
    let topdir = infer_topdir_for_trash_root(trash_root);
    list_trash_with_topdir(trash_root, topdir.as_deref())
}

/// Lists valid entries in a trash root, resolving relative `Path=` entries
/// against `topdir` when present.
#[cfg_attr(not(test), allow(dead_code))]
pub fn list_trash_with_topdir(
    trash_root: &Path,
    topdir: Option<&Path>,
) -> io::Result<Vec<TrashListing>> {
    let mut listings = Vec::new();
    collect_trash_listings(trash_root, topdir, MAX_TRASH_LISTINGS, &mut listings)?;
    sort_trash_listings(&mut listings);
    Ok(listings)
}

/// Lists valid entries across multiple trash roots, capping the total at
/// [`MAX_TRASH_LISTINGS`]. Per-mount roots that cannot be read are skipped.
pub fn list_trash_all(roots: &[ResolvedTrashRoot]) -> io::Result<Vec<TrashListing>> {
    let mut listings = Vec::new();
    for (index, resolved) in roots.iter().enumerate() {
        if listings.len() >= MAX_TRASH_LISTINGS {
            break;
        }
        let result = collect_trash_listings(
            &resolved.root,
            resolved.topdir.as_deref(),
            MAX_TRASH_LISTINGS,
            &mut listings,
        );
        if let Err(err) = result {
            // Propagate errors for the primary (home) trash root; skip
            // unreadable per-mount roots so one mount cannot break the view.
            if index == 0 {
                return Err(err);
            }
        }
    }
    sort_trash_listings(&mut listings);
    listings.truncate(MAX_TRASH_LISTINGS);
    Ok(listings)
}

/// Discovers the home trash root plus any existing per-mount trash roots on
/// currently mounted filesystems (Linux only; returns only `home_trash` on
/// other platforms).
pub fn discover_trash_roots(home_trash: &Path) -> Vec<ResolvedTrashRoot> {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut roots = vec![ResolvedTrashRoot {
        root: home_trash.to_path_buf(),
        topdir: None,
    }];
    #[cfg(target_os = "linux")]
    {
        let home_dev = mounts::device_id_or_ancestor(home_trash).ok();
        let uid = unsafe { libc::geteuid() };
        let mut seen = HashSet::new();
        seen.insert(home_trash.to_path_buf());
        for mount_point in mounts::list_mount_points() {
            if let Some(home_dev) = home_dev
                && mounts::device_id(&mount_point).ok() == Some(home_dev)
            {
                continue;
            }
            let shared_base = mount_point.join(".Trash");
            if is_valid_shared_trash_dir(&shared_base) {
                let candidate = shared_base.join(uid.to_string());
                if is_existing_owned_dir(&candidate, uid) && seen.insert(candidate.clone()) {
                    roots.push(ResolvedTrashRoot {
                        root: candidate,
                        topdir: Some(mount_point.clone()),
                    });
                }
            }
            let per_user = mount_point.join(format!(".Trash-{uid}"));
            if is_existing_owned_dir(&per_user, uid) && seen.insert(per_user.clone()) {
                roots.push(ResolvedTrashRoot {
                    root: per_user,
                    topdir: Some(mount_point),
                });
            }
        }
    }
    roots
}

fn sort_trash_listings(listings: &mut [TrashListing]) {
    listings.sort_by(|a, b| {
        b.deletion_date
            .cmp(&a.deletion_date)
            .then_with(|| a.original.cmp(&b.original))
    });
}

fn collect_trash_listings(
    trash_root: &Path,
    topdir: Option<&Path>,
    limit: usize,
    out: &mut Vec<TrashListing>,
) -> io::Result<()> {
    let info_dir = trash_root.join("info");
    let files_dir = trash_root.join("files");
    let entries = match fs::read_dir(&info_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    for entry in entries.flatten() {
        if out.len() >= limit {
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
        let Some((raw_original, deletion_date)) = parse_trash_info(&text) else {
            continue;
        };
        let Some(original) = resolve_info_original_path(&raw_original, topdir) else {
            continue;
        };
        let trashed = files_dir.join(payload_name);
        if fs::symlink_metadata(&trashed).is_err() {
            continue;
        }
        out.push(TrashListing {
            original,
            trashed,
            info,
            deletion_date,
        });
    }
    Ok(())
}

fn resolve_info_original_path(raw: &Path, topdir: Option<&Path>) -> Option<PathBuf> {
    if raw.is_absolute() {
        return Some(lexical_normalize(raw));
    }
    let topdir = topdir?;
    let mut has_normal = false;
    for component in raw.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if !has_normal {
        return None;
    }
    let normalized_top = lexical_normalize(topdir);
    let resolved = lexical_normalize(&normalized_top.join(raw));
    resolved.starts_with(&normalized_top).then_some(resolved)
}

pub(crate) fn parse_trash_info(text: &str) -> Option<(PathBuf, String)> {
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

pub(crate) fn percent_decode(text: &str) -> Option<Vec<u8>> {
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
            .map_or_else(|| home.join(".local/share"), PathBuf::from);
        data_home.join("Trash")
    };
    Ok(root)
}

/// Resolves the appropriate trash root for `path` according to the
/// freedesktop.org Trash specification (on non-macOS Unix) and `policy`.
pub fn resolve_trash_root_for(
    path: &Path,
    policy: CrossDeviceTrash,
) -> io::Result<ResolvedTrashRoot> {
    let home_trash = default_trash_root()?;
    #[cfg(target_os = "macos")]
    {
        let _ = (path, policy);
        Ok(ResolvedTrashRoot {
            root: home_trash,
            topdir: None,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let uid = unsafe { libc::geteuid() };
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canonical_parent = fs::canonicalize(parent).unwrap_or_else(|_| {
            if parent.is_absolute() {
                lexical_normalize(parent)
            } else {
                std::env::current_dir().map_or_else(
                    |_| lexical_normalize(parent),
                    |cwd| lexical_normalize(&cwd.join(parent)),
                )
            }
        });
        let probe_path = match path.file_name() {
            Some(name) => canonical_parent.join(name),
            None => canonical_parent,
        };
        resolve_trash_root_with(&probe_path, &home_trash, policy, uid, mounts::device_id)
    }
}

/// Testable core of [`resolve_trash_root_for`] with injectable device-ID lookup
/// and user ID.
#[cfg(not(target_os = "macos"))]
pub fn resolve_trash_root_with<F>(
    path: &Path,
    home_trash: &Path,
    policy: CrossDeviceTrash,
    uid: u32,
    mut dev_of: F,
) -> io::Result<ResolvedTrashRoot>
where
    F: FnMut(&Path) -> io::Result<u64>,
{
    let item_parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let item_dev = dev_of(item_parent)?;
    if let Ok(home_dev) = mounts::device_id_or_ancestor_with(home_trash, &mut dev_of)
        && home_dev == item_dev
    {
        return Ok(ResolvedTrashRoot {
            root: home_trash.to_path_buf(),
            topdir: None,
        });
    }

    let topdir = mounts::topdir_with(item_parent, &mut dev_of)?;

    // Method 1: `$topdir/.Trash/$uid` when `$topdir/.Trash` is a real directory
    // with the sticky bit set.
    let shared = topdir.join(".Trash");
    if is_valid_shared_trash_dir(&shared) {
        let candidate = shared.join(uid.to_string());
        if ensure_user_trash_dir(&candidate, uid).is_ok() {
            return Ok(ResolvedTrashRoot {
                root: candidate,
                topdir: Some(topdir),
            });
        }
    }

    // Method 2: `$topdir/.Trash-$uid`.
    let per_user = topdir.join(format!(".Trash-{uid}"));
    if ensure_user_trash_dir(&per_user, uid).is_ok() {
        return Ok(ResolvedTrashRoot {
            root: per_user,
            topdir: Some(topdir),
        });
    }

    // Fallback when neither per-mount trash directory can be used.
    match policy {
        CrossDeviceTrash::Home => Ok(ResolvedTrashRoot {
            root: home_trash.to_path_buf(),
            topdir: None,
        }),
        CrossDeviceTrash::Refuse => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "cannot create per-mount trash under {} (use delete_permanent or set [delete] cross_device_trash = \"home\")",
                topdir.display()
            ),
        )),
    }
}

#[cfg(not(target_os = "macos"))]
fn is_valid_shared_trash_dir(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            !meta.file_type().is_symlink()
                && meta.file_type().is_dir()
                && (meta.mode() & STICKY_BIT) != 0
        }
        Err(_) => false,
    }
}

#[cfg(target_os = "linux")]
fn is_existing_owned_dir(path: &Path, expected_uid: u32) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            !meta.file_type().is_symlink()
                && meta.file_type().is_dir()
                && meta.uid() == expected_uid
        }
        Err(_) => false,
    }
}

#[cfg(not(target_os = "macos"))]
fn ensure_user_trash_dir(dir: &Path, expected_uid: u32) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            match DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        Err(err) => return Err(err),
    }
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() || meta.uid() != expected_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a valid user trash directory", dir.display()),
        ));
    }
    for sub in ["files", "info"] {
        let sub_path = dir.join(sub);
        match fs::symlink_metadata(&sub_path) {
            Ok(sub_meta) => {
                if sub_meta.file_type().is_symlink() || !sub_meta.file_type().is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{} is not a directory", sub_path.display()),
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                DirBuilder::new().mode(0o700).create(&sub_path)?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Moves `path` into the desktop trash using the default cross-device policy.
#[allow(dead_code)]
pub fn move_to_trash(path: &Path) -> io::Result<TrashMove> {
    move_to_trash_with_policy(path, CrossDeviceTrash::Home)
}

/// Moves `path` into the appropriate desktop trash root, honoring `policy`
/// when a per-mount trash directory cannot be created.
pub fn move_to_trash_with_policy(path: &Path, policy: CrossDeviceTrash) -> io::Result<TrashMove> {
    let resolved = resolve_trash_root_for(path, policy)?;
    move_to_trash_with_topdir(path, &resolved.root, resolved.topdir.as_deref())
}

/// Moves `path` into a specific trash root (used by tests and custom config).
pub fn move_to_trash_in(path: &Path, trash_root: &Path) -> io::Result<TrashMove> {
    move_to_trash_with_topdir(path, trash_root, None)
}

/// Moves `path` into a specific trash root, writing a relative `Path=` into
/// `.trashinfo` when `topdir` is `Some` and prefixes `path`.
pub fn move_to_trash_with_topdir(
    path: &Path,
    trash_root: &Path,
    topdir: Option<&Path>,
) -> io::Result<TrashMove> {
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

    let info_path = topdir
        .and_then(|top| relative_to_topdir(&original, top))
        .unwrap_or_else(|| original.clone());

    let content = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_path(&info_path),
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

fn relative_to_topdir(original: &Path, topdir: &Path) -> Option<PathBuf> {
    let norm_top = lexical_normalize(topdir);
    if let Ok(rel) = original.strip_prefix(&norm_top)
        && !rel.as_os_str().is_empty()
    {
        return Some(rel.to_path_buf());
    }
    let canon_top = fs::canonicalize(topdir).ok()?;
    let canon_parent = fs::canonicalize(original.parent()?).ok()?;
    let canon_full = canon_parent.join(original.file_name()?);
    let rel = canon_full.strip_prefix(&canon_top).ok()?;
    (!rel.as_os_str().is_empty()).then(|| rel.to_path_buf())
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

pub(crate) fn percent_encode_path(path: &Path) -> String {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(byte as char);
        } else {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("%{byte:02X}"));
        }
    }
    out
}

fn utc_timestamp(time: SystemTime) -> String {
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |duration| {
        i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
    });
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

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn resolve_trash_root_same_device_uses_home() {
        let tmp = TempDir::new().unwrap();
        let home_trash = tmp.path().join("home/Trash");
        let file = tmp.path().join("home/file.txt");
        let resolved =
            resolve_trash_root_with(&file, &home_trash, CrossDeviceTrash::Refuse, 1000, |_| {
                Ok(10)
            })
            .unwrap();
        assert_eq!(resolved.root, home_trash);
        assert!(resolved.topdir.is_none());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn resolve_trash_root_uses_sticky_shared_trash() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap();
        let home_trash = tmp.path().join("home/Trash");
        let mount = tmp.path().join("mnt");
        let sub = mount.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let shared = mount.join(".Trash");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();

        let uid = unsafe { libc::geteuid() };
        let file = sub.join("photo.jpg");
        let mount_clone = mount.clone();
        let resolved = resolve_trash_root_with(
            &file,
            &home_trash,
            CrossDeviceTrash::Refuse,
            uid,
            move |p| {
                if p.starts_with(&mount_clone) {
                    Ok(20)
                } else {
                    Ok(10)
                }
            },
        )
        .unwrap();
        assert_eq!(resolved.root, shared.join(uid.to_string()));
        assert_eq!(resolved.topdir.as_deref(), Some(mount.as_path()));
        let mode = fs::symlink_metadata(&resolved.root).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn resolve_trash_root_rejects_non_sticky_and_symlink_shared_trash() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let uid = unsafe { libc::geteuid() };

        // Case 1: .Trash without sticky bit must be rejected -> falls through to .Trash-$uid.
        let tmp = TempDir::new().unwrap();
        let home_trash = tmp.path().join("home/Trash");
        let mount = tmp.path().join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let shared = mount.join(".Trash");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        let file = mount.join("doc.txt");
        let mount_clone = mount.clone();
        let resolved = resolve_trash_root_with(
            &file,
            &home_trash,
            CrossDeviceTrash::Refuse,
            uid,
            move |p| Ok(if p.starts_with(&mount_clone) { 20 } else { 10 }),
        )
        .unwrap();
        assert_eq!(resolved.root, mount.join(format!(".Trash-{uid}")));
        assert_eq!(resolved.topdir.as_deref(), Some(mount.as_path()));
        assert!(!shared.join(uid.to_string()).exists());

        // Case 2: .Trash symlink must be rejected -> falls through to .Trash-$uid.
        let tmp2 = TempDir::new().unwrap();
        let mount2 = tmp2.path().join("mnt");
        let real_shared = tmp2.path().join("real_shared");
        fs::create_dir_all(&mount2).unwrap();
        fs::create_dir_all(&real_shared).unwrap();
        fs::set_permissions(&real_shared, fs::Permissions::from_mode(0o1777)).unwrap();
        symlink(&real_shared, mount2.join(".Trash")).unwrap();
        let file2 = mount2.join("doc.txt");
        let mount2_clone = mount2.clone();
        let resolved2 = resolve_trash_root_with(
            &file2,
            &home_trash,
            CrossDeviceTrash::Refuse,
            uid,
            move |p| Ok(if p.starts_with(&mount2_clone) { 21 } else { 10 }),
        )
        .unwrap();
        assert_eq!(resolved2.root, mount2.join(format!(".Trash-{uid}")));
        assert_eq!(resolved2.topdir.as_deref(), Some(mount2.as_path()));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn resolve_trash_root_rejects_wrong_owner_and_handles_readonly_fallback() {
        use std::os::unix::fs::PermissionsExt;

        let uid = unsafe { libc::geteuid() };
        let fake_uid = uid.wrapping_add(1);

        // Wrong owner: pre-create .Trash-<fake_uid> owned by current `uid`, then
        // resolve as `fake_uid`. Must reject and obey CrossDeviceTrash policy.
        let tmp = TempDir::new().unwrap();
        let home_trash = tmp.path().join("home/Trash");
        let mount = tmp.path().join("mnt");
        fs::create_dir_all(mount.join(format!(".Trash-{fake_uid}"))).unwrap();
        let file = mount.join("item.txt");
        let m1 = mount.clone();
        let err = resolve_trash_root_with(
            &file,
            &home_trash,
            CrossDeviceTrash::Refuse,
            fake_uid,
            move |p| Ok(if p.starts_with(&m1) { 30 } else { 10 }),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("delete_permanent"));

        let m2 = mount.clone();
        let fallback = resolve_trash_root_with(
            &file,
            &home_trash,
            CrossDeviceTrash::Home,
            fake_uid,
            move |p| Ok(if p.starts_with(&m2) { 30 } else { 10 }),
        )
        .unwrap();
        assert_eq!(fallback.root, home_trash);
        assert!(fallback.topdir.is_none());

        // Read-only mount: skip only when running as root (chmod 0555 does not restrict root).
        if uid != 0 {
            let ro_tmp = TempDir::new().unwrap();
            let ro_mount = ro_tmp.path().join("ro");
            fs::create_dir_all(&ro_mount).unwrap();
            fs::set_permissions(&ro_mount, fs::Permissions::from_mode(0o555)).unwrap();
            let ro_file = ro_mount.join("file.txt");

            let r1 = ro_mount.clone();
            let refused = resolve_trash_root_with(
                &ro_file,
                &home_trash,
                CrossDeviceTrash::Refuse,
                uid,
                move |p| Ok(if p.starts_with(&r1) { 40 } else { 10 }),
            );
            assert!(refused.is_err());

            let r2 = ro_mount.clone();
            let home_fallback = resolve_trash_root_with(
                &ro_file,
                &home_trash,
                CrossDeviceTrash::Home,
                uid,
                move |p| Ok(if p.starts_with(&r2) { 40 } else { 10 }),
            )
            .unwrap();
            assert_eq!(home_fallback.root, home_trash);
            assert!(home_fallback.topdir.is_none());

            let _ = fs::set_permissions(&ro_mount, fs::Permissions::from_mode(0o755));
        }
    }

    #[test]
    fn relative_path_round_trips_through_list_and_restore() {
        let tmp = TempDir::new().unwrap();
        let mount = tmp.path().join("usb");
        let nested = mount.join("docs/sub");
        fs::create_dir_all(&nested).unwrap();
        let trash_root = mount.join(".Trash-1000");
        let original = nested.join("report 1.txt");
        fs::write(&original, b"hello usb").unwrap();

        let record = move_to_trash_with_topdir(&original, &trash_root, Some(&mount)).unwrap();
        let info_text = fs::read_to_string(&record.info).unwrap();
        assert!(
            info_text.contains("Path=docs/sub/report%201.txt\n"),
            "expected relative Path=, got:\n{info_text}"
        );

        let listings = list_trash(&trash_root).unwrap();
        assert_eq!(listings.len(), 1);
        assert_eq!(listings[0].original, lexical_normalize(&original));
        assert_eq!(listings[0].trash_root(), Some(trash_root.as_path()));

        restore_from_trash(&listings[0].as_move()).unwrap();
        assert_eq!(fs::read(&original).unwrap(), b"hello usb");
        assert!(!record.trashed.exists());
        assert!(!record.info.exists());
    }

    #[test]
    fn list_trash_all_merges_roots_and_rejects_relative_parent_escape() {
        let tmp = TempDir::new().unwrap();
        let home_trash = tmp.path().join("home/Trash");
        let mount = tmp.path().join("usb");
        let mount_trash = mount.join(".Trash-1000");
        fs::create_dir_all(&mount).unwrap();

        let a = tmp.path().join("a.txt");
        let b = mount.join("b.txt");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();
        move_to_trash_in(&a, &home_trash).unwrap();
        move_to_trash_with_topdir(&b, &mount_trash, Some(&mount)).unwrap();

        // Malicious relative path escaping topdir must be ignored.
        fs::write(mount_trash.join("files/evil.txt"), b"x").unwrap();
        fs::write(
            mount_trash.join("info/evil.txt.trashinfo"),
            b"[Trash Info]\nPath=../outside.txt\nDeletionDate=2026-01-01T00:00:00\n",
        )
        .unwrap();

        let roots = vec![
            ResolvedTrashRoot {
                root: home_trash.clone(),
                topdir: None,
            },
            ResolvedTrashRoot {
                root: mount_trash.clone(),
                topdir: Some(mount.clone()),
            },
        ];
        let listings = list_trash_all(&roots).unwrap();
        assert_eq!(listings.len(), 2);
        assert!(
            listings
                .iter()
                .any(|e| e.trash_root() == Some(home_trash.as_path()))
        );
        assert!(
            listings
                .iter()
                .any(|e| e.trash_root() == Some(mount_trash.as_path()))
        );
    }

    #[test]
    #[ignore = "requires two distinct filesystems (set KURO_TRASH_DIR on another mount or tmpfs)"]
    fn exdev_home_fallback_moves_file_across_devices() {
        let Some(custom_trash) = std::env::var_os("KURO_TRASH_DIR").map(PathBuf::from) else {
            return;
        };
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("cross-dev.txt");
        fs::write(&file, b"cross-device payload").unwrap();
        let record = move_to_trash_in(&file, &custom_trash).unwrap();
        assert!(!file.exists());
        assert_eq!(fs::read(&record.trashed).unwrap(), b"cross-device payload");
        restore_from_trash(&record).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"cross-device payload");
    }
}
