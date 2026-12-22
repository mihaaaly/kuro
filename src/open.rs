//! File-kind classification and terminal-only opening policy.
//!
//! The UI thread may only use [`quick_classify`], which relies on directory
//! status, the file extension, and permission bits. Content sniffing uses
//! [`Classifier::classify`] and must run on the preview worker thread.

use std::fs::File;
use std::io::{self, Read};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lru::LruCache;

use crate::fs::FileEntry;
use crate::preview::text::BINARY_SNIFF_BYTES;

/// Maximum number of cached path classifications.
pub const CLASSIFICATION_CACHE_CAPACITY: usize = 64;

/// File categories that drive `Enter` dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    Dir,
    Text,
    Image,
    Pdf,
    Archive,
    Audio,
    Video,
    Binary,
    Executable,
    Special,
    Unsupported,
}

impl FileKind {
    /// Human-readable label used in metadata overlays.
    pub fn label(self) -> &'static str {
        match self {
            Self::Dir => "Directory",
            Self::Text => "Text file",
            Self::Image => "Image",
            Self::Pdf => "PDF document",
            Self::Archive => "Archive",
            Self::Audio => "Audio",
            Self::Video => "Video",
            Self::Binary => "Binary file",
            Self::Executable => "Executable",
            Self::Special => "Special file",
            Self::Unsupported => "File",
        }
    }
}

const TEXT_EXTENSIONS: &[&str] = &[
    "txt",
    "text",
    "md",
    "markdown",
    "rst",
    "log",
    "csv",
    "tsv",
    "json",
    "jsonl",
    "toml",
    "yaml",
    "yml",
    "ini",
    "cfg",
    "conf",
    "xml",
    "html",
    "htm",
    "xhtml",
    "css",
    "scss",
    "sass",
    "less",
    "js",
    "mjs",
    "cjs",
    "jsx",
    "ts",
    "tsx",
    "rs",
    "py",
    "pyi",
    "rb",
    "php",
    "pl",
    "pm",
    "lua",
    "sh",
    "bash",
    "zsh",
    "fish",
    "ksh",
    "c",
    "h",
    "cc",
    "cpp",
    "cxx",
    "hpp",
    "hh",
    "hxx",
    "go",
    "java",
    "kt",
    "kts",
    "scala",
    "swift",
    "m",
    "mm",
    "cs",
    "fs",
    "vb",
    "dart",
    "ex",
    "exs",
    "erl",
    "hrl",
    "hs",
    "lhs",
    "ml",
    "mli",
    "clj",
    "cljs",
    "cljc",
    "el",
    "lisp",
    "scm",
    "rkt",
    "sql",
    "graphql",
    "gql",
    "proto",
    "thrift",
    "asm",
    "s",
    "tex",
    "bib",
    "org",
    "adoc",
    "diff",
    "patch",
    "vim",
    "nix",
    "zig",
    "nim",
    "v",
    "sv",
    "vhdl",
    "awk",
    "sed",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "env",
    "properties",
    "lock",
    "gitignore",
    "gitattributes",
    "editorconfig",
];

const ARCHIVE_EXTENSIONS: &[&str] = &[
    "zip", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "zstd", "7z", "rar", "lz4",
    "lzma",
];

fn extension_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
}

fn is_text_extension(ext: &str) -> bool {
    TEXT_EXTENSIONS.contains(&ext)
}

fn is_archive_extension(ext: &str) -> bool {
    ARCHIVE_EXTENSIONS.contains(&ext)
}

/// Returns true when the entry's permission bits mark it executable.
fn is_executable(entry: &FileEntry) -> bool {
    !entry.is_dir && entry.mode & 0o111 != 0
}

/// Cheap, allocation-light classification that is safe on the UI thread.
///
/// It never touches file contents. Unknown extensions return
/// [`FileKind::Unsupported`] until the worker refines them by sniffing.
pub fn quick_classify(entry: &FileEntry) -> FileKind {
    if entry.is_dir {
        return FileKind::Dir;
    }
    if entry.is_special {
        return FileKind::Special;
    }
    if crate::preview::image::is_supported_image_path(&entry.path) {
        return FileKind::Image;
    }
    if let Some(ext) = extension_lower(&entry.path) {
        if ext == "pdf" {
            return FileKind::Pdf;
        }
        if is_archive_extension(&ext) {
            return FileKind::Archive;
        }
    }
    if crate::preview::media::is_audio_path(&entry.path) {
        return FileKind::Audio;
    }
    if crate::preview::media::is_video_path(&entry.path) {
        return FileKind::Video;
    }
    if is_executable(entry) {
        return FileKind::Executable;
    }
    if let Some(ext) = extension_lower(&entry.path)
        && is_text_extension(&ext)
    {
        return FileKind::Text;
    }
    FileKind::Unsupported
}

