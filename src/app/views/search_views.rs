//! File opening, fullscreen viewers, and worker result application.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::fs::op_worker::OpKind;
use crate::viewer::{PagerState, View};

use super::super::{Action, AppState, PendingIntent};

impl AppState {
    pub(in crate::app) fn handle_trash_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Refresh,
            Restore(crate::fs::trash::TrashMove),
        }
        let mut effect = Effect::None;
        if let Some(View::Trash(state)) = self.views.last_mut() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('j') | KeyCode::Down => state.move_selection(1),
                KeyCode::Char('k') | KeyCode::Up => state.move_selection(-1),
                KeyCode::Char('g') | KeyCode::Home => state.select_first(),
                KeyCode::Char('G') | KeyCode::End => state.select_last(),
                KeyCode::PageDown => state.move_selection(10),
                KeyCode::PageUp => state.move_selection(-10),
                KeyCode::Char('r') => effect = Effect::Refresh,
                KeyCode::Enter => {
                    if let Some(entry) = state.selected_entry() {
                        effect = Effect::Restore(entry.as_move());
                    }
                }
                _ => {}
            }
        }
        match effect {
            Effect::Close => self.pop_view(),
            Effect::Refresh => self.refresh_trash_view(),
            Effect::Restore(record) => {
                self.start_operation(
                    OpKind::RestoreTrash {
                        moves: vec![record],
                    },
                    PendingIntent::Normal,
                );
            }
            Effect::None => {}
        }
        Action::Continue
    }

    pub(in crate::app) fn handle_help_key(&mut self, key: KeyEvent) -> Action {
        let total = crate::ui::help::total_lines(self.keymap.help_entries().len());
        let modal_height = self.terminal_height.saturating_sub(2).clamp(3, 34);
        let list_height = usize::from(modal_height.saturating_sub(2)).saturating_sub(1);
        let max_scroll = total.saturating_sub(list_height);
        let page = list_height.max(1);

        let mut close = false;
        if let Some(View::Help(scroll)) = self.views.last_mut() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q' | '?') | KeyCode::Enter => {
                    close = true;
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    *scroll = (*scroll + 1).min(max_scroll);
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *scroll = scroll.saturating_sub(1);
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    *scroll = (*scroll + page).min(max_scroll);
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = (*scroll + (page / 2).max(1)).min(max_scroll);
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(page);
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = scroll.saturating_sub((page / 2).max(1));
                }
                KeyCode::Char('g') | KeyCode::Home => *scroll = 0,
                KeyCode::Char('G') | KeyCode::End => *scroll = max_scroll,
                _ => {}
            }
        }
        if close {
            self.pop_view();
        }
        Action::Continue
    }

    pub(in crate::app) fn handle_search_key(&mut self, key: KeyEvent) -> Action {
        let mut close = false;
        let mut jump = false;
        {
            let Some(View::Search(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => close = true,
                KeyCode::Char('j') | KeyCode::Down => state.move_selection(1),
                KeyCode::Char('k') | KeyCode::Up => state.move_selection(-1),
                KeyCode::Char('g') | KeyCode::Home => state.select_first(),
                KeyCode::Char('G') | KeyCode::End => state.select_last(),
                KeyCode::PageDown => state.move_selection(10),
                KeyCode::PageUp => state.move_selection(-10),
                KeyCode::Enter => jump = true,
                _ => {}
            }
        }
        if close {
            if let Some(worker) = &self.search_worker {
                worker.cancel();
            }
            self.pop_view();
        } else if jump {
            let target = match self.views.last() {
                Some(View::Search(state)) => state.selected_result().cloned(),
                _ => None,
            };
            if let Some(target) = target {
                if let Some(worker) = &self.search_worker {
                    worker.cancel();
                }
                self.pop_view();
                if target.is_dir {
                    self.load_dir(&target.path, None);
                } else {
                    let parent = target
                        .path
                        .parent()
                        .map_or_else(|| self.tab().cwd.clone(), Path::to_path_buf);
                    self.load_dir(&parent, Some(&target.name));
                }
            }
        }
        Action::Continue
    }

    pub(in crate::app) fn handle_content_search_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Open(PathBuf, usize),
            ToggleMark(PathBuf),
            MarkAll(Vec<PathBuf>),
            InvertMarks(Vec<PathBuf>),
            ClearMarks,
        }
        let mut effect = Effect::None;
        {
            let Some(View::ContentSearch(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('j' | 'n') | KeyCode::Down => {
                    state.move_selection(1);
                }
                KeyCode::Char('k' | 'N') | KeyCode::Up => {
                    state.move_selection(-1);
                }
                KeyCode::Char('g') | KeyCode::Home => state.select_first(),
                KeyCode::Char('G') | KeyCode::End => state.select_last(),
                KeyCode::PageDown => state.move_selection(10),
                KeyCode::PageUp => state.move_selection(-10),
                KeyCode::Enter => {
                    if let Some(hit) = state.selected_result() {
                        effect = Effect::Open(hit.path.clone(), hit.line);
                    }
                }
                KeyCode::Char(' ') => {
                    if let Some(hit) = state.selected_result() {
                        effect = Effect::ToggleMark(hit.path.clone());
                    }
                }
                KeyCode::Char('A') => {
                    effect =
                        Effect::MarkAll(state.results.iter().map(|hit| hit.path.clone()).collect());
                }
                KeyCode::Char('I') => {
                    let mut seen = HashSet::new();
                    let paths = state
                        .results
                        .iter()
                        .filter(|hit| seen.insert(hit.path.clone()))
                        .map(|hit| hit.path.clone())
                        .collect();
                    effect = Effect::InvertMarks(paths);
                }
                KeyCode::Char('C') => effect = Effect::ClearMarks,
                _ => {}
            }
        }
        match effect {
            Effect::None => {}
            Effect::Close => self.pop_view(),
            Effect::Open(path, line) => return self.open_content_hit(path, line),
            Effect::ToggleMark(path) => {
                let tab = self.tab_mut();
                tab.range = None;
                if !tab.marks.remove(&path) {
                    tab.marks.insert(path);
                }
            }
            Effect::MarkAll(paths) => {
                let tab = self.tab_mut();
                tab.range = None;
                tab.marks.extend(paths);
            }
            Effect::InvertMarks(paths) => {
                let tab = self.tab_mut();
                tab.range = None;
                for path in paths {
                    if !tab.marks.remove(&path) {
                        tab.marks.insert(path);
                    }
                }
            }
            Effect::ClearMarks => {
                let tab = self.tab_mut();
                tab.range = None;
                tab.marks.clear();
            }
        }
        Action::Continue
    }

    pub(in crate::app) fn open_content_hit(&mut self, path: PathBuf, line: usize) -> Action {
        if self.editor.is_some() {
            return Action::OpenEditorAt { path, line };
        }
        let content = crate::ui::viewer::content_area(Rect::new(
            0,
            0,
            self.terminal_width,
            self.terminal_height,
        ));
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let mut pager = PagerState::new(path.clone(), name, content.height, content.width);
        match crate::preview::text::read_limited_with(&path, self.preview_text_cap) {
            Ok((bytes, truncated)) => match crate::preview::text::decode_text(&bytes, truncated) {
                Some(decoded) => {
                    let text = crate::preview::text::expand_tabs(
                        &decoded.text,
                        crate::preview::text::TAB_WIDTH,
                    );
                    let lines = text
                        .lines()
                        .map(|line| ratatui::text::Line::raw(line.to_string()))
                        .collect();
                    pager.set_content(lines, truncated);
                }
                None => pager.set_error("file is binary; cannot display as text".to_string()),
            },
            Err(err) => pager.set_error(err.to_string()),
        }
        pager.scroll_to_line(line);
        self.push_view(View::Pager(pager));
        Action::Continue
    }
}
