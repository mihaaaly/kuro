//! Cursor movement, filtering, marking, range selection, and sorting.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::ui::modal::{InputPurpose, ModalState};

use super::{Action, AppState, RangeSelect};

impl AppState {
    pub(super) fn clear_filter(&mut self) {
        let tab = self.tab_mut();
        tab.filter = None;
        tab.filter_input = None;
        tab.rebuild_filtered();
        self.request_preview();
    }

    pub(super) fn rebuild_filtered_preserve(&mut self) {
        self.tab_mut().rebuild_filtered();
        self.request_preview();
    }

    pub(super) fn handle_filter_key(&mut self, key: KeyEvent) -> Action {
        let mut cancel = false;
        let mut submit = false;
        {
            let tab = self.tab_mut();
            let Some(input) = tab.filter_input.as_mut() else {
                return Action::Continue;
            };
            match key.code {
                KeyCode::Esc => cancel = true,
                KeyCode::Enter => submit = true,
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    input.clear();
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    input.push(c);
                }
                _ => {}
            }
        }
        if cancel {
            self.clear_filter();
        } else if submit {
            let value = self.tab().filter_input.clone().unwrap_or_default();
            {
                let tab = self.tab_mut();
                tab.filter = if value.is_empty() { None } else { Some(value) };
                tab.filter_input = None;
            }
            self.rebuild_filtered_preserve();
        } else {
            let query = self
                .tab()
                .filter_input
                .clone()
                .filter(|value| !value.is_empty());
            self.tab_mut().filter = query;
            self.rebuild_filtered_preserve();
        }
        Action::Continue
    }

    pub(super) fn start_filter(&mut self) {
        let existing = self.tab().filter.clone().unwrap_or_default();
        self.tab_mut().filter_input = Some(existing);
    }

    pub(super) fn start_search_prompt(&mut self) {
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::SearchQuery,
            value: String::new(),
        });
    }

    pub(super) fn start_content_search_prompt(&mut self) {
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::ContentSearchQuery,
            value: String::new(),
        });
    }

    pub(super) fn start_command(&mut self) {
        self.tab_mut().status_error = None;
        self.command_history_index = None;
        self.command_history_draft.clear();
        self.command_completion = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::Command,
            value: String::new(),
        });
    }

    pub(super) fn jump_home(&mut self) {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string());
        match home {
            Ok(path) => {
                self.load_dir(&path, None);
            }
            Err(message) => self.tab_mut().status_error = Some(message),
        }
    }

    pub fn select_next(&mut self) {
        if !self.tab().entries.is_empty() {
            let len = self.tab().entries.len();
            let selected = (self.tab().selected + 1) % len;
            self.tab_mut().selected = selected;
        }
        self.update_range_marks();
        self.request_preview();
    }

    /// Selects the previous entry, wrapping at the start.
    pub fn select_previous(&mut self) {
        if !self.tab().entries.is_empty() {
            let len = self.tab().entries.len();
            let selected = self.tab().selected;
            self.tab_mut().selected = if selected == 0 { len - 1 } else { selected - 1 };
        }
        self.update_range_marks();
        self.request_preview();
    }

    pub fn select_first(&mut self) {
        self.tab_mut().selected = 0;
        self.update_range_marks();
        self.request_preview();
    }

    pub fn select_last(&mut self) {
        let len = self.tab().entries.len();
        self.tab_mut().selected = len.saturating_sub(1);
        self.update_range_marks();
        self.request_preview();
    }

    /// Navigates into the selected directory, if any. Returns true on success.
    pub fn enter_selected(&mut self) -> bool {
        let Some(entry) = self.selected_entry() else {
            return false;
        };
        if !entry.is_dir {
            return false;
        }
        let target = entry.path.clone();
        self.load_dir(&target, None)
    }

    /// Navigates to the parent directory, selecting the directory we came from.
    /// Returns false at the filesystem root.
    pub fn leave_to_parent(&mut self) -> bool {
        let Some(cwd) = self.tab().cwd.parent().map(Path::to_path_buf) else {
            return false;
        };
        if cwd == self.tab().cwd {
            return false;
        }
        let old_name = self
            .tab()
            .cwd
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        self.load_dir(&cwd, old_name.as_deref())
    }

    /// Toggles hidden-file visibility, preserving the selected entry if
    /// possible. The refreshed listing arrives asynchronously.
    pub fn toggle_hidden(&mut self) {
        if self.dir_worker.is_none() {
            return;
        }
        let (cwd, previous, selected_name, selected) = {
            let tab = self.tab();
            (
                tab.cwd.clone(),
                tab.show_hidden,
                tab.selected().map(|entry| entry.name.clone()),
                tab.selected,
            )
        };
        let next_visible = !previous;
        self.tab_mut().show_hidden = next_visible;
        self.request_directory(&cwd, next_visible, selected_name, selected, previous);
    }

    pub(super) fn update_range_marks(&mut self) {
        let tab = self.tab_mut();
        let Some(range) = &tab.range else {
            return;
        };
        if tab.entries.is_empty() {
            tab.marks = range.base.clone();
            return;
        }
        let anchor = range.anchor.min(tab.entries.len() - 1);
        let current = tab.selected.min(tab.entries.len() - 1);
        let (start, end) = if anchor <= current {
            (anchor, current)
        } else {
            (current, anchor)
        };
        let mut marks = range.base.clone();
        for entry in &tab.entries[start..=end] {
            marks.insert(entry.path.clone());
        }
        tab.marks = marks;
    }

    pub(super) fn toggle_range_mode(&mut self) {
        let start_new = {
            let tab = self.tab_mut();
            if tab.range.is_some() {
                tab.range = None;
                false
            } else {
                tab.range = Some(RangeSelect {
                    anchor: tab.selected,
                    base: tab.marks.clone(),
                });
                true
            }
        };
        if start_new {
            self.update_range_marks();
        }
    }

    pub(super) fn toggle_mark_current(&mut self) {
        let entry = self.selected_entry().cloned();
        let Some(entry) = entry else {
            return;
        };
        let tab = self.tab_mut();
        tab.range = None;
        if !tab.marks.remove(&entry.path) {
            tab.marks.insert(entry.path);
        }
    }

    pub(super) fn mark_all_visible(&mut self) {
        let tab = self.tab_mut();
        tab.range = None;
        let paths: Vec<PathBuf> = tab.entries.iter().map(|entry| entry.path.clone()).collect();
        tab.marks.extend(paths);
    }

    pub(super) fn invert_marks_visible(&mut self) {
        let tab = self.tab_mut();
        tab.range = None;
        for entry in &tab.entries {
            if !tab.marks.remove(&entry.path) {
                tab.marks.insert(entry.path.clone());
            }
        }
    }

    pub(super) fn clear_marks(&mut self) {
        let tab = self.tab_mut();
        tab.range = None;
        tab.marks.clear();
    }

    pub(super) fn marked_or_selected_paths(&self) -> Vec<PathBuf> {
        let tab = self.tab();
        if !tab.marks.is_empty() {
            let visible: HashSet<&PathBuf> =
                tab.all_entries.iter().map(|entry| &entry.path).collect();
            let mut paths: Vec<PathBuf> = tab
                .all_entries
                .iter()
                .filter(|entry| tab.marks.contains(&entry.path))
                .map(|entry| entry.path.clone())
                .collect();
            let mut extras: Vec<PathBuf> = tab
                .marks
                .iter()
                .filter(|path| !visible.contains(path))
                .cloned()
                .collect();
            extras.sort();
            paths.extend(extras);
            return paths;
        }
        tab.selected()
            .map(|entry| vec![entry.path.clone()])
            .unwrap_or_default()
    }

    pub(super) fn cycle_sort_key(&mut self) {
        self.sort.cycle_key();
        self.apply_sorting();
    }

    pub(super) fn toggle_sort_reverse(&mut self) {
        self.sort.toggle_reverse();
        self.apply_sorting();
    }

    pub(super) fn toggle_sort_dirs_first(&mut self) {
        self.sort.toggle_dirs_first();
        self.apply_sorting();
    }

    pub(super) fn apply_sorting(&mut self) {
        let sort = self.sort;
        let dir_sizes = self.dir_sizes_enabled.then_some(&self.dir_size_cache);
        for tab in &mut self.tabs {
            tab.sort_and_rebuild(sort, dir_sizes);
        }
        self.request_preview();
    }
}
