//! Preview abstraction: content model, previewer trait, and registry.

pub mod archive;
pub mod archive_worker;
pub mod dir;
pub mod external;
pub mod hex;
pub mod image;
pub mod media;
pub mod pdf;
pub mod text;
pub mod worker;

use std::path::PathBuf;

use ratatui::layout::Size;
use ratatui::text::Line;
use ratatui_image::picker::Picker;

use crate::fs::FileEntry;
use crate::preview::external::{ExternalPreviewer, ExternalPreviewerSpec};

/// Maximum number of entries rendered for a directory preview.
pub const MAX_DIR_PREVIEW_ENTRIES: usize = 200;

/// Context passed to previewers that need terminal pane dimensions.
#[derive(Debug, Clone, Copy)]
pub struct PreviewContext {
    /// Inner cell size available in the preview pane.
    pub image_size: Size,
    /// Zero-based page shown for paged previews such as PDF summaries.
    pub pdf_page: u16,
}

impl Default for PreviewContext {
    fn default() -> Self {
        Self {
            image_size: Size::new(80, 24),
            pdf_page: 0,
        }
    }
}

/// Metadata shown for binary or otherwise un-previewable entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataInfo {
    pub path: PathBuf,
    pub name: String,
    pub kind: String,
    pub is_dir: bool,
    pub size: u64,
    pub mode: u32,
}

impl MetadataInfo {
    pub fn from_entry(entry: &FileEntry, kind: &str) -> Self {
        Self {
            path: entry.path.clone(),
            name: entry.name.clone(),
            kind: kind.to_string(),
            is_dir: entry.is_dir,
            size: entry.size,
            mode: entry.mode,
        }
    }
}

/// Completed preview content, produced on the preview worker thread.
#[derive(Debug, Clone)]
pub enum PreviewContent {
    /// No entry is selected.
    Empty,
    /// A preview has been requested and is being built.
    Loading,
    Directory {
        entries: Vec<FileEntry>,
        truncated: bool,
    },
    Text {
        lines: Vec<Line<'static>>,
        truncated: bool,
    },
    /// Compact git diff for a modified file, rendered with diff colors.
    Diff {
        lines: Vec<String>,
        truncated: bool,
    },
    Metadata(MetadataInfo),
    Image(image::ImagePreview),
    Error(String),
}

impl PreviewContent {
    /// Number of lines this content renders as, used to clamp scrolling.
    pub fn line_count(&self) -> usize {
        match self {
            Self::Empty | Self::Loading | Self::Image(_) | Self::Error(_) => 1,
            Self::Metadata(_) => 6,
            Self::Directory {
                entries, truncated, ..
            } => entries.len() + usize::from(*truncated),
            Self::Text { lines, truncated } => lines.len() + usize::from(*truncated),
            Self::Diff { lines, truncated } => lines.len() + usize::from(*truncated),
        }
    }

    /// Image previews depend on the current pane size and are cached by the
    /// image previewer instead of the generic preview cache.
    pub fn is_cacheable(&self) -> bool {
        !matches!(self, Self::Image(_))
    }
}

/// A preview provider. Implementations must be cheap to call from the worker
/// thread and must never run on the UI thread.
///
/// The default methods keep in-process previewers simple; command-backed
/// previewers can override [`Previewer::preview_cancellable`] to stop work
/// promptly when a newer request supersedes them.
pub trait Previewer: Send + Sync {
    fn can_handle(&self, entry: &FileEntry) -> bool;
    fn preview(&self, entry: &FileEntry) -> PreviewContent;

    /// Variant of [`Previewer::preview`] that receives terminal geometry.
    fn preview_with_context(&self, entry: &FileEntry, _ctx: &PreviewContext) -> PreviewContent {
        self.preview(entry)
    }

    /// Variant that also receives a cancellation probe polled by long-running
    /// previewers. Returning early with an error is fine; the worker drops
    /// stale generations anyway.
    fn preview_cancellable(
        &self,
        entry: &FileEntry,
        ctx: &PreviewContext,
        _cancelled: &(dyn Fn() -> bool + Sync),
    ) -> PreviewContent {
        self.preview_with_context(entry, ctx)
    }
}

impl<T: Previewer + ?Sized> Previewer for std::sync::Arc<T> {
    fn can_handle(&self, entry: &FileEntry) -> bool {
        (**self).can_handle(entry)
    }

    fn preview(&self, entry: &FileEntry) -> PreviewContent {
        (**self).preview(entry)
    }

    fn preview_with_context(&self, entry: &FileEntry, ctx: &PreviewContext) -> PreviewContent {
        (**self).preview_with_context(entry, ctx)
    }

    fn preview_cancellable(
        &self,
        entry: &FileEntry,
        ctx: &PreviewContext,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> PreviewContent {
        (**self).preview_cancellable(entry, ctx, cancelled)
    }
}

/// Ordered set of previewers; the first one that can handle an entry wins.
pub struct PreviewRegistry {
    previewers: Vec<Box<dyn Previewer>>,
    image_previewer: std::sync::Arc<image::ImagePreviewer>,
    pdf_previewer: std::sync::Arc<pdf::PdfPreviewer>,
}

impl PreviewRegistry {
    /// Default registry using the halfblocks fallback protocol.
    pub fn new() -> Self {
        Self::with_picker(Picker::halfblocks())
    }

    /// Registry with directory, image, and text previews using defaults.
    pub fn with_picker(picker: Picker) -> Self {
        Self::with_picker_and_config(picker, text::MAX_PREVIEW_BYTES, image::IMAGE_CACHE_CAPACITY)
    }