/// Cheap MIME guess from the entry's extension (UI-safe, no file IO).
pub fn quick_mime(entry: &FileEntry) -> Option<String> {
    if entry.is_dir || entry.is_special {
        return None;
    }
    let ext = extension_lower(&entry.path)?;
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" | "tgz" => "application/gzip",
        "xz" | "txz" => "application/x-xz",
        "zst" | "zstd" | "tzst" => "application/zstd",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "wav" | "wave" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "m4a" | "aac" => "audio/mp4",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        _ if is_text_extension(&ext) => "text/plain",
        _ => return None,
    };
    Some(mime.to_string())
}

/// Returns the editor command configured through `$EDITOR`, if any.
pub fn configured_editor() -> Option<String> {
    std::env::var("EDITOR")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Classification {
    kind: FileKind,
    mime: Option<String>,
}

/// Worker-side classification with magic-byte sniffing and caching.
///
/// `classify` may perform file IO and must never be called on the UI thread.
pub struct Classifier {
    cache: Mutex<LruCache<PathBuf, Classification>>,
}

impl Default for Classifier {
    fn default() -> Self {
        Self::new()
    }
}

impl Classifier {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(LruCache::new(
                NonZeroUsize::new(CLASSIFICATION_CACHE_CAPACITY)
                    .expect("classification cache capacity is non-zero"),
            )),
        }
    }

    /// Classifies `entry`, consulting the per-path cache first.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn classify(&self, entry: &FileEntry) -> FileKind {
        self.classify_with_mime(entry).0
    }

    /// Classifies `entry` and returns its sniffed/known MIME type.
    pub fn classify_with_mime(&self, entry: &FileEntry) -> (FileKind, Option<String>) {
        if let Some(cached) = self.cached(&entry.path) {
            return (cached.kind, cached.mime);
        }
        let classification = classify_entry_details(entry);
        if let Ok(mut cache) = self.cache.lock() {
            cache.put(entry.path.clone(), classification.clone());
        }
        (classification.kind, classification.mime)
    }

    fn cached(&self, path: &Path) -> Option<Classification> {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.get(path).cloned()
    }

    /// Drops all cached classifications, e.g. after filesystem mutations.
    pub fn clear(&self) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.clear();
    }
}

/// Classifies an entry from its metadata, extension, and (when needed)
/// leading content bytes. Runs on the worker thread.
#[cfg_attr(not(test), allow(dead_code))]
pub fn classify_entry(entry: &FileEntry) -> FileKind {
    classify_entry_details(entry).kind
}

fn classify_entry_details(entry: &FileEntry) -> Classification {
    if entry.is_dir {
        return Classification {
            kind: FileKind::Dir,
            mime: None,
        };
    }
    if entry.is_special {
        return Classification {
            kind: FileKind::Special,
            mime: None,
        };
    }
    let quick = quick_classify(entry);
    match quick {
        // These are already authoritative from metadata/extension; avoid
        // reading file contents for them.
        FileKind::Dir
        | FileKind::Image
        | FileKind::Pdf
        | FileKind::Archive
        | FileKind::Audio
        | FileKind::Video
        | FileKind::Executable
        | FileKind::Special => {
            return Classification {
                kind: quick,
                mime: quick_mime(entry),
            };
        }
        FileKind::Text | FileKind::Binary | FileKind::Unsupported => {}
    }

    let bytes = match read_sniff_bytes(&entry.path) {
        Ok(bytes) => bytes,
        Err(_) => {
            return Classification {
                kind: quick,
                mime: quick_mime(entry),
            };
        }
    };
    if let Some(kind) = magic_kind(&bytes) {
        let mime = infer::get(&bytes)
            .map(|kind| kind.mime_type().to_string())
            .or_else(|| quick_mime(entry));
        return Classification { kind, mime };
    }
    if crate::preview::text::looks_like_text(&bytes) {
        Classification {
            kind: FileKind::Text,
            mime: Some("text/plain".to_string()),
        }
    } else {
        let mime = infer::get(&bytes)
            .map(|kind| kind.mime_type().to_string())
            .or_else(|| Some("application/octet-stream".to_string()));
        Classification {
            kind: FileKind::Binary,
            mime,
        }
    }
}

