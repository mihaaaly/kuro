//! View stack and fullscreen viewer/pager state.
//!
//! The stack always starts with [`View::Browse`]. Fullscreen views push on
//! top and are popped with `Esc`/`q`, keeping event routing centralized in
//! [`crate::app::AppState`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ratatui::layout::Size;
use ratatui::text::Line;

use crate::fs::content_search::ContentSearchHit;
use crate::fs::search::SearchMatch;
use crate::fs::trash::TrashListing;
use crate::preview::PreviewContent;
use crate::preview::archive::{ArchiveEntry, ArchiveListing};
use crate::preview::hex::{HEX_BYTES_PER_ROW, HexPage, parse_hex_query};
use crate::preview::image::{
    MAX_VIEW_SCALE, MIN_VIEW_SCALE, ViewerImage, ViewerRenderParams, ZoomMode,
};
use crate::preview::pdf::PdfPageContent;

/// A screen in the app's view stack.
pub enum View {
    Browse,
    ImageViewer(ImageViewerState),
    Pager(PagerState),
    HexViewer(HexViewerState),
    ArchiveViewer(ArchiveViewerState),
    PdfViewer(PdfViewerState),
    Search(SearchPanelState),
    ContentSearch(ContentSearchPanelState),
    Trash(TrashViewState),
    Help(usize),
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

/// Streaming recursive content-search results panel.
pub struct ContentSearchPanelState {
    pub root: PathBuf,
    pub query: String,
    pub results: Vec<ContentSearchHit>,
    pub selected: usize,
    pub generation: u64,
    pub done: bool,
    pub truncated: bool,
    pub error: Option<String>,
    pub scanned_files: usize,
    pub scanned_bytes: u64,
}

impl ContentSearchPanelState {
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
            scanned_files: 0,
            scanned_bytes: 0,
        }
    }

    pub fn selected_result(&self) -> Option<&ContentSearchHit> {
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

    pub fn clamp_selection(&mut self) {
        if self.results.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.results.len() - 1);
        }
    }
}

/// Fullscreen listing of desktop-trash entries.
pub struct TrashViewState {
    pub root: PathBuf,
    pub entries: Vec<TrashListing>,
    pub selected: usize,
    pub error: Option<String>,
}

impl TrashViewState {
    pub fn new(root: PathBuf, entries: Vec<TrashListing>) -> Self {
        Self {
            root,
            entries,
            selected: 0,
            error: None,
        }
    }

    pub fn selected_entry(&self) -> Option<&TrashListing> {
        self.entries.get(self.selected)
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.entries.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
    }

    pub fn select_first(&mut self) {
        self.selected = 0;
    }

    pub fn select_last(&mut self) {
        self.selected = self.entries.len().saturating_sub(1);
    }

    pub fn clamp_selection(&mut self) {
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.entries.len() - 1);
        }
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
        let step_x = (vp_w / 10).max(8) as i32;
        let step_y = (vp_h / 10).max(8) as i32;
        self.pan = (
            self.pan.0.saturating_add(dx.saturating_mul(step_x)),
            self.pan.1.saturating_add(dy.saturating_mul(step_y)),
        );
        true
    }
}

/// State of the fullscreen hex/binary viewer.
pub struct HexViewerState {
    pub path: PathBuf,
    pub name: String,
    pub file_size: u64,
    /// Row-aligned byte offset of the loaded page.
    pub offset: u64,
    pub bytes: Vec<u8>,
    /// Rows visible in the current viewport (also page load height).
    pub rows: usize,
    pub loading: bool,
    pub error: Option<String>,
    /// Generation of the latest page/search request.
    pub generation: u64,
    pub search_input: Option<String>,
    pub search: Option<HexSearchState>,
    pub highlight: Option<u64>,
}

/// Active hex search metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexSearchState {
    pub query: String,
    pub needle: Vec<u8>,
    pub searching: bool,
    pub message: Option<String>,
}

impl HexViewerState {
    pub fn new(path: PathBuf, name: String, rows: usize) -> Self {
        Self {
            path,
            name,
            file_size: 0,
            offset: 0,
            bytes: Vec::new(),
            rows: rows.max(1),
            loading: true,
            error: None,
            generation: 0,
            search_input: None,
            search: None,
            highlight: None,
        }
    }

