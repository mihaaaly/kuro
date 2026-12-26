//! Image previewer: decodes and resizes images on the worker thread.

use std::fmt;
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, Rgba, RgbaImage,
};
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
/// Maximum number of animated GIF files whose frames are cached.
pub const GIF_CACHE_CAPACITY: usize = 2;
/// Maximum frames decoded per animated GIF.
pub const MAX_GIF_FRAMES: usize = 64;
/// Maximum total decoded pixels across all frames of one GIF.
pub const MAX_GIF_PIXELS: u64 = 64_000_000;
/// Maximum bytes accepted for an in-memory archive image entry.
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum bytes scanned for EXIF metadata (bounds TIFF parsing).
const MAX_EXIF_SCAN_BYTES: usize = 1024 * 1024;

/// Hard pixel-dimension cap protecting against decompression bombs.
pub const MAX_IMAGE_DIMENSION: u32 = 16_384;
/// Hard allocation cap for a single decoded image (256 MiB).
pub const MAX_IMAGE_ALLOC: u64 = 256 * 1024 * 1024;
/// Hard cap on a rendered viewer viewport in pixels.
pub const MAX_VIEWPORT_PIXELS: u64 = 64_000_000;
/// Lower and upper bounds for manual viewer zoom factors.
pub const MIN_VIEW_SCALE: f64 = 1e-4;
pub const MAX_VIEW_SCALE: f64 = 4096.0;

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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

/// Zoom mode for the fullscreen image viewer.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ZoomMode {
    /// Scale the image to fit the current viewport (allowing upscaling).
    #[default]
    Fit,
    /// Manual scale factor where `1.0` is 100% (one image pixel per
    /// terminal pixel).
    Manual(f64),
}

/// Parameters sent to the worker for a fullscreen viewer render.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerRenderParams {
    /// Cell area available for the image (excluding the status line).
    pub viewport: Size,
    /// Clockwise quarter turns applied after EXIF orientation.
    pub rotation: u8,
    pub zoom: ZoomMode,
    /// Image offset from centered, in screen pixels (positive moves the
    /// image right/down).
    pub pan: (i32, i32),
    /// Zero-based animated GIF frame index (ignored for static images).
    pub frame: usize,
}

/// Image details shown in the viewer metadata overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageMetadata {
    pub path: PathBuf,
    pub format: String,
    pub file_size: u64,
    pub image_size: (u32, u32),
    pub exif: Vec<(String, String)>,
}

/// A pre-encoded fullscreen viewer frame.
pub struct ViewerImage {
    pub path: PathBuf,
    pub protocol: StatefulProtocol,
    pub viewport: Size,
    /// Pan actually used after clamping to the image bounds.
    pub pan: (i32, i32),
    /// Effective scale factor applied to source pixels.
    pub scale: f64,
    /// Rotated source image dimensions in pixels.
    pub image_size: (u32, u32),
    /// Viewport dimensions in terminal pixels.
    pub viewport_pixels: (u32, u32),
    /// Frame index actually rendered.
    pub frame: usize,
    /// Total frames available in the animation (1 for static images).
    pub frame_count: usize,
    /// File/dimension/EXIF details for the metadata overlay.
    pub metadata: Option<ImageMetadata>,
}

impl fmt::Debug for ViewerImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewerImage")
            .field("path", &self.path)
            .field("viewport", &self.viewport)
            .field("pan", &self.pan)
            .field("scale", &self.scale)
            .field("image_size", &self.image_size)
            .field("viewport_pixels", &self.viewport_pixels)
            .field("frame", &self.frame)
            .field("frame_count", &self.frame_count)
            .finish_non_exhaustive()
    }
}

struct GifFrames {
    frames: Vec<Arc<DynamicImage>>,
}

/// Decodes supported image files and prepares them for rendering.
pub struct ImagePreviewer {
    picker: Picker,
    decoded: Mutex<LruCache<(PathBuf, u8, usize), Arc<DynamicImage>>>,
    gif_frames: Mutex<LruCache<PathBuf, Arc<GifFrames>>>,
    metadata: Mutex<LruCache<PathBuf, Arc<ImageMetadata>>>,
}

impl ImagePreviewer {
    pub fn new(picker: Picker) -> Self {
        Self::with_cache_capacity(picker, IMAGE_CACHE_CAPACITY)
    }

