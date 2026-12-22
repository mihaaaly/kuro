//! Image previewer: decodes and resizes images on the worker thread.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use image::{DynamicImage, ImageReader};
use lru::LruCache;
use ratatui::layout::Size;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, ResizeEncodeRender};

use crate::fs::FileEntry;

use super::{PreviewContent, PreviewContext, Previewer};

/// Supported image extensions.
pub const SUPPORTED_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

/// Maximum number of decoded source images kept in memory.
pub const IMAGE_CACHE_CAPACITY: usize = 8;

/// Default cell area used when no explicit pane size is supplied.
const DEFAULT_IMAGE_SIZE: Size = Size::new(80, 24);

/// Returns true when `path` has a supported image extension.
pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|ext| SUPPORTED_EXTENSIONS.contains(&ext.as_str()))
}

/// A resized, encoded image ready to render with [`ratatui_image::StatefulImage`].
///
/// The inner protocol is shared behind an `Arc<Mutex<_>>` so preview results
/// remain cheaply cloneable for the worker cache.
#[derive(Clone)]
pub struct ImagePreview {
    pub path: PathBuf,
    /// Cell area the protocol was pre-encoded for.
    pub size: Size,
    state: Arc<Mutex<StatefulProtocol>>,
}

impl ImagePreview {
    pub fn new(path: PathBuf, state: StatefulProtocol, size: Size) -> Self {
        Self {
            path,
            size,
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// Locks the underlying protocol for rendering.
    pub fn lock_state(&self) -> MutexGuard<'_, StatefulProtocol> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl fmt::Debug for ImagePreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImagePreview")
            .field("path", &self.path)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Decodes supported image files and prepares them for rendering.
pub struct ImagePreviewer {
    picker: Picker,
    decoded: Mutex<LruCache<PathBuf, Arc<DynamicImage>>>,
}

impl ImagePreviewer {
    pub fn new(picker: Picker) -> Self {
        Self {
            picker,
            decoded: Mutex::new(LruCache::new(
                std::num::NonZeroUsize::new(IMAGE_CACHE_CAPACITY)
                    .expect("image cache capacity is non-zero"),
            )),
        }
    }

    fn cached_decode(&self, path: &Path) -> Result<Arc<DynamicImage>, String> {
        {
            let mut cache = self
                .decoded
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(image) = cache.get(path) {
                return Ok(Arc::clone(image));
            }
        }
        let image = Arc::new(decode_image(path)?);
        let mut cache = self
            .decoded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.put(path.to_path_buf(), Arc::clone(&image));
        Ok(image)
    }
}

impl Default for ImagePreviewer {
    fn default() -> Self {
        Self::new(Picker::halfblocks())
    }
}

impl Previewer for ImagePreviewer {
    fn can_handle(&self, entry: &FileEntry) -> bool {
        !entry.is_dir && is_supported_image_path(&entry.path)
    }

    fn preview(&self, entry: &FileEntry) -> PreviewContent {
        self.preview_with_context(entry, &PreviewContext::default())
    }

    fn preview_with_context(&self, entry: &FileEntry, ctx: &PreviewContext) -> PreviewContent {
        let image = match self.cached_decode(&entry.path) {
            Ok(image) => image,
            Err(err) => return PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        };

        let mut protocol = self.picker.new_resize_protocol(image.as_ref().clone());
        let area = if ctx.image_size.width == 0 || ctx.image_size.height == 0 {
            DEFAULT_IMAGE_SIZE
        } else {
            ctx.image_size
        };
        let resize = Resize::Fit(None);
        let target = protocol.size_for(resize.clone(), area);
        protocol.resize_encode(&resize, target);
        match protocol.last_encoding_result() {
            Some(Ok(())) => {}
            Some(Err(err)) => {
                return PreviewContent::Error(format!("{}: {err}", entry.path.display()));
            }
            None => {}
        }
        PreviewContent::Image(ImagePreview::new(entry.path.clone(), protocol, target))
    }
}

fn decode_image(path: &Path) -> Result<DynamicImage, String> {
    let reader = ImageReader::open(path)
        .map_err(|err| err.to_string())?
        .with_guessed_format()
        .map_err(|err| err.to_string())?;
    reader.decode().map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn entry(name: &str, is_dir: bool) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from("/tmp").join(name),
            is_dir,
            size: 0,
            mode: 0o644,
        }
    }

    #[test]
    fn can_handle_matches_supported_extensions() {
        let previewer = ImagePreviewer::default();
        for name in ["a.png", "b.JPG", "c.jpeg", "d.webp", "e.gif"] {
            assert!(previewer.can_handle(&entry(name, false)), "{name}");
        }
        for name in ["a.txt", "b.rs", "noext", "c.bmp", "d.svg"] {
            assert!(!previewer.can_handle(&entry(name, false)), "{name}");
        }
        assert!(!previewer.can_handle(&entry("dir.png", true)));
    }

    #[test]
    fn corrupt_images_return_error_without_panicking() {
        let tmp = TempDir::new().unwrap();
        let previewer = ImagePreviewer::default();
        for ext in SUPPORTED_EXTENSIONS {
            let path = tmp.path().join(format!("broken.{ext}"));
            fs::write(&path, b"this is definitely not an image").unwrap();
            let meta = fs::metadata(&path).unwrap();
            let file_entry = FileEntry {
                name: path.file_name().unwrap().to_string_lossy().into_owned(),
                path,
                is_dir: false,
                size: meta.len(),
                mode: 0o644,
            };
            assert!(matches!(
                previewer.preview(&file_entry),
                PreviewContent::Error(_)
            ));
        }
    }

    #[test]
    fn valid_image_produces_image_preview() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("pixel.png");
        let image = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        DynamicImage::ImageRgba8(image).save(&path).unwrap();

        let previewer = ImagePreviewer::default();
        let file_entry = FileEntry {
            name: "pixel.png".to_string(),
            path,
            is_dir: false,
            size: fs::metadata(tmp.path().join("pixel.png")).unwrap().len(),
            mode: 0o644,
        };
        let content = previewer.preview_with_context(
            &file_entry,
            &PreviewContext {
                image_size: Size::new(20, 10),
            },
        );
        match content {
            PreviewContent::Image(preview) => {
                assert!(preview.size.width <= 20);
                assert!(preview.size.height <= 10);
                assert!(preview.size.width > 0 && preview.size.height > 0);
                let state = preview.lock_state();
                assert!(
                    state
                        .needs_resize(&Resize::Fit(None), Size::new(20, 10))
                        .is_none(),
                    "image must be pre-encoded for the requested pane size"
                );
            }
            other => panic!("expected image preview, got {other:?}"),
        }
    }
}
