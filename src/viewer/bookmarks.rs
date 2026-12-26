//! State for the `:bookmarks` and `:zi` (frecency) fullscreen list views.

use std::path::PathBuf;

/// Interactive list view for directory bookmarks (`:bookmarks`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarksViewState {
    pub entries: Vec<(char, PathBuf)>,
    pub selected: usize,
}

impl BookmarksViewState {
    pub fn new(entries: Vec<(char, PathBuf)>) -> Self {
        Self {
            entries,
            selected: 0,
        }
    }

    pub fn selected_entry(&self) -> Option<&(char, PathBuf)> {
        self.entries.get(self.selected)
    }

    pub fn select_next(&mut self) {
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = (self.selected + 1).min(self.entries.len() - 1);
        }
    }

    pub fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn clamp_selection(&mut self) {
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.entries.len() - 1);
        }
    }
}

/// Interactive list view for frecency directory jumps (`:zi [query]`).
#[derive(Debug, Clone, PartialEq)]
pub struct FrecencyViewState {
    pub query: String,
    pub entries: Vec<(PathBuf, f64)>,
    pub selected: usize,
}

impl FrecencyViewState {
    pub fn new(query: String, entries: Vec<(PathBuf, f64)>) -> Self {
        Self {
            query,
            entries,
            selected: 0,
        }
    }

    pub fn selected_path(&self) -> Option<&PathBuf> {
        self.entries.get(self.selected).map(|(path, _)| path)
    }

    pub fn select_next(&mut self) {
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = (self.selected + 1).min(self.entries.len() - 1);
        }
    }

    pub fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }
}
