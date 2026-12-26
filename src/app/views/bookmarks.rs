//! Key handlers for the `:bookmarks` and `:zi` (frecency) list views.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::viewer::View;

use super::super::{Action, AppState};

impl AppState {
    pub(super) fn handle_bookmarks_key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.pop_view(),
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(View::Bookmarks(state)) = self.views.last_mut() {
                    state.select_next();
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(View::Bookmarks(state)) = self.views.last_mut() {
                    state.select_previous();
                }
            }
            KeyCode::Enter => {
                let target = match self.views.last() {
                    Some(View::Bookmarks(state)) => state.selected_entry().cloned(),
                    _ => None,
                };
                if let Some((slot, _)) = target {
                    self.pop_view();
                    self.jump_to_bookmark(slot);
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                let target = match self.views.last() {
                    Some(View::Bookmarks(state)) => state.selected_entry().map(|(slot, _)| *slot),
                    _ => None,
                };
                if let Some(slot) = target {
                    self.delete_bookmark(slot);
                    let entries = self.bookmarks.list();
                    if let Some(View::Bookmarks(state)) = self.views.last_mut() {
                        state.entries = entries;
                        state.clamp_selection();
                    }
                }
            }
            _ => {}
        }
        Action::Continue
    }

    pub(super) fn handle_frecency_key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Esc => self.pop_view(),
            KeyCode::Down => {
                if let Some(View::Frecency(state)) = self.views.last_mut() {
                    state.select_next();
                }
            }
            KeyCode::Up => {
                if let Some(View::Frecency(state)) = self.views.last_mut() {
                    state.select_previous();
                }
            }
            KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(View::Frecency(state)) = self.views.last_mut() {
                    state.select_next();
                }
            }
            KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(View::Frecency(state)) = self.views.last_mut() {
                    state.select_previous();
                }
            }
            KeyCode::Enter => {
                let target = match self.views.last() {
                    Some(View::Frecency(state)) => state.selected_path().cloned(),
                    _ => None,
                };
                if let Some(path) = target {
                    self.pop_view();
                    if path.is_dir() {
                        self.load_dir(&path, None);
                    } else {
                        self.tab_mut().status_error =
                            Some(format!("Directory no longer exists: {}", path.display()));
                        self.status_message = None;
                    }
                }
            }
            KeyCode::Backspace => {
                if let Some(View::Frecency(state)) = self.views.last_mut() {
                    state.query.pop();
                    let query = state.query.clone();
                    let now = crate::frecency::now_secs();
                    let entries = self
                        .frecency
                        .query(&query, now)
                        .into_iter()
                        .map(|(entry, score)| (entry.path.clone(), score))
                        .collect();
                    if let Some(View::Frecency(state)) = self.views.last_mut() {
                        state.entries = entries;
                        state.selected = 0;
                    }
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(View::Frecency(state)) = self.views.last_mut() {
                    state.query.clear();
                    let now = crate::frecency::now_secs();
                    let entries = self
                        .frecency
                        .query("", now)
                        .into_iter()
                        .map(|(entry, score)| (entry.path.clone(), score))
                        .collect();
                    if let Some(View::Frecency(state)) = self.views.last_mut() {
                        state.entries = entries;
                        state.selected = 0;
                    }
                }
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                if let Some(View::Frecency(state)) = self.views.last_mut() {
                    state.query.push(c);
                    let query = state.query.clone();
                    let now = crate::frecency::now_secs();
                    let entries = self
                        .frecency
                        .query(&query, now)
                        .into_iter()
                        .map(|(entry, score)| (entry.path.clone(), score))
                        .collect();
                    if let Some(View::Frecency(state)) = self.views.last_mut() {
                        state.entries = entries;
                        state.selected = 0;
                    }
                }
            }
            _ => {}
        }
        Action::Continue
    }
}
