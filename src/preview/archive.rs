//! Archive listing, bounded entry preview, and safe extraction.
//!
//! All operations here perform file/archive IO and must run on a worker
//! thread. Entry names are normalized and validated; traversal, absolute
//! paths, symlinks, and extraction bombs are rejected or capped.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use tar::Archive;
use xz2::read::XzDecoder;

use crate::fs::format_size;

use super::{PreviewContent, Previewer};

/// Maximum archive entries listed.
pub const MAX_ARCHIVE_ENTRIES: usize = 10_000;
/// Maximum bytes scanned while listing a sequential (tar/compressed) archive.
pub const MAX_ARCHIVE_LIST_SCAN_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum bytes read for one archive entry preview.
pub const MAX_ARCHIVE_PREVIEW_BYTES: usize = 16 * 1024 * 1024;
/// Maximum decompressed bytes for one extracted entry.
pub const MAX_ARCHIVE_EXTRACT_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum cumulative decompressed bytes per extraction request.
pub const MAX_ARCHIVE_EXTRACT_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum entries extracted per request.
pub const MAX_ARCHIVE_EXTRACT_ENTRIES: usize = 2_000;

/// One entry in an archive listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    pub is_symlink: bool,
}

/// Listing of an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveListing {
    pub format: String,
    pub entries: Vec<ArchiveEntry>,
    pub truncated: bool,
    pub skipped_unsafe: usize,
    /// True for single-stream compressed files (`.gz`, `.xz`, `.zst`).
    pub single_stream: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    TarXz,
    TarZst,
    Gz,
    Xz,
    Zst,
    Unsupported,
}

impl ArchiveFormat {
    fn label(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarXz => "tar.xz",
            Self::TarZst => "tar.zst",
            Self::Gz => "gzip",
            Self::Xz => "xz",
            Self::Zst => "zstd",
            Self::Unsupported => "unsupported",
        }
    }
}

fn extension_lower(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

pub fn is_archive_path(path: &Path) -> bool {
    matches!(
        extension_lower(path).as_str(),
        "zip"
            | "tar"
            | "gz"
            | "tgz"
            | "bz2"
            | "tbz2"
            | "xz"
            | "txz"
            | "zst"
            | "zstd"
            | "tzst"
            | "7z"
            | "rar"
            | "lz4"
            | "lzma"
    )
}

fn detect_format(path: &Path) -> ArchiveFormat {
    let ext = extension_lower(path);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "zip" => ArchiveFormat::Zip,
        "tar" => ArchiveFormat::Tar,
        "tgz" => ArchiveFormat::TarGz,
        "txz" => ArchiveFormat::TarXz,
        "tzst" => ArchiveFormat::TarZst,
        "gz" if name.ends_with(".tar.gz") => ArchiveFormat::TarGz,
        "xz" if name.ends_with(".tar.xz") => ArchiveFormat::TarXz,
        "zst" | "zstd" if name.ends_with(".tar.zst") || name.ends_with(".tar.zstd") => {
            ArchiveFormat::TarZst
        }
        "gz" => ArchiveFormat::Gz,
        "xz" => ArchiveFormat::Xz,
        "zst" | "zstd" => ArchiveFormat::Zst,
        _ => {
            // Magic-byte fallback for extensionless files (263 bytes covers tar "ustar" at offset 257).
            let magic = read_magic(path, 263).unwrap_or_default();
            if magic.starts_with(&[0x50, 0x4b, 0x03, 0x04])
                || magic.starts_with(&[0x50, 0x4b, 0x05, 0x06])
            {
                ArchiveFormat::Zip
            } else if magic.starts_with(&[0x1f, 0x8b]) {
                ArchiveFormat::Gz
            } else if magic.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
                ArchiveFormat::Xz
            } else if magic.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
                ArchiveFormat::Zst
            } else if magic.len() >= 263 && &magic[257..262] == b"ustar" {
                ArchiveFormat::Tar
            } else {
                ArchiveFormat::Unsupported
            }
        }
    }
}

fn read_magic(path: &Path, len: usize) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut buffer = vec![0u8; len];
    let read = file.read(&mut buffer)?;
    buffer.truncate(read);
    Ok(buffer)
}

