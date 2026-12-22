//! Application state, navigation, and key dispatch.

use std::fs as stdfs;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Rect, Size};

use crate::fs::{self, FileEntry, ops};
use crate::open::{self, FileKind};
use crate::preview::image;
use crate::preview::worker::{PreviewResult, PreviewWorker, ViewerRenderResult, WorkerResult};
use crate::preview::{MetadataInfo, PreviewContent};
use crate::ui::modal::{InputPurpose, ModalState};
use crate::viewer::{ImageViewerState, PagerState, View};

/// What the main loop should do after a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Continue,
    Quit,
    OpenEditor(PathBuf),
    RunExecutable(PathBuf),
}

/// Pending file operation waiting to be pasted into another directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clipboard {
    Copy(PathBuf),
    Move(PathBuf),
}

impl Clipboard {
    pub fn path(&self) -> &Path {
        match self {
            Self::Copy(path) | Self::Move(path) => path,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Copy(_) => "copy",
            Self::Move(_) => "move",
        }
    }
}

/// All UI-visible state of the file manager.
pub struct AppState {
    pub cwd: PathBuf,
    pub entries: Vec<FileEntry>,
    pub selected: usize,
    pub show_hidden: bool,
    /// Contents of the parent directory, rendered in the left column.
    pub parent_entries: Vec<FileEntry>,
    pub status_error: Option<String>,
    pub preview: PreviewContent,
    pub preview_generation: u64,
    pub preview_scroll: u16,
    /// Path of the entry the current preview (or pending request) belongs to.
    pub preview_target: Option<PathBuf>,
    pub terminal_width: u16,
    pub terminal_height: u16,
    pub modal: Option<ModalState>,
    pub clipboard: Option<Clipboard>,
    pub preview_kind: FileKind,
    pub views: Vec<View>,
    editor: Option<String>,
    needs_clear: bool,
    worker: Option<PreviewWorker>,
}

impl AppState {
    /// Creates state rooted at `start`, falling back to the process working
    /// directory if `start` cannot be read.
    pub fn new(start: &Path) -> Self {
        let start = normalize(start);
        let mut app = Self {
            cwd: start.clone(),
            entries: Vec::new(),
            selected: 0,
            show_hidden: false,
            parent_entries: Vec::new(),
            status_error: None,
            preview: PreviewContent::Empty,
            preview_generation: 0,
            preview_scroll: 0,
            preview_target: None,
            terminal_width: 80,
            terminal_height: 24,
            modal: None,
            clipboard: None,
            preview_kind: FileKind::Unsupported,
            views: vec![View::Browse],
            editor: None,
            needs_clear: false,
            worker: None,
        };
        if !app.load_dir(start.clone(), None)
            && let Ok(cwd) = std::env::current_dir()
        {
            let cwd = normalize(&cwd);
            if cwd != start {
                app.load_dir(cwd, None);
            }
        }
        app
    }

    pub fn selected_entry(&self) -> Option<&FileEntry> {
        self.entries.get(self.selected)
    }

    /// Configures the editor command; `None` routes text opening to the
    /// built-in read-only pager.
    pub fn set_editor(&mut self, editor: Option<String>) {
        self.editor = editor;
    }

    pub fn is_browsing(&self) -> bool {
        matches!(self.views.last(), Some(View::Browse))
    }

    /// Returns and resets the flag asking the main loop for a full redraw
    /// (used to clear graphics when leaving fullscreen views).
    pub fn take_needs_clear(&mut self) -> bool {
        std::mem::take(&mut self.needs_clear)
    }

    fn push_view(&mut self, view: View) {
        self.views.push(view);
        self.needs_clear = true;
    }

    fn pop_view(&mut self) {
        if self.views.len() <= 1 {
            return;
        }
        self.views.pop();
        self.needs_clear = true;
        if self.is_browsing() {
            self.request_preview_force();
        }
    }

    /// Attaches the background preview worker and requests a preview for the
    /// current selection.
    pub fn attach_preview_worker(&mut self, worker: PreviewWorker) {
        self.worker = Some(worker);
        self.preview_target = None;
        self.request_preview();
    }

    /// Applies a preview result if it belongs to the latest generation.
    /// Returns false for stale results, which must be ignored without redraw.
    pub fn apply_preview_result(&mut self, result: PreviewResult) -> bool {
        if result.generation != self.preview_generation {
            return false;
        }
        let kind = result.kind;
        self.preview = result.content;
        self.preview_kind = kind;
        self.preview_scroll = 0;
        self.attach_preview_to_pager();
        true
    }

    /// Applies any worker message, ignoring stale results.
    pub fn apply_worker_result(&mut self, result: WorkerResult) -> bool {
        match result {
            WorkerResult::Preview(result) => self.apply_preview_result(result),
            WorkerResult::Viewer(result) => self.apply_viewer_result(*result),
        }
    }

    fn apply_viewer_result(&mut self, result: ViewerRenderResult) -> bool {
        let Some(View::ImageViewer(state)) = self.views.last_mut() else {
            return false;
        };
        if result.generation != state.generation {
            return false;
        }
        if state.current_path() != Some(result.path.as_path()) {
            return false;
        }
        state.loading = false;
        match result.result {
            Ok(image) => {
                state.pan = image.pan;
                state.image = Some(image);
                state.error = None;
            }
            Err(error) => {
                state.image = None;
                state.error = Some(error);
            }
        }
        true
    }