    /// Creates an image previewer with a bounded decoded-image cache size.
    pub fn with_cache_capacity(picker: Picker, cache_capacity: usize) -> Self {
        let capacity = cache_capacity.clamp(1, 64);
        Self {
            picker,
            decoded: Mutex::new(LruCache::new(
                std::num::NonZeroUsize::new(capacity).expect("image cache capacity is non-zero"),
            )),
            gif_frames: Mutex::new(LruCache::new(
                std::num::NonZeroUsize::new(GIF_CACHE_CAPACITY)
                    .expect("gif cache capacity is non-zero"),
            )),
            metadata: Mutex::new(LruCache::new(
                std::num::NonZeroUsize::new(capacity).expect("metadata cache capacity is non-zero"),
            )),
        }
    }

    /// Drops cached decoded/rotated source images, GIF frames, and metadata.
    pub fn clear_decoded(&self) {
        self.decoded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.gif_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn cached_decode(&self, path: &Path) -> Result<Arc<DynamicImage>, String> {
        self.cached_decoded(path, 0, 0)
    }

    fn gif_frames_for(&self, path: &Path) -> Result<Option<Arc<GifFrames>>, String> {
        if !is_gif_path(path) {
            return Ok(None);
        }
        {
            let mut cache = self
                .gif_frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(frames) = cache.get(path) {
                return Ok(Some(Arc::clone(frames)));
            }
        }
        let frames = Arc::new(decode_gif_frames(path)?);
        let mut cache = self
            .gif_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.put(path.to_path_buf(), Arc::clone(&frames));
        Ok(Some(frames))
    }

    fn cached_decoded(
        &self,
        path: &Path,
        rotation: u8,
        frame: usize,
    ) -> Result<Arc<DynamicImage>, String> {
        let quarter_turns = rotation % 4;
        let gif = self.gif_frames_for(path)?;
        let frame_count = gif.as_ref().map_or(1, |gif| gif.frames.len());
        let frame = if frame_count == 0 {
            0
        } else {
            frame % frame_count
        };
        let key = (path.to_path_buf(), quarter_turns, frame);
        {
            let mut cache = self
                .decoded
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(image) = cache.get(&key) {
                return Ok(Arc::clone(image));
            }
        }
        let base = if let Some(gif) = gif {
            Arc::clone(
                gif.frames
                    .get(frame)
                    .ok_or_else(|| "GIF has no decodable frames".to_string())?,
            )
        } else if quarter_turns == 0 {
            Arc::new(decode_image(path)?)
        } else {
            Arc::clone(&self.cached_decoded(path, 0, 0)?)
        };
        let image = if quarter_turns == 0 {
            base
        } else {
            Arc::new(match quarter_turns {
                1 => base.rotate90(),
                2 => base.rotate180(),
                3 => base.rotate270(),
                _ => unreachable!("rotation is modulo 4"),
            })
        };
        let mut cache = self
            .decoded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.put(key, Arc::clone(&image));
        Ok(image)
    }

    fn metadata_for(&self, path: &Path, source_size: (u32, u32)) -> Option<Arc<ImageMetadata>> {
        {
            let cache = self
                .metadata
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(info) = cache.peek(path) {
                return Some(Arc::clone(info));
            }
        }
        let info = Arc::new(probe_image_metadata(path, source_size)?);
        let mut cache = self
            .metadata
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.put(path.to_path_buf(), Arc::clone(&info));
        Some(info)
    }

    /// Encodes an already-decoded image as a pane preview (used by
    /// external-command image previewers).
    pub fn preview_dynamic_with_context(
        &self,
        label: &Path,
        image: DynamicImage,
        ctx: &PreviewContext,
    ) -> PreviewContent {
        let area = if ctx.image_size.width == 0 || ctx.image_size.height == 0 {
            DEFAULT_IMAGE_SIZE
        } else {
            ctx.image_size
        };
        match encode_preview(&self.picker, label.to_path_buf(), image, area) {
            Ok(preview) => PreviewContent::Image(preview),
            Err(err) => PreviewContent::Error(format!("{}: {err}", label.display())),
        }
    }

    /// Renders a fullscreen viewer frame on the worker thread.
    pub fn render_viewer(
        &self,
        path: &Path,
        params: &ViewerRenderParams,
    ) -> Result<ViewerImage, String> {
        let gif_count = if is_gif_path(path) {
            self.gif_frames_for(path)?.map_or(0, |gif| gif.frames.len())
        } else {
            1
        };
        let frame_count = gif_count.max(1);
        let frame = params.frame % frame_count;
        let source = self.cached_decoded(path, params.rotation % 4, frame)?;
        let metadata = self.metadata_for(path, (source.width().max(1), source.height().max(1)));
        let mut rendered = self.render_viewer_dynamic(path, &source, params)?;
        rendered.frame = frame;
        rendered.frame_count = frame_count;
        rendered.metadata = metadata.map(|info| (*info).clone());
        Ok(rendered)
    }

    /// Renders an already-decoded image (used by PDF pages and archive
    /// previews) with the same fit/zoom/pan pipeline as local images.
    pub fn render_viewer_dynamic(
        &self,
        label: &Path,
        source: &DynamicImage,
        params: &ViewerRenderParams,
    ) -> Result<ViewerImage, String> {
        if params.viewport.width == 0 || params.viewport.height == 0 {
            return Err("image viewport is empty".to_string());
        }
        let font = self.picker.font_size();
        let font_w = u32::from(font.width.max(1));
        let font_h = u32::from(font.height.max(1));
        let vp_w = u32::from(params.viewport.width).saturating_mul(font_w);
        let vp_h = u32::from(params.viewport.height).saturating_mul(font_h);
        if vp_w == 0 || vp_h == 0 {
            return Err("image viewport is empty".to_string());
        }
        if u64::from(vp_w).saturating_mul(u64::from(vp_h)) > MAX_VIEWPORT_PIXELS {
            return Err("image viewport exceeds pixel limit".to_string());
        }

        let (viewport_w, viewport_h) = (vp_w, vp_h);
        let (source_w, source_h) = (source.width().max(1), source.height().max(1));
        let fit_scale = (f64::from(viewport_w) / f64::from(source_w))
            .min(f64::from(viewport_h) / f64::from(source_h));
        let scale = match params.zoom {
            ZoomMode::Fit => fit_scale,
            ZoomMode::Manual(value) => value,
        };
        let scale = if scale.is_finite() && scale > 0.0 {
            scale.clamp(MIN_VIEW_SCALE, MAX_VIEW_SCALE)
        } else {
            fit_scale
        };

        let (output, effective_pan) =
            render_view_image(source, (viewport_w, viewport_h), scale, params.pan);

        let mut protocol = self.picker.new_resize_protocol(output);
        let resize = Resize::Fit(None);
        let target = protocol.size_for(resize.clone(), params.viewport);
        protocol.resize_encode(&resize, target);
        if let Some(Err(err)) = protocol.last_encoding_result() {
            return Err(format!("{}: {err}", label.display()));
        }
        Ok(ViewerImage {
            path: label.to_path_buf(),
            protocol,
            viewport: params.viewport,
            pan: effective_pan,
            scale,
            image_size: (source_w, source_h),
            viewport_pixels: (viewport_w, viewport_h),
            frame: params.frame,
            frame_count: 1,
            metadata: None,
        })
    }
}

impl Default for ImagePreviewer {
    fn default() -> Self {
        Self::new(Picker::halfblocks())
    }
}

impl Previewer for ImagePreviewer {
    fn can_handle(&self, entry: &FileEntry) -> bool {
        !entry.is_dir && !entry.is_special && is_supported_image_path(&entry.path)
    }