/// Normalizes an archive entry path and reports whether it is safe to use.
/// Returns `None` for absolute paths, traversal (`..`), NUL bytes, or empty
/// names.
pub fn normalize_entry_path(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return None;
    }
    let bytes = replaced.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return None;
    }
    let mut parts = Vec::new();
    for part in replaced.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn single_stream_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    for suffix in [".gz", ".xz", ".zst", ".zstd", ".GZ", ".XZ"] {
        if let Some(stripped) = name.strip_suffix(suffix)
            && !stripped.is_empty()
        {
            return stripped.to_string();
        }
    }
    name
}

fn open_decoder(path: &Path, format: ArchiveFormat) -> Result<Box<dyn Read>, String> {
    let file = File::open(path).map_err(|err| err.to_string())?;
    let reader: Box<dyn Read> = match format {
        ArchiveFormat::Tar
        | ArchiveFormat::TarGz
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZst => {
            unreachable!()
        }
        ArchiveFormat::Zip | ArchiveFormat::Unsupported => {
            return Err("unsupported archive format".to_string());
        }
        ArchiveFormat::Gz => Box::new(GzDecoder::new(file)),
        ArchiveFormat::Xz => Box::new(XzDecoder::new(file)),
        ArchiveFormat::Zst => {
            Box::new(zstd::stream::read::Decoder::new(file).map_err(|err| err.to_string())?)
        }
    };
    Ok(reader)
}

fn open_tar_reader(path: &Path, format: ArchiveFormat) -> Result<Box<dyn Read>, String> {
    let file = File::open(path).map_err(|err| err.to_string())?;
    let reader: Box<dyn Read> = match format {
        ArchiveFormat::Tar => Box::new(file),
        ArchiveFormat::TarGz => Box::new(GzDecoder::new(file)),
        ArchiveFormat::TarXz => Box::new(XzDecoder::new(file)),
        ArchiveFormat::TarZst => {
            Box::new(zstd::stream::read::Decoder::new(file).map_err(|err| err.to_string())?)
        }
        _ => return Err("not a tar archive".to_string()),
    };
    Ok(reader)
}

/// Lists the archive entries with entry-count and scan-size caps.
pub fn list_archive(path: &Path) -> Result<ArchiveListing, String> {
    let metadata = fs::metadata(path).map_err(|err| err.to_string())?;
    if !metadata.is_file() {
        return Err("not a regular file".to_string());
    }
    let format = detect_format(path);
    match format {
        ArchiveFormat::Zip => list_zip(path),
        ArchiveFormat::Tar
        | ArchiveFormat::TarGz
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZst => list_tar(path, format),
        ArchiveFormat::Gz | ArchiveFormat::Xz | ArchiveFormat::Zst => {
            let name = single_stream_name(path);
            let name = normalize_entry_path(&name)
                .ok_or_else(|| "unsafe compressed file name".to_string())?;
            Ok(ArchiveListing {
                format: format.label().to_string(),
                entries: vec![ArchiveEntry {
                    path: name,
                    size: 0,
                    is_dir: false,
                    is_symlink: false,
                }],
                truncated: false,
                skipped_unsafe: 0,
                single_stream: true,
            })
        }
        ArchiveFormat::Unsupported => Err(format!(
            "unsupported archive format ({})",
            extension_lower(path)
        )),
    }
}

fn list_zip(path: &Path) -> Result<ArchiveListing, String> {
    let file = File::open(path).map_err(|err| err.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|err| err.to_string())?;
    let total = archive.len();
    let mut entries = Vec::new();
    let mut skipped_unsafe = 0usize;
    let mut truncated = false;
    for index in 0..total {
        if entries.len() >= MAX_ARCHIVE_ENTRIES {
            truncated = true;
            break;
        }
        let entry = archive.by_index_raw(index).map_err(|err| err.to_string())?;
        let raw_name = entry.name().map_err(|err| err.to_string())?.into_owned();
        let is_dir = entry.is_dir() || raw_name.ends_with('/');
        let raw_name = raw_name.trim_end_matches('/');
        let Some(normalized) = normalize_entry_path(raw_name) else {
            skipped_unsafe += 1;
            continue;
        };
        entries.push(ArchiveEntry {
            path: normalized,
            size: entry.size(),
            is_dir,
            is_symlink: entry.is_symlink(),
        });
    }
    Ok(ArchiveListing {
        format: "zip".to_string(),
        entries,
        truncated,
        skipped_unsafe,
        single_stream: false,
    })
}

