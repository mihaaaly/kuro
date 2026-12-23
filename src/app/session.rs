//! Session snapshot collection and restoration on `AppState`.

use std::path::{Path, PathBuf};

use crate::fs::{SortKey, lexical_normalize};
use crate::session::{
    MAX_SESSION_COMMAND_HISTORY, MAX_SESSION_TABS, SessionData, SessionHistoryEntry, SessionSort,
    SessionTab, encode_session, load_session, save_session as write_session_file,
};
use crate::ui::theme::{ColorDepth, built_in};
use crate::viewer::View;

use super::{AppState, HistoryEntry, NavHistory, TabState};

impl AppState {
    /// Overrides the session file path (used by tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_session_path(&mut self, path: PathBuf) {
        self.session_path = Some(path);
    }

    pub(super) fn resolved_session_path(&self) -> Result<PathBuf, String> {
        if let Some(path) = &self.session_path {
            return Ok(path.clone());
        }
        crate::state::session_path().map_err(|err| err.to_string())
    }

    /// Restores session state from `path`. A missing file is a no-op; a
    /// malformed file returns an error without mutating the app.
    pub fn restore_session_from_file(&mut self, path: &Path) -> Result<(), String> {
        let Some(data) = load_session(path)? else {
            return Ok(());
        };
        self.apply_session_data(data)
    }

    /// Saves the current session to the resolved session path.
    pub fn save_session(&self) -> Result<(), String> {
        let path = self.resolved_session_path()?;
        self.save_session_to(&path)
    }

    /// Saves the current session to an explicit path.
    pub fn save_session_to(&self, path: &Path) -> Result<(), String> {
        let tabs: Vec<SessionTab> = self
            .tabs
            .iter()
            .take(MAX_SESSION_TABS)
            .map(|tab| SessionTab {
                cwd: tab.cwd.clone(),
                selected: tab
                    .selected()
                    .map(|entry| entry.name.clone())
                    .or_else(|| tab.startup_select.clone()),
                back: tab
                    .history
                    .back
                    .iter()
                    .map(|entry| SessionHistoryEntry {
                        path: entry.path.clone(),
                        selected: entry.selected_name.clone(),
                    })
                    .collect(),
                forward: tab
                    .history
                    .forward
                    .iter()
                    .map(|entry| SessionHistoryEntry {
                        path: entry.path.clone(),
                        selected: entry.selected_name.clone(),
                    })
                    .collect(),
            })
            .collect();
        let mut command_history = self.command_history.clone();
        if command_history.len() > MAX_SESSION_COMMAND_HISTORY {
            let drop = command_history.len() - MAX_SESSION_COMMAND_HISTORY;
            command_history.drain(0..drop);
        }
        let data = SessionData {
            version: crate::session::SESSION_VERSION,
            active_tab: self.active_tab.min(tabs.len().saturating_sub(1)),
            theme: self.theme_override.clone(),
            sort: SessionSort {
                key: self.sort.key.label().to_string(),
                reverse: self.sort.reverse,
                dirs_first: self.sort.dirs_first,
            },
            command_history,
            tabs,
        };
        // Round-trip through the bounded encoder so invalid states are caught
        // before writing anything to disk.
        encode_session(&data)?;
        write_session_file(path, &data)
    }

    fn apply_session_data(&mut self, data: SessionData) -> Result<(), String> {
        let hidden = self.config.hidden_files;
        let diff_preview = self.config.git.diff_preview;
        let mut restorable: Vec<TabState> = Vec::new();
        let mut original_to_new: Vec<Option<usize>> = vec![None; data.tabs.len()];
        let mut skipped_tabs = 0usize;
        for (original_index, snapshot) in data.tabs.iter().enumerate() {
            let cwd = lexical_normalize(&snapshot.cwd);
            if !cwd.is_dir() {
                skipped_tabs += 1;
                continue;
            }
            let id = restorable.len() as u64 + 1;
            let mut tab = TabState::new(id, &cwd, hidden);
            tab.diff_preview = diff_preview;
            tab.startup_select = snapshot.selected.clone();
            tab.history = NavHistory {
                back: restore_history(&snapshot.back),
                forward: restore_history(&snapshot.forward),
            };
            original_to_new[original_index] = Some(restorable.len());
            restorable.push(tab);
        }
        if restorable.is_empty() {
            return Err("saved session has no existing directories".to_string());
        }
        let active = original_to_new[data.active_tab]
            .or_else(|| {
                original_to_new[..data.active_tab]
                    .iter()
                    .rev()
                    .flatten()
                    .next()
                    .copied()
            })
            .or_else(|| {
                original_to_new[data.active_tab + 1..]
                    .iter()
                    .flatten()
                    .next()
                    .copied()
            })
            .unwrap_or(0);

        let sort_key = session_sort_key(&data.sort.key);
        let mut warning = None;
        let mut restored_theme = None;
        if let Some(name) = &data.theme {
            match ColorDepth::parse(&self.config.theme.depth) {
                Ok(depth) => match built_in(name, depth, &self.config.theme.colors) {
                    Ok(theme) => restored_theme = Some(theme),
                    Err(err) => warning = Some(format!("theme: {err}")),
                },
                Err(err) => warning = Some(format!("theme: {err}")),
            }
        }

        self.tabs = restorable;
        self.active_tab = active;
        self.next_tab_id = self.tabs.len() as u64 + 1;
        self.sort = crate::fs::SortConfig {
            key: sort_key,
            reverse: data.sort.reverse,
            dirs_first: data.sort.dirs_first,
        };
        if let Some(theme) = restored_theme {
            self.theme = theme;
            if let Some(name) = &data.theme {
                self.config.theme.name = name.clone();
            }
            self.theme_override = data.theme.clone();
        }
        self.command_history = data.command_history;
        self.command_history_index = None;
        self.command_history_draft.clear();
        self.command_completion = None;
        self.command_preview_cache = None;
        self.views.clear();
        self.views.push(View::Browse);
        self.modal = None;
        self.clipboard = None;
        self.active_operation = None;
        self.startup_generation = None;
        self.startup_fallback = None;
        self.needs_clear = true;
        let mut notices = Vec::new();
        if skipped_tabs > 0 {
            notices.push(format!("skipped {skipped_tabs} missing tab(s)"));
        }
        if let Some(warning) = warning {
            notices.push(warning);
        }
        if !notices.is_empty() {
            self.status_message = Some(format!("session: {}", notices.join("; ")));
        }
        self.refresh_active_tab();
        self.update_watcher_roots();
        Ok(())
    }
}

fn restore_history(entries: &[SessionHistoryEntry]) -> Vec<HistoryEntry> {
    entries
        .iter()
        .filter_map(|entry| {
            let path = lexical_normalize(&entry.path);
            if path.is_dir() {
                Some(HistoryEntry {
                    path,
                    selected_name: entry.selected.clone(),
                })
            } else {
                None
            }
        })
        .collect()
}

fn session_sort_key(key: &str) -> SortKey {
    match key {
        "size" => SortKey::Size,
        "mtime" | "modified" => SortKey::Mtime,
        "extension" | "ext" => SortKey::Extension,
        _ => SortKey::Name,
    }
}