    fn preview(&self, entry: &FileEntry) -> PreviewContent {
        self.preview_with_context(entry, &PreviewContext::default())
    }

    fn preview_with_context(&self, entry: &FileEntry, ctx: &PreviewContext) -> PreviewContent {
        let image = match self.cached_decode(&entry.path) {
            Ok(image) => image,
            Err(err) => return PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        };

        let area = if ctx.image_size.width == 0 || ctx.image_size.height == 0 {
            DEFAULT_IMAGE_SIZE
        } else {
            ctx.image_size
        };
        match encode_preview(
            &self.picker,
            entry.path.clone(),
            image.as_ref().clone(),
            area,
        ) {
            Ok(preview) => PreviewContent::Image(preview),
            Err(err) => PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        }
    }
}

/// Encodes an in-memory image as a pane preview for `area`.
pub fn encode_preview(
    picker: &Picker,
    path: PathBuf,
    image: DynamicImage,
    area: Size,
) -> Result<ImagePreview, String> {
    let mut protocol = picker.new_resize_protocol(image);
    let resize = Resize::Fit(None);
    let target = protocol.size_for(resize.clone(), area);
    protocol.resize_encode(&resize, target);
    match protocol.last_encoding_result() {
        Some(Ok(())) | None => Ok(ImagePreview::new(path, protocol, target)),
        Some(Err(err)) => Err(err.to_string()),
    }
}

/// Decodes an in-memory image with the same bomb limits as file decoding.
pub fn decode_image_bytes(bytes: &[u8]) -> Result<DynamicImage, String> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("embedded image exceeds size limit".to_string());
    }
    let format = image::guess_format(bytes).map_err(|err| err.to_string())?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return Err(format!("unsupported embedded image format: {format:?}"));
    }
    let reader = ImageReader::with_format(Cursor::new(bytes), format);
    decode_reader(reader)
}