fn list_tar(path: &Path, format: ArchiveFormat) -> Result<ArchiveListing, String> {
    let reader = open_tar_reader(path, format)?;
    let limited = reader.take(MAX_ARCHIVE_LIST_SCAN_BYTES);
    let mut archive = Archive::new(limited);
    let mut entries = Vec::new();
    let mut skipped_unsafe = 0usize;
    let mut truncated = false;
    let iterator = archive.entries().map_err(|err| err.to_string())?;
    for item in iterator {
        let entry = match item {
            Ok(entry) => entry,
            Err(err) => {
                if entries.is_empty() {
                    return Err(err.to_string());
                }
                truncated = true;
                break;
            }
        };
        if entries.len() >= MAX_ARCHIVE_ENTRIES {
            truncated = true;
            break;
        }
        let raw_path = entry
            .path()
            .map_err(|err| err.to_string())?
            .to_string_lossy()
            .into_owned();
        let raw_trimmed = raw_path.trim_end_matches('/');
        if raw_trimmed.is_empty() {
            continue;
        }
        let entry_type = entry.header().entry_type();
        let is_dir = entry_type.is_dir() || raw_path.ends_with('/');
        let is_symlink = entry_type.is_symlink() || entry_type.is_hard_link();
        let size = entry.header().size().unwrap_or(0);
        let Some(normalized) = normalize_entry_path(raw_trimmed) else {
            skipped_unsafe += 1;
            continue;
        };
        entries.push(ArchiveEntry {
            path: normalized,
            size,
            is_dir,
            is_symlink,
        });
    }
    Ok(ArchiveListing {
        format: format.label().to_string(),
        entries,
        truncated,
        skipped_unsafe,
        single_stream: false,
    })
}

/// Reads at most `limit` bytes of `entry_path`, returning the bytes and
/// whether the entry was longer than the cap.
pub fn read_entry_bounded(
    archive_path: &Path,
    entry_path: &str,
    limit: usize,
) -> Result<(Vec<u8>, bool), String> {
    let normalized =
        normalize_entry_path(entry_path).ok_or_else(|| "unsafe archive entry path".to_string())?;
    let format = detect_format(archive_path);
    match format {
        ArchiveFormat::Zip => {
            let file = File::open(archive_path).map_err(|err| err.to_string())?;
            let mut archive = zip::ZipArchive::new(file).map_err(|err| err.to_string())?;
            let mut matched = None;
            for index in 0..archive.len() {
                let entry = archive.by_index_raw(index).map_err(|err| err.to_string())?;
                let raw_name = entry.name().map_err(|err| err.to_string())?.into_owned();
                if entry.is_dir() || entry.is_symlink() {
                    continue;
                }
                if normalize_entry_path(raw_name.trim_end_matches('/')).as_deref()
                    == Some(normalized.as_str())
                {
                    matched = Some(index);
                    break;
                }
            }
            let index = matched.ok_or_else(|| format!("entry not found: {normalized}"))?;
            let mut entry = archive.by_index(index).map_err(|err| err.to_string())?;
            read_bounded(&mut entry, limit)
        }
        ArchiveFormat::Tar
        | ArchiveFormat::TarGz
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZst => {
            let reader = open_tar_reader(archive_path, format)?;
            let limited = reader.take(MAX_ARCHIVE_LIST_SCAN_BYTES);
            let mut archive = Archive::new(limited);
            let iterator = archive.entries().map_err(|err| err.to_string())?;
            for item in iterator {
                let mut entry = item.map_err(|err| err.to_string())?;
                let raw_path = entry
                    .path()
                    .map_err(|err| err.to_string())?
                    .to_string_lossy()
                    .into_owned();
                let entry_type = entry.header().entry_type();
                if entry_type.is_dir() || entry_type.is_symlink() || entry_type.is_hard_link() {
                    continue;
                }
                if normalize_entry_path(raw_path.trim_end_matches('/')).as_deref()
                    == Some(normalized.as_str())
                {
                    return read_bounded(&mut entry, limit);
                }
            }
            Err(format!("entry not found: {normalized}"))
        }
        ArchiveFormat::Gz | ArchiveFormat::Xz | ArchiveFormat::Zst => {
            let name = single_stream_name(archive_path);
            if normalized != name {
                return Err(format!("entry not found: {normalized}"));
            }
            let mut reader = open_decoder(archive_path, format)?;
            read_bounded(&mut reader, limit)
        }
        ArchiveFormat::Unsupported => Err(format!(
            "unsupported archive format ({})",
            extension_lower(archive_path)
        )),
    }
}