    fn attach_preview_to_pager(&mut self) {
        let waiting = matches!(self.views.last(), Some(View::Pager(pager))
            if pager.loading
                && self.preview_target.as_deref() == Some(pager.path.as_path()));
        if !waiting {
            return;
        }
        let Some(View::Pager(pager)) = self.views.last_mut() else {
            return;
        };
        match &self.preview {
            PreviewContent::Text { lines, truncated } => {
                pager.set_content(lines.clone(), *truncated)
            }
            PreviewContent::Error(message) => pager.set_error(message.clone()),
            PreviewContent::Metadata(info) => {
                pager.set_error(format!("{}: not displayable as text", info.kind));
            }
            _ => {}
        }
    }

    /// Updates the cached terminal size and refreshes active fullscreen views
    /// or the image preview when the dimensions changed.
    pub fn set_terminal_size(&mut self, width: u16, height: u16) {
        let changed = width != self.terminal_width || height != self.terminal_height;
        self.terminal_width = width;
        self.terminal_height = height;
        self.preview_scroll = self.preview_scroll.min(self.max_preview_scroll());

        let mut viewer_resized = false;
        let content = crate::ui::viewer::content_area(Rect::new(0, 0, width, height));
        if let Some(view) = self.views.last_mut() {
            match view {
                View::Browse => {}
                View::ImageViewer(state) => {
                    let viewport = Size::new(content.width, content.height);
                    if state.viewport != viewport {
                        state.viewport = viewport;
                        viewer_resized = true;
                    }
                }
                View::Pager(state) => {
                    state.viewport_height = content.height.max(1);
                    state.viewport_width = content.width.max(1);
                    state.clamp_scroll();
                }
            }
        }
        if viewer_resized {
            self.request_viewer_render();
        }
        if changed
            && self.is_browsing()
            && self
                .selected_entry()
                .is_some_and(|entry| image::is_supported_image_path(&entry.path))
        {
            self.preview_target = None;
            self.request_preview();
        }
    }

    fn preview_image_size(&self) -> Size {
        let area = Rect::new(0, 0, self.terminal_width, self.terminal_height);
        let inner = crate::ui::preview_inner_area(area);
        Size::new(inner.width.max(1), inner.height.max(1))
    }

    /// Scrolls the preview pane by half a page.
    pub fn scroll_preview(&mut self, down: bool) {
        let step = self.preview_scroll_step();
        let next = if down {
            self.preview_scroll.saturating_add(step)
        } else {
            self.preview_scroll.saturating_sub(step)
        };
        self.preview_scroll = next.min(self.max_preview_scroll());
    }

    fn preview_inner_height(&self) -> u16 {
        self.terminal_height.saturating_sub(3).max(1)
    }

    fn preview_scroll_step(&self) -> u16 {
        (self.preview_inner_height() / 2).max(1)
    }

    pub fn max_preview_scroll(&self) -> u16 {
        let lines = u16::try_from(self.preview.line_count()).unwrap_or(u16::MAX);
        lines.saturating_sub(self.preview_inner_height())
    }

    /// Index of `cwd` within `parent_entries`, used to highlight the parent column.
    pub fn parent_selected(&self) -> Option<usize> {
        let name = self.cwd.file_name()?.to_string_lossy();
        self.parent_entries.iter().position(|e| e.name == name)
    }

    /// Selects the next entry, wrapping at the end.
    pub fn select_next(&mut self) {
        if !self.entries.is_empty() {
            self.selected = (self.selected + 1) % self.entries.len();
        }
        self.request_preview();
    }

    /// Selects the previous entry, wrapping at the start.
    pub fn select_previous(&mut self) {
        if !self.entries.is_empty() {
            self.selected = if self.selected == 0 {
                self.entries.len() - 1
            } else {
                self.selected - 1
            };
        }
        self.request_preview();
    }

    pub fn select_first(&mut self) {
        self.selected = 0;
        self.request_preview();
    }

    pub fn select_last(&mut self) {
        self.selected = self.entries.len().saturating_sub(1);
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
        self.load_dir(target, None)
    }

    /// Navigates to the parent directory, selecting the directory we came from.
    /// Returns false at the filesystem root.
    pub fn leave_to_parent(&mut self) -> bool {
        let Some(parent) = self.cwd.parent().map(Path::to_path_buf) else {
            return false;
        };
        if parent == self.cwd {
            return false;
        }
        let old_name = self
            .cwd
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        self.load_dir(parent, old_name.as_deref())
    }

    /// Toggles hidden-file visibility, preserving the selected entry if possible.
    pub fn toggle_hidden(&mut self) {
        let next_visible = !self.show_hidden;
        let selected_name = self.selected_entry().map(|entry| entry.name.clone());
        match fs::read_dir(&self.cwd, next_visible) {
            Ok(entries) => {
                self.show_hidden = next_visible;
                self.entries = entries;
                self.selected = selected_name
                    .and_then(|name| self.entries.iter().position(|e| e.name == name))
                    .unwrap_or(0)
                    .min(self.entries.len().saturating_sub(1));
                self.refresh_parent();
                self.status_error = None;
                self.request_preview();
            }
            Err(err) => {
                self.status_error = Some(format!("{}: {err}", self.cwd.display()));
            }
        }
    }