    pub fn set_rows(&mut self, rows: usize) {
        self.rows = rows.max(1);
    }

    fn max_offset(&self) -> u64 {
        if self.file_size == 0 {
            0
        } else {
            ((self.file_size - 1) / HEX_BYTES_PER_ROW as u64) * HEX_BYTES_PER_ROW as u64
        }
    }

    fn set_offset(&mut self, offset: u64) -> bool {
        let aligned = offset - (offset % HEX_BYTES_PER_ROW as u64);
        let clamped = aligned.min(self.max_offset());
        if clamped == self.offset {
            return false;
        }
        self.offset = clamped;
        self.loading = true;
        self.error = None;
        true
    }

    pub fn scroll_rows(&mut self, delta: isize) -> bool {
        let step = delta * HEX_BYTES_PER_ROW as isize;
        let next = if step >= 0 {
            self.offset.saturating_add(step as u64)
        } else {
            self.offset.saturating_sub(step.unsigned_abs() as u64)
        };
        self.set_offset(next)
    }

    pub fn scroll_page(&mut self, down: bool) -> bool {
        let step = (self.rows.saturating_sub(1)).max(1);
        self.scroll_rows(if down {
            step as isize
        } else {
            -(step as isize)
        })
    }

    pub fn go_top(&mut self) -> bool {
        self.set_offset(0)
    }

    pub fn go_bottom(&mut self) -> bool {
        let last_offset = self.max_offset();
        self.set_offset(last_offset)
    }

    pub fn apply_page(&mut self, page: HexPage) {
        self.file_size = page.file_size;
        self.offset = page.offset;
        self.bytes = page.bytes;
        self.loading = false;
        self.error = None;
    }

    pub fn set_error(&mut self, message: String) {
        self.loading = false;
        self.error = Some(message);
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

    /// Submits the search input, returning the bytes to search and the start
    /// offset for the worker.
    pub fn submit_search(&mut self) -> Option<(Vec<u8>, u64)> {
        let input = self.search_input.take()?;
        let trimmed = input.trim().to_string();
        if trimmed.is_empty() {
            self.search = None;
            self.highlight = None;
            return None;
        }
        let Some(needle) = parse_hex_query(&trimmed) else {
            self.search = Some(HexSearchState {
                query: trimmed,
                needle: Vec::new(),
                searching: false,
                message: Some("invalid search query".to_string()),
            });
            return None;
        };
        let start = self
            .highlight
            .map(|offset| offset.saturating_add(1))
            .unwrap_or(self.offset);
        self.search = Some(HexSearchState {
            query: trimmed,
            needle: needle.clone(),
            searching: true,
            message: None,
        });
        Some((needle, start))
    }

    /// Prepares a repeat search (`n`) from the previous search.
    pub fn repeat_search(&mut self) -> Option<(Vec<u8>, u64)> {
        let search = self.search.as_mut()?;
        if search.needle.is_empty() {
            return None;
        }
        search.searching = true;
        search.message = None;
        let needle = search.needle.clone();
        let start = self
            .highlight
            .map(|offset| offset.saturating_add(needle.len() as u64))
            .unwrap_or(self.offset);
        Some((needle, start))
    }

    pub fn apply_search_result(&mut self, offset: Option<u64>) -> Option<u64> {
        if let Some(search) = &mut self.search {
            search.searching = false;
            if offset.is_none() {
                search.message = Some("not found".to_string());
            }
        }
        if offset.is_none() {
            self.loading = false;
        }
        self.highlight = offset;
        offset
    }

    pub fn search_error(&mut self, message: String) {
        if let Some(search) = &mut self.search {
            search.searching = false;
            search.message = Some(message);
        }
        self.loading = false;
    }

    /// Byte index range within the current page that matches the search.
    pub fn highlight_range(&self) -> Option<(usize, usize)> {
        let highlight = self.highlight?;
        let needle_len = self.search.as_ref().map(|s| s.needle.len())?;
        let page_start = self.offset;
        let page_end = page_start.saturating_add(self.bytes.len() as u64);
        if highlight < page_start || highlight >= page_end {
            return None;
        }
        let start = (highlight - page_start) as usize;
        let end = (start + needle_len).min(self.bytes.len());
        Some((start, end))
    }

    pub fn format_offset(&self) -> String {
        crate::preview::hex::format_offset(self.offset)
    }
}

/// One visible row in the archive browser's virtual directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveNode {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub is_symlink: bool,
}