fn read_bounded(reader: &mut dyn Read, limit: usize) -> Result<(Vec<u8>, bool), String> {
    let mut bytes = Vec::new();
    let take = (limit as u64).saturating_add(1);
    reader
        .take(take)
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    Ok((bytes, truncated))
}

/// Extracts a selected archive entry (file or directory subtree) into
/// `dest_dir`. Returns the created top-level target path.
///
/// Refuses unsafe paths, symlink entries, existing destinations, and
/// decompression bombs; partial output is removed on failure.
pub fn extract_entry(
    archive_path: &Path,
    entry_path: &str,
    dest_dir: &Path,
    cancel: impl Fn() -> bool + Copy,
) -> Result<PathBuf, String> {
    let normalized =
        normalize_entry_path(entry_path).ok_or_else(|| "unsafe archive entry path".to_string())?;
    let listing = list_archive(archive_path)?;
    let prefix = format!("{normalized}/");
    let explicit = listing
        .entries
        .iter()
        .find(|candidate| candidate.path == normalized);
    let has_children = listing
        .entries
        .iter()
        .any(|candidate| candidate.path.starts_with(&prefix));
    if explicit.is_none() && !has_children {
        return Err(format!("entry not found: {normalized}"));
    }
    if explicit.is_some_and(|entry| entry.is_symlink) {
        return Err(format!("refusing to extract symbolic link: {normalized}"));
    }
    let is_dir = explicit.is_some_and(|entry| entry.is_dir) || has_children;
    let dest_root =
        fs::canonicalize(dest_dir).map_err(|err| format!("{}: {err}", dest_dir.display()))?;
    if !dest_root.is_dir() {
        return Err("destination is not a directory".to_string());
    }
    let base_name = normalized
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "invalid entry name".to_string())?;
    let target = dest_root.join(base_name);
    ensure_absent(&target)?;

    if is_dir {
        extract_directory(archive_path, &normalized, &target, &listing, cancel)?;
        Ok(target)
    } else {
        let result =
            write_file_entry(archive_path, &normalized, &target, cancel, &mut 0).map(|_| ());
        if let Err(err) = result {
            let _ = fs::remove_file(&target);
            return Err(err);
        }
        Ok(target)
    }
}

fn ensure_absent(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(format!("destination already exists: {}", path.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

fn ensure_safe_parent(root: &Path, relative: &Path) -> Result<(), String> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                current.push(part);
                match fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(format!(
                                "refusing to traverse symlink in destination: {}",
                                current.display()
                            ));
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(format!("{}: {err}", current.display())),
                }
            }
            _ => return Err("unsafe destination path".to_string()),
        }
    }
    Ok(())
}

fn extract_directory(
    archive_path: &Path,
    entry_dir: &str,
    target: &Path,
    listing: &ArchiveListing,
    cancel: impl Fn() -> bool + Copy,
) -> Result<(), String> {
    let prefix = format!("{entry_dir}/");
    let children: Vec<&ArchiveEntry> = listing
        .entries
        .iter()
        .filter(|entry| entry.path.starts_with(&prefix))
        .collect();
    if children.len() > MAX_ARCHIVE_EXTRACT_ENTRIES {
        return Err("archive directory exceeds extraction entry limit".to_string());
    }
    let wanted: HashSet<String> = children
        .iter()
        .filter(|child| !child.is_dir && !child.is_symlink && child.path != entry_dir)
        .map(|child| child.path.clone())
        .collect();
    match fs::create_dir(target) {
        Ok(()) => {}
        Err(err) => return Err(format!("{}: {err}", target.display())),
    }
    if wanted.is_empty() {
        return Ok(());
    }

    let mut total_written = 0u64;
    let mut written_paths = Vec::new();
    let result = extract_directory_entries(
        archive_path,
        &prefix,
        target,
        &wanted,
        cancel,
        &mut total_written,
        &mut written_paths,
    );
    if let Err(err) = result {
        for path in written_paths.iter().rev() {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_dir_all(target);
        return Err(err);
    }
    Ok(())
}

fn prepare_extracted_file(target: &Path, suffix: &str) -> Result<(PathBuf, File), String> {
    let relative = Path::new(suffix);
    ensure_safe_parent(target, relative)?;
    let output_path = target.join(relative);
    ensure_absent(&output_path)?;
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&output_path)
        .map_err(|err| format!("{}: {err}", output_path.display()))?;
    Ok((output_path, output))
}

