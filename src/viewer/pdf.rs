//! Fullscreen PDF viewer state.

use std::path::PathBuf;

use ratatui::layout::Size;
use ratatui::text::Line;

use crate::preview::image::{
    MAX_VIEW_SCALE, MIN_VIEW_SCALE, ViewerImage, ViewerRenderParams, ZoomMode,
};
use crate::preview::pdf::PdfPageContent;

/// State of the fullscreen PDF viewer.
pub struct PdfViewerState {
    pub path: PathBuf,
    pub name: String,
    /// Zero-based current page.
    pub page: u16,
    pub page_count: u32,
    pub zoom: ZoomMode,
    pub rotation: u8,
    pub pan: (i32, i32),
    pub viewport: Size,
    pub image: Option<ViewerImage>,
    pub text: Option<Vec<Line<'static>>>,
    pub text_truncated: bool,
    pub text_scroll: usize,
    pub metadata: Option<Vec<String>>,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: u64,
}

impl PdfViewerState {
    pub fn new(path: PathBuf, name: String, viewport: Size) -> Self {
        Self {
            path,
            name,
            page: 0,
            page_count: 0,
            zoom: ZoomMode::Fit,
            rotation: 0,
            pan: (0, 0),
            viewport,
            image: None,
            text: None,
            text_truncated: false,
            text_scroll: 0,
            metadata: None,
            loading: true,
            error: None,
            generation: 0,
        }
    }

    pub fn render_params(&self) -> ViewerRenderParams {
        ViewerRenderParams {
            viewport: self.viewport,
            rotation: self.rotation % 4,
            zoom: self.zoom,
            pan: self.pan,
            frame: 0,
        }
    }

    fn reset_page_content(&mut self) {
        self.image = None;
        self.text = None;
        self.text_truncated = false;
        self.text_scroll = 0;
        self.metadata = None;
        self.error = None;
        self.loading = true;
        self.pan = (0, 0);
    }

    pub fn next_page(&mut self) -> bool {
        if self.page_count == 0 || u32::from(self.page) + 1 >= self.page_count {
            return false;
        }
        self.page += 1;
        self.reset_page_content();
        true
    }

    pub fn previous_page(&mut self) -> bool {
        if self.page == 0 {
            return false;
        }
        self.page -= 1;
        self.reset_page_content();
        true
    }

    pub fn first_page(&mut self) -> bool {
        if self.page == 0 {
            return false;
        }
        self.page = 0;
        self.reset_page_content();
        true
    }

    pub fn last_page(&mut self) -> bool {
        if self.page_count == 0 {
            return false;
        }
        let last = u16::try_from(self.page_count - 1).unwrap_or(u16::MAX);
        if self.page == last {
            return false;
        }
        self.page = last;
        self.reset_page_content();
        true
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
        self.loading = true;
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
        self.loading = true;
        true
    }

    pub fn zoom_fit(&mut self) -> bool {
        if self.zoom == ZoomMode::Fit {
            return false;
        }
        self.zoom = ZoomMode::Fit;
        self.loading = true;
        true
    }

    pub fn zoom_100(&mut self) -> bool {
        if self.zoom == ZoomMode::Manual(1.0) {
            return false;
        }
        self.zoom = ZoomMode::Manual(1.0);
        self.loading = true;
        true
    }

    pub fn rotate_clockwise(&mut self) {
        self.rotation = (self.rotation + 1) % 4;
        self.pan = (0, 0);
        self.loading = true;
    }

    pub fn rotate_counterclockwise(&mut self) {
        self.rotation = (self.rotation + 3) % 4;
        self.pan = (0, 0);
        self.loading = true;
    }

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
        self.loading = true;
        true
    }

    pub fn scroll_text(&mut self, delta: isize, viewport_height: usize) -> bool {
        let Some(lines) = &self.text else {
            return false;
        };
        let max_scroll = lines.len().saturating_sub(viewport_height.max(1));
        let next = if delta >= 0 {
            self.text_scroll.saturating_add(delta.unsigned_abs())
        } else {
            self.text_scroll.saturating_sub(delta.unsigned_abs())
        }
        .min(max_scroll);
        let changed = next != self.text_scroll;
        self.text_scroll = next;
        changed
    }

    pub fn apply_result(&mut self, page_count: u32, result: Result<PdfPageContent, String>) {
        self.loading = false;
        if page_count > 0 {
            self.page_count = page_count;
        }
        match result {
            Ok(PdfPageContent::Image(image)) => {
                self.pan = image.pan;
                self.image = Some(*image);
                self.text = None;
                self.metadata = None;
                self.error = None;
            }
            Ok(PdfPageContent::Text { lines, truncated }) => {
                self.image = None;
                self.text = Some(lines);
                self.text_truncated = truncated;
                self.text_scroll = 0;
                self.metadata = None;
                self.error = None;
            }
            Ok(PdfPageContent::Metadata { lines }) => {
                self.image = None;
                self.text = None;
                self.metadata = Some(lines);
                self.error = None;
            }
            Err(error) => {
                self.image = None;
                self.text = None;
                self.metadata = None;
                self.error = Some(error);
            }
        }
    }
}
