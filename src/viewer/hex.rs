//! Fullscreen hex viewer state.

use std::path::PathBuf;

use crate::preview::hex::{HEX_BYTES_PER_ROW, HexPage, parse_hex_query};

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
        let bytes = (delta.unsigned_abs() as u64).saturating_mul(HEX_BYTES_PER_ROW as u64);
        let next = if delta >= 0 {
            self.offset.saturating_add(bytes)
        } else {
            self.offset.saturating_sub(bytes)
        };
        self.set_offset(next)
    }

    pub fn scroll_page(&mut self, down: bool) -> bool {
        let step = isize::try_from((self.rows.saturating_sub(1)).max(1)).unwrap_or(isize::MAX);
        self.scroll_rows(if down { step } else { -step })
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
            .map_or(self.offset, |offset| offset.saturating_add(1));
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
        let start = self.highlight.map_or(self.offset, |offset| {
            offset.saturating_add(needle.len() as u64)
        });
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
        let start = usize::try_from(highlight - page_start).ok()?;
        let end = (start + needle_len).min(self.bytes.len());
        Some((start, end))
    }

    pub fn format_offset(&self) -> String {
        crate::preview::hex::format_offset(self.offset)
    }
}