    /// Dispatches a key press to a navigation, view, or file-operation action.
    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        if self.modal.is_some() {
            return self.handle_modal_key(key);
        }
        if !self.is_browsing() {
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return Action::Quit;
            }
            return self.handle_view_key(key);
        }

        match key.code {
            KeyCode::Esc => {
                self.clipboard = None;
            }
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Action::Quit;
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.scroll_preview(true);
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.scroll_preview(false);
            }
            KeyCode::Char('j') | KeyCode::Down => self.select_next(),
            KeyCode::Char('k') | KeyCode::Up => self.select_previous(),
            KeyCode::Char('h') | KeyCode::Left => {
                self.leave_to_parent();
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.enter_selected();
            }
            KeyCode::Enter => {
                if let Some(entry) = self.selected_entry().cloned() {
                    if entry.is_dir {
                        self.enter_selected();
                    } else {
                        return self.enter_file(&entry);
                    }
                }
            }
            KeyCode::Char('g') => self.select_first(),
            KeyCode::Char('G') => self.select_last(),
            KeyCode::Char('.') => self.toggle_hidden(),
            KeyCode::Char('a') => self.start_new_entry(),
            KeyCode::Char('r') => self.start_rename(),
            KeyCode::Char('y') => self.start_clipboard(false),
            KeyCode::Char('d') => self.start_clipboard(true),
            KeyCode::Char('p') => self.paste_clipboard(),
            KeyCode::Char('D') => self.start_delete(),
            _ => {}
        }
        Action::Continue
    }

    fn enter_file(&mut self, entry: &FileEntry) -> Action {
        let kind = if self.preview_target.as_deref() == Some(entry.path.as_path()) {
            self.preview_kind
        } else {
            open::quick_classify(entry)
        };
        match kind {
            FileKind::Dir => {
                self.enter_selected();
                Action::Continue
            }
            FileKind::Image => {
                self.open_image_viewer(entry);
                Action::Continue
            }
            FileKind::Text => {
                if self.editor.is_some() {
                    Action::OpenEditor(entry.path.clone())
                } else {
                    self.open_pager(entry);
                    Action::Continue
                }
            }
            FileKind::Executable => {
                self.start_run_executable(entry);
                Action::Continue
            }
            FileKind::Binary | FileKind::Pdf | FileKind::Archive | FileKind::Unsupported => {
                self.open_metadata_overlay(entry, kind);
                Action::Continue
            }
        }
    }

    fn open_image_viewer(&mut self, entry: &FileEntry) {
        let mut images: Vec<PathBuf> = self
            .entries
            .iter()
            .filter(|candidate| {
                !candidate.is_dir && image::is_supported_image_path(&candidate.path)
            })
            .map(|candidate| candidate.path.clone())
            .collect();
        let index = match images.iter().position(|path| path == &entry.path) {
            Some(index) => index,
            None => {
                images.push(entry.path.clone());
                images.len() - 1
            }
        };
        let content = crate::ui::viewer::content_area(Rect::new(
            0,
            0,
            self.terminal_width,
            self.terminal_height,
        ));
        let viewport = Size::new(content.width, content.height);
        self.push_view(View::ImageViewer(ImageViewerState::new(
            images, index, viewport,
        )));
        self.request_viewer_render();
    }

    fn open_pager(&mut self, entry: &FileEntry) {
        let content = crate::ui::viewer::content_area(Rect::new(
            0,
            0,
            self.terminal_width,
            self.terminal_height,
        ));
        let mut pager = PagerState::new(
            entry.path.clone(),
            entry.name.clone(),
            content.height,
            content.width,
        );
        if self.preview_target.as_deref() == Some(entry.path.as_path()) {
            match &self.preview {
                PreviewContent::Text { lines, truncated } => {
                    pager.set_content(lines.clone(), *truncated)
                }
                PreviewContent::Error(message) => pager.set_error(message.clone()),
                PreviewContent::Metadata(info) => {
                    pager.set_error(format!("{}: not displayable as text", info.kind))
                }
                _ => {}
            }
        }
        self.push_view(View::Pager(pager));
    }

    fn start_run_executable(&mut self, entry: &FileEntry) {
        self.status_error = None;
        self.modal = Some(ModalState::ConfirmRun {
            path: entry.path.clone(),
            name: entry.name.clone(),
        });
    }

    fn open_metadata_overlay(&mut self, entry: &FileEntry, kind: FileKind) {
        let note = match kind {
            FileKind::Binary => {
                "Binary file — hex viewer planned for Milestone 9. Preview stays in the terminal."
            }
            FileKind::Pdf => {
                "PDF — built-in terminal PDF viewer planned for Milestone 9. Preview stays in the terminal."
            }
            FileKind::Archive => {
                "Archive — built-in terminal archive browser planned for Milestone 9. Preview stays in the terminal."
            }
            _ => "No built-in viewer for this file type yet. Preview stays in the terminal.",
        };
        self.modal = Some(ModalState::Metadata {
            info: MetadataInfo::from_entry(entry, kind.label()),
            note: note.to_string(),
        });
    }

    fn request_viewer_render(&mut self) {
        let Some(View::ImageViewer(state)) = self.views.last() else {
            return;
        };
        let Some(path) = state.current_path().map(Path::to_path_buf) else {
            return;
        };
        let params = state.render_params();
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let generation = worker.request_viewer(&path, params);
        if let Some(View::ImageViewer(state)) = self.views.last_mut() {
            state.generation = generation;
            state.loading = true;
            state.error = None;
        }
    }

    fn handle_view_key(&mut self, key: KeyEvent) -> Action {
        match self.views.last() {
            Some(View::ImageViewer(_)) => self.handle_image_viewer_key(key),
            Some(View::Pager(_)) => self.handle_pager_key(key),
            _ => Action::Continue,
        }
    }

    fn handle_image_viewer_key(&mut self, key: KeyEvent) -> Action {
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
                KeyCode::Char('+') | KeyCode::Char('=') if state.zoom_in() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('-') | KeyCode::Char('_') if state.zoom_out() => {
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

    fn handle_pager_key(&mut self, key: KeyEvent) -> Action {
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
                _ => {}
            }
        }
        if close {
            self.pop_view();
        }
        Action::Continue
    }

    fn handle_modal_key(&mut self, key: KeyEvent) -> Action {
        let Some(modal) = self.modal.take() else {
            return Action::Continue;
        };
        match modal {
            ModalState::Input { purpose, mut value } => {
                match key.code {
                    KeyCode::Esc => return Action::Continue,
                    KeyCode::Enter => {
                        self.submit_input(purpose, &value);
                        return Action::Continue;
                    }
                    KeyCode::Backspace => {
                        value.pop();
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        value.clear();
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        value.push(c);
                    }
                    _ => {}
                }
                self.modal = Some(ModalState::Input { purpose, value });
            }
            ModalState::ConfirmDelete { path, name, is_dir } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => self.confirm_delete(&path),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => {
                    self.modal = Some(ModalState::ConfirmDelete { path, name, is_dir });
                }
            },
            ModalState::ConfirmRun { path, name } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => return Action::RunExecutable(path),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => {
                    self.modal = Some(ModalState::ConfirmRun { path, name });
                }
            },
            ModalState::Metadata { info, note } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {}
                _ => {
                    self.modal = Some(ModalState::Metadata { info, note });
                }
            },
        }
        Action::Continue
    }

    fn start_new_entry(&mut self) {
        self.status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::NewEntry,
            value: String::new(),
        });
    }

    fn start_rename(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::Rename {
                target: entry.path,
                old_name: entry.name.clone(),
            },
            value: entry.name,
        });
    }

    fn start_delete(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.status_error = None;
        self.modal = Some(ModalState::ConfirmDelete {
            path: entry.path,
            name: entry.name,
            is_dir: entry.is_dir,
        });
    }

    fn start_clipboard(&mut self, cut: bool) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        self.clipboard = Some(if cut {
            Clipboard::Move(path)
        } else {
            Clipboard::Copy(path)
        });
        self.status_error = None;
    }

    fn paste_clipboard(&mut self) {
        let Some(clipboard) = self.clipboard.clone() else {
            return;
        };
        let source = clipboard.path().to_path_buf();
        let Some(name) = source.file_name().map(|name| name.to_os_string()) else {
            self.status_error = Some(format!("{}: invalid name", source.display()));
            return;
        };
        let dest = self.cwd.join(&name);
        let result = match clipboard {
            Clipboard::Copy(_) => ops::copy(&source, &dest),
            Clipboard::Move(_) => ops::move_entry(&source, &dest),
        };
        match result {
            Ok(()) => {
                self.clipboard = None;
                self.status_error = None;
                let name = name.to_string_lossy().into_owned();
                self.reload_after_change(Some(&name));
            }
            Err(err) => {
                self.status_error = Some(format!("{}: {err}", dest.display()));
            }
        }
    }

    fn submit_input(&mut self, purpose: InputPurpose, raw_value: &str) {
        let value = raw_value.trim();
        if value.is_empty() {
            self.status_error = Some("Name cannot be empty".to_string());
            return;
        }
        match purpose {
            InputPurpose::NewEntry => {
                let (name, is_dir) = match value.strip_suffix('/') {
                    Some(stripped) => (stripped, true),
                    None => (value, false),
                };
                if name.is_empty() || name.contains('/') {
                    self.status_error = Some(format!("Invalid name: {raw_value}"));
                    return;
                }
                let target = self.cwd.join(name);
                let result = if is_dir {
                    ops::create_dir(&target)
                } else {
                    ops::create_file(&target)
                };
                match result {
                    Ok(()) => {
                        self.status_error = None;
                        self.reload_after_change(Some(name));
                    }
                    Err(err) => {
                        self.status_error = Some(format!("{}: {err}", target.display()));
                    }
                }
            }
            InputPurpose::Rename { target, old_name } => {
                if value.contains('/') {
                    self.status_error = Some(format!("Invalid name: {raw_value}"));
                    return;
                }
                if value == old_name {
                    return;
                }
                let dest = target
                    .parent()
                    .map(|parent| parent.join(value))
                    .unwrap_or_else(|| self.cwd.join(value));
                match ops::rename(&target, &dest) {
                    Ok(()) => {
                        self.status_error = None;
                        self.reload_after_change(Some(value));
                    }
                    Err(err) => {
                        self.status_error = Some(format!("{}: {err}", target.display()));
                    }
                }
            }
        }
    }

    fn confirm_delete(&mut self, path: &Path) {
        match ops::delete(path) {
            Ok(()) => {
                if self
                    .clipboard
                    .as_ref()
                    .is_some_and(|clipboard| clipboard.path().starts_with(path))
                {
                    self.clipboard = None;
                }
                self.status_error = None;
                self.reload_after_change(None);
            }
            Err(err) => {
                self.status_error = Some(format!("{}: {err}", path.display()));
            }
        }
    }

    /// Reloads the current directory after external edits (e.g. `$EDITOR`).
    pub fn reload_after_external_change(&mut self) {
        self.reload_after_change(None);
    }

    fn reload_after_change(&mut self, select_name: Option<&str>) {
        let desired = select_name
            .map(str::to_string)
            .or_else(|| self.selected_entry().map(|entry| entry.name.clone()));
        if let Some(worker) = &self.worker {
            worker.invalidate_all();
        }
        match fs::read_dir(&self.cwd, self.show_hidden) {
            Ok(entries) => {
                self.entries = entries;
                self.selected = desired
                    .and_then(|name| self.entries.iter().position(|e| e.name == name))
                    .unwrap_or_else(|| self.selected.min(self.entries.len().saturating_sub(1)));
                self.refresh_parent();
                self.status_error = None;
                self.request_preview_force();
            }
            Err(err) => {
                self.status_error = Some(format!("{}: {err}", self.cwd.display()));
            }
        }
    }

    fn load_dir(&mut self, target: PathBuf, select_name: Option<&str>) -> bool {
        let target = normalize(&target);
        match fs::read_dir(&target, self.show_hidden) {
            Ok(entries) => {
                self.cwd = target;
                self.entries = entries;
                self.selected = select_name
                    .and_then(|name| self.entries.iter().position(|e| e.name == name))
                    .unwrap_or(0)
                    .min(self.entries.len().saturating_sub(1));
                self.refresh_parent();
                self.status_error = None;
                self.request_preview();
                true
            }
            Err(err) => {
                self.status_error = Some(format!("{}: {err}", target.display()));
                false
            }
        }
    }

    /// Requests a preview for the selected entry if the target changed.
    /// Identical targets keep their existing content and scroll position.
    fn request_preview(&mut self) {
        self.request_preview_with_force(false);
    }

    fn request_preview_force(&mut self) {
        self.preview_target = None;
        self.request_preview_with_force(true);
    }

    fn request_preview_with_force(&mut self, force: bool) {
        let target_entry = self.selected_entry().cloned();
        let target_path = target_entry.as_ref().map(|entry| entry.path.clone());
        if !force && target_path == self.preview_target {
            return;
        }
        self.preview_target = target_path;
        self.preview_scroll = 0;
        self.preview_kind = match &target_entry {
            Some(entry) => open::quick_classify(entry),
            None => FileKind::Unsupported,
        };
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        match target_entry {
            Some(entry) => {
                self.preview_generation =
                    worker.request_with_size(&entry, self.preview_image_size());
                self.preview = PreviewContent::Loading;
            }
            None => {
                self.preview_generation = worker.cancel_pending();
                self.preview = PreviewContent::Empty;
            }
        }
    }

    fn refresh_parent(&mut self) {
        self.parent_entries = self
            .cwd
            .parent()
            .and_then(|parent| fs::read_dir(parent, self.show_hidden).ok())
            .unwrap_or_default();
    }
}