fn extract_directory_entries(
    archive_path: &Path,
    prefix: &str,
    target: &Path,
    wanted: &HashSet<String>,
    cancel: impl Fn() -> bool + Copy,
    total_written: &mut u64,
    written_paths: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let format = detect_format(archive_path);
    match format {
        ArchiveFormat::Zip => {
            let file = File::open(archive_path).map_err(|err| err.to_string())?;
            let mut archive = zip::ZipArchive::new(file).map_err(|err| err.to_string())?;
            let mut indices = Vec::new();
            for index in 0..archive.len() {
                if cancel() {
                    return Err("extraction cancelled".to_string());
                }
                let entry = archive.by_index_raw(index).map_err(|err| err.to_string())?;
                if entry.is_dir() || entry.is_symlink() {
                    continue;
                }
                let raw_name = entry.name().map_err(|err| err.to_string())?.into_owned();
                if let Some(normalized) = normalize_entry_path(raw_name.trim_end_matches('/'))
                    && wanted.contains(&normalized)
                {
                    indices.push((index, normalized));
                }
            }
            for (index, normalized) in indices {
                if cancel() {
                    return Err("extraction cancelled".to_string());
                }
                let suffix = &normalized[prefix.len()..];
                let (output_path, mut output) = prepare_extracted_file(target, suffix)?;
                written_paths.push(output_path);
                let mut entry = archive.by_index(index).map_err(|err| err.to_string())?;
                copy_reader(&mut entry, &mut output, &normalized, cancel, total_written)?;
                output.flush().map_err(|err| err.to_string())?;
            }
            Ok(())
        }
        ArchiveFormat::Tar
        | ArchiveFormat::TarGz
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZst => {
            let reader = open_tar_reader(archive_path, format)?;
            let limited = reader.take(MAX_ARCHIVE_LIST_SCAN_BYTES);
            let mut archive = Archive::new(limited);
            let iterator = archive.entries().map_err(|err| err.to_string())?;
            for item in iterator {
                if cancel() {
                    return Err("extraction cancelled".to_string());
                }
                let mut entry = item.map_err(|err| err.to_string())?;
                let entry_type = entry.header().entry_type();
                if entry_type.is_dir() || entry_type.is_symlink() || entry_type.is_hard_link() {
                    continue;
                }
                let raw_path = entry
                    .path()
                    .map_err(|err| err.to_string())?
                    .to_string_lossy()
                    .into_owned();
                if let Some(normalized) = normalize_entry_path(raw_path.trim_end_matches('/'))
                    && wanted.contains(&normalized)
                {
                    let suffix = &normalized[prefix.len()..];
                    let (output_path, mut output) = prepare_extracted_file(target, suffix)?;
                    written_paths.push(output_path);
                    copy_reader(&mut entry, &mut output, &normalized, cancel, total_written)?;
                    output.flush().map_err(|err| err.to_string())?;
                }
            }
            Ok(())
        }
        ArchiveFormat::Gz | ArchiveFormat::Xz | ArchiveFormat::Zst | ArchiveFormat::Unsupported => {
            Err("archive format does not support directory extraction".to_string())
        }
    }
}

