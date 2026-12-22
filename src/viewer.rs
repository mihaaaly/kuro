//! View stack and fullscreen viewer/pager state.
//!
//! The stack always starts with [`View::Browse`]. Fullscreen views push on
//! top and are popped with `Esc`/`q`, keeping event routing centralized in
//! [`crate::app::AppState`].

use std::path::{Path, PathBuf};

use ratatui::layout::Size;
use ratatui::text::Line;

use crate::fs::search::SearchMatch;
use crate::preview::image::{
    MAX_VIEW_SCALE, MIN_VIEW_SCALE, ViewerImage, ViewerRenderParams, ZoomMode,
};

/// A screen in the app's view stack.
pub enum View {
    Browse,
    ImageViewer(ImageViewerState),
    Pager(PagerState),
    Search(SearchPanelState),
    Help,
}

/// Streaming recursive-search results panel.
pub struct SearchPanelState {
    pub root: PathBuf,
    pub query: String,
    pub results: Vec<SearchMatch>,
    pub selected: usize,
    pub generation: u64,
    pub done: bool,
    pub truncated: bool,
    pub error: Option<String>,
}

impl SearchPanelState {
    pub fn new(root: PathBuf, query: String, generation: u64) -> Self {
        Self {
            root,
            query,
            results: Vec::new(),
            selected: 0,
            generation,
            done: false,
            truncated: false,
            error: None,
        }
    }

    pub fn selected_result(&self) -> Option<&SearchMatch> {
        self.results.get(self.selected)
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.results.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.results.len() as isize;
        let next = (self.selected as isize + delta).rem_euclid(len);
        self.selected = next as usize;
    }

    pub fn select_first(&mut self) {
        self.selected = 0;
    }

    pub fn select_last(&mut self) {
        self.selected = self.results.len().saturating_sub(1);
    }
}

/// State of the fullscreen image viewer.
pub struct ImageViewerState {
    /// Image files in the directory the viewer was opened from.
    pub images: Vec<PathBuf>,
    pub index: usize,
    /// Clockwise quarter turns applied to the image.
    pub rotation: u8,
    pub zoom: ZoomMode,
    pub pan: (i32, i32),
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
        self.image = None;
        self.error = None;
        self.loading = true;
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
        let step_x = (vp_w / 10).max(8) as i32;
        let step_y = (vp_h / 10).max(8) as i32;
        self.pan = (
            self.pan.0.saturating_add(dx.saturating_mul(step_x)),
            self.pan.1.saturating_add(dy.saturating_mul(step_y)),
        );
        true
    }
}

/// Search results in the pager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchState {
    pub query: String,
    pub matches: Vec<usize>,
    pub current: Option<usize>,
}

/// Read-only text pager state.
pub struct PagerState {
    pub path: PathBuf,
    pub name: String,
    pub lines: Vec<Line<'static>>,
    pub truncated: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub scroll_y: usize,
    pub scroll_x: u16,
    pub viewport_height: u16,
    pub viewport_width: u16,
    max_line_chars: usize,
    pub search_input: Option<String>,
    pub search: Option<SearchState>,
}

impl PagerState {
    pub fn new(path: PathBuf, name: String, viewport_height: u16, viewport_width: u16) -> Self {
        Self {
            path,
            name,
            lines: Vec::new(),
            truncated: false,
            loading: true,
            error: None,
            scroll_y: 0,
            scroll_x: 0,
            viewport_height: viewport_height.max(1),
            viewport_width: viewport_width.max(1),
            max_line_chars: 0,
            search_input: None,
            search: None,
        }
    }

    pub fn set_content(&mut self, lines: Vec<Line<'static>>, truncated: bool) {
        self.max_line_chars = lines.iter().map(line_chars).max().unwrap_or_default();
        self.lines = lines;
        self.truncated = truncated;
        self.loading = false;
        self.error = None;
        self.clamp_scroll();
        self.refresh_search_matches();
    }