fn decode_reader<R: std::io::BufRead + std::io::Seek>(
    mut reader: ImageReader<R>,
) -> Result<DynamicImage, String> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|err| err.to_string())?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).map_err(|err| err.to_string())?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn is_gif_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"))
}

fn decode_gif_frames(path: &Path) -> Result<GifFrames, String> {
    let metadata = std::fs::metadata(path).map_err(|err| err.to_string())?;
    if !metadata.is_file() {
        return Err("not a regular file".to_string());
    }
    let file = File::open(path).map_err(|err| err.to_string())?;
    let decoder = GifDecoder::new(BufReader::new(file)).map_err(|err| err.to_string())?;
    let mut frames = Vec::new();
    let mut pixels = 0u64;
    for frame in decoder.into_frames().take(MAX_GIF_FRAMES) {
        let frame = frame.map_err(|err| err.to_string())?;
        let buffer = frame.into_buffer();
        let width = u64::from(buffer.width());
        let height = u64::from(buffer.height());
        if width > u64::from(MAX_IMAGE_DIMENSION)
            || height > u64::from(MAX_IMAGE_DIMENSION)
            || width.saturating_mul(height) > MAX_IMAGE_ALLOC / 4
        {
            return Err("GIF frame exceeds size limits".to_string());
        }
        let frame_pixels = width.saturating_mul(height);
        if !frames.is_empty() && pixels.saturating_add(frame_pixels) > MAX_GIF_PIXELS {
            break;
        }
        pixels = pixels.saturating_add(frame_pixels);
        frames.push(Arc::new(DynamicImage::ImageRgba8(buffer)));
    }
    if frames.is_empty() {
        return Err("GIF has no decodable frames".to_string());
    }
    Ok(GifFrames { frames })
}

/// Reads EXIF and file-level image metadata on the worker thread.
pub fn probe_image_metadata(path: &Path, source_size: (u32, u32)) -> Option<ImageMetadata> {
    let file_size = std::fs::metadata(path).ok()?.len();
    let format = image_format_label(path);
    let mut exif_fields = Vec::new();
    if let Ok(file) = File::open(path) {
        let mut bytes = Vec::new();
        if file
            .take(MAX_EXIF_SCAN_BYTES as u64)
            .read_to_end(&mut bytes)
            .is_ok()
        {
            let reader = exif::Reader::new();
            let mut cursor = Cursor::new(bytes);
            if let Ok(exif) = reader.read_from_container(&mut cursor) {
                for (tag, label) in [
                    (exif::Tag::Make, "Camera make"),
                    (exif::Tag::Model, "Camera model"),
                    (exif::Tag::LensModel, "Lens"),
                    (exif::Tag::DateTimeOriginal, "Taken"),
                    (exif::Tag::ExposureTime, "Exposure"),
                    (exif::Tag::FNumber, "Aperture"),
                    (exif::Tag::PhotographicSensitivity, "ISO"),
                    (exif::Tag::FocalLength, "Focal length"),
                    (exif::Tag::Orientation, "EXIF orientation"),
                ] {
                    if let Some(field) = exif.get_field(tag, exif::In::PRIMARY) {
                        let value = field.display_value().with_unit(&exif).to_string();
                        if !value.is_empty() {
                            exif_fields.push((label.to_string(), value));
                        }
                    }
                }
            }
        }
    }
    Some(ImageMetadata {
        path: path.to_path_buf(),
        format,
        file_size,
        image_size: source_size,
        exif: exif_fields,
    })
}