fn write_file_entry(
    archive_path: &Path,
    entry_path: &str,
    target: &Path,
    cancel: impl Fn() -> bool + Copy,
    total_written: &mut u64,
) -> Result<u64, String> {
    let normalized =
        normalize_entry_path(entry_path).ok_or_else(|| "unsafe archive entry path".to_string())?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|err| format!("{}: {err}", target.display()))?;
    let format = detect_format(archive_path);
    let written = match format {
        ArchiveFormat::Zip => {
            let file = File::open(archive_path).map_err(|err| err.to_string())?;
            let mut archive = zip::ZipArchive::new(file).map_err(|err| err.to_string())?;
            let mut found = None;
            for index in 0..archive.len() {
                let entry = archive.by_index_raw(index).map_err(|err| err.to_string())?;
                let raw_name = entry.name().map_err(|err| err.to_string())?.into_owned();
                if entry.is_dir() || entry.is_symlink() {
                    continue;
                }
                if normalize_entry_path(raw_name.trim_end_matches('/')).as_deref()
                    == Some(normalized.as_str())
                {
                    found = Some(index);
                    break;
                }
            }
            let index = found.ok_or_else(|| format!("entry not found: {normalized}"))?;
            let mut entry = archive.by_index(index).map_err(|err| err.to_string())?;
            copy_reader(&mut entry, &mut output, &normalized, cancel, total_written)?
        }
        ArchiveFormat::Tar
        | ArchiveFormat::TarGz
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZst => {
            let reader = open_tar_reader(archive_path, format)?;
            let limited = reader.take(MAX_ARCHIVE_LIST_SCAN_BYTES);
            let mut archive = Archive::new(limited);
            let iterator = archive.entries().map_err(|err| err.to_string())?;
            let mut written = None;
            for item in iterator {
                let mut entry = item.map_err(|err| err.to_string())?;
                let raw_path = entry
                    .path()
                    .map_err(|err| err.to_string())?
                    .to_string_lossy()
                    .into_owned();
                let entry_type = entry.header().entry_type();
                if entry_type.is_dir() || entry_type.is_symlink() || entry_type.is_hard_link() {
                    continue;
                }
                if normalize_entry_path(raw_path.trim_end_matches('/')).as_deref()
                    == Some(normalized.as_str())
                {
                    written = Some(copy_reader(
                        &mut entry,
                        &mut output,
                        &normalized,
                        cancel,
                        total_written,
                    )?);
                    break;
                }
            }
            written.ok_or_else(|| format!("entry not found: {normalized}"))?
        }
        ArchiveFormat::Gz | ArchiveFormat::Xz | ArchiveFormat::Zst => {
            let name = single_stream_name(archive_path);
            if normalized != name {
                return Err(format!("entry not found: {normalized}"));
            }
            let mut reader = open_decoder(archive_path, format)?;
            copy_reader(&mut reader, &mut output, &normalized, cancel, total_written)?
        }
        ArchiveFormat::Unsupported => {
            return Err(format!(
                "unsupported archive format ({})",
                extension_lower(archive_path)
            ));
        }
    };
    output.flush().map_err(|err| err.to_string())?;
    Ok(written)
}

fn copy_reader(
    reader: &mut dyn Read,
    output: &mut File,
    entry_path: &str,
    cancel: impl Fn() -> bool + Copy,
    total_written: &mut u64,
) -> Result<u64, String> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut entry_written = 0u64;
    loop {
        if cancel() {
            return Err("extraction cancelled".to_string());
        }
        let read = reader.read(&mut buffer).map_err(|err| err.to_string())?;
        if read == 0 {
            break;
        }
        entry_written = entry_written.saturating_add(read as u64);
        *total_written = total_written.saturating_add(read as u64);
        if entry_written > MAX_ARCHIVE_EXTRACT_ENTRY_BYTES {
            return Err(format!("entry exceeds extraction size limit: {entry_path}"));
        }
        if *total_written > MAX_ARCHIVE_EXTRACT_TOTAL_BYTES {
            return Err("extraction exceeds total size limit".to_string());
        }
        output
            .write_all(&buffer[..read])
            .map_err(|err| err.to_string())?;
    }
    Ok(entry_written)
}

/// Summary preview lines shown in the browse preview pane.
pub struct ArchivePreviewer;

impl Previewer for ArchivePreviewer {
    fn can_handle(&self, entry: &crate::fs::FileEntry) -> bool {
        !entry.is_dir && !entry.is_special && is_archive_path(&entry.path)
    }

