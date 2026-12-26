//! Directory loading, navigation history, and preview requests.

use std::path::Path;

use crate::fs::git::GitStatus;
use crate::open::{self, FileKind};
use crate::preview::PreviewContent;

use super::{AppState, HistoryEntry, PendingDir, preview_pdf_page_count};

impl AppState {
    pub(super) fn reload_after_change(&mut self, select_name: Option<&str>) {
        let desired = select_name
            .map(str::to_string)
            .or_else(|| self.selected_entry().map(|entry| entry.name.clone()));
        if let Some(worker) = &self.worker {
            worker.invalidate_all();
        }
        if let Some(worker) = &self.archive_worker {
            worker.invalidate_all();
        }
        let cwd_for_invalidation = self.tab().cwd.clone();
        self.invalidate_dir_size_subtree(&cwd_for_invalidation);
        if self.dir_worker.is_none() {
            return;
        }
        let (cwd, show_hidden, selected) = {
            let tab = self.tab();
            (tab.cwd.clone(), tab.show_hidden, tab.selected)
        };
        self.request_directory(&cwd, show_hidden, desired, selected, show_hidden);
    }

    pub(super) fn load_dir(&mut self, target: &Path, select_name: Option<&str>) -> bool {
        if self.dir_worker.is_none() {
            return false;
        }
        let (show_hidden, entry) = {
            let tab = self.tab();
            (
                tab.show_hidden,
                HistoryEntry {
                    path: tab.cwd.clone(),
                    selected_name: tab.selected().map(|entry| entry.name.clone()),
                },
            )
        };
        {
            let tab = self.tab_mut();
            tab.history.back.push(entry);
            tab.history.forward.clear();
        }
        self.request_directory(
            target,
            show_hidden,
            select_name.map(str::to_string),
            0,
            show_hidden,
        );
        true
    }

    pub(super) fn history_back(&mut self) -> bool {
        let (entry, show_hidden) = {
            let tab = self.tab();
            (tab.history.back.last().cloned(), tab.show_hidden)
        };
        let Some(entry) = entry else {
            return false;
        };
        let current = {
            let tab = self.tab_mut();
            tab.history.back.pop();
            let current = HistoryEntry {
                path: tab.cwd.clone(),
                selected_name: tab.selected().map(|entry| entry.name.clone()),
            };
            tab.history.forward.push(current);
            tab.show_hidden
        };
        self.request_directory(
            &entry.path,
            show_hidden,
            entry.selected_name,
            0,
            show_hidden,
        );
        let _ = current;
        true
    }

    pub(super) fn history_forward(&mut self) -> bool {
        let (entry, show_hidden) = {
            let tab = self.tab();
            (tab.history.forward.last().cloned(), tab.show_hidden)
        };
        let Some(entry) = entry else {
            return false;
        };
        {
            let tab = self.tab_mut();
            tab.history.forward.pop();
            let current = HistoryEntry {
                path: tab.cwd.clone(),
                selected_name: tab.selected().map(|entry| entry.name.clone()),
            };
            tab.history.back.push(current);
        }
        self.request_directory(
            &entry.path,
            show_hidden,
            entry.selected_name,
            0,
            show_hidden,
        );
        true
    }

    pub(super) fn request_directory(
        &mut self,
        path: &Path,
        show_hidden: bool,
        select_name: Option<String>,
        fallback_index: usize,
        previous_show_hidden: bool,
    ) -> u64 {
        let Some(worker) = self.dir_worker.as_ref() else {
            return self.dir_generation;
        };
        if let Some(size_worker) = self.dir_size_worker.as_ref() {
            size_worker.cancel();
            self.dir_size_generation = self.dir_size_generation.wrapping_add(1);
        }
        let tab_id = self.tab().id;
        let generation = worker.request(path, show_hidden);
        self.dir_generation = generation;
        self.pending_dir = Some(PendingDir {
            tab_id,
            generation,
            select_name,
            fallback_index,
            previous_show_hidden,
        });
        generation
    }

    /// Requests a preview for the selected entry if the target changed.
    /// Identical targets keep their existing content and scroll position.
    pub(super) fn request_preview(&mut self) {
        self.request_preview_with_force(false);
    }

    pub(super) fn request_preview_force(&mut self) {
        self.tab_mut().preview_target = None;
        self.tab_mut().preview_pdf_page = 0;
        self.tab_mut().preview_pdf_page_count = None;
        self.request_preview_with_force(true);
    }

    pub(super) fn preview_page_step(&mut self, next: bool) {
        if !self.is_browsing() || self.tab().preview_kind != FileKind::Pdf {
            return;
        }
        let current = self.tab().preview_pdf_page;
        let page_count = self
            .tab()
            .preview_pdf_page_count
            .or_else(|| preview_pdf_page_count(&self.tab().preview));
        if let Some(count) = page_count {
            self.tab_mut().preview_pdf_page_count = Some(count);
        }
        let target = if next {
            if page_count.is_some_and(|count| u32::from(current) + 1 >= count) {
                return;
            }
            let Some(target) = current.checked_add(1) else {
                return;
            };
            target
        } else {
            if current == 0 {
                return;
            }
            current - 1
        };
        self.tab_mut().preview_pdf_page = target;
        self.request_preview_with_force(true);
    }

    pub(super) fn request_preview_with_force(&mut self, force: bool) {
        let target_entry = self.selected_entry().cloned();
        let target_path = target_entry.as_ref().map(|entry| entry.path.clone());
        let target_changed = target_path != self.tab().preview_target;
        if !force && !target_changed {
            return;
        }
        let kind = match &target_entry {
            Some(entry) => open::quick_classify(entry),
            None => FileKind::Unsupported,
        };
        {
            let tab = self.tab_mut();
            tab.preview_target = target_path;
            tab.preview_scroll = 0;
            if target_changed {
                tab.preview_pdf_page = 0;
                tab.preview_pdf_page_count = None;
            }
            tab.preview_kind = kind;
            tab.preview_mime = None;
        }
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let diff_mode = self.config.git.diff_preview
            && self.tab().diff_preview
            && target_entry.as_ref().is_some_and(|entry| {
                if entry.is_dir || entry.is_special {
                    return false;
                }
                let tab = self.tab();
                match tab.git_status.get(&entry.path) {
                    Some(GitStatus::Untracked) => false,
                    None if self.config.git.show_status && tab.git_status_loaded => false,
                    _ => true,
                }
            });
        match target_entry {
            Some(entry) => {
                let generation = worker.request_with_size_diff_page(
                    &entry,
                    self.preview_image_size(),
                    diff_mode,
                    self.tab().preview_pdf_page,
                );
                let tab = self.tab_mut();
                tab.preview_generation = generation;
                tab.preview = PreviewContent::Loading;
            }
            None => {
                let generation = worker.cancel_pending();
                let tab = self.tab_mut();
                tab.preview_generation = generation;
                tab.preview = PreviewContent::Empty;
            }
        }
    }
}