/// Builds the immediate children of `cwd` inside an archive listing.
pub fn archive_nodes(entries: &[ArchiveEntry], cwd: &str) -> Vec<ArchiveNode> {
    let prefix = if cwd.is_empty() {
        String::new()
    } else {
        format!("{cwd}/")
    };
    let mut nodes: BTreeMap<String, ArchiveNode> = BTreeMap::new();
    for entry in entries {
        let relative = if prefix.is_empty() {
            entry.path.as_str()
        } else if let Some(rest) = entry.path.strip_prefix(&prefix) {
            rest
        } else {
            continue;
        };
        if relative.is_empty() {
            continue;
        }
        if let Some((dir_name, _)) = relative.split_once('/') {
            let path = if cwd.is_empty() {
                dir_name.to_string()
            } else {
                format!("{cwd}/{dir_name}")
            };
            nodes.entry(dir_name.to_string()).or_insert(ArchiveNode {
                name: dir_name.to_string(),
                path,
                is_dir: true,
                size: 0,
                is_symlink: false,
            });
        } else {
            nodes
                .entry(relative.to_string())
                .or_insert_with(|| ArchiveNode {
                    name: relative.to_string(),
                    path: entry.path.clone(),
                    is_dir: entry.is_dir,
                    size: entry.size,
                    is_symlink: entry.is_symlink,
                });
        }
    }
    let mut nodes: Vec<ArchiveNode> = nodes.into_values().collect();
    nodes.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    nodes
}

/// State of the archive browser view.
pub struct ArchiveViewerState {
    pub archive_path: PathBuf,
    pub name: String,
    pub dest_dir: PathBuf,
    pub format: String,
    pub entries: Vec<ArchiveEntry>,
    pub nodes: Vec<ArchiveNode>,
    pub truncated: bool,
    pub skipped_unsafe: usize,
    /// Current virtual directory inside the archive (empty string = root).
    pub cwd: String,
    pub selected: usize,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: u64,
    pub preview: PreviewContent,
    pub preview_generation: u64,
    pub preview_target: Option<String>,
    pub preview_loading: bool,
    pub extracting: bool,
    pub extract_generation: u64,
    pub status: Option<String>,
    pub viewport: Size,
}

impl ArchiveViewerState {
    pub fn new(archive_path: PathBuf, name: String, dest_dir: PathBuf, viewport: Size) -> Self {
        Self {
            archive_path,
            name,
            dest_dir,
            format: String::new(),
            entries: Vec::new(),
            nodes: Vec::new(),
            truncated: false,
            skipped_unsafe: 0,
            cwd: String::new(),
            selected: 0,
            loading: true,
            error: None,
            generation: 0,
            preview: PreviewContent::Empty,
            preview_generation: 0,
            preview_target: None,
            preview_loading: false,
            extracting: false,
            extract_generation: 0,
            status: None,
            viewport,
        }
    }

    pub fn apply_listing(&mut self, listing: ArchiveListing) {
        self.format = listing.format;
        self.entries = listing.entries;
        self.truncated = listing.truncated;
        self.skipped_unsafe = listing.skipped_unsafe;
        self.loading = false;
        self.error = None;
        self.rebuild_nodes();
    }

    pub fn set_error(&mut self, message: String) {
        self.loading = false;
        self.error = Some(message);
        self.entries.clear();
        self.nodes.clear();
    }

    pub fn rebuild_nodes(&mut self) {
        self.nodes = archive_nodes(&self.entries, &self.cwd);
        self.selected = self.selected.min(self.nodes.len().saturating_sub(1));
    }

    pub fn selected_node(&self) -> Option<&ArchiveNode> {
        self.nodes.get(self.selected)
    }

    pub fn move_selection(&mut self, delta: isize) -> bool {
        if self.nodes.is_empty() {
            self.selected = 0;
            return false;
        }
        let len = self.nodes.len() as isize;
        let next = (self.selected as isize + delta).rem_euclid(len) as usize;
        let changed = next != self.selected;
        self.selected = next;
        changed
    }

    pub fn select_first(&mut self) -> bool {
        let changed = self.selected != 0;
        self.selected = 0;
        changed
    }