    /// Registry with configured text read cap and decoded-image cache size.
    pub fn with_picker_and_config(
        picker: Picker,
        text_max_bytes: usize,
        image_cache_entries: usize,
    ) -> Self {
        Self::with_picker_and_config_and_previewers(
            picker,
            text_max_bytes,
            image_cache_entries,
            Vec::new(),
        )
    }

    /// Registry with built-in previewers plus ordered external-command
    /// previewers. External rules take priority in configured order.
    pub fn with_picker_and_config_and_previewers(
        picker: Picker,
        text_max_bytes: usize,
        image_cache_entries: usize,
        external: Vec<ExternalPreviewerSpec>,
    ) -> Self {
        let image_previewer = std::sync::Arc::new(image::ImagePreviewer::with_cache_capacity(
            picker,
            image_cache_entries,
        ));
        let pdf_previewer = std::sync::Arc::new(pdf::PdfPreviewer::new());
        let mut registry = Self {
            previewers: Vec::new(),
            image_previewer: std::sync::Arc::clone(&image_previewer),
            pdf_previewer: std::sync::Arc::clone(&pdf_previewer),
        };
        // `register` inserts at the front, so add lower priority first.
        registry.register(Box::new(text::TextPreviewer::with_max_bytes(
            text_max_bytes,
        )));
        registry.register(Box::new(pdf_previewer));
        registry.register(Box::new(archive::ArchivePreviewer));
        registry.register(Box::new(media::MediaPreviewer));
        registry.register(Box::new(image_previewer.clone()));
        registry.register(Box::new(dir::DirPreviewer));
        for spec in external.into_iter().rev() {
            registry.register(Box::new(ExternalPreviewer::new(
                spec,
                std::sync::Arc::clone(&image_previewer),
            )));
        }
        registry
    }

    /// Shared image decoder used by both pane previews and the fullscreen
    /// viewer, keeping the decoded-image budget bounded in one cache.
    pub fn image_previewer(&self) -> std::sync::Arc<image::ImagePreviewer> {
        std::sync::Arc::clone(&self.image_previewer)
    }

    /// Shared PDF browse-pane previewer so worker invalidation clears its
    /// cached `pdftotext` fallback pages too.
    pub fn pdf_previewer(&self) -> std::sync::Arc<pdf::PdfPreviewer> {
        std::sync::Arc::clone(&self.pdf_previewer)
    }

    /// Registers a previewer with higher priority than existing ones.
    pub fn register(&mut self, previewer: Box<dyn Previewer>) {
        self.previewers.insert(0, previewer);
    }

    /// Produces preview content for `entry`, falling back to metadata.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn preview(&self, entry: &FileEntry) -> PreviewContent {
        self.preview_with_context(entry, &PreviewContext::default())
    }

    /// Produces preview content for `entry` using terminal geometry.
    pub fn preview_with_context(&self, entry: &FileEntry, ctx: &PreviewContext) -> PreviewContent {
        self.preview_with_context_cancellable(entry, ctx, &|| false)
    }

    /// Produces preview content while polling `cancelled` between blocking
    /// steps (notably external command previewers).
    pub fn preview_with_context_cancellable(
        &self,
        entry: &FileEntry,
        ctx: &PreviewContext,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> PreviewContent {
        if entry.is_special {
            return PreviewContent::Metadata(MetadataInfo::from_entry(
                entry,
                crate::open::FileKind::Special.label(),
            ));
        }
        for previewer in &self.previewers {
            if previewer.can_handle(entry) {
                return previewer.preview_cancellable(entry, ctx, cancelled);
            }
        }
        let kind = if entry.is_dir { "Directory" } else { "File" };
        PreviewContent::Metadata(MetadataInfo::from_entry(entry, kind))
    }
}

impl Default for PreviewRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(name: &str, is_dir: bool) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from("/nonexistent").join(name),
            is_dir,
            size: 0,
            mode: 0o644,
            is_symlink: false,
            is_special: false,
            mtime: 0,
        }
    }

    #[test]
    fn registry_dispatches_to_matching_previewer() {
        let registry = PreviewRegistry::new();
        let dir = registry.preview(&entry("some-dir", true));
        assert!(matches!(
            dir,
            PreviewContent::Directory { .. } | PreviewContent::Error(_)
        ));

        let missing = registry.preview(&entry("missing.txt", false));
        assert!(matches!(missing, PreviewContent::Error(_)));
    }

    #[test]
    fn special_files_never_reach_content_previewers() {
        let registry = PreviewRegistry::new();
        let mut special = entry("device.png", false);
        special.is_special = true;
        match registry.preview(&special) {
            PreviewContent::Metadata(info) => {
                assert_eq!(info.kind, crate::open::FileKind::Special.label());
            }
            other => panic!("expected metadata, got {other:?}"),
        }
    }

    #[test]
    fn registered_previewer_takes_priority() {
        struct MarkerPreviewer;
        impl Previewer for MarkerPreviewer {
            fn can_handle(&self, entry: &FileEntry) -> bool {
                !entry.is_dir
            }
            fn preview(&self, entry: &FileEntry) -> PreviewContent {
                PreviewContent::Error(format!("marker:{}", entry.name))
            }
        }

        let mut registry = PreviewRegistry::new();
        registry.register(Box::new(MarkerPreviewer));
        match registry.preview(&entry("file.txt", false)) {
            PreviewContent::Error(message) => assert_eq!(message, "marker:file.txt"),
            other => panic!("unexpected preview: {other:?}"),
        }
    }
}