    fn preview(&self, entry: &crate::fs::FileEntry) -> PreviewContent {
        match list_archive(&entry.path) {
            Ok(listing) => {
                let mut lines: Vec<String> = vec![
                    format!("Archive ({}) — {}", listing.format, entry.name),
                    format!("File size: {}", format_size(entry.size)),
                    format!(
                        "Entries: {}{}",
                        listing.entries.len(),
                        if listing.truncated {
                            " (truncated)"
                        } else {
                            ""
                        }
                    ),
                ];
                if listing.skipped_unsafe > 0 {
                    lines.push(format!(
                        "Skipped unsafe entries: {}",
                        listing.skipped_unsafe
                    ));
                }
                lines.push(String::new());
                for item in listing.entries.iter().take(120) {
                    let suffix = if item.is_dir {
                        "/".to_string()
                    } else if item.is_symlink {
                        " -> symlink".to_string()
                    } else {
                        format!(" ({})", format_size(item.size))
                    };
                    lines.push(format!("{}{suffix}", item.path));
                }
                if listing.entries.len() > 120 {
                    lines.push(format!("… {} more entries", listing.entries.len() - 120));
                }
                PreviewContent::Text {
                    lines: lines.into_iter().map(ratatui::text::Line::raw).collect(),
                    truncated: listing.truncated,
                }
            }
            Err(err) => PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            if name.ends_with('/') {
                writer
                    .add_directory(name.trim_end_matches('/'), options)
                    .unwrap();
            } else {
                writer.start_file(*name, options).unwrap();
                writer.write_all(data).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    fn make_tar_gz(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, *name, *data).unwrap();
        }
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap();
    }

    #[test]
    fn normalizes_safe_and_rejects_unsafe_paths() {
        assert_eq!(
            normalize_entry_path("./a//b.txt").as_deref(),
            Some("a/b.txt")
        );
        assert_eq!(normalize_entry_path("dir/"), Some("dir".to_string()));
        assert!(normalize_entry_path("../evil").is_none());
        assert!(normalize_entry_path("/etc/passwd").is_none());
        assert!(normalize_entry_path("a/../../b").is_none());
        assert!(normalize_entry_path("C:\\evil").is_none());
        assert!(normalize_entry_path("").is_none());
    }

    #[test]
    fn lists_and_reads_zip_entries_and_skips_traversal() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("sample.zip");
        make_zip(
            &archive,
            &[
                ("dir/", b""),
                ("dir/hello.txt", b"hello world"),
                ("../evil.txt", b"bad"),
            ],
        );
        let listing = list_archive(&archive).unwrap();
        assert_eq!(listing.format, "zip");
        assert!(
            listing
                .entries
                .iter()
                .any(|entry| entry.path == "dir/hello.txt")
        );
        assert_eq!(listing.skipped_unsafe, 1);
        assert!(
            !listing
                .entries
                .iter()
                .any(|entry| entry.path.contains("evil"))
        );

        let (bytes, truncated) = read_entry_bounded(&archive, "dir/hello.txt", 1024).unwrap();
        assert_eq!(bytes, b"hello world");
        assert!(!truncated);

        let (bytes, truncated) = read_entry_bounded(&archive, "dir/hello.txt", 5).unwrap();
        assert_eq!(bytes, b"hello");
        assert!(truncated);
    }