    pub fn set_error(&mut self, message: String) {
        self.error = Some(message);
        self.loading = false;
        self.lines.clear();
        self.max_line_chars = 0;
        self.scroll_y = 0;
        self.scroll_x = 0;
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn clamp_scroll(&mut self) {
        let max_y = self
            .lines
            .len()
            .saturating_sub(usize::from(self.viewport_height));
        self.scroll_y = self.scroll_y.min(max_y);
        self.scroll_x = self.scroll_x.min(self.max_scroll_x());
    }

    pub fn max_scroll_x(&self) -> u16 {
        self.max_line_chars
            .saturating_sub(usize::from(self.viewport_width))
            .min(usize::from(u16::MAX)) as u16
    }

    pub fn scroll_vertical(&mut self, delta: isize) -> bool {
        let max_y = self
            .lines
            .len()
            .saturating_sub(usize::from(self.viewport_height));
        let next = if delta >= 0 {
            self.scroll_y.saturating_add(delta as usize)
        } else {
            self.scroll_y.saturating_sub(delta.unsigned_abs())
        };
        let next = next.min(max_y);
        let changed = next != self.scroll_y;
        self.scroll_y = next;
        changed
    }

    pub fn scroll_page(&mut self, down: bool) -> bool {
        let step = (usize::from(self.viewport_height) / 2).max(1);
        self.scroll_vertical(if down {
            step as isize
        } else {
            -(step as isize)
        })
    }

    pub fn scroll_horizontal(&mut self, delta: i32) -> bool {
        let max_x = i32::from(self.max_scroll_x());
        let next = (i32::from(self.scroll_x) + delta).clamp(0, max_x) as u16;
        let changed = next != self.scroll_x;
        self.scroll_x = next;
        changed
    }

    pub fn scroll_to_top(&mut self) -> bool {
        let changed = self.scroll_y != 0;
        self.scroll_y = 0;
        changed
    }

    pub fn scroll_to_bottom(&mut self) -> bool {
        let bottom = self
            .lines
            .len()
            .saturating_sub(usize::from(self.viewport_height));
        let changed = self.scroll_y != bottom;
        self.scroll_y = bottom;
        changed
    }

    pub fn start_search(&mut self) {
        self.search_input = Some(String::new());
    }

    pub fn cancel_search_input(&mut self) {
        self.search_input = None;
    }

    pub fn push_search_char(&mut self, ch: char) {
        if let Some(input) = &mut self.search_input {
            input.push(ch);
        }
    }

    pub fn pop_search_char(&mut self) {
        if let Some(input) = &mut self.search_input {
            input.pop();
        }
    }

    pub fn clear_search_input(&mut self) {
        if let Some(input) = &mut self.search_input {
            input.clear();
        }
    }

    pub fn submit_search(&mut self) {
        let Some(input) = self.search_input.take() else {
            return;
        };
        let query = input.trim().to_string();
        if query.is_empty() {
            self.search = None;
            return;
        }
        let matches = compute_search_matches(&self.lines, &query);
        let current = if matches.is_empty() {
            None
        } else {
            matches
                .iter()
                .position(|&line| line >= self.scroll_y)
                .or(Some(0))
        };
        self.search = Some(SearchState {
            query,
            matches,
            current,
        });
        if let Some(line) = self.current_match_line() {
            self.ensure_visible(line);
        }
    }

    pub fn current_match_line(&self) -> Option<usize> {
        let search = self.search.as_ref()?;
        search
            .current
            .and_then(|idx| search.matches.get(idx).copied())
    }

    /// Moves to the next/previous search match, wrapping around.
    pub fn jump_match(&mut self, forward: bool) -> bool {
        let Some(search) = &mut self.search else {
            return false;
        };
        if search.matches.is_empty() {
            return false;
        }
        let len = search.matches.len();
        let next = match (search.current, forward) {
            (Some(current), true) => (current + 1) % len,
            (Some(current), false) => (current + len - 1) % len,
            (None, true) => 0,
            (None, false) => len - 1,
        };
        search.current = Some(next);
        let line = search.matches[next];
        self.ensure_visible(line);
        true
    }

    pub fn ensure_visible(&mut self, line: usize) {
        let height = usize::from(self.viewport_height.max(1));
        if line < self.scroll_y {
            self.scroll_y = line;
        } else if line >= self.scroll_y + height {
            self.scroll_y = line + 1 - height;
        }
    }

    fn refresh_search_matches(&mut self) {
        let Some(query) = self.search.as_ref().map(|search| search.query.clone()) else {
            return;
        };
        let matches = compute_search_matches(&self.lines, &query);
        if let Some(search) = &mut self.search {
            search.matches = matches;
            search.current = if search.matches.is_empty() {
                None
            } else {
                Some(search.current.unwrap_or(0).min(search.matches.len() - 1))
            };
        }
        if let Some(line) = self.current_match_line() {
            self.ensure_visible(line);
        }
    }
}

fn line_chars(line: &Line<'_>) -> usize {
    line.spans
        .iter()
        .map(|span| span.content.chars().count())
        .sum()
}

pub fn line_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// Finds all lines containing `query` (case-insensitive substring).
pub fn compute_search_matches(lines: &[Line<'_>], query: &str) -> Vec<usize> {
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| {
            let text = line_text(line).to_lowercase();
            text.contains(&needle).then_some(idx)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewer_with_images(count: usize) -> ImageViewerState {
        let images = (0..count)
            .map(|idx| PathBuf::from(format!("/tmp/{idx}.png")))
            .collect();
        ImageViewerState::new(images, 0, Size::new(80, 23))
    }

    #[test]
    fn image_viewer_zoom_and_rotation_controls() {
        let mut state = viewer_with_images(1);
        assert!(
            !state.zoom_in(),
            "zoom requires a rendered frame for fit scale"
        );
        assert!(!state.zoom_fit());
        assert!(state.zoom_100());
        assert_eq!(state.zoom, ZoomMode::Manual(1.0));
        assert!(!state.zoom_100());

        state.rotate_clockwise();
        assert_eq!(state.rotation, 1);
        state.rotate_clockwise();
        state.rotate_clockwise();
        state.rotate_clockwise();
        assert_eq!(state.rotation, 0);
        state.rotate_counterclockwise();
        assert_eq!(state.rotation, 3);
    }

    #[test]
    fn image_viewer_next_prev_wraps_and_resets() {
        let mut state = viewer_with_images(3);
        state.rotation = 2;
        state.zoom = ZoomMode::Manual(2.0);
        state.pan = (10, 20);

        assert!(state.next_image());
        assert_eq!(state.index, 1);
        assert_eq!(state.rotation, 0);
        assert_eq!(state.zoom, ZoomMode::Fit);
        assert_eq!(state.pan, (0, 0));
        assert!(state.image.is_none());

        assert!(state.previous_image());
        assert_eq!(state.index, 0);
        assert!(state.previous_image());
        assert_eq!(state.index, 2);
    }

    #[test]
    fn image_viewer_single_image_does_not_switch() {
        let mut state = viewer_with_images(1);
        assert!(!state.next_image());
        assert!(!state.previous_image());
        assert_eq!(state.index, 0);
    }

    fn pager_with_lines() -> PagerState {
        let mut pager = PagerState::new(
            PathBuf::from("/tmp/notes.txt"),
            "notes.txt".to_string(),
            5,
            20,
        );
        let lines = vec![
            Line::raw("alpha"),
            Line::raw("beta needle"),
            Line::raw("gamma"),
            Line::raw("delta NEEDLE"),
            Line::raw("epsilon"),
            Line::raw("zeta"),
        ];
        pager.set_content(lines, false);
        pager
    }

    #[test]
    fn pager_vertical_and_horizontal_scrolling_clamp() {
        let mut pager = pager_with_lines();
        assert!(!pager.loading);
        assert_eq!(pager.scroll_y, 0);
        assert!(pager.scroll_page(true));
        assert_eq!(
            pager.scroll_y, 1,
            "clamped to max 1 for 6 lines in height 5"
        );
        assert!(!pager.scroll_page(true));
        assert!(pager.scroll_vertical(-1));
        assert_eq!(pager.scroll_y, 0);
        assert!(!pager.scroll_to_top());
        assert!(pager.scroll_to_bottom());
        assert_eq!(pager.scroll_y, 1);

        let mut wide = PagerState::new(PathBuf::from("/tmp/wide"), "wide".to_string(), 5, 10);
        wide.set_content(vec![Line::raw("0123456789abcdefghij")], false);
        assert_eq!(wide.max_scroll_x(), 10);
        assert!(wide.scroll_horizontal(100));
        assert_eq!(wide.scroll_x, 10);
        assert!(wide.scroll_horizontal(-100));
        assert_eq!(wide.scroll_x, 0);
    }

    #[test]
    fn pager_search_jumps_between_case_insensitive_matches() {
        let mut pager = pager_with_lines();
        pager.start_search();
        for ch in "needle".chars() {
            pager.push_search_char(ch);
        }
        pager.submit_search();
        let search = pager.search.as_ref().unwrap();
        assert_eq!(search.query, "needle");
        assert_eq!(search.matches, vec![1, 3]);
        assert_eq!(search.current, Some(0));
        assert_eq!(
            pager.scroll_y, 0,
            "first match already fits in the viewport"
        );

        assert!(pager.jump_match(true));
        assert_eq!(pager.current_match_line(), Some(3));
        assert_eq!(pager.scroll_y, 0, "line 3 already fits in the viewport");
        assert!(pager.jump_match(true));
        assert_eq!(pager.current_match_line(), Some(1));
        assert_eq!(pager.scroll_y, 0, "wrapped and scrolled back to line 1");
        assert!(pager.jump_match(false));
        assert_eq!(pager.current_match_line(), Some(3));

        pager.ensure_visible(5);
        assert_eq!(
            pager.scroll_y, 1,
            "line 5 scrolled to the bottom of height 5"
        );
        pager.ensure_visible(0);
        assert_eq!(pager.scroll_y, 0, "line 0 scrolled to the top");
    }

    #[test]
    fn pager_cancel_and_clear_search_input() {
        let mut pager = pager_with_lines();
        pager.start_search();
        pager.push_search_char('a');
        pager.push_search_char('b');
        pager.pop_search_char();
        assert_eq!(pager.search_input.as_deref(), Some("a"));
        pager.clear_search_input();
        assert_eq!(pager.search_input.as_deref(), Some(""));
        pager.cancel_search_input();
        assert!(pager.search_input.is_none());
        assert!(pager.search.is_none());
    }
}
