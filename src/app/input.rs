//! Top-level key and mouse dispatch and browse-mode action routing.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::config::{ActionId, CommandSpec};
use crate::ui;
use crate::viewer::View;

use super::{Action, AppState, PendingBookmark, command};

impl AppState {
    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        if self.modal.is_some() {
            return self.handle_modal_key(key);
        }
        if let Some(pending) = self.pending_bookmark.take() {
            return self.handle_pending_bookmark_key(pending, key);
        }
        if self.is_browsing() && self.active_operation.is_some() {
            if key.code == KeyCode::Esc {
                self.cancel_operation();
            } else if key.code == KeyCode::Char('c')
                && key.modifiers.contains(KeyModifiers::CONTROL)
            {
                return Action::Quit;
            }
            return Action::Continue;
        }
        if !self.is_browsing() {
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return Action::Quit;
            }
            return self.handle_view_key(key);
        }
        if self.tab().filter_input.is_some() {
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return Action::Quit;
            }
            return self.handle_filter_key(key);
        }
        if let Some(action) = self.keymap.action_for(&key) {
            return self.dispatch_browse_action(action);
        }
        Action::Continue
    }

    pub(super) fn dispatch_browse_action(&mut self, action: ActionId) -> Action {
        match action {
            ActionId::Quit => return Action::Quit,
            ActionId::Cancel => {
                let tab = self.tab_mut();
                if tab.range.is_some() {
                    tab.range = None;
                } else if tab.filter.is_some() {
                    self.clear_filter();
                } else {
                    self.clipboard = None;
                }
            }
            ActionId::MoveDown => self.select_next(),
            ActionId::MoveUp => self.select_previous(),
            ActionId::Parent => {
                self.leave_to_parent();
            }
            ActionId::HistoryBack => {
                self.history_back();
            }
            ActionId::HistoryForward => {
                self.history_forward();
            }
            ActionId::EnterOrOpen => {
                if let Some(entry) = self.selected_entry().cloned() {
                    if entry.is_dir {
                        self.enter_selected();
                    } else {
                        return self.enter_file(&entry);
                    }
                }
            }
            ActionId::First => self.select_first(),
            ActionId::Last => self.select_last(),
            ActionId::ToggleHidden => self.toggle_hidden(),
            ActionId::ToggleDirSizes => self.toggle_dir_sizes(),
            ActionId::NewEntry => self.start_new_entry(),
            ActionId::Rename => self.start_rename(),
            ActionId::Copy => self.start_clipboard(false),
            ActionId::CopyNames => return self.copy_names_action(),
            ActionId::Cut => self.start_clipboard(true),
            ActionId::Paste => self.paste_clipboard(),
            ActionId::Duplicate => self.start_duplicate(),
            ActionId::Trash => {
                let permanent = !self.config.delete.use_trash;
                self.start_delete(permanent);
            }
            ActionId::DeletePermanent => self.start_delete(true),
            ActionId::Undo => self.start_undo(),
            ActionId::Redo => self.start_redo(),
            ActionId::BatchRename => self.start_batch_rename(),
            ActionId::BulkRenameEditor => return self.start_bulk_rename_editor(),
            ActionId::Permissions => self.start_permissions(),
            ActionId::Symlink => self.start_symlink(),
            ActionId::Touch => self.start_touch(),
            ActionId::CopyPath => return self.copy_paths_action(),
            ActionId::SendToPane => self.send_paths_to_tmux_pane(None),
            ActionId::Filter => self.start_filter(),
            ActionId::NextMatch => {
                if self.tab().filter.is_some() {
                    self.select_next();
                }
            }
            ActionId::PreviousMatch => {
                if self.tab().filter.is_some() {
                    self.select_previous();
                }
            }
            ActionId::Search => self.start_search_prompt(),
            ActionId::ContentSearch => self.start_content_search_prompt(),
            ActionId::HexView => self.open_hex_selected(),
            ActionId::Help => self.push_view(View::Help(0)),
            ActionId::Command => self.start_command(),
            ActionId::JumpHome => self.jump_home(),
            ActionId::JumpRoot => self.jump_to_project_root(),
            ActionId::BookmarkSet => {
                self.pending_bookmark = Some(PendingBookmark::Set);
                self.tab_mut().status_error = None;
                self.status_message = Some("Set bookmark (a-z, 0-9; Esc to cancel)…".to_string());
            }
            ActionId::BookmarkJump => {
                self.pending_bookmark = Some(PendingBookmark::Jump);
                self.tab_mut().status_error = None;
                self.status_message =
                    Some("Jump to bookmark (a-z, 0-9, or ' for back; Esc to cancel)…".to_string());
            }
            ActionId::ToggleDiff => self.toggle_diff_preview(),
            ActionId::NewTab => self.new_tab(),
            ActionId::CloseTab => self.close_tab(),
            ActionId::NextTab => self.next_tab(),
            ActionId::PreviousTab => self.previous_tab(),
            ActionId::SortKey => self.cycle_sort_key(),
            ActionId::SortReverse => self.toggle_sort_reverse(),
            ActionId::SortDirsFirst => self.toggle_sort_dirs_first(),
            ActionId::ToggleMark => self.toggle_mark_current(),
            ActionId::RangeSelect => self.toggle_range_mode(),
            ActionId::MarkAll => self.mark_all_visible(),
            ActionId::InvertMarks => self.invert_marks_visible(),
            ActionId::ClearMarks => self.clear_marks(),
            ActionId::ToggleMouse => {
                self.mouse_enabled = !self.mouse_enabled;
                return Action::SetMouseCapture(self.mouse_enabled);
            }
            ActionId::PreviewScrollDown => self.scroll_preview(true),
            ActionId::PreviewScrollUp => self.scroll_preview(false),
            ActionId::PreviewPageNext => self.preview_page_step(true),
            ActionId::PreviewPagePrevious => self.preview_page_step(false),
            ActionId::Custom(index) => return self.run_custom_action(index),
        }
        Action::Continue
    }

    fn handle_pending_bookmark_key(&mut self, pending: PendingBookmark, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Esc => {
                self.status_message = None;
            }
            KeyCode::Char('\'') if pending == PendingBookmark::Jump => {
                self.jump_to_bookmark('\'');
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && crate::bookmarks::is_valid_key(c) =>
            {
                match pending {
                    PendingBookmark::Set => {
                        let cwd = self.tab().cwd.clone();
                        self.set_bookmark(c, &cwd);
                    }
                    PendingBookmark::Jump => self.jump_to_bookmark(c),
                }
            }
            _ => {
                self.status_message = None;
                self.tab_mut().status_error =
                    Some("Invalid bookmark key (expected a-z or 0-9)".to_string());
            }
        }
        Action::Continue
    }

    pub(super) fn action_for_command(
        &self,
        spec: &CommandSpec,
        entry: PathBuf,
        selected: Vec<PathBuf>,
    ) -> Action {
        if spec.uses_paths0() {
            return Action::RunCommandWithPaths0 {
                template: spec.clone(),
                entry,
                selected,
            };
        }
        let cwd = self.tab().cwd.clone();
        Action::RunCommand(spec.expand(&entry, &selected, &cwd))
    }

    /// Returns cached completion candidates for rendering the command modal
    /// without running `read_dir` on every draw frame.
    pub fn command_completions_for_render(&mut self, value: &str) -> &[String] {
        if let Some(cycle) = &self.command_completion
            && !cycle.candidates.is_empty()
        {
            return &cycle.candidates;
        }
        if value.trim().is_empty() {
            return &[];
        }
        let cwd = self.tab().cwd.clone();
        let cache_hit =
            self.command_preview_cache
                .as_ref()
                .is_some_and(|(cached_cwd, cached_value, _)| {
                    cached_cwd == &cwd && cached_value == value
                });
        if !cache_hit {
            let candidates = command::complete(value, &cwd);
            self.command_preview_cache = Some((cwd, value.to_string(), candidates));
        }
        self.command_preview_cache
            .as_ref()
            .map_or(&[], |(_, _, candidates)| candidates.as_slice())
    }

    pub(super) fn run_custom_action(&mut self, index: usize) -> Action {
        let Some(action) = self.custom_actions.get(index).cloned() else {
            self.tab_mut().status_error = Some(format!("Unknown custom action #{index}"));
            return Action::Continue;
        };
        let cwd = self.tab().cwd.clone();
        let entry = self
            .selected_entry()
            .map_or_else(|| cwd, |entry| entry.path.clone());
        let selected = self.marked_or_selected_paths();
        self.action_for_command(&action.command, entry, selected)
    }

    /// Handles mouse input (only delivered when mouse capture is enabled).
    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> Action {
        if self.modal.is_some()
            || self.active_operation.is_some()
            || !self.is_browsing()
            || !self.mouse_enabled
        {
            return Action::Continue;
        }
        let area = Rect::new(0, 0, self.terminal_width, self.terminal_height);
        let layout = ui::browse_layout_with(
            area,
            self.tabs.len(),
            self.show_parent_pane,
            self.show_preview_pane,
        );
        let inner = ui::current_list_inner_with(
            area,
            self.tabs.len(),
            self.show_parent_pane,
            self.show_preview_pane,
        );
        let contains = |rect: Rect| {
            mouse.column >= rect.x
                && mouse.column < rect.x.saturating_add(rect.width)
                && mouse.row >= rect.y
                && mouse.row < rect.y.saturating_add(rect.height)
        };
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                if contains(layout.current) {
                    self.select_next();
                } else if layout.preview.is_some_and(contains) {
                    self.scroll_preview(true);
                }
            }
            MouseEventKind::ScrollUp => {
                if contains(layout.current) {
                    self.select_previous();
                } else if layout.preview.is_some_and(contains) {
                    self.scroll_preview(false);
                }
            }
            MouseEventKind::Down(MouseButton::Left) if contains(inner) => {
                let row = usize::from(mouse.row - inner.y);
                let height = usize::from(inner.height);
                let offset = ui::list::visible_offset(
                    self.tab().entries.len(),
                    Some(self.tab().selected),
                    height,
                );
                let index = offset + row;
                if index < self.tab().entries.len() {
                    self.tab_mut().selected = index;
                    self.update_range_marks();
                    self.request_preview();
                    let now = Instant::now();
                    let double_click = self.last_click.is_some_and(|(time, last_index)| {
                        last_index == index
                            && now.duration_since(time) <= Duration::from_millis(400)
                    });
                    self.last_click = if double_click {
                        None
                    } else {
                        Some((now, index))
                    };
                    if double_click && let Some(entry) = self.selected_entry().cloned() {
                        if entry.is_dir {
                            self.enter_selected();
                        } else {
                            return self.enter_file(&entry);
                        }
                    }
                }
            }
            _ => {}
        }
        Action::Continue
    }
}