fn normalize(path: &Path) -> PathBuf {
    stdfs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use ratatui::text::Line;

    use crate::preview::PreviewRegistry;
    use tempfile::TempDir;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn fixture() -> TempDir {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("alpha")).unwrap();
        fs::write(root.join("alpha").join("nested.txt"), b"nested").unwrap();
        fs::create_dir(root.join("beta")).unwrap();
        fs::write(root.join("zeta.txt"), b"data").unwrap();
        fs::write(root.join(".hidden"), b"secret").unwrap();
        tmp
    }

    #[test]
    fn parent_child_navigation_remembers_position() {
        let tmp = fixture();
        let mut app = AppState::new(tmp.path());
        let names: Vec<&str> = app.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta", "zeta.txt"]);

        // j moves down, k back up, G/g jump to ends.
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.selected, 1);
        app.handle_key(key(KeyCode::Char('G')));
        assert_eq!(app.selected, 2);
        app.handle_key(key(KeyCode::Char('g')));
        assert_eq!(app.selected, 0);

        // Entering a regular file is a no-op.
        app.select_last();
        assert!(!app.enter_selected());
        assert_eq!(app.cwd, normalize(tmp.path()));

        // Enter the first directory via `l`.
        app.select_first();
        app.handle_key(key(KeyCode::Char('l')));
        assert_eq!(app.cwd, normalize(&tmp.path().join("alpha")));
        assert_eq!(app.entries.len(), 1);
        assert_eq!(app.entries[0].name, "nested.txt");

        // Parent column highlights the directory we are inside.
        let parent_selected = app.parent_selected().unwrap();
        assert_eq!(app.parent_entries[parent_selected].name, "alpha");

        // `h` returns to the parent and reselects "alpha".
        app.handle_key(key(KeyCode::Char('h')));
        assert_eq!(app.cwd, normalize(tmp.path()));
        assert_eq!(app.selected_entry().unwrap().name, "alpha");
    }

    #[test]
    fn selection_wraps_and_empty_dirs_are_safe() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("empty")).unwrap();
        let mut app = AppState::new(tmp.path());
        app.select_last();
        app.select_next();
        assert_eq!(app.selected, 0);
        app.select_previous();
        assert_eq!(app.selected, 0);

        app.enter_selected();
        assert!(app.entries.is_empty());
        app.select_next();
        app.select_previous();
        app.select_last();
        assert_eq!(app.selected, 0);
        assert!(app.selected_entry().is_none());
    }

    #[test]
    fn root_has_no_parent_navigation() {
        let mut app = AppState::new(Path::new("/"));
        assert_eq!(app.cwd, PathBuf::from("/"));
        assert!(!app.leave_to_parent());
        assert_eq!(app.cwd, PathBuf::from("/"));
    }

    #[test]
    fn hidden_toggle_preserves_selection() {
        let tmp = fixture();
        let mut app = AppState::new(tmp.path());
        app.select_last(); // zeta.txt
        app.handle_key(key(KeyCode::Char('.')));
        assert!(app.show_hidden);
        assert!(app.entries.iter().any(|e| e.name == ".hidden"));
        assert_eq!(app.selected_entry().unwrap().name, "zeta.txt");
        app.handle_key(key(KeyCode::Char('.')));
        assert!(!app.show_hidden);
        assert!(!app.entries.iter().any(|e| e.name == ".hidden"));
    }

    #[test]
    fn permission_denied_directory_is_reported_not_fatal() {
        let tmp = fixture();
        let denied = tmp.path().join("denied");
        fs::create_dir(&denied).unwrap();
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
        // Skip if the current user can still read it (e.g. running as root).
        let readable = fs::read_dir(&denied).is_ok();

        let mut app = AppState::new(tmp.path());
        if !readable {
            let idx = app.entries.iter().position(|e| e.name == "denied").unwrap();
            app.selected = idx;
            assert!(!app.enter_selected());
            assert_eq!(app.cwd, normalize(tmp.path()));
            assert!(app.status_error.is_some());
        }

        fs::set_permissions(&denied, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn quit_keys_return_quit() {
        let tmp = TempDir::new().unwrap();
        let mut app = AppState::new(tmp.path());
        assert_eq!(app.handle_key(key(KeyCode::Char('q'))), Action::Quit);
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Action::Quit
        );
        assert_eq!(app.handle_key(key(KeyCode::Char('j'))), Action::Continue);
    }

    #[test]
    fn preview_scrolling_is_half_page_and_clamped() {
        let tmp = TempDir::new().unwrap();
        let mut app = AppState::new(tmp.path());
        app.preview = PreviewContent::Text {
            lines: (0..100).map(|i| Line::raw(format!("line {i}"))).collect(),
            truncated: false,
        };
        app.set_terminal_size(app.terminal_width, 25); // inner height 22 -> step 11, max scroll 78
        assert_eq!(app.max_preview_scroll(), 78);

        let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        app.handle_key(ctrl('d'));
        assert_eq!(app.preview_scroll, 11);
        app.handle_key(ctrl('d'));
        assert_eq!(app.preview_scroll, 22);
        app.handle_key(ctrl('u'));
        assert_eq!(app.preview_scroll, 11);
        for _ in 0..20 {
            app.handle_key(ctrl('d'));
        }
        assert_eq!(app.preview_scroll, 78);
        for _ in 0..20 {
            app.handle_key(ctrl('u'));
        }
        assert_eq!(app.preview_scroll, 0);
    }

    #[test]
    fn stale_preview_results_are_ignored() {
        let tmp = TempDir::new().unwrap();
        let mut app = AppState::new(tmp.path());
        app.preview_generation = 5;
        app.preview = PreviewContent::Loading;

        let stale = PreviewResult {
            generation: 4,
            content: PreviewContent::Error("stale".to_string()),
            kind: FileKind::Binary,
        };
        assert!(!app.apply_preview_result(stale));
        assert!(matches!(app.preview, PreviewContent::Loading));

        let fresh = PreviewResult {
            generation: 5,
            content: PreviewContent::Error("fresh".to_string()),
            kind: FileKind::Text,
        };
        assert!(app.apply_preview_result(fresh));
        assert!(matches!(&app.preview, PreviewContent::Error(msg) if msg == "fresh"));
        assert_eq!(app.preview_kind, FileKind::Text);
    }

    fn type_text(app: &mut AppState, text: &str) {
        for ch in text.chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
    }

    #[test]
    fn enter_on_text_requests_editor_when_configured() {
        let tmp = fixture();
        let mut app = AppState::new(tmp.path());
        app.set_editor(Some("vi".to_string()));
        app.select_last();
        let expected = app.selected_entry().unwrap().path.clone();
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::OpenEditor(expected)
        );
    }

    #[test]
    fn enter_on_text_opens_pager_without_editor() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("notes.txt"), b"hello\nworld\n").unwrap();
        let mut app = AppState::new(tmp.path());
        app.select_first();
        assert_eq!(app.preview_kind, FileKind::Text);
        app.preview = PreviewContent::Text {
            lines: vec![Line::raw("hello"), Line::raw("world")],
            truncated: false,
        };
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
        match app.views.last() {
            Some(View::Pager(pager)) => {
                assert_eq!(pager.name, "notes.txt");
                assert_eq!(pager.line_count(), 2);
                assert!(!pager.loading);
            }
            _ => panic!("expected pager view"),
        }
    }

    #[test]
    fn enter_on_image_opens_fullscreen_viewer_and_esc_closes() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("image.png"), b"not-a-real-image").unwrap();
        fs::write(tmp.path().join("other.png"), b"also-not").unwrap();
        let mut app = AppState::new(tmp.path());

        app.select_first();
        assert_eq!(app.preview_kind, FileKind::Image);
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
        match app.views.last() {
            Some(View::ImageViewer(state)) => {
                assert_eq!(
                    state.current_path(),
                    Some(tmp.path().join("image.png").as_path())
                );
                assert_eq!(state.images.len(), 2);
            }
            _ => panic!("expected image viewer view"),
        }

        // `r` rotates, `n` switches images, and `q` returns to Browse.
        app.handle_key(key(KeyCode::Char('r')));
        match app.views.last() {
            Some(View::ImageViewer(state)) => assert_eq!(state.rotation, 1),
            _ => panic!("expected image viewer view"),
        }
        app.handle_key(key(KeyCode::Char('n')));
        match app.views.last() {
            Some(View::ImageViewer(state)) => {
                assert_eq!(state.index, 1);
                assert_eq!(state.rotation, 0);
            }
            _ => panic!("expected image viewer view"),
        }
        app.handle_key(key(KeyCode::Char('q')));
        assert!(app.is_browsing());
        assert!(app.take_needs_clear());
    }

    #[test]
    fn enter_on_binary_or_pdf_shows_terminal_metadata_overlay() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("data.bin"), b"\0binary").unwrap();
        fs::write(tmp.path().join("doc.pdf"), b"%PDF-1.7\n").unwrap();
        let mut app = AppState::new(tmp.path());

        app.select_first(); // data.bin
        app.preview_kind = FileKind::Binary;
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
        match &app.modal {
            Some(ModalState::Metadata { info, note }) => {
                assert_eq!(info.kind, "Binary file");
                assert!(note.contains("terminal"));
            }
            other => panic!("expected metadata modal, got {other:?}"),
        }
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());

        app.select_next(); // doc.pdf
        app.preview_kind = FileKind::Pdf;
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
        match &app.modal {
            Some(ModalState::Metadata { info, note }) => {
                assert_eq!(info.kind, FileKind::Pdf.label());
                assert!(note.contains("PDF"));
                assert!(note.contains("terminal"));
            }
            other => panic!("expected metadata modal, got {other:?}"),
        }
    }

    #[test]
    fn enter_on_executable_requires_confirmation_then_runs() {
        let tmp = TempDir::new().unwrap();
        let tool = tmp.path().join("tool");
        fs::write(&tool, b"#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let mut app = AppState::new(tmp.path());
        app.select_first();
        assert_eq!(app.preview_kind, FileKind::Executable);
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
        assert!(matches!(app.modal, Some(ModalState::ConfirmRun { .. })));

        app.handle_key(key(KeyCode::Char('n')));
        assert!(app.modal.is_none());

        app.handle_key(key(KeyCode::Enter));
        assert_eq!(
            app.handle_key(key(KeyCode::Char('y'))),
            Action::RunExecutable(tool)
        );
    }

    #[test]
    fn pager_search_input_and_navigation_keys() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("notes.txt"), b"alpha\nneedle\nomega\n").unwrap();
        let mut app = AppState::new(tmp.path());
        // Keep a small pager viewport so vertical scrolling is observable.
        app.set_terminal_size(40, 4);
        app.select_first();
        app.preview = PreviewContent::Text {
            lines: vec![
                Line::raw("alpha"),
                Line::raw("needle"),
                Line::raw("omega"),
                Line::raw("four"),
                Line::raw("five"),
            ],
            truncated: false,
        };
        app.handle_key(key(KeyCode::Enter));
        assert!(!app.is_browsing());

        app.handle_key(key(KeyCode::Char('/')));
        type_text(&mut app, "needle");
        app.handle_key(key(KeyCode::Enter));
        match app.views.last() {
            Some(View::Pager(pager)) => {
                assert_eq!(pager.current_match_line(), Some(1));
                assert_eq!(pager.scroll_y, 0);
                assert!(pager.search_input.is_none());
            }
            _ => panic!("expected pager view"),
        }

        app.handle_key(key(KeyCode::Char('G')));
        match app.views.last() {
            Some(View::Pager(pager)) => assert_eq!(pager.scroll_y, 2),
            _ => panic!("expected pager view"),
        }
        app.handle_key(key(KeyCode::Char('g')));
        app.handle_key(key(KeyCode::Char('j')));
        match app.views.last() {
            Some(View::Pager(pager)) => assert_eq!(pager.scroll_y, 1),
            _ => panic!("expected pager view"),
        }
        app.handle_key(key(KeyCode::Esc));
        assert!(app.is_browsing());
    }

    #[test]
    fn create_file_and_directory_via_input_modal() {
        let tmp = TempDir::new().unwrap();
        let mut app = AppState::new(tmp.path());

        app.handle_key(key(KeyCode::Char('a')));
        assert!(matches!(app.modal, Some(ModalState::Input { .. })));
        type_text(&mut app, "new.txt");
        app.handle_key(key(KeyCode::Enter));
        assert!(tmp.path().join("new.txt").is_file());
        assert_eq!(app.selected_entry().unwrap().name, "new.txt");
        assert!(app.modal.is_none());

        app.handle_key(key(KeyCode::Char('a')));
        type_text(&mut app, "subdir/");
        app.handle_key(key(KeyCode::Enter));
        assert!(tmp.path().join("subdir").is_dir());
        assert_eq!(app.selected_entry().unwrap().name, "subdir");
    }

    #[test]
    fn rename_uses_prefilled_modal_and_ctrl_u_clear() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("old.txt"), b"x").unwrap();
        let mut app = AppState::new(tmp.path());

        app.handle_key(key(KeyCode::Char('r')));
        match &app.modal {
            Some(ModalState::Input { value, .. }) => assert_eq!(value, "old.txt"),
            other => panic!("expected input modal, got {other:?}"),
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(&mut app, "new.txt");
        app.handle_key(key(KeyCode::Enter));
        assert!(!tmp.path().join("old.txt").exists());
        assert!(tmp.path().join("new.txt").is_file());
        assert_eq!(app.selected_entry().unwrap().name, "new.txt");
    }

    #[test]
    fn copy_and_move_clipboard_operations() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("dest1")).unwrap();
        fs::create_dir(tmp.path().join("dest2")).unwrap();
        fs::write(tmp.path().join("file.txt"), b"data").unwrap();
        let mut app = AppState::new(tmp.path());

        // Copy file.txt into dest1.
        app.select_last();
        assert_eq!(app.selected_entry().unwrap().name, "file.txt");
        app.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(app.clipboard, Some(Clipboard::Copy(_))));
        app.select_first();
        app.handle_key(key(KeyCode::Char('l')));
        assert_eq!(app.cwd, normalize(&tmp.path().join("dest1")));
        app.handle_key(key(KeyCode::Char('p')));
        assert!(tmp.path().join("dest1").join("file.txt").is_file());
        assert!(tmp.path().join("file.txt").is_file());
        assert!(app.clipboard.is_none());

        // Move file.txt into dest2.
        app.handle_key(key(KeyCode::Char('h')));
        app.select_last();
        assert_eq!(app.selected_entry().unwrap().name, "file.txt");
        app.handle_key(key(KeyCode::Char('d')));
        assert!(matches!(app.clipboard, Some(Clipboard::Move(_))));
        app.select_first();
        assert_eq!(app.selected_entry().unwrap().name, "dest1");
        app.select_next();
        assert_eq!(app.selected_entry().unwrap().name, "dest2");
        app.handle_key(key(KeyCode::Char('l')));
        app.handle_key(key(KeyCode::Char('p')));
        assert!(!tmp.path().join("file.txt").exists());
        assert!(tmp.path().join("dest2").join("file.txt").is_file());
    }

    #[test]
    fn delete_requires_confirmation() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("doomed.txt"), b"x").unwrap();
        let mut app = AppState::new(tmp.path());

        app.handle_key(key(KeyCode::Char('D')));
        assert!(matches!(app.modal, Some(ModalState::ConfirmDelete { .. })));
        app.handle_key(key(KeyCode::Char('n')));
        assert!(app.modal.is_none());
        assert!(tmp.path().join("doomed.txt").exists());

        app.handle_key(key(KeyCode::Char('D')));
        app.handle_key(key(KeyCode::Char('y')));
        assert!(app.modal.is_none());
        assert!(!tmp.path().join("doomed.txt").exists());
        assert!(app.entries.is_empty());
    }

    #[test]
    fn attached_worker_delivers_text_preview() {
        let tmp = fixture();
        let mut app = AppState::new(tmp.path());
        let worker = PreviewWorker::spawn(PreviewRegistry::new());
        let results = worker.results().clone();
        app.attach_preview_worker(worker);

        // "alpha" directory is selected first; move to zeta.txt (last entry).
        app.select_last();
        assert!(matches!(app.preview, PreviewContent::Loading));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let result = results
                .recv_timeout(remaining)
                .expect("worker should deliver a preview");
            if app.apply_worker_result(result) {
                break;
            }
        }
        assert_eq!(app.preview_kind, FileKind::Text);
        match &app.preview {
            PreviewContent::Text { lines, .. } => {
                let text: String = lines
                    .iter()
                    .flat_map(|line| line.spans.iter())
                    .map(|span| span.content.as_ref())
                    .collect();
                assert_eq!(text, "data");
            }
            other => panic!("expected text preview, got {other:?}"),
        }
    }

    #[test]
    fn pager_waiting_for_preview_gets_worker_content() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("notes.txt"), b"hello pager").unwrap();
        let mut app = AppState::new(tmp.path());
        let worker = PreviewWorker::spawn(PreviewRegistry::new());
        let results = worker.results().clone();
        app.attach_preview_worker(worker);
        app.select_first();
        assert!(matches!(app.preview, PreviewContent::Loading));

        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
        assert!(matches!(app.views.last(), Some(View::Pager(pager)) if pager.loading));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let result = results
                .recv_timeout(remaining)
                .expect("worker should deliver a preview");
            if app.apply_worker_result(result) {
                break;
            }
        }
        match app.views.last() {
            Some(View::Pager(pager)) => {
                assert!(!pager.loading);
                assert_eq!(pager.line_count(), 1);
            }
            _ => panic!("expected pager view"),
        }
    }
}