    #[test]
    fn lists_and_reads_tar_gz_entries() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("sample.tar.gz");
        make_tar_gz(
            &archive,
            &[("notes/readme.txt", b"tar contents"), ("top.txt", b"top")],
        );
        let listing = list_archive(&archive).unwrap();
        assert_eq!(listing.format, "tar.gz");
        assert_eq!(listing.entries.len(), 2);
        let (bytes, _) = read_entry_bounded(&archive, "notes/readme.txt", 1024).unwrap();
        assert_eq!(bytes, b"tar contents");
    }

    #[test]
    fn extracts_file_and_directory_without_overwriting() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("sample.zip");
        make_zip(
            &archive,
            &[
                ("pkg/", b""),
                ("pkg/a.txt", b"aaa"),
                ("pkg/sub/b.txt", b"bbb"),
                ("single.txt", b"single"),
            ],
        );
        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();

        let target = extract_entry(&archive, "single.txt", &dest, || false).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"single");
        assert!(extract_entry(&archive, "single.txt", &dest, || false).is_err());

        let dir_target = extract_entry(&archive, "pkg", &dest, || false).unwrap();
        assert_eq!(fs::read(dir_target.join("a.txt")).unwrap(), b"aaa");
        assert_eq!(fs::read(dir_target.join("sub/b.txt")).unwrap(), b"bbb");
        assert!(extract_entry(&archive, "../evil", &dest, || false).is_err());
    }

    #[test]
    fn extracts_implicit_directory_without_directory_entry() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("implicit.zip");
        make_zip(&archive, &[("dir/a.txt", b"a"), ("dir/sub/b.txt", b"b")]);
        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();
        let target = extract_entry(&archive, "dir", &dest, || false).unwrap();
        assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"a");
        assert_eq!(fs::read(target.join("sub/b.txt")).unwrap(), b"b");
    }

    #[test]
    fn extraction_honors_cancellation_and_cleans_up() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("big.zip");
        let data = vec![0u8; 64 * 1024];
        make_zip(&archive, &[("big.bin", &data)]);
        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();
        let result = extract_entry(&archive, "big.bin", &dest, || true);
        assert!(result.is_err());
        assert!(!dest.join("big.bin").exists());
    }

    #[test]
    fn rejects_symlink_entries_on_extract() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("links.tar");
        {
            let file = File::create(&archive).unwrap();
            let mut builder = tar::Builder::new(file);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            builder
                .append_link(&mut header, "link", "/etc/passwd")
                .unwrap();
            builder.finish().unwrap();
        }
        let listing = list_archive(&archive).unwrap();
        assert!(listing.entries.iter().any(|entry| entry.is_symlink));
        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();
        assert!(extract_entry(&archive, "link", &dest, || false).is_err());
    }

    #[test]
    fn handles_single_stream_gzip() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("hello.txt.gz");
        let mut encoder = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::default(),
        );
        encoder.write_all(b"compressed hello").unwrap();
        encoder.finish().unwrap();
        let listing = list_archive(&path).unwrap();
        assert!(listing.single_stream);
        assert_eq!(listing.entries[0].path, "hello.txt");
        let (bytes, _) = read_entry_bounded(&path, "hello.txt", 1024).unwrap();
        assert_eq!(bytes, b"compressed hello");
    }

    #[test]
    fn unsupported_format_reports_clear_error() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("file.7z");
        fs::write(&path, b"7z data").unwrap();
        let err = list_archive(&path).unwrap_err();
        assert!(err.contains("unsupported archive format"));
    }

    #[test]
    fn extraction_cleans_up_on_duplicate_or_conflicting_entries() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();

        let duplicate = tmp.path().join("duplicate.zip");
        make_zip(
            &duplicate,
            &[("pkg/a.txt", b"first"), ("pkg\\a.txt", b"second")],
        );
        let err = extract_entry(&duplicate, "pkg", &dest, || false).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert!(!dest.join("pkg").exists());

        let conflict = tmp.path().join("conflict.zip");
        make_zip(
            &conflict,
            &[("pkg/a.txt", b"file"), ("pkg/a.txt/child.txt", b"nested")],
        );
        let err = extract_entry(&conflict, "pkg", &dest, || false).unwrap_err();
        assert!(!err.is_empty());
        assert!(!dest.join("pkg").exists());
    }

    #[test]
    fn extraction_refuses_to_write_through_existing_symlink_destination() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("pkg.zip");
        make_zip(&archive, &[("pkg/a.txt", b"aaa")]);
        let dest = tmp.path().join("out");
        let outside = tmp.path().join("outside");
        fs::create_dir(&dest).unwrap();
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dest.join("pkg")).unwrap();
        let err = extract_entry(&archive, "pkg", &dest, || false).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert!(!outside.join("a.txt").exists());
    }

    #[test]
    fn bounded_reads_stop_at_the_limit() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("bomb.txt.gz");
        let mut encoder = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let chunk = vec![0u8; 1024 * 1024];
        for _ in 0..8 {
            encoder.write_all(&chunk).unwrap();
        }
        encoder.finish().unwrap();
        let (bytes, truncated) = read_entry_bounded(&path, "bomb.txt", 1024).unwrap();
        assert_eq!(bytes.len(), 1024);
        assert!(truncated);
    }

    #[test]
    fn extensionless_tar_is_detected_by_ustar_magic() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("archive_without_ext");
        {
            let file = File::create(&path).unwrap();
            let mut builder = tar::Builder::new(file);
            let data = b"hello ustar";
            let mut header = tar::Header::new_ustar();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "pkg/file.txt", &data[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let listing = list_archive(&path).unwrap();
        assert_eq!(listing.format, "tar");
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].path, "pkg/file.txt");

        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();
        let extracted = extract_entry(&path, "pkg", &dest, || false).unwrap();
        assert_eq!(
            fs::read(extracted.join("file.txt")).unwrap(),
            b"hello ustar"
        );
    }
}
