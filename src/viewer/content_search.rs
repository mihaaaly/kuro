//! Content search panel state.

use std::path::PathBuf;

use crate::fs::content_search::ContentSearchHit;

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
        let len = self.results.len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let step = delta.unsigned_abs() % len;
        self.selected = if delta >= 0 {
            (self.selected + step) % len
        } else {
            (self.selected + len - step) % len
        };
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
