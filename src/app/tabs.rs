//! Tab creation, closing, switching, and refresh logic.

use super::{AppState, TabState};

impl AppState {
    pub(super) fn new_tab(&mut self) {
        self.new_tab_at(None);
    }

    pub(super) fn new_tab_at(&mut self, path: Option<String>) {
        let (cwd, show_hidden) = {
            let tab = self.tab();
            (tab.cwd.clone(), tab.show_hidden)
        };
        let (target, select_name) = match path {
            Some(raw) => {
                let resolved = self.resolve_command_path(&raw);
                if !resolved.exists() {
                    self.tab_mut().status_error =
                        Some(format!("No such file or directory: {}", resolved.display()));
                    return;
                }
                if resolved.is_file() {
                    match (resolved.parent(), resolved.file_name()) {
                        (Some(parent), Some(name)) => (
                            parent.to_path_buf(),
                            Some(name.to_string_lossy().into_owned()),
                        ),
                        _ => (resolved, None),
                    }
                } else {
                    (resolved, None)
                }
            }
            None => (cwd, None),
        };
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = TabState::new(id, &target, show_hidden);
        tab.diff_preview = self.config.git.diff_preview;
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.needs_clear = true;
        self.request_directory(&target, show_hidden, select_name, 0, show_hidden);
        self.update_watcher_roots();
    }

    pub(super) fn close_tab(&mut self) {
        if self.tabs.len() <= 1 {
            self.tab_mut().status_error = Some("Cannot close the last tab".to_string());
            return;
        }
        self.tabs.remove(self.active_tab);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.needs_clear = true;
        self.refresh_active_tab();
        self.update_watcher_roots();
    }

    pub(super) fn refresh_active_tab(&mut self) {
        let (cwd, show_hidden, selected_name, selected) = {
            let tab = self.tab_mut();
            let startup_select = tab.startup_select.take();
            (
                tab.cwd.clone(),
                tab.show_hidden,
                startup_select.or_else(|| tab.selected().map(|entry| entry.name.clone())),
                tab.selected,
            )
        };
        self.request_directory(&cwd, show_hidden, selected_name, selected, show_hidden);
    }

    pub(super) fn switch_tab(&mut self, index: usize) {
        if index >= self.tabs.len() || index == self.active_tab {
            return;
        }
        self.active_tab = index;
        self.needs_clear = true;
        self.refresh_active_tab();
        self.update_watcher_roots();
    }

    pub(super) fn next_tab(&mut self) {
        if self.tabs.len() <= 1 {
            return;
        }
        let next = (self.active_tab + 1) % self.tabs.len();
        self.switch_tab(next);
    }

    pub(super) fn previous_tab(&mut self) {
        if self.tabs.len() <= 1 {
            return;
        }
        let previous = if self.active_tab == 0 {
            self.tabs.len() - 1
        } else {
            self.active_tab - 1
        };
        self.switch_tab(previous);
    }
}
