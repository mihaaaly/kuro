//! Fullscreen image viewer state.

use std::path::{Path, PathBuf};

use ratatui::layout::Size;

use crate::preview::image::{
    MAX_VIEW_SCALE, MIN_VIEW_SCALE, ViewerImage, ViewerRenderParams, ZoomMode,
};

/// State of the fullscreen image viewer.
pub struct ImageViewerState {
    /// Image files in the directory the viewer was opened from.
    pub images: Vec<PathBuf>,
    pub index: usize,
    /// Clockwise quarter turns applied to the image.
    pub rotation: u8,
    pub zoom: ZoomMode,
    pub pan: (i32, i32),
    /// Zero-based animated GIF frame shown in the viewer.
    pub frame: usize,
    pub frame_count: usize,
    pub show_metadata: bool,
    pub image: Option<ViewerImage>,
    pub loading: bool,
    pub error: Option<String>,
    /// Worker generation of the latest viewer render request.
    pub generation: u64,
    /// Cell area available for the image.
    pub viewport: Size,
}

impl ImageViewerState {
    pub fn new(images: Vec<PathBuf>, index: usize, viewport: Size) -> Self {
        let index = index.min(images.len().saturating_sub(1));
        Self {
            images,
            index,
            rotation: 0,
            zoom: ZoomMode::Fit,
            pan: (0, 0),
            frame: 0,
            frame_count: 1,
            show_metadata: false,
            image: None,
            loading: true,
            error: None,
            generation: 0,
            viewport,
        }
    }

    pub fn current_path(&self) -> Option<&Path> {
        self.images.get(self.index).map(PathBuf::as_path)
    }

    pub fn render_params(&self) -> ViewerRenderParams {
        ViewerRenderParams {
            viewport: self.viewport,
            rotation: self.rotation,
            zoom: self.zoom,
            pan: self.pan,
            frame: self.frame,
        }
    }

    fn effective_scale(&self) -> Option<f64> {
        self.image.as_ref().map(|image| image.scale)
    }

    pub fn zoom_in(&mut self) -> bool {
        let Some(current) = self.effective_scale() else {
            return false;
        };
        let base = match self.zoom {
            ZoomMode::Fit => current,
            ZoomMode::Manual(value) => value,
        };
        self.zoom = ZoomMode::Manual((base * 1.25).clamp(MIN_VIEW_SCALE, MAX_VIEW_SCALE));
        true
    }

    pub fn zoom_out(&mut self) -> bool {
        let Some(current) = self.effective_scale() else {
            return false;
        };
        let base = match self.zoom {
            ZoomMode::Fit => current,
            ZoomMode::Manual(value) => value,
        };
        self.zoom = ZoomMode::Manual((base / 1.25).clamp(MIN_VIEW_SCALE, MAX_VIEW_SCALE));
        true
    }

    pub fn zoom_fit(&mut self) -> bool {
        if self.zoom == ZoomMode::Fit {
            return false;
        }
        self.zoom = ZoomMode::Fit;
        true
    }

    pub fn zoom_100(&mut self) -> bool {
        if self.zoom == ZoomMode::Manual(1.0) {
            return false;
        }
        self.zoom = ZoomMode::Manual(1.0);
        true
    }

    pub fn rotate_clockwise(&mut self) {
        self.rotation = (self.rotation + 1) % 4;
        self.pan = (0, 0);
    }

    pub fn rotate_counterclockwise(&mut self) {
        self.rotation = (self.rotation + 3) % 4;
        self.pan = (0, 0);
    }

    pub fn next_image(&mut self) -> bool {
        if self.images.len() <= 1 {
            return false;
        }
        self.index = (self.index + 1) % self.images.len();
        self.reset_for_new_image();
        true
    }

    pub fn previous_image(&mut self) -> bool {
        if self.images.len() <= 1 {
            return false;
        }
        self.index = if self.index == 0 {
            self.images.len() - 1
        } else {
            self.index - 1
        };
        self.reset_for_new_image();
        true
    }

    fn reset_for_new_image(&mut self) {
        self.rotation = 0;
        self.zoom = ZoomMode::Fit;
        self.pan = (0, 0);
        self.frame = 0;
        self.frame_count = 1;
        self.show_metadata = false;
        self.image = None;
        self.error = None;
        self.loading = true;
    }

    pub fn next_frame(&mut self) -> bool {
        if self.frame_count <= 1 {
            return false;
        }
        self.frame = (self.frame + 1) % self.frame_count;
        self.image = None;
        self.loading = true;
        true
    }

    pub fn previous_frame(&mut self) -> bool {
        if self.frame_count <= 1 {
            return false;
        }
        self.frame = if self.frame == 0 {
            self.frame_count - 1
        } else {
            self.frame - 1
        };
        self.image = None;
        self.loading = true;
        true
    }

    pub fn toggle_metadata(&mut self) {
        self.show_metadata = !self.show_metadata;
    }

    /// Pans the image by one step in the given direction, in screen-pixel
    /// units scaled to the viewport. `dx > 0` moves the image right (viewing
    /// its left side); `dy > 0` moves it down.
    pub fn pan_by(&mut self, dx: i32, dy: i32) -> bool {
        let Some(image) = &self.image else {
            return false;
        };
        if dx == 0 && dy == 0 {
            return false;
        }
        let (vp_w, vp_h) = image.viewport_pixels;
        let step_x = i32::try_from((vp_w / 10).max(8)).unwrap_or(i32::MAX);
        let step_y = i32::try_from((vp_h / 10).max(8)).unwrap_or(i32::MAX);
        self.pan = (
            self.pan.0.saturating_add(dx.saturating_mul(step_x)),
            self.pan.1.saturating_add(dy.saturating_mul(step_y)),
        );
        true
    }
}
