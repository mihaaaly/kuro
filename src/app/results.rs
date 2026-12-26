//! Worker result application (directory loads, git status, fs watcher).

use std::path::PathBuf;

use crate::fs::SortKey;
use crate::fs::dir::DirResult;
use crate::fs::dir_size::DirSizeUpdate;
use crate::fs::git::GitResult;
use crate::fs::matches_filter;
use crate::fs::watcher::FsChange;

use super::AppState;

impl AppState {
    pub fn reload_after_external_change(&mut self) {
        self.reload_after_change(None);
    }

    /// Handles a debounced filesystem change: invalidates cached previews
    /// and refreshes the current and parent listings.
    pub fn apply_fs_change(&mut self, _change: FsChange) -> bool {
        if self.dir_worker.is_none() {
            return false;
        }
        if let Some(worker) = &self.worker {
            worker.invalidate_all();
        }
        if let Some(worker) = &self.archive_worker {
            worker.invalidate_all();
        }
        let cwd_for_invalidation = self.tab().cwd.clone();
        self.invalidate_dir_size_subtree(&cwd_for_invalidation);
        let desired = self.selected_entry().map(|entry| entry.name.clone());
        let (cwd, show_hidden, selected) = {
            let tab = self.tab();
            (tab.cwd.clone(), tab.show_hidden, tab.selected)
        };
        self.request_directory(&cwd, show_hidden, desired, selected, show_hidden);
        true
    }

    /// Applies a directory snapshot if it belongs to the latest request.
    /// Returns false for stale results, which are ignored without redraw.
    pub fn apply_dir_result(&mut self, result: DirResult) -> bool {
        if result.generation != self.dir_generation {
            return false;
        }
        let Some(pending) = self.pending_dir.take() else {
            return false;
        };
        if pending.generation != result.generation {
            self.pending_dir = Some(pending);
            return false;
        }
        let Some(tab_idx) = self.tabs.iter().position(|tab| tab.id == pending.tab_id) else {
            return false;
        };
        match result.listing {
            Ok(listing) => {
                if self.startup_generation == Some(result.generation) {
                    self.startup_generation = None;
                }
                let sort = self.sort;
                let same_dir = self.tabs[tab_idx].cwd == result.path;
                {
                    let tab = &mut self.tabs[tab_idx];
                    tab.show_hidden = result.show_hidden;
                    tab.cwd = result.path.clone();
                    if !same_dir {
                        tab.filter = None;
                        tab.filter_input = None;
                        tab.marks.clear();
                        tab.range = None;
                        tab.git_status.clear();
                        tab.git_status_loaded = false;
                    }
                    tab.all_entries = listing.entries;
                    tab.parent_entries = listing.parent_entries;
                    let dir_sizes = self.dir_sizes_enabled.then_some(&self.dir_size_cache);
                    let lookup = |entry: &crate::fs::FileEntry| {
                        dir_sizes
                            .and_then(|cache| cache.peek(&(entry.path.clone(), entry.mtime)))
                            .map(|val| val.bytes)
                    };
                    sort.apply_with_sizes(&mut tab.all_entries, lookup);
                    sort.apply_with_sizes(&mut tab.parent_entries, lookup);
                    let selected_path = pending
                        .select_name
                        .as_deref()
                        .and_then(|name| tab.all_entries.iter().position(|e| e.name == name))
                        .map(|index| tab.all_entries[index].path.clone());
                    let query = tab.filter.clone().filter(|query| !query.is_empty());
                    tab.entries = match query {
                        Some(query) => tab
                            .all_entries
                            .iter()
                            .filter(|entry| matches_filter(&entry.name, &query))
                            .cloned()
                            .collect(),
                        None => tab.all_entries.clone(),
                    };
                    tab.selected = selected_path
                        .and_then(|path| tab.entries.iter().position(|e| e.path == path))
                        .unwrap_or(pending.fallback_index)
                        .min(tab.entries.len().saturating_sub(1));
                    if same_dir {
                        tab.prune_marks();
                    }
                    tab.status_error = if listing.unreadable_entries > 0 {
                        let detail = listing
                            .first_error
                            .map(|err| format!(" ({err})"))
                            .unwrap_or_default();
                        Some(format!(
                            "{}: {} unreadable entries{detail}",
                            tab.cwd.display(),
                            listing.unreadable_entries
                        ))
                    } else {
                        None
                    };
                }
                if tab_idx == self.active_tab {
                    if self.config.git.show_status {
                        if let Some(worker) = self.git_worker.as_ref() {
                            worker.request(&result.path, result.generation);
                        }
                    } else {
                        let tab = self.tab_mut();
                        tab.git_status.clear();
                        tab.git_status_loaded = false;
                    }
                    self.update_watcher_roots();
                    self.schedule_dir_sizes();
                    if !same_dir || self.frecency.entries().is_empty() {
                        self.record_frecency_visit(&result.path);
                    }
                    if self.is_browsing() {
                        self.request_preview_force();
                    }
                }
                true
            }
            Err(message) => {
                self.tabs[tab_idx].show_hidden = pending.previous_show_hidden;
                if self.startup_generation == Some(result.generation) {
                    self.startup_generation = None;
                    if let Some(fallback) = self.startup_fallback.take() {
                        self.tabs[tab_idx].status_error = None;
                        let show_hidden = self.tabs[tab_idx].show_hidden;
                        self.active_tab = tab_idx;
                        self.request_directory(&fallback, show_hidden, None, 0, show_hidden);
                        return true;
                    }
                }
                self.tabs[tab_idx].status_error =
                    Some(format!("{}: {message}", result.path.display()));
                true
            }
        }
    }