fn image_format_label(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map_or_else(|| "Image".to_string(), str::to_ascii_uppercase)
}

fn decode_image(path: &Path) -> Result<DynamicImage, String> {
    let metadata = std::fs::metadata(path).map_err(|err| err.to_string())?;
    if !metadata.is_file() {
        return Err("not a regular file".to_string());
    }
    let reader = ImageReader::open(path)
        .map_err(|err| err.to_string())?
        .with_guessed_format()
        .map_err(|err| err.to_string())?;
    decode_reader(reader)
}

/// Crops, scales, and pans `source` into a viewport-sized output image.
/// Returns the image and the pan actually used after clamping.
fn render_view_image(
    source: &DynamicImage,
    viewport_px: (u32, u32),
    scale: f64,
    pan: (i32, i32),
) -> (DynamicImage, (i32, i32)) {
    let (vp_w, vp_h) = (i64::from(viewport_px.0), i64::from(viewport_px.1));
    let source_w = source.width().max(1);
    let source_h = source.height().max(1);
    let sw = float_to_i64((f64::from(source_w) * scale).round()).max(1);
    let sh = float_to_i64((f64::from(source_h) * scale).round()).max(1);

    let max_pan_x = i32::try_from((sw - vp_w).max(0) / 2).unwrap_or(i32::MAX);
    let max_pan_y = i32::try_from((sh - vp_h).max(0) / 2).unwrap_or(i32::MAX);
    let pan_x = pan.0.clamp(-max_pan_x, max_pan_x);
    let pan_y = pan.1.clamp(-max_pan_y, max_pan_y);
    let left = (vp_w - sw) / 2 + i64::from(pan_x);
    let top = (vp_h - sh) / 2 + i64::from(pan_y);

    let mut output = RgbaImage::from_pixel(viewport_px.0, viewport_px.1, Rgba([0, 0, 0, 0]));

    let vis_x0 = u32::try_from(left.clamp(0, vp_w)).unwrap_or(0);
    let vis_x1 = u32::try_from((left + sw).clamp(0, vp_w)).unwrap_or(viewport_px.0);
    let vis_y0 = u32::try_from(top.clamp(0, vp_h)).unwrap_or(0);
    let vis_y1 = u32::try_from((top + sh).clamp(0, vp_h)).unwrap_or(viewport_px.1);
    if vis_x0 >= vis_x1 || vis_y0 >= vis_y1 {
        return (DynamicImage::ImageRgba8(output), (pan_x, pan_y));
    }

    let src_x0 = u32::try_from(
        float_to_i64(((f64::from(vis_x0) - left as f64) / scale).floor())
            .clamp(0, i64::from(source_w) - 1),
    )
    .unwrap_or(0);
    let src_y0 = u32::try_from(
        float_to_i64(((f64::from(vis_y0) - top as f64) / scale).floor())
            .clamp(0, i64::from(source_h) - 1),
    )
    .unwrap_or(0);
    let src_x1 = u32::try_from(
        float_to_i64(((f64::from(vis_x1) - left as f64) / scale).ceil())
            .clamp(i64::from(src_x0) + 1, i64::from(source_w)),
    )
    .unwrap_or(source_w);
    let src_y1 = u32::try_from(
        float_to_i64(((f64::from(vis_y1) - top as f64) / scale).ceil())
            .clamp(i64::from(src_y0) + 1, i64::from(source_h)),
    )
    .unwrap_or(source_h);
    let crop_w = src_x1 - src_x0;
    let crop_h = src_y1 - src_y0;
    let dst_w = vis_x1 - vis_x0;
    let dst_h = vis_y1 - vis_y0;
    let crop = source.crop_imm(src_x0, src_y0, crop_w, crop_h);
    let resized = crop.resize_exact(dst_w, dst_h, FilterType::Triangle);
    let rgba = resized.to_rgba8();
    image::imageops::overlay(&mut output, &rgba, i64::from(vis_x0), i64::from(vis_y0));
    (DynamicImage::ImageRgba8(output), (pan_x, pan_y))
}

