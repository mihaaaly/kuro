//! File opening, fullscreen viewers, and worker result application.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::viewer::View;

use super::super::{Action, AppState};

impl AppState {
    pub(in crate::app) fn handle_image_viewer_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Render,
        }
        let mut effect = Effect::None;
        {
            let Some(View::ImageViewer(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('+' | '=') if state.zoom_in() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('-' | '_') if state.zoom_out() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('0') if state.zoom_fit() => effect = Effect::Render,
                KeyCode::Char('1') if state.zoom_100() => effect = Effect::Render,
                KeyCode::Char('r') => {
                    state.rotate_clockwise();
                    effect = Effect::Render;
                }
                KeyCode::Char('R') => {
                    state.rotate_counterclockwise();
                    effect = Effect::Render;
                }
                KeyCode::Char('n') if state.next_image() => effect = Effect::Render,
                KeyCode::Char('p') if state.previous_image() => effect = Effect::Render,
                KeyCode::Char('.' | '>') if state.next_frame() => {
                    effect = Effect::Render;
                }
                KeyCode::Char(',' | '<') if state.previous_frame() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('i') => state.toggle_metadata(),
                KeyCode::Left | KeyCode::Char('h') if state.pan_by(1, 0) => {
                    effect = Effect::Render;
                }
                KeyCode::Right | KeyCode::Char('l') if state.pan_by(-1, 0) => {
                    effect = Effect::Render;
                }
                KeyCode::Up | KeyCode::Char('k') if state.pan_by(0, 1) => {
                    effect = Effect::Render;
                }
                KeyCode::Down | KeyCode::Char('j') if state.pan_by(0, -1) => {
                    effect = Effect::Render;
                }
                _ => {}
            }
        }
        match effect {
            Effect::None => {}
            Effect::Close => self.pop_view(),
            Effect::Render => self.request_viewer_render(),
        }
        Action::Continue
    }

    pub(in crate::app) fn handle_pager_key(&mut self, key: KeyEvent) -> Action {
        let mut close = false;
        {
            let Some(View::Pager(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            if state.search_input.is_some() {
                match key.code {
                    KeyCode::Esc => state.cancel_search_input(),
                    KeyCode::Enter => state.submit_search(),
                    KeyCode::Backspace => state.pop_search_char(),
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.clear_search_input();
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        state.push_search_char(c);
                    }
                    _ => {}
                }
                return Action::Continue;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => close = true,
                KeyCode::Char('j') | KeyCode::Down => {
                    state.scroll_vertical(1);
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    state.scroll_vertical(-1);
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    state.scroll_page(true);
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    state.scroll_page(false);
                }
                KeyCode::PageDown => {
                    state.scroll_page(true);
                }
                KeyCode::PageUp => {
                    state.scroll_page(false);
                }
                KeyCode::Char('g') | KeyCode::Home => {
                    state.scroll_to_top();
                }
                KeyCode::Char('G') | KeyCode::End => {
                    state.scroll_to_bottom();
                }
                KeyCode::Char('h') | KeyCode::Left => {
                    state.scroll_horizontal(-8);
                }
                KeyCode::Char('l') | KeyCode::Right => {
                    state.scroll_horizontal(8);
                }
                KeyCode::Char('0') => {
                    let delta = -i32::from(state.scroll_x);
                    state.scroll_horizontal(delta);
                }
                KeyCode::Char('/') => state.start_search(),
                KeyCode::Char('n') => {
                    state.jump_match(true);
                }
                KeyCode::Char('N') => {
                    state.jump_match(false);
                }
                KeyCode::Char('#') => {
                    state.toggle_line_numbers();
                }
                KeyCode::Char('w') => {
                    state.toggle_wrap();
                }
                _ => {}
            }
        }
        if close {
            self.pop_view();
        }
        Action::Continue
    }

    pub(in crate::app) fn handle_hex_viewer_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Load,
        }
        let mut effect = Effect::None;
        let mut search_request: Option<(Vec<u8>, u64)> = None;
        {
            let Some(View::HexViewer(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            if state.search_input.is_some() {
                match key.code {
                    KeyCode::Esc => state.cancel_search_input(),
                    KeyCode::Enter => {
                        search_request = state.submit_search();
                    }
                    KeyCode::Backspace => state.pop_search_char(),
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.clear_search_input();
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        state.push_search_char(c);
                    }
                    _ => {}
                }
            } else {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                    KeyCode::Char('j') | KeyCode::Down => {
                        if state.scroll_rows(1) {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        if state.scroll_rows(-1) {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::PageDown | KeyCode::Char(' ') => {
                        if state.scroll_page(true) {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::PageUp => {
                        if state.scroll_page(false) {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::Char('g') | KeyCode::Home => {
                        if state.go_top() {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::Char('G') | KeyCode::End => {
                        if state.go_bottom() {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::Char('/') => state.start_search(),
                    KeyCode::Char('n') => {
                        search_request = state.repeat_search();
                    }
                    _ => {}
                }
            }
        }
        match effect {
            Effect::None => {}
            Effect::Close => self.pop_view(),
            Effect::Load => self.request_hex_load_at(None),
        }
        if let Some((needle, start)) = search_request {
            self.request_hex_search(&needle, start);
        }
        Action::Continue
    }

    pub(in crate::app) fn handle_archive_viewer_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Preview,
            Extract,
        }
        let mut effect = Effect::None;
        {
            let Some(View::ArchiveViewer(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            if state.extracting {
                if key.code == KeyCode::Esc
                    && let Some(worker) = &self.archive_worker
                {
                    worker.cancel_extraction();
                    state.status = Some("Cancelling extraction…".to_string());
                }
                return Action::Continue;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('j') | KeyCode::Down => {
                    if state.move_selection(1) {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    if state.move_selection(-1) {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Char('g') | KeyCode::Home => {
                    if state.select_first() {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Char('G') | KeyCode::End => {
                    if state.select_last() {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
                    if state.enter_selected() || state.previewable_selected().is_some() {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Char('h') | KeyCode::Backspace | KeyCode::Left if state.go_parent() => {
                    effect = Effect::Preview;
                }
                KeyCode::Char('e' | 'x') if state.selected_node().is_some() => {
                    effect = Effect::Extract;
                }
                _ => {}
            }
        }
        match effect {
            Effect::None => {}
            Effect::Close => self.pop_view(),
            Effect::Preview => self.request_archive_preview(false),
            Effect::Extract => self.start_archive_extraction(),
        }
        Action::Continue
    }

    pub(in crate::app) fn start_archive_extraction(&mut self) {
        let request = {
            let Some(View::ArchiveViewer(state)) = self.views.last_mut() else {
                return;
            };
            let Some(node) = state.selected_node().cloned() else {
                return;
            };
            if node.is_symlink {
                state.status = Some("Refusing to extract a symbolic link entry".to_string());
                return;
            }
            state.extracting = true;
            state.status = Some(format!("Extracting {}…", node.path));
            (
                state.archive_path.clone(),
                node.path,
                state.dest_dir.clone(),
            )
        };
        let Some(worker) = self.archive_worker.as_ref() else {
            if let Some(View::ArchiveViewer(state)) = self.views.last_mut() {
                state.extracting = false;
                state.status = Some("archive worker is not available".to_string());
            }
            return;
        };
        let generation = worker.request_extract(&request.0, &request.1, &request.2);
        if let Some(View::ArchiveViewer(state)) = self.views.last_mut() {
            state.extract_generation = generation;
        }
    }

    pub(in crate::app) fn handle_pdf_viewer_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Render,
            Scroll,
        }
        let mut effect = Effect::None;
        {
            let Some(View::PdfViewer(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            let has_image = state.image.is_some();
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('n') | KeyCode::Right | KeyCode::PageDown if state.next_page() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('p') | KeyCode::Left | KeyCode::PageUp if state.previous_page() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('g') | KeyCode::Home if state.first_page() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('G') | KeyCode::End if state.last_page() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('+' | '=') if state.zoom_in() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('-' | '_') if state.zoom_out() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('0') if state.zoom_fit() => effect = Effect::Render,
                KeyCode::Char('1') if state.zoom_100() => effect = Effect::Render,
                KeyCode::Char('r') => {
                    state.rotate_clockwise();
                    effect = Effect::Render;
                }
                KeyCode::Char('R') => {
                    state.rotate_counterclockwise();
                    effect = Effect::Render;
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    if has_image {
                        if state.pan_by(0, -1) {
                            effect = Effect::Render;
                        }
                    } else {
                        state.scroll_text(1, state.viewport.height as usize);
                        effect = Effect::Scroll;
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    if has_image {
                        if state.pan_by(0, 1) {
                            effect = Effect::Render;
                        }
                    } else {
                        state.scroll_text(-1, state.viewport.height as usize);
                        effect = Effect::Scroll;
                    }
                }
                KeyCode::Char('h') if has_image && state.pan_by(1, 0) => {
                    effect = Effect::Render;
                }
                KeyCode::Char('l') if has_image && state.pan_by(-1, 0) => {
                    effect = Effect::Render;
                }
                _ => {}
            }
        }
        match effect {
            Effect::None | Effect::Scroll => {}
            Effect::Close => self.pop_view(),
            Effect::Render => self.request_pdf_render(),
        }
        Action::Continue
    }
}
