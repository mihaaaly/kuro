//! Fullscreen trash view state.

use std::path::PathBuf;

use crate::fs::trash::TrashListing;

/// Fullscreen listing of desktop-trash entries.
pub struct TrashViewState {
    pub root: PathBuf,
    pub root_count: usize,
    pub entries: Vec<TrashListing>,
    pub selected: usize,
    pub error: Option<String>,
}

impl TrashViewState {
    pub fn new(root: PathBuf, entries: Vec<TrashListing>) -> Self {
        Self {
            root,
            root_count: 1,
            entries,
            selected: 0,
            error: None,
        }
    }

    pub fn selected_entry(&self) -> Option<&TrashListing> {
        self.entries.get(self.selected)
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.entries.len();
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