#[allow(clippy::cast_possible_truncation)] // finite pixel coordinate bounded by image/viewport size
fn float_to_i64(value: f64) -> i64 {
    value as i64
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
            is_symlink: false,
            is_special: false,
            mtime: 0,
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
        let mut special = entry("special.png", false);
        special.is_special = true;
        assert!(!previewer.can_handle(&special));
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
                is_symlink: false,
                is_special: false,
                mtime: 0,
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
            is_symlink: false,
            is_special: false,
            mtime: 0,
        };
        let content = previewer.preview_with_context(
            &file_entry,
            &PreviewContext {
                image_size: Size::new(20, 10),
                pdf_page: 0,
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

    #[test]
    fn decode_rejects_oversized_dimensions() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("huge.gif");
        // GIF89a header declaring a 65535x65535 logical screen and immediate
        // trailer: no pixel data needed to trigger the dimension limit.
        fs::write(
            &path,
            [
                b'G', b'I', b'F', b'8', b'9', b'a', 0xff, 0xff, 0xff, 0xff, 0, 0, 0, b';',
            ],
        )
        .unwrap();
        assert!(decode_image(&path).is_err());
    }

    #[test]
    fn render_view_image_crops_and_clamps_pan() {
        let source = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            100,
            50,
            image::Rgba([255, 0, 0, 255]),
        ));
        let (output, pan) = render_view_image(&source, (200, 100), 4.0, (999, -999));
        assert_eq!(output.width(), 200);
        assert_eq!(output.height(), 100);
        // Scaled image is 400x200, so the maximum pan is 100x50.
        assert_eq!(pan, (100, -50));

        let (fit, pan) = render_view_image(&source, (200, 100), 2.0, (50, 0));
        assert_eq!(fit.width(), 200);
        assert_eq!(fit.height(), 100);
        assert_eq!(pan, (0, 0));
    }

    #[test]
    fn animated_gif_frames_render_and_step_with_bounds() {
        use image::Frame;
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("anim.gif");
        let file = File::create(&path).unwrap();
        let mut encoder = image::codecs::gif::GifEncoder::new(file);
        for color in [
            image::Rgba([255, 0, 0, 255]),
            image::Rgba([0, 255, 0, 255]),
            image::Rgba([0, 0, 255, 255]),
        ] {
            let frame = image::RgbaImage::from_pixel(4, 4, color);
            encoder.encode_frame(Frame::new(frame)).unwrap();
        }
        drop(encoder);

        let previewer = ImagePreviewer::default();
        let params = ViewerRenderParams {
            viewport: Size::new(20, 10),
            rotation: 0,
            zoom: ZoomMode::Fit,
            pan: (0, 0),
            frame: 0,
        };
        let first = previewer.render_viewer(&path, &params).unwrap();
        assert_eq!(first.frame, 0);
        assert_eq!(first.frame_count, 3);
        assert!(first.metadata.is_some());
        let last = previewer
            .render_viewer(&path, &ViewerRenderParams { frame: 2, ..params })
            .unwrap();
        assert_eq!(last.frame, 2);
        let wrapped = previewer
            .render_viewer(&path, &ViewerRenderParams { frame: 5, ..params })
            .unwrap();
        assert_eq!(wrapped.frame, 2);
    }

    #[test]
    fn probes_image_metadata_fields() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("pixel.png");
        let image = image::RgbaImage::from_pixel(4, 2, image::Rgba([255, 0, 0, 255]));
        DynamicImage::ImageRgba8(image).save(&path).unwrap();
        let info = probe_image_metadata(&path, (4, 2)).unwrap();
        assert_eq!(info.format, "PNG");
        assert_eq!(info.image_size, (4, 2));
        assert_eq!(info.file_size, std::fs::metadata(&path).unwrap().len());
    }

    #[test]
    fn render_viewer_rotates_and_pans_off_ui_thread() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("wide.png");
        let image = image::RgbaImage::from_pixel(8, 4, image::Rgba([0, 255, 0, 255]));
        DynamicImage::ImageRgba8(image).save(&path).unwrap();

        let previewer = ImagePreviewer::default();
        let params = ViewerRenderParams {
            viewport: Size::new(20, 10),
            rotation: 1,
            zoom: ZoomMode::Fit,
            pan: (0, 0),
            frame: 0,
        };
        let rendered = previewer.render_viewer(&path, &params).unwrap();
        assert_eq!(rendered.image_size, (4, 8));
        assert_eq!(rendered.path, path);
        assert!(
            rendered
                .protocol
                .needs_resize(&Resize::Fit(None), Size::new(20, 10))
                .is_none()
        );
    }
}