    pub fn select_last(&mut self) -> bool {
        let last = self.nodes.len().saturating_sub(1);
        let changed = self.selected != last;
        self.selected = last;
        changed
    }

    /// Enters the selected virtual directory. Returns false for files.
    pub fn enter_selected(&mut self) -> bool {
        let Some(node) = self.selected_node().cloned() else {
            return false;
        };
        if !node.is_dir {
            return false;
        }
        self.cwd = node.path;
        self.selected = 0;
        self.preview = PreviewContent::Empty;
        self.preview_target = None;
        self.rebuild_nodes();
        true
    }

    pub fn go_parent(&mut self) -> bool {
        if self.cwd.is_empty() {
            return false;
        }
        let previous = self.cwd.clone();
        let parent = self
            .cwd
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_string())
            .unwrap_or_default();
        let child_name = previous.rsplit('/').next().unwrap_or_default().to_string();
        self.cwd = parent;
        self.preview = PreviewContent::Empty;
        self.preview_target = None;
        self.rebuild_nodes();
        if let Some(index) = self.nodes.iter().position(|node| node.name == child_name) {
            self.selected = index;
        }
        true
    }

    pub fn previewable_selected(&self) -> Option<&ArchiveNode> {
        let node = self.selected_node()?;
        if node.is_dir || node.is_symlink {
            None
        } else {
            Some(node)
        }
    }

    pub fn apply_preview(
        &mut self,
        generation: u64,
        entry_path: &str,
        result: Result<PreviewContent, String>,
    ) -> bool {
        if generation != self.preview_generation
            || self.preview_target.as_deref() != Some(entry_path)
        {
            return false;
        }
        self.preview_loading = false;
        match result {
            Ok(content) => {
                self.preview = content;
                self.status = None;
            }
            Err(err) => {
                self.preview = PreviewContent::Error(err);
            }
        }
        true
    }

    pub fn finish_extract(
        &mut self,
        generation: u64,
        entry_path: &str,
        result: Result<PathBuf, String>,
    ) -> Option<Result<PathBuf, String>> {
        if generation != self.extract_generation {
            return None;
        }
        self.extracting = false;
        match result {
            Ok(path) => {
                self.status = Some(format!("Extracted {entry_path} → {}", path.display()));
                Some(Ok(path))
            }
            Err(err) => {
                self.status = Some(format!("Extract failed: {err}"));
                Some(Err(err))
            }
        }
    }
}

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
        let last = (self.page_count - 1).min(u32::from(u16::MAX)) as u16;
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
        let step_x = (vp_w / 10).max(8) as i32;
        let step_y = (vp_h / 10).max(8) as i32;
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
            self.text_scroll.saturating_add(delta as usize)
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
    pub line_numbers: bool,
    pub wrap: bool,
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
            line_numbers: false,
            wrap: false,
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

    /// Scrolls so the 1-based `line` is near the top of the viewport.
    pub fn scroll_to_line(&mut self, line: usize) {
        let target = line.saturating_sub(1);
        let max_y = self
            .lines
            .len()
            .saturating_sub(usize::from(self.viewport_height));
        self.scroll_y = target.min(max_y);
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

    pub fn toggle_line_numbers(&mut self) -> bool {
        self.line_numbers = !self.line_numbers;
        self.line_numbers
    }

    pub fn toggle_wrap(&mut self) -> bool {
        self.wrap = !self.wrap;
        if self.wrap {
            self.scroll_x = 0;
        }
        self.wrap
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
    fn image_viewer_steps_gif_frames_and_toggles_metadata() {
        let mut state = viewer_with_images(2);
        assert!(!state.next_frame());
        state.frame_count = 3;
        assert!(state.next_frame());
        assert_eq!(state.frame, 1);
        assert!(state.previous_frame());
        assert_eq!(state.frame, 0);
        assert!(state.previous_frame());
        assert_eq!(state.frame, 2);
        assert!(!state.show_metadata);
        state.toggle_metadata();
        assert!(state.show_metadata);
        state.next_image();
        assert_eq!(state.frame, 0);
        assert!(!state.show_metadata);
    }

    #[test]
    fn pager_line_number_and_wrap_toggles() {
        let mut pager = pager_with_lines();
        assert!(!pager.line_numbers);
        assert!(!pager.wrap);
        assert!(pager.toggle_line_numbers());
        assert!(pager.toggle_wrap());
        pager.scroll_x = 5;
        // Toggling wrap off keeps state; toggling on resets horizontal scroll.
        assert!(!pager.toggle_wrap());
        pager.scroll_x = 4;
        assert!(pager.toggle_wrap());
        assert_eq!(pager.scroll_x, 0);
    }

    #[test]
    fn hex_viewer_navigation_clamps_to_file_bounds() {
        let mut state = HexViewerState::new(PathBuf::from("/tmp/data.bin"), "data.bin".into(), 4);
        state.apply_page(HexPage {
            path: PathBuf::from("/tmp/data.bin"),
            file_size: 100,
            offset: 0,
            bytes: vec![0; 64],
        });
        assert!(!state.scroll_rows(-1));
        assert!(state.scroll_rows(1));
        assert_eq!(state.offset, 16);
        assert!(state.scroll_page(true));
        assert_eq!(state.offset, 64);
        assert!(state.go_bottom());
        assert_eq!(state.offset, 96);
        assert!(!state.go_bottom());
        assert!(state.go_top());
        assert_eq!(state.offset, 0);
    }

    #[test]
    fn hex_viewer_search_parses_queries_and_highlights_page() {
        let mut state = HexViewerState::new(PathBuf::from("/tmp/data.bin"), "data.bin".into(), 4);
        state.apply_page(HexPage {
            path: PathBuf::from("/tmp/data.bin"),
            file_size: 32,
            offset: 0,
            bytes: b"hello needle tail".to_vec(),
        });
        state.start_search();
        for ch in "0x6e6565646c65".chars() {
            state.push_search_char(ch);
        }
        let (needle, start) = state.submit_search().unwrap();
        assert_eq!(needle, b"needle");
        assert_eq!(start, 0);
        assert!(state.apply_search_result(Some(6)).is_some());
        assert_eq!(state.highlight_range(), Some((6, 12)));
        assert!(state.repeat_search().is_some());
    }

    #[test]
    fn archive_nodes_navigate_virtual_directories() {
        let entries = vec![
            ArchiveEntry {
                path: "dir/a.txt".to_string(),
                size: 3,
                is_dir: false,
                is_symlink: false,
            },
            ArchiveEntry {
                path: "dir/sub/b.txt".to_string(),
                size: 4,
                is_dir: false,
                is_symlink: false,
            },
            ArchiveEntry {
                path: "top.txt".to_string(),
                size: 5,
                is_dir: false,
                is_symlink: false,
            },
        ];
        let mut state = ArchiveViewerState::new(
            PathBuf::from("/tmp/a.zip"),
            "a.zip".into(),
            PathBuf::from("/tmp"),
            Size::new(100, 30),
        );
        state.apply_listing(ArchiveListing {
            format: "zip".into(),
            entries,
            truncated: false,
            skipped_unsafe: 0,
            single_stream: false,
        });
        assert_eq!(state.nodes.len(), 2);
        assert_eq!(state.nodes[0].name, "dir");
        assert!(state.nodes[0].is_dir);
        assert!(state.enter_selected());
        assert_eq!(state.cwd, "dir");
        assert_eq!(state.nodes.len(), 2);
        assert_eq!(state.nodes[0].name, "sub");
        assert!(state.go_parent());
        assert_eq!(state.cwd, "");
    }

    #[test]
    fn pdf_state_switches_pages_and_handles_text_fallback() {
        let mut state = PdfViewerState::new(
            PathBuf::from("/tmp/doc.pdf"),
            "doc.pdf".into(),
            Size::new(80, 20),
        );
        state.apply_result(
            3,
            Ok(crate::preview::pdf::PdfPageContent::Text {
                lines: vec![Line::raw("page one")],
                truncated: false,
            }),
        );
        assert_eq!(state.page_count, 3);
        assert_eq!(state.text.as_ref().unwrap().len(), 1);
        assert!(state.next_page());
        assert_eq!(state.page, 1);
        assert!(state.loading);
        assert!(state.last_page());
        assert_eq!(state.page, 2);
        assert!(state.first_page());
        assert_eq!(state.page, 0);
        assert!(!state.previous_page());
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