fn read_sniff_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(BINARY_SNIFF_BYTES as u64)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Maps supported magic signatures to a file kind. Binary formats that we do
/// not have a viewer for are left to the text/binary sniffing fallback.
fn magic_kind(bytes: &[u8]) -> Option<FileKind> {
    let kind = infer::get(bytes)?;
    match kind.mime_type() {
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" => Some(FileKind::Image),
        "application/pdf" => Some(FileKind::Pdf),
        "application/zip"
        | "application/x-tar"
        | "application/gzip"
        | "application/x-xz"
        | "application/zstd"
        | "application/x-7z-compressed"
        | "application/vnd.rar" => Some(FileKind::Archive),
        mime if mime.starts_with("audio/") => Some(FileKind::Audio),
        mime if mime.starts_with("video/") => Some(FileKind::Video),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn entry(path: &Path, is_dir: bool, mode: u32) -> FileEntry {
        FileEntry {
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path: path.to_path_buf(),
            is_dir,
            size: 0,
            mode,
            is_symlink: false,
            is_special: false,
            mtime: 0,
        }
    }

    #[test]
    fn quick_classifies_by_metadata_and_extension() {
        assert_eq!(
            quick_classify(&entry(Path::new("/tmp/dir"), true, 0o755)),
            FileKind::Dir
        );
        for name in ["a.png", "b.JPG", "c.jpeg", "d.webp", "e.gif"] {
            assert_eq!(
                quick_classify(&entry(&Path::new("/tmp").join(name), false, 0o644)),
                FileKind::Image,
                "{name}"
            );
        }
        assert_eq!(
            quick_classify(&entry(Path::new("/tmp/doc.pdf"), false, 0o644)),
            FileKind::Pdf
        );
        for name in ["a.zip", "b.tar", "c.tar.gz", "d.7z"] {
            assert_eq!(
                quick_classify(&entry(&Path::new("/tmp").join(name), false, 0o644)),
                FileKind::Archive,
                "{name}"
            );
        }
        assert_eq!(
            quick_classify(&entry(Path::new("/tmp/run.sh"), false, 0o755)),
            FileKind::Executable
        );
        assert_eq!(
            quick_classify(&entry(Path::new("/tmp/notes.txt"), false, 0o644)),
            FileKind::Text
        );
        assert_eq!(
            quick_classify(&entry(Path::new("/tmp/song.mp3"), false, 0o644)),
            FileKind::Audio
        );
        assert_eq!(
            quick_classify(&entry(Path::new("/tmp/clip.mp4"), false, 0o644)),
            FileKind::Video
        );
        assert_eq!(
            quick_classify(&entry(Path::new("/tmp/app.ts"), false, 0o644)),
            FileKind::Text,
            ".ts remains TypeScript text, not video transport stream"
        );
        assert_eq!(
            quick_classify(&entry(Path::new("/tmp/mystery"), false, 0o644)),
            FileKind::Unsupported
        );

        let mut special = entry(Path::new("/tmp/pipe"), false, 0o644);
        special.is_special = true;
        assert_eq!(quick_classify(&special), FileKind::Special);
        assert_eq!(classify_entry(&special), FileKind::Special);
        let mut special_png = entry(Path::new("/tmp/device.png"), false, 0o644);
        special_png.is_special = true;
        assert_eq!(quick_classify(&special_png), FileKind::Special);
    }

    #[test]
    fn classify_sniffs_text_and_binary_content() {
        let tmp = TempDir::new().unwrap();

        let text = tmp.path().join("README");
        fs::write(&text, b"hello\nworld\n").unwrap();
        assert_eq!(classify_entry(&entry(&text, false, 0o644)), FileKind::Text);

        let binary = tmp.path().join("data.bin");
        fs::write(&binary, b"abc\0def").unwrap();
        assert_eq!(
            classify_entry(&entry(&binary, false, 0o644)),
            FileKind::Binary
        );

        let invalid = tmp.path().join("latin1");
        fs::write(&invalid, [0xff, 0xfe, b'a']).unwrap();
        assert_eq!(
            classify_entry(&entry(&invalid, false, 0o644)),
            FileKind::Binary
        );
    }

    #[test]
    fn classify_detects_magic_bytes_without_extension() {
        let tmp = TempDir::new().unwrap();

        let png = tmp.path().join("blob");
        fs::write(&png, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
        assert_eq!(classify_entry(&entry(&png, false, 0o644)), FileKind::Image);

        let pdf = tmp.path().join("doc");
        fs::write(&pdf, b"%PDF-1.7\n").unwrap();
        assert_eq!(classify_entry(&entry(&pdf, false, 0o644)), FileKind::Pdf);
    }

    #[test]
    fn binary_extension_text_file_is_refined_to_binary() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("actually.bin.txt");
        fs::write(&path, b"has a nul\0byte").unwrap();
        let mut item = entry(&path, false, 0o644);
        assert_eq!(quick_classify(&item), FileKind::Text);
        assert_eq!(classify_entry(&item), FileKind::Binary);

        let executable = tmp.path().join("tool");
        fs::write(&executable, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        item = entry(&executable, false, 0o755);
        assert_eq!(classify_entry(&item), FileKind::Executable);
    }

    #[test]
    fn classifier_caches_until_cleared() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("file.dat");
        fs::write(&path, b"hello").unwrap();
        let item = entry(&path, false, 0o644);
        let classifier = Classifier::new();
        assert_eq!(classifier.classify(&item), FileKind::Text);

        fs::write(&path, b"abc\0def").unwrap();
        assert_eq!(classifier.classify(&item), FileKind::Text);
        classifier.clear();
        assert_eq!(classifier.classify(&item), FileKind::Binary);
    }
}