    /// Applies a git status snapshot if it matches the active directory.
    pub fn apply_git_result(&mut self, result: GitResult) -> bool {
        if result.generation != self.dir_generation {
            return false;
        }
        if self.pending_dir.is_some() || result.dir != self.tab().cwd {
            return false;
        }
        let previously_modified = self
            .selected_entry()
            .and_then(|entry| self.tab().git_status.get(&entry.path).copied());
        let changed = self.tab().git_status != result.statuses;
        {
            let tab = self.tab_mut();
            tab.git_status = result.statuses;
            tab.git_status_loaded = true;
        }
        if changed && self.config.git.diff_preview && self.tab().diff_preview {
            let now_modified = self
                .selected_entry()
                .and_then(|entry| self.tab().git_status.get(&entry.path).copied());
            if previously_modified != now_modified && self.is_browsing() {
                self.request_preview_force();
            }
        }
        true
    }

    pub(super) fn toggle_dir_sizes(&mut self) {
        self.dir_sizes_enabled = !self.dir_sizes_enabled;
        self.tab_mut().status_error = None;
        self.status_message = Some(format!(
            "Directory sizes: {}",
            if self.dir_sizes_enabled { "on" } else { "off" }
        ));
        if self.dir_sizes_enabled {
            self.schedule_dir_sizes();
        } else if let Some(worker) = self.dir_size_worker.as_ref() {
            worker.cancel();
            self.dir_size_generation = self.dir_size_generation.wrapping_add(1);
        }
        if self.sort.key == SortKey::Size {
            self.apply_sorting();
        }
    }

    /// Schedules recursive size calculation for uncached directories in the
    /// active tab, ordered nearest-to-selection first. Cancels any stale work.
    pub(super) fn schedule_dir_sizes(&mut self) {
        let Some(worker) = self.dir_size_worker.as_ref() else {
            return;
        };
        if !self.dir_sizes_enabled {
            worker.cancel();
            return;
        }
        let selected = self.tab().selected;
        let mut targets: Vec<(usize, PathBuf, i64)> = self
            .tab()
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.is_dir
                    && !self
                        .dir_size_cache
                        .contains(&(entry.path.clone(), entry.mtime))
            })
            .map(|(index, entry)| (index.abs_diff(selected), entry.path.clone(), entry.mtime))
            .collect();
        if targets.is_empty() {
            worker.cancel();
            return;
        }
        targets.sort_by_key(|(distance, _, _)| *distance);
        let ordered: Vec<(PathBuf, i64)> = targets
            .into_iter()
            .map(|(_, path, mtime)| (path, mtime))
            .collect();
        self.dir_size_generation = worker.request(ordered);
    }

    /// Applies one computed directory size update; returns false if stale.
    pub fn apply_dir_size_update(&mut self, update: DirSizeUpdate) -> bool {
        if !self.dir_sizes_enabled || update.generation != self.dir_size_generation {
            return false;
        }
        self.dir_size_cache
            .put((update.path, update.mtime), update.value);
        if self.sort.key == SortKey::Size {
            let sort = self.sort;
            let active = self.active_tab;
            self.tabs[active].sort_and_rebuild(sort, Some(&self.dir_size_cache));
        }
        true
    }

    pub(super) fn invalidate_dir_size_subtree(&mut self, root: &std::path::Path) {
        let keys: Vec<(PathBuf, i64)> = self
            .dir_size_cache
            .iter()
            .filter(|((path, _), _)| path.starts_with(root) || root.starts_with(path))
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            self.dir_size_cache.pop(&key);
        }
    }

    pub(super) fn toggle_diff_preview(&mut self) {
        if !self.config.git.diff_preview {
            self.tab_mut().status_error =
                Some("Git diff preview is disabled ([git] diff_preview = true)".to_string());
            self.status_message = None;
            return;
        }
        let enabled = {
            let tab = self.tab_mut();
            tab.diff_preview = !tab.diff_preview;
            tab.status_error = None;
            tab.diff_preview
        };
        self.status_message = Some(format!(
            "Git diff preview: {}",
            if enabled { "on" } else { "off" }
        ));
        if self.is_browsing() {
            self.request_preview_force();
        }
    }
}
