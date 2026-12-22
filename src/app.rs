//! Application state, tabs, navigation history, marks, key dispatch, and
//! mouse handling.

use std::collections::HashSet;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Rect, Size};

use crate::fs::dir::{DirResult, DirectoryWorker};
use crate::fs::op_worker::{ConflictChoice, JournalOp, OpEvent, OpKind, OpResult, OperationWorker};
use crate::fs::ops::OpProgress;
use crate::fs::rename::plan_batch_rename;
use crate::fs::search::{SearchUpdate, SearchWorker};
use crate::fs::watcher::{FsChange, FsWatcher};
use crate::fs::{FileEntry, SortConfig, matches_filter};
use crate::open::{self, FileKind};
use crate::preview::image;
use crate::preview::worker::{PreviewResult, PreviewWorker, ViewerRenderResult, WorkerResult};
use crate::preview::{MetadataInfo, PreviewContent};
use crate::ui;
use crate::ui::modal::{InputPurpose, ModalState, SymlinkFocus};
use crate::viewer::{ImageViewerState, PagerState, SearchPanelState, View};

/// What the main loop should do after a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Continue,
    Quit,
    OpenEditor(PathBuf),
    RunExecutable(PathBuf),
    SetMouseCapture(bool),
    CopyToClipboard(String),
}

/// Pending file operation waiting to be pasted into another directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clipboard {
    Copy(Vec<PathBuf>),
    Move(Vec<PathBuf>),
}

impl Clipboard {
    pub fn paths(&self) -> &[PathBuf] {
        match self {
            Self::Copy(paths) | Self::Move(paths) => paths,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Copy(_) => "copy",
            Self::Move(_) => "move",
        }
    }
}

/// One location remembered by per-tab back/forward history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub path: PathBuf,
    pub selected_name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavHistory {
    pub back: Vec<HistoryEntry>,
    pub forward: Vec<HistoryEntry>,
}

struct RangeSelect {
    anchor: usize,
    base: HashSet<PathBuf>,
}

/// State that is independent per tab.
pub struct TabState {
    pub id: u64,
    pub cwd: PathBuf,
    /// Unfiltered, sorted listing.
    pub all_entries: Vec<FileEntry>,
    /// Visible listing (filtered view of `all_entries`).
    pub entries: Vec<FileEntry>,
    pub selected: usize,
    pub show_hidden: bool,
    pub parent_entries: Vec<FileEntry>,
    pub status_error: Option<String>,
    pub preview: PreviewContent,
    pub preview_generation: u64,
    pub preview_scroll: u16,
    pub preview_target: Option<PathBuf>,
    pub preview_kind: FileKind,
    pub history: NavHistory,
    pub filter: Option<String>,
    pub filter_input: Option<String>,
    pub marks: HashSet<PathBuf>,
    range: Option<RangeSelect>,
}

impl TabState {
    fn new(id: u64, start: &Path, show_hidden: bool) -> Self {
        Self {
            id,
            cwd: start.to_path_buf(),
            all_entries: Vec::new(),
            entries: Vec::new(),
            selected: 0,
            show_hidden,
            parent_entries: Vec::new(),
            status_error: None,
            preview: PreviewContent::Empty,
            preview_generation: 0,
            preview_scroll: 0,
            preview_target: None,
            preview_kind: FileKind::Unsupported,
            history: NavHistory::default(),
            filter: None,
            filter_input: None,
            marks: HashSet::new(),
            range: None,
        }
    }

    fn rebuild_filtered(&mut self) {
        let selected_path = self
            .entries
            .get(self.selected)
            .map(|entry| entry.path.clone());
        let query = self.filter.clone().filter(|query| !query.is_empty());
        self.entries = match query {
            Some(query) => self
                .all_entries
                .iter()
                .filter(|entry| matches_filter(&entry.name, &query))
                .cloned()
                .collect(),
            None => self.all_entries.clone(),
        };
        self.selected = selected_path
            .and_then(|path| self.entries.iter().position(|entry| entry.path == path))
            .unwrap_or(0)
            .min(self.entries.len().saturating_sub(1));
        self.range = None;
    }

    fn selected(&self) -> Option<&FileEntry> {
        self.entries.get(self.selected)
    }

    fn sort_and_rebuild(&mut self, sort: SortConfig) {
        let selected_path = self
            .entries
            .get(self.selected)
            .map(|entry| entry.path.clone());
        sort.apply(&mut self.all_entries);
        sort.apply(&mut self.parent_entries);
        let query = self.filter.clone().filter(|query| !query.is_empty());
        self.entries = match query {
            Some(query) => self
                .all_entries
                .iter()
                .filter(|entry| matches_filter(&entry.name, &query))
                .cloned()
                .collect(),
            None => self.all_entries.clone(),
        };
        self.selected = selected_path
            .and_then(|path| self.entries.iter().position(|entry| entry.path == path))
            .unwrap_or(0)
            .min(self.entries.len().saturating_sub(1));
    }

    fn prune_marks(&mut self) {
        let existing: HashSet<PathBuf> = self
            .all_entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        self.marks.retain(|path| existing.contains(path));
    }
}

struct PendingDir {
    tab_id: u64,
    generation: u64,
    select_name: Option<String>,
    fallback_index: usize,
    previous_show_hidden: bool,
}

/// UI-visible state of the current file operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveOperation {
    pub id: u64,
    pub label: String,
    pub progress: OpProgress,
    pub cancel_requested: bool,
}

#[derive(Debug)]
struct PendingOp {
    id: u64,
    intent: PendingIntent,
}

#[derive(Debug)]
enum PendingIntent {
    Normal,
    Paste,
    Undo(JournalOp),
    Redo(JournalOp),
}

/// All UI-visible state of the file manager.
pub struct AppState {
    pub tabs: Vec<TabState>,
    pub active_tab: usize,
    pub terminal_width: u16,
    pub terminal_height: u16,
    pub modal: Option<ModalState>,
    pub clipboard: Option<Clipboard>,
    pub sort: SortConfig,
    pub mouse_enabled: bool,
    pub views: Vec<View>,
    pub status_message: Option<String>,
    pub active_operation: Option<ActiveOperation>,
    trash_root: Option<PathBuf>,
    editor: Option<String>,
    needs_clear: bool,
    worker: Option<PreviewWorker>,
    dir_worker: Option<DirectoryWorker>,
    search_worker: Option<SearchWorker>,
    op_worker: Option<OperationWorker>,
    pending_op: Option<PendingOp>,
    undo_stack: Vec<JournalOp>,
    redo_stack: Vec<JournalOp>,
    dir_generation: u64,
    pending_dir: Option<PendingDir>,
    startup_generation: Option<u64>,
    startup_fallback: Option<PathBuf>,
    watcher: Option<FsWatcher>,
    watched_roots: Option<(PathBuf, Option<PathBuf>)>,
    next_tab_id: u64,
    last_click: Option<(Instant, usize)>,
}

impl Deref for AppState {
    type Target = TabState;

    fn deref(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }
}

impl DerefMut for AppState {
    fn deref_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active_tab]
    }
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|value| {
            matches!(
                value.to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

impl AppState {
    /// Creates state rooted at `start`, falling back to the process working
    /// directory if `start` cannot be read.
    pub fn new(start: &Path) -> Self {
        let dir_worker = DirectoryWorker::spawn();
        let search_worker = SearchWorker::spawn();
        let op_worker = OperationWorker::spawn();
        let mut app = Self {
            tabs: vec![TabState::new(1, start, false)],
            active_tab: 0,
            terminal_width: 80,
            terminal_height: 24,
            modal: None,
            clipboard: None,
            sort: SortConfig::default(),
            mouse_enabled: env_flag("KURO_MOUSE"),
            views: vec![View::Browse],
            status_message: None,
            active_operation: None,
            trash_root: None,
            editor: None,
            needs_clear: false,
            worker: None,
            dir_worker: Some(dir_worker),
            search_worker: Some(search_worker),
            op_worker: Some(op_worker),
            pending_op: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dir_generation: 0,
            pending_dir: None,
            startup_generation: None,
            startup_fallback: std::env::current_dir().ok(),
            watcher: None,
            watched_roots: None,
            next_tab_id: 2,
            last_click: None,
        };
        let generation = app.request_directory(start.to_path_buf(), false, None, 0, false);
        app.startup_generation = Some(generation);
        app
    }

    fn tab(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }

    fn tab_mut(&mut self) -> &mut TabState {
        let index = self.active_tab;
        &mut self.tabs[index]
    }

    /// True while a directory snapshot request is outstanding.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_loading_directory(&self) -> bool {
        self.pending_dir.is_some()
    }

    /// Channel on which directory snapshots arrive.
    pub fn directory_results(&self) -> Option<Receiver<DirResult>> {
        self.dir_worker
            .as_ref()
            .map(|worker| worker.results().clone())
    }

    /// Channel on which streaming search updates arrive.
    pub fn search_results(&self) -> Option<Receiver<SearchUpdate>> {
        self.search_worker
            .as_ref()
            .map(|worker| worker.results().clone())
    }

    /// Channel on which operation progress/conflict/finished events arrive.
    pub fn operation_results(&self) -> Option<Receiver<OpEvent>> {
        self.op_worker
            .as_ref()
            .map(|worker| worker.results().clone())
    }

    /// True while a file operation is running.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_operation_active(&self) -> bool {
        self.active_operation.is_some()
    }

    /// Overrides the trash root (used by tests and future config support).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_trash_root(&mut self, root: PathBuf) {
        self.trash_root = Some(root);
    }

    fn start_operation(&mut self, kind: OpKind, intent: PendingIntent) -> bool {
        if self.active_operation.is_some() {
            self.tab_mut().status_error = Some("Operation already in progress".to_string());
            return false;
        }
        let Some(worker) = self.op_worker.as_ref() else {
            self.tab_mut().status_error = Some("Operation worker unavailable".to_string());
            return false;
        };
        let label = kind.label().to_string();
        let id = worker.request(kind);
        self.active_operation = Some(ActiveOperation {
            id,
            label,
            progress: OpProgress::default(),
            cancel_requested: false,
        });
        self.pending_op = Some(PendingOp { id, intent });
        self.tab_mut().status_error = None;
        self.status_message = None;
        true
    }

    fn cancel_operation(&mut self) {
        if let Some(operation) = self.active_operation.as_mut() {
            operation.cancel_requested = true;
        }
        if let Some(worker) = self.op_worker.as_ref() {
            worker.cancel_current();
        }
        self.status_message = Some("Cancelling…".to_string());
        self.tab_mut().status_error = None;
    }

    /// Applies an operation event; returns false for stale events.
    pub fn apply_op_event(&mut self, event: OpEvent) -> bool {
        match event {
            OpEvent::Progress {
                op_id,
                label,
                progress,
            } => {
                let Some(operation) = self.active_operation.as_mut() else {
                    return false;
                };
                if operation.id != op_id {
                    return false;
                }
                operation.label = label;
                operation.progress = progress;
                true
            }
            OpEvent::Conflict {
                op_id,
                source,
                dest,
            } => {
                if self.active_operation.as_ref().map(|op| op.id) != Some(op_id) {
                    return false;
                }
                self.modal = Some(ModalState::Conflict { source, dest });
                true
            }
            OpEvent::Finished { op_id, result } => {
                if self.active_operation.as_ref().map(|op| op.id) != Some(op_id) {
                    return false;
                }
                self.active_operation = None;
                let pending = self.pending_op.take();
                if matches!(self.modal, Some(ModalState::Conflict { .. })) {
                    self.modal = None;
                }
                let intent = pending
                    .filter(|pending| pending.id == op_id)
                    .map(|pending| pending.intent)
                    .unwrap_or(PendingIntent::Normal);
                self.finish_operation(intent, result);
                true
            }
        }
    }

    fn finish_operation(&mut self, intent: PendingIntent, result: OpResult) {
        let mut stack_message = None;
        match intent {
            PendingIntent::Normal => {
                if let Some(journal) = result.journal.clone()
                    && !journal.entries.is_empty()
                {
                    self.undo_stack.push(journal);
                    self.redo_stack.clear();
                }
            }
            PendingIntent::Paste => {
                let completed = result
                    .journal
                    .as_ref()
                    .is_some_and(|journal| !journal.entries.is_empty());
                if completed && result.error.is_none() && !result.cancelled {
                    self.clipboard = None;
                }
                if let Some(journal) = result.journal.clone()
                    && !journal.entries.is_empty()
                {
                    self.undo_stack.push(journal);
                    self.redo_stack.clear();
                }
            }
            PendingIntent::Undo(op) => {
                if result.error.is_none() && !result.cancelled {
                    if self.undo_stack.last() == Some(&op) {
                        self.undo_stack.pop();
                    }
                    stack_message = Some(format!("Undone: {}", op.label));
                    self.redo_stack.push(op);
                }
            }
            PendingIntent::Redo(op) => {
                if result.error.is_none() && !result.cancelled {
                    if self.redo_stack.last() == Some(&op) {
                        self.redo_stack.pop();
                    }
                    let updated = result
                        .journal
                        .clone()
                        .map(|journal| JournalOp {
                            label: op.label.clone(),
                            entries: journal.entries,
                        })
                        .unwrap_or(op.clone());
                    stack_message = Some(format!("Redone: {}", op.label));
                    self.undo_stack.push(updated);
                }
            }
        }

        if let Some(error) = result.error {
            self.tab_mut().status_error = Some(error);
            self.status_message = None;
        } else if result.cancelled {
            self.status_message = Some(result.message.unwrap_or_else(|| "Cancelled".to_string()));
            self.tab_mut().status_error = None;
        } else if stack_message.is_some() {
            self.status_message = stack_message;
            self.tab_mut().status_error = None;
        } else if let Some(message) = result.message {
            self.status_message = Some(message);
            self.tab_mut().status_error = None;
        }

        if result.reload {
            self.reload_after_change(result.select_name.as_deref());
        }
    }

    /// Attaches the filesystem watcher and starts watching the current
    /// directory and its parent.
    pub fn attach_fs_watcher(&mut self, watcher: FsWatcher) {
        self.watcher = Some(watcher);
        self.update_watcher_roots();
    }

    /// Stops background workers and the watcher before exit.
    pub fn shutdown_workers(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.shutdown();
        }
        if let Some(mut dir_worker) = self.dir_worker.take() {
            dir_worker.shutdown();
        }
        if let Some(mut search_worker) = self.search_worker.take() {
            search_worker.shutdown();
        }
        if let Some(mut op_worker) = self.op_worker.take() {
            op_worker.shutdown();
        }
        if let Some(mut watcher) = self.watcher.take() {
            watcher.shutdown();
        }
        self.watched_roots = None;
    }

    fn update_watcher_roots(&mut self) {
        let current = self.tab().cwd.clone();
        let parent = current.parent().map(Path::to_path_buf);
        if self.watched_roots.as_ref() == Some(&(current.clone(), parent.clone())) {
            return;
        }
        if let Some(watcher) = self.watcher.as_ref() {
            watcher.set_roots(&current, parent.as_deref());
            self.watched_roots = Some((current, parent));
        }
    }

    pub fn selected_entry(&self) -> Option<&FileEntry> {
        self.tab().selected()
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
        self.tab_mut().preview_target = None;
        self.request_preview();
    }

    /// Applies a preview result if it belongs to the latest generation.
    /// Returns false for stale results, which must be ignored without redraw.
    pub fn apply_preview_result(&mut self, result: PreviewResult) -> bool {
        if result.generation != self.tab().preview_generation {
            return false;
        }
        let kind = result.kind;
        {
            let tab = self.tab_mut();
            tab.preview = result.content;
            tab.preview_kind = kind;
            tab.preview_scroll = 0;
        }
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
        let waiting = matches!(
            self.views.last(),
            Some(View::Pager(pager))
                if pager.loading
                    && self.tab().preview_target.as_deref() == Some(pager.path.as_path())
        );
        if !waiting {
            return;
        }
        let preview = self.tab().preview.clone();
        let Some(View::Pager(pager)) = self.views.last_mut() else {
            return;
        };
        match preview {
            PreviewContent::Text { lines, truncated } => {
                pager.set_content(lines, truncated);
            }
            PreviewContent::Error(message) => pager.set_error(message),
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
        let max_scroll = self.max_preview_scroll();
        self.tab_mut().preview_scroll = self.tab().preview_scroll.min(max_scroll);

        let mut viewer_resized = false;
        let content = crate::ui::viewer::content_area(Rect::new(0, 0, width, height));
        if let Some(view) = self.views.last_mut() {
            match view {
                View::Browse | View::Search(_) | View::Help => {}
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
            self.tab_mut().preview_target = None;
            self.request_preview();
        }
    }

    fn preview_image_size(&self) -> Size {
        let area = Rect::new(0, 0, self.terminal_width, self.terminal_height);
        let inner = ui::preview_inner_for(area, self.tabs.len());
        Size::new(inner.width.max(1), inner.height.max(1))
    }

    /// Scrolls the preview pane by half a page.
    pub fn scroll_preview(&mut self, down: bool) {
        let step = self.preview_scroll_step();
        let max = self.max_preview_scroll();
        let tab = self.tab_mut();
        let next = if down {
            tab.preview_scroll.saturating_add(step)
        } else {
            tab.preview_scroll.saturating_sub(step)
        };
        tab.preview_scroll = next.min(max);
    }

    fn preview_inner_height(&self) -> u16 {
        let area = Rect::new(0, 0, self.terminal_width, self.terminal_height);
        ui::preview_inner_for(area, self.tabs.len()).height.max(1)
    }

    fn preview_scroll_step(&self) -> u16 {
        (self.preview_inner_height() / 2).max(1)
    }

    pub fn max_preview_scroll(&self) -> u16 {
        let lines = u16::try_from(self.tab().preview.line_count()).unwrap_or(u16::MAX);
        lines.saturating_sub(self.preview_inner_height())
    }

    /// Index of `cwd` within `parent_entries`, used to highlight the parent column.
    pub fn parent_selected(&self) -> Option<usize> {
        let tab = self.tab();
        let name = tab.cwd.file_name()?.to_string_lossy();
        tab.parent_entries.iter().position(|e| e.name == name)
    }

    fn clear_filter(&mut self) {
        let tab = self.tab_mut();
        tab.filter = None;
        tab.filter_input = None;
        tab.rebuild_filtered();
        self.request_preview();
    }

    fn rebuild_filtered_preserve(&mut self) {
        self.tab_mut().rebuild_filtered();
        self.request_preview();
    }

    fn handle_filter_key(&mut self, key: KeyEvent) -> Action {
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

    fn start_filter(&mut self) {
        let existing = self.tab().filter.clone().unwrap_or_default();
        self.tab_mut().filter_input = Some(existing);
    }

    fn start_search_prompt(&mut self) {
        self.status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::SearchQuery,
            value: String::new(),
        });
    }

    fn start_command(&mut self) {
        self.status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::Command,
            value: String::new(),
        });
    }

    fn jump_home(&mut self) {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string());
        match home {
            Ok(path) => {
                self.load_dir(path, None);
            }
            Err(message) => self.status_error = Some(message),
        }
    }

    fn new_tab(&mut self) {
        let (cwd, show_hidden) = {
            let tab = self.tab();
            (tab.cwd.clone(), tab.show_hidden)
        };
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(TabState::new(id, &cwd, show_hidden));
        self.active_tab = self.tabs.len() - 1;
        self.needs_clear = true;
        self.request_directory(cwd, show_hidden, None, 0, show_hidden);
        self.update_watcher_roots();
    }

    fn close_tab(&mut self) {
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

    fn refresh_active_tab(&mut self) {
        let (cwd, show_hidden, selected_name, selected) = {
            let tab = self.tab();
            (
                tab.cwd.clone(),
                tab.show_hidden,
                tab.selected().map(|entry| entry.name.clone()),
                tab.selected,
            )
        };
        self.request_directory(cwd, show_hidden, selected_name, selected, show_hidden);
    }

    fn switch_tab(&mut self, index: usize) {
        if index >= self.tabs.len() || index == self.active_tab {
            return;
        }
        self.active_tab = index;
        self.needs_clear = true;
        self.refresh_active_tab();
        self.update_watcher_roots();
    }

    fn next_tab(&mut self) {
        if self.tabs.len() <= 1 {
            return;
        }
        let next = (self.active_tab + 1) % self.tabs.len();
        self.switch_tab(next);
    }

    fn previous_tab(&mut self) {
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

    /// Selects the next entry, wrapping at the end.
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
        self.load_dir(target, None)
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
        self.load_dir(cwd, old_name.as_deref())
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
        self.request_directory(cwd, next_visible, selected_name, selected, previous);
    }

    fn update_range_marks(&mut self) {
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

    fn toggle_range_mode(&mut self) {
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

    fn toggle_mark_current(&mut self) {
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

    fn mark_all_visible(&mut self) {
        let tab = self.tab_mut();
        tab.range = None;
        let paths: Vec<PathBuf> = tab.entries.iter().map(|entry| entry.path.clone()).collect();
        tab.marks.extend(paths);
    }

    fn invert_marks_visible(&mut self) {
        let tab = self.tab_mut();
        tab.range = None;
        for entry in &tab.entries {
            if !tab.marks.remove(&entry.path) {
                tab.marks.insert(entry.path.clone());
            }
        }
    }

    fn clear_marks(&mut self) {
        let tab = self.tab_mut();
        tab.range = None;
        tab.marks.clear();
    }

    fn marked_or_selected_paths(&self) -> Vec<PathBuf> {
        let tab = self.tab();
        if !tab.marks.is_empty() {
            return tab
                .all_entries
                .iter()
                .filter(|entry| tab.marks.contains(&entry.path))
                .map(|entry| entry.path.clone())
                .collect();
        }
        tab.selected()
            .map(|entry| vec![entry.path.clone()])
            .unwrap_or_default()
    }

    fn cycle_sort_key(&mut self) {
        self.sort.cycle_key();
        self.apply_sorting();
    }

    fn toggle_sort_reverse(&mut self) {
        self.sort.toggle_reverse();
        self.apply_sorting();
    }

    fn toggle_sort_dirs_first(&mut self) {
        self.sort.toggle_dirs_first();
        self.apply_sorting();
    }

    fn apply_sorting(&mut self) {
        let sort = self.sort;
        for tab in &mut self.tabs {
            tab.sort_and_rebuild(sort);
        }
        self.request_preview();
    }

    /// Dispatches a key press to a navigation, view, or file-operation action.
    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        if self.modal.is_some() {
            return self.handle_modal_key(key);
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
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => {
                let tab = self.tab_mut();
                if tab.range.is_some() {
                    tab.range = None;
                } else if tab.filter.is_some() {
                    self.clear_filter();
                } else {
                    self.clipboard = None;
                }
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
            KeyCode::Char('h') => {
                self.leave_to_parent();
            }
            KeyCode::Left if alt => {
                self.history_back();
            }
            KeyCode::Right if alt => {
                self.history_forward();
            }
            KeyCode::Left => {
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
            KeyCode::Char('y') if alt => return self.copy_names_action(),
            KeyCode::Char('y') => self.start_clipboard(false),
            KeyCode::Char('d') => self.start_clipboard(true),
            KeyCode::Char('p') => self.paste_clipboard(),
            KeyCode::Char('c') => self.start_duplicate(),
            KeyCode::Char('D') if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.start_delete(true)
            }
            KeyCode::Char('D') => self.start_delete(false),
            KeyCode::Char('u') => self.start_undo(),
            KeyCode::Char('U') => self.start_redo(),
            KeyCode::Char('B') => self.start_batch_rename(),
            KeyCode::Char('P') => self.start_permissions(),
            KeyCode::Char('L') => self.start_symlink(),
            KeyCode::Char('T') => self.start_touch(),
            KeyCode::Char('Y') => return self.copy_paths_action(),
            KeyCode::Char('/') => self.start_filter(),
            KeyCode::Char('n') if self.tab().filter.is_some() => self.select_next(),
            KeyCode::Char('N') if self.tab().filter.is_some() => self.select_previous(),
            KeyCode::Char('f') => self.start_search_prompt(),
            KeyCode::Char('?') => self.push_view(View::Help),
            KeyCode::Char(':') => self.start_command(),
            KeyCode::Char('~') => self.jump_home(),
            KeyCode::Char('t') => self.new_tab(),
            KeyCode::Char('w') => self.close_tab(),
            KeyCode::Tab => self.next_tab(),
            KeyCode::BackTab => self.previous_tab(),
            KeyCode::Char('[') => {
                self.history_back();
            }
            KeyCode::Char(']') => {
                self.history_forward();
            }
            KeyCode::Char('s') => self.cycle_sort_key(),
            KeyCode::Char('S') => self.toggle_sort_reverse(),
            KeyCode::Char('o') => self.toggle_sort_dirs_first(),
            KeyCode::Char(' ') => self.toggle_mark_current(),
            KeyCode::Char('V') => self.toggle_range_mode(),
            KeyCode::Char('A') => self.mark_all_visible(),
            KeyCode::Char('I') => self.invert_marks_visible(),
            KeyCode::Char('C') => self.clear_marks(),
            KeyCode::Char('M') => {
                self.mouse_enabled = !self.mouse_enabled;
                return Action::SetMouseCapture(self.mouse_enabled);
            }
            _ => {}
        }
        Action::Continue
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
        let layout = ui::browse_layout(area, self.tabs.len());
        let inner = ui::current_list_inner(area, self.tabs.len());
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

    fn enter_file(&mut self, entry: &FileEntry) -> Action {
        let kind = if self.tab().preview_target.as_deref() == Some(entry.path.as_path()) {
            self.tab().preview_kind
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
            FileKind::Binary
            | FileKind::Pdf
            | FileKind::Archive
            | FileKind::Special
            | FileKind::Unsupported => {
                self.open_metadata_overlay(entry, kind);
                Action::Continue
            }
        }
    }

    fn open_image_viewer(&mut self, entry: &FileEntry) {
        let mut images: Vec<PathBuf> = self
            .tab()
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
        if self.tab().preview_target.as_deref() == Some(entry.path.as_path()) {
            let preview = self.tab().preview.clone();
            match preview {
                PreviewContent::Text { lines, truncated } => pager.set_content(lines, truncated),
                PreviewContent::Error(message) => pager.set_error(message),
                PreviewContent::Metadata(info) => {
                    pager.set_error(format!("{}: not displayable as text", info.kind))
                }
                _ => {}
            }
        }
        self.push_view(View::Pager(pager));
    }

    fn start_run_executable(&mut self, entry: &FileEntry) {
        self.tab_mut().status_error = None;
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
            FileKind::Special => {
                "Special file (FIFO, socket, or device) — content previews are skipped for safety."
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
            Some(View::Search(_)) => self.handle_search_key(key),
            Some(View::Help) => {
                self.pop_view();
                Action::Continue
            }
            _ => Action::Continue,
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> Action {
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
                    self.load_dir(target.path, None);
                } else {
                    let parent = target
                        .path
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| self.tab().cwd.clone());
                    self.load_dir(parent, Some(&target.name));
                }
            }
        }
        Action::Continue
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
            ModalState::ConfirmDelete {
                paths,
                label,
                has_dir,
                permanent,
            } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => self.confirm_delete(&paths, permanent),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => {
                    self.modal = Some(ModalState::ConfirmDelete {
                        paths,
                        label,
                        has_dir,
                        permanent,
                    });
                }
            },
            ModalState::Conflict { source, dest } => {
                let choice = match key.code {
                    KeyCode::Char('s') => Some(ConflictChoice::Skip),
                    KeyCode::Char('o') => Some(ConflictChoice::Overwrite),
                    KeyCode::Char('r') => Some(ConflictChoice::Rename),
                    KeyCode::Char('S') => Some(ConflictChoice::SkipAll),
                    KeyCode::Char('O') => Some(ConflictChoice::OverwriteAll),
                    KeyCode::Char('R') => Some(ConflictChoice::RenameAll),
                    _ => None,
                };
                match choice {
                    Some(choice) => {
                        if let Some(worker) = self.op_worker.as_ref() {
                            worker.resolve_conflict(choice);
                        }
                    }
                    None if key.code == KeyCode::Esc => {
                        self.cancel_operation();
                    }
                    None => {
                        self.modal = Some(ModalState::Conflict { source, dest });
                    }
                }
            }
            ModalState::Permissions {
                path,
                name,
                mut value,
                mut error,
            } => {
                match key.code {
                    KeyCode::Esc => return Action::Continue,
                    KeyCode::Enter => match u32::from_str_radix(value.trim(), 8) {
                        Ok(mode) if mode <= 0o7777 => {
                            self.start_operation(
                                OpKind::Chmod { path, mode },
                                PendingIntent::Normal,
                            );
                            return Action::Continue;
                        }
                        Ok(_) => error = Some("mode must be between 0000 and 7777".to_string()),
                        Err(_) => error = Some("invalid octal mode".to_string()),
                    },
                    KeyCode::Backspace => {
                        value.pop();
                        error = None;
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        value.clear();
                        error = None;
                    }
                    KeyCode::Char(c)
                        if c.is_ascii_digit()
                            && !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        value.push(c);
                        error = None;
                    }
                    _ => {}
                }
                self.modal = Some(ModalState::Permissions {
                    path,
                    name,
                    value,
                    error,
                });
            }
            ModalState::Symlink {
                mut target,
                mut name,
                mut focus,
            } => {
                match key.code {
                    KeyCode::Esc => return Action::Continue,
                    KeyCode::Tab | KeyCode::BackTab => {
                        focus = match focus {
                            SymlinkFocus::Target => SymlinkFocus::Name,
                            SymlinkFocus::Name => SymlinkFocus::Target,
                        };
                    }
                    KeyCode::Enter => {
                        let target_text = target.trim().to_string();
                        let name_text = name.trim().to_string();
                        if target_text.is_empty() || name_text.is_empty() {
                            self.tab_mut().status_error =
                                Some("symlink target and link name are required".to_string());
                        } else if name_text.contains('/') {
                            self.tab_mut().status_error =
                                Some(format!("invalid link name: {name_text}"));
                        } else {
                            let target_path = PathBuf::from(expand_tilde(&target_text));
                            let link = self.tab().cwd.join(&name_text);
                            self.start_operation(
                                OpKind::Symlink {
                                    target: target_path,
                                    link,
                                },
                                PendingIntent::Normal,
                            );
                            return Action::Continue;
                        }
                    }
                    KeyCode::Backspace => match focus {
                        SymlinkFocus::Target => {
                            target.pop();
                        }
                        SymlinkFocus::Name => {
                            name.pop();
                        }
                    },
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        match focus {
                            SymlinkFocus::Target => target.clear(),
                            SymlinkFocus::Name => name.clear(),
                        }
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        match focus {
                            SymlinkFocus::Target => target.push(c),
                            SymlinkFocus::Name => name.push(c),
                        }
                    }
                    _ => {}
                }
                self.modal = Some(ModalState::Symlink {
                    target,
                    name,
                    focus,
                });
            }
            ModalState::BatchRename {
                mut expression,
                preview,
                error,
                renames,
                sources,
                existing,
            } => {
                let mut changed = false;
                match key.code {
                    KeyCode::Esc => return Action::Continue,
                    KeyCode::Enter => {
                        if error.is_none() && !renames.is_empty() {
                            self.clear_marks();
                            self.start_operation(
                                OpKind::BatchRename { entries: renames },
                                PendingIntent::Normal,
                            );
                            return Action::Continue;
                        }
                        self.modal = Some(ModalState::BatchRename {
                            expression,
                            preview,
                            error,
                            renames,
                            sources,
                            existing,
                        });
                        return Action::Continue;
                    }
                    KeyCode::Backspace => {
                        expression.pop();
                        changed = true;
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        expression.clear();
                        changed = true;
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        expression.push(c);
                        changed = true;
                    }
                    _ => {}
                }
                if changed {
                    self.update_batch_rename_modal(expression, sources, existing);
                } else {
                    self.modal = Some(ModalState::BatchRename {
                        expression,
                        preview,
                        error,
                        renames,
                        sources,
                        existing,
                    });
                }
            }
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
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::NewEntry,
            value: String::new(),
        });
    }

    fn start_rename(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::Rename {
                target: entry.path,
                old_name: entry.name.clone(),
            },
            value: entry.name,
        });
    }

    fn start_delete(&mut self, permanent: bool) {
        let paths = self.marked_or_selected_paths();
        if paths.is_empty() {
            return;
        }
        let label = if paths.len() == 1 {
            paths[0]
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| paths[0].display().to_string())
        } else {
            format!("{} items", paths.len())
        };
        let has_dir = self
            .tab()
            .all_entries
            .iter()
            .any(|entry| entry.is_dir && paths.contains(&entry.path));
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::ConfirmDelete {
            paths,
            label,
            has_dir,
            permanent,
        });
    }

    fn start_duplicate(&mut self) {
        let paths = self.marked_or_selected_paths();
        if paths.is_empty() {
            return;
        }
        if self.start_operation(OpKind::Duplicate { paths }, PendingIntent::Normal) {
            self.clear_marks();
        }
    }

    fn start_touch(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.start_operation(OpKind::Touch { path: entry.path }, PendingIntent::Normal);
    }

    fn start_permissions(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Permissions {
            path: entry.path,
            name: entry.name,
            value: format!("{:04o}", entry.mode & 0o7777),
            error: None,
        });
    }

    fn start_symlink(&mut self) {
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Symlink {
            target: String::new(),
            name: String::new(),
            focus: SymlinkFocus::Target,
        });
    }

    fn start_batch_rename(&mut self) {
        let tab = self.tab();
        if tab.marks.is_empty() {
            self.tab_mut().status_error =
                Some("Mark entries first (Space, V, or A) to batch rename".to_string());
            return;
        }
        let sources: Vec<(PathBuf, String)> = tab
            .all_entries
            .iter()
            .filter(|entry| tab.marks.contains(&entry.path))
            .map(|entry| (entry.path.clone(), entry.name.clone()))
            .collect();
        let existing: HashSet<String> = tab
            .all_entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        self.tab_mut().status_error = None;
        self.update_batch_rename_modal(String::new(), sources, existing);
    }

    fn update_batch_rename_modal(
        &mut self,
        expression: String,
        sources: Vec<(PathBuf, String)>,
        existing: HashSet<String>,
    ) {
        let names: Vec<String> = sources.iter().map(|(_, name)| name.clone()).collect();
        let plan = plan_batch_rename(&names, &existing, &expression);
        let renames: Vec<(PathBuf, PathBuf)> = plan
            .renames
            .iter()
            .filter_map(|(old, new)| {
                let source = sources
                    .iter()
                    .find(|(_, name)| name == old)
                    .map(|(path, _)| path.clone())?;
                let parent = source
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf();
                Some((source, parent.join(new)))
            })
            .collect();
        let preview: Vec<String> = plan
            .renames
            .iter()
            .take(12)
            .map(|(old, new)| format!("{old} -> {new}"))
            .collect();
        self.modal = Some(ModalState::BatchRename {
            expression,
            preview,
            error: plan.error,
            renames,
            sources,
            existing,
        });
    }

    fn start_undo(&mut self) {
        let Some(op) = self.undo_stack.last().cloned() else {
            self.status_message = Some("Nothing to undo".to_string());
            self.tab_mut().status_error = None;
            return;
        };
        self.start_operation(
            OpKind::ApplyJournal {
                entries: op.entries.clone(),
                undo: true,
            },
            PendingIntent::Undo(op),
        );
    }

    fn start_redo(&mut self) {
        let Some(op) = self.redo_stack.last().cloned() else {
            self.status_message = Some("Nothing to redo".to_string());
            self.tab_mut().status_error = None;
            return;
        };
        self.start_operation(
            OpKind::ApplyJournal {
                entries: op.entries.clone(),
                undo: false,
            },
            PendingIntent::Redo(op),
        );
    }

    fn copy_paths_action(&mut self) -> Action {
        self.copy_selection_text(true)
    }

    fn copy_names_action(&mut self) -> Action {
        self.copy_selection_text(false)
    }

    fn copy_selection_text(&mut self, full_path: bool) -> Action {
        let mut paths = self.marked_or_selected_paths();
        if paths.is_empty() {
            return Action::Continue;
        }
        if self.tab().marks.is_empty()
            && let Some(entry) = self.selected_entry()
        {
            paths = vec![entry.path.clone()];
        }
        let text = paths
            .iter()
            .map(|path| {
                if full_path {
                    path.to_string_lossy().into_owned()
                } else {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_string_lossy().into_owned())
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.tab_mut().status_error = None;
        Action::CopyToClipboard(text)
    }

    fn start_clipboard(&mut self, cut: bool) {
        let paths = self.marked_or_selected_paths();
        if paths.is_empty() {
            return;
        }
        self.clipboard = Some(if cut {
            Clipboard::Move(paths)
        } else {
            Clipboard::Copy(paths)
        });
        self.clear_marks();
        self.tab_mut().status_error = None;
    }

    fn paste_clipboard(&mut self) {
        let Some(clipboard) = self.clipboard.clone() else {
            return;
        };
        let cwd = self.tab().cwd.clone();
        let sources = clipboard.paths().to_vec();
        if sources.is_empty() {
            return;
        }
        let kind = match clipboard {
            Clipboard::Copy(_) => OpKind::Copy {
                sources,
                dest_dir: cwd,
            },
            Clipboard::Move(_) => OpKind::Move {
                sources,
                dest_dir: cwd,
            },
        };
        self.clear_marks();
        self.start_operation(kind, PendingIntent::Paste);
    }

    fn submit_input(&mut self, purpose: InputPurpose, raw_value: &str) {
        let value = raw_value.trim();
        if value.is_empty() {
            match purpose {
                InputPurpose::Command | InputPurpose::SearchQuery => return,
                _ => {
                    self.tab_mut().status_error = Some("Name cannot be empty".to_string());
                    return;
                }
            }
        }
        match purpose {
            InputPurpose::NewEntry => {
                let (name, is_dir) = match value.strip_suffix('/') {
                    Some(stripped) => (stripped, true),
                    None => (value, false),
                };
                if name.is_empty() || name.contains('/') {
                    self.tab_mut().status_error = Some(format!("Invalid name: {raw_value}"));
                    return;
                }
                let target = self.tab().cwd.join(name);
                self.start_operation(
                    OpKind::Create {
                        path: target,
                        is_dir,
                    },
                    PendingIntent::Normal,
                );
            }
            InputPurpose::Rename { target, old_name } => {
                if value.contains('/') {
                    self.tab_mut().status_error = Some(format!("Invalid name: {raw_value}"));
                    return;
                }
                if value == old_name {
                    return;
                }
                let dest = target
                    .parent()
                    .map(|parent| parent.join(value))
                    .unwrap_or_else(|| self.tab().cwd.join(value));
                self.start_operation(
                    OpKind::Rename {
                        from: target,
                        to: dest,
                    },
                    PendingIntent::Normal,
                );
            }
            InputPurpose::Command => self.submit_command(value),
            InputPurpose::SearchQuery => {
                let root = self.tab().cwd.clone();
                let query = value.to_string();
                let Some(worker) = self.search_worker.as_ref() else {
                    return;
                };
                let generation = worker.request(&root, &query);
                let state = SearchPanelState::new(root, query, generation);
                self.push_view(View::Search(state));
            }
        }
    }

    fn submit_command(&mut self, value: &str) {
        let mut parts = value.split_whitespace();
        let Some(command) = parts.next() else {
            return;
        };
        let rest = parts.collect::<Vec<_>>().join(" ");
        match command {
            "cd" | "path" => {
                if rest.is_empty() {
                    let cwd = self.tab().cwd.display().to_string();
                    self.tab_mut().status_error = Some(format!("cwd: {cwd}"));
                    return;
                }
                let expanded = expand_tilde(&rest);
                let target = if Path::new(&expanded).is_absolute() {
                    PathBuf::from(expanded)
                } else {
                    self.tab().cwd.join(expanded)
                };
                self.load_dir(target, None);
            }
            _ => {
                self.tab_mut().status_error = Some(format!(
                    "Unknown command ':{command}' (try :cd <path> or :path <path>)"
                ));
            }
        }
    }

    fn confirm_delete(&mut self, paths: &[PathBuf], permanent: bool) {
        let clipboard_affected = self.clipboard.as_ref().is_some_and(|clipboard| {
            clipboard
                .paths()
                .iter()
                .any(|source| paths.iter().any(|path| source.starts_with(path)))
        });
        if clipboard_affected {
            self.clipboard = None;
        }
        self.clear_marks();
        let kind = if permanent {
            OpKind::DeletePermanent {
                paths: paths.to_vec(),
            }
        } else {
            OpKind::Trash {
                paths: paths.to_vec(),
                trash_root: self.trash_root.clone(),
            }
        };
        self.start_operation(kind, PendingIntent::Normal);
    }

    /// Reloads the current directory after external edits (e.g. `$EDITOR`).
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
        let desired = self.selected_entry().map(|entry| entry.name.clone());
        let (cwd, show_hidden, selected) = {
            let tab = self.tab();
            (tab.cwd.clone(), tab.show_hidden, tab.selected)
        };
        self.request_directory(cwd, show_hidden, desired, selected, show_hidden);
        true
    }

    /// Applies a streaming search update if it belongs to the open panel.
    pub fn apply_search_update(&mut self, update: SearchUpdate) -> bool {
        let Some(View::Search(state)) = self.views.last_mut() else {
            return false;
        };
        if update.generation != state.generation {
            return false;
        }
        state.results.extend(update.matches);
        state.truncated |= update.truncated;
        if update.done {
            state.done = true;
        }
        if let Some(error) = update.error {
            state.error = Some(error);
            state.done = true;
        }
        if state.selected >= state.results.len() {
            state.selected = state.results.len().saturating_sub(1);
        }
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
                    }
                    tab.all_entries = listing.entries;
                    tab.parent_entries = listing.parent_entries;
                    sort.apply(&mut tab.all_entries);
                    sort.apply(&mut tab.parent_entries);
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
                    self.update_watcher_roots();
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
                        self.request_directory(fallback, show_hidden, None, 0, show_hidden);
                        return true;
                    }
                }
                self.tabs[tab_idx].status_error =
                    Some(format!("{}: {message}", result.path.display()));
                true
            }
        }
    }

    fn reload_after_change(&mut self, select_name: Option<&str>) {
        let desired = select_name
            .map(str::to_string)
            .or_else(|| self.selected_entry().map(|entry| entry.name.clone()));
        if let Some(worker) = &self.worker {
            worker.invalidate_all();
        }
        if self.dir_worker.is_none() {
            return;
        }
        let (cwd, show_hidden, selected) = {
            let tab = self.tab();
            (tab.cwd.clone(), tab.show_hidden, tab.selected)
        };
        self.request_directory(cwd, show_hidden, desired, selected, show_hidden);
    }

    fn load_dir(&mut self, target: PathBuf, select_name: Option<&str>) -> bool {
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

    fn history_back(&mut self) -> bool {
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
        self.request_directory(entry.path, show_hidden, entry.selected_name, 0, show_hidden);
        let _ = current;
        true
    }

    fn history_forward(&mut self) -> bool {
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
        self.request_directory(entry.path, show_hidden, entry.selected_name, 0, show_hidden);
        true
    }

    fn request_directory(
        &mut self,
        path: PathBuf,
        show_hidden: bool,
        select_name: Option<String>,
        fallback_index: usize,
        previous_show_hidden: bool,
    ) -> u64 {
        let Some(worker) = self.dir_worker.as_ref() else {
            return self.dir_generation;
        };
        let tab_id = self.tab().id;
        let generation = worker.request(&path, show_hidden);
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
    fn request_preview(&mut self) {
        self.request_preview_with_force(false);
    }

    fn request_preview_force(&mut self) {
        self.tab_mut().preview_target = None;
        self.request_preview_with_force(true);
    }

    fn request_preview_with_force(&mut self, force: bool) {
        let target_entry = self.selected_entry().cloned();
        let target_path = target_entry.as_ref().map(|entry| entry.path.clone());
        if !force && target_path == self.tab().preview_target {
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
            tab.preview_kind = kind;
        }
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        match target_entry {
            Some(entry) => {
                let generation = worker.request_with_size(&entry, self.preview_image_size());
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

fn expand_tilde(value: &str) -> String {
    if value == "~" {
        return std::env::var("HOME").unwrap_or_else(|_| "~".to_string());
    }
    if let Some(rest) = value.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use ratatui::text::Line;

    use crate::preview::PreviewRegistry;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn settle(app: &mut AppState) {
        settle_with_conflict(app, None);
    }

    fn settle_with_conflict(app: &mut AppState, conflict_key: Option<KeyCode>) {
        let dir_rx = app
            .directory_results()
            .expect("directory worker should be available");
        let op_rx = app
            .operation_results()
            .expect("operation worker should be available");
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.is_loading_directory() || app.is_operation_active() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            crossbeam_channel::select! {
                recv(op_rx) -> message => {
                    let event = message.expect("operation event should arrive");
                    app.apply_op_event(event);
                    if matches!(app.modal, Some(ModalState::Conflict { .. }))
                        && let Some(code) = conflict_key
                    {
                        app.handle_key(key(code));
                    }
                }
                recv(dir_rx) -> message => {
                    let result = message.expect("directory snapshot should arrive");
                    app.apply_dir_result(result);
                }
                default(remaining) => panic!("timed out waiting for app to settle"),
            }
        }
    }

    fn settled_app(path: &Path) -> AppState {
        let mut app = AppState::new(path);
        settle(&mut app);
        app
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
        let mut app = settled_app(tmp.path());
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
        assert_eq!(app.cwd, crate::fs::normalize_path(tmp.path()));

        // Enter the first directory via `l`.
        app.select_first();
        app.handle_key(key(KeyCode::Char('l')));
        settle(&mut app);
        assert_eq!(
            app.cwd,
            crate::fs::normalize_path(&tmp.path().join("alpha"))
        );
        assert_eq!(app.entries.len(), 1);
        assert_eq!(app.entries[0].name, "nested.txt");

        // Parent column highlights the directory we are inside.
        let parent_selected = app.parent_selected().unwrap();
        assert_eq!(app.parent_entries[parent_selected].name, "alpha");

        // `h` returns to the parent and reselects "alpha".
        app.handle_key(key(KeyCode::Char('h')));
        settle(&mut app);
        assert_eq!(app.cwd, crate::fs::normalize_path(tmp.path()));
        assert_eq!(app.selected_entry().unwrap().name, "alpha");
    }

    #[test]
    fn selection_wraps_and_empty_dirs_are_safe() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("empty")).unwrap();
        let mut app = settled_app(tmp.path());
        app.select_last();
        app.select_next();
        assert_eq!(app.selected, 0);
        app.select_previous();
        assert_eq!(app.selected, 0);

        app.enter_selected();
        settle(&mut app);
        assert!(app.entries.is_empty());
        app.select_next();
        app.select_previous();
        app.select_last();
        assert_eq!(app.selected, 0);
        assert!(app.selected_entry().is_none());
    }

    #[test]
    fn root_has_no_parent_navigation() {
        let mut app = settled_app(Path::new("/"));
        assert_eq!(app.cwd, PathBuf::from("/"));
        assert!(!app.leave_to_parent());
        assert_eq!(app.cwd, PathBuf::from("/"));
    }

    #[test]
    fn hidden_toggle_preserves_selection() {
        let tmp = fixture();
        let mut app = settled_app(tmp.path());
        app.select_last(); // zeta.txt
        app.handle_key(key(KeyCode::Char('.')));
        settle(&mut app);
        assert!(app.show_hidden);
        assert!(app.entries.iter().any(|e| e.name == ".hidden"));
        assert_eq!(app.selected_entry().unwrap().name, "zeta.txt");
        app.handle_key(key(KeyCode::Char('.')));
        settle(&mut app);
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

        let mut app = settled_app(tmp.path());
        if !readable {
            let idx = app.entries.iter().position(|e| e.name == "denied").unwrap();
            app.selected = idx;
            assert!(app.enter_selected());
            settle(&mut app);
            assert_eq!(app.cwd, crate::fs::normalize_path(tmp.path()));
            assert!(app.status_error.is_some());
        }

        fs::set_permissions(&denied, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn quit_keys_return_quit() {
        let tmp = TempDir::new().unwrap();
        let mut app = settled_app(tmp.path());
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
        let mut app = settled_app(tmp.path());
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
        let mut app = settled_app(tmp.path());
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
        let mut app = settled_app(tmp.path());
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
        let mut app = settled_app(tmp.path());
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
        let mut app = settled_app(tmp.path());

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
        let mut app = settled_app(tmp.path());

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
        let mut app = settled_app(tmp.path());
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
        let mut app = settled_app(tmp.path());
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
        let mut app = settled_app(tmp.path());

        app.handle_key(key(KeyCode::Char('a')));
        assert!(matches!(app.modal, Some(ModalState::Input { .. })));
        type_text(&mut app, "new.txt");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert!(tmp.path().join("new.txt").is_file());
        assert_eq!(app.selected_entry().unwrap().name, "new.txt");
        assert!(app.modal.is_none());

        app.handle_key(key(KeyCode::Char('a')));
        type_text(&mut app, "subdir/");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert!(tmp.path().join("subdir").is_dir());
        assert_eq!(app.selected_entry().unwrap().name, "subdir");
    }

    #[test]
    fn rename_uses_prefilled_modal_and_ctrl_u_clear() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("old.txt"), b"x").unwrap();
        let mut app = settled_app(tmp.path());

        app.handle_key(key(KeyCode::Char('r')));
        match &app.modal {
            Some(ModalState::Input { value, .. }) => assert_eq!(value, "old.txt"),
            other => panic!("expected input modal, got {other:?}"),
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(&mut app, "new.txt");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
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
        let mut app = settled_app(tmp.path());

        // Copy file.txt into dest1.
        app.select_last();
        assert_eq!(app.selected_entry().unwrap().name, "file.txt");
        app.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(app.clipboard, Some(Clipboard::Copy(_))));
        app.select_first();
        app.handle_key(key(KeyCode::Char('l')));
        settle(&mut app);
        assert_eq!(
            app.cwd,
            crate::fs::normalize_path(&tmp.path().join("dest1"))
        );
        app.handle_key(key(KeyCode::Char('p')));
        settle(&mut app);
        assert!(tmp.path().join("dest1").join("file.txt").is_file());
        assert!(tmp.path().join("file.txt").is_file());
        assert!(app.clipboard.is_none());

        // Move file.txt into dest2.
        app.handle_key(key(KeyCode::Char('h')));
        settle(&mut app);
        app.select_last();
        assert_eq!(app.selected_entry().unwrap().name, "file.txt");
        app.handle_key(key(KeyCode::Char('d')));
        assert!(matches!(app.clipboard, Some(Clipboard::Move(_))));
        app.select_first();
        assert_eq!(app.selected_entry().unwrap().name, "dest1");
        app.select_next();
        assert_eq!(app.selected_entry().unwrap().name, "dest2");
        app.handle_key(key(KeyCode::Char('l')));
        settle(&mut app);
        app.handle_key(key(KeyCode::Char('p')));
        settle(&mut app);
        assert!(!tmp.path().join("file.txt").exists());
        assert!(tmp.path().join("dest2").join("file.txt").is_file());
    }

    #[test]
    fn delete_requires_confirmation() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("doomed.txt"), b"x").unwrap();
        let mut app = settled_app(tmp.path());
        app.set_trash_root(tmp.path().join(".kuro-trash"));

        app.handle_key(key(KeyCode::Char('D')));
        assert!(matches!(app.modal, Some(ModalState::ConfirmDelete { .. })));
        app.handle_key(key(KeyCode::Char('n')));
        assert!(app.modal.is_none());
        assert!(tmp.path().join("doomed.txt").exists());

        app.handle_key(key(KeyCode::Char('D')));
        app.handle_key(key(KeyCode::Char('y')));
        settle(&mut app);
        assert!(app.modal.is_none());
        assert!(!tmp.path().join("doomed.txt").exists());
        assert!(app.entries.is_empty());
        assert!(tmp.path().join(".kuro-trash").is_dir());
    }

    #[test]
    fn attached_worker_delivers_text_preview() {
        let tmp = fixture();
        let mut app = settled_app(tmp.path());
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
        let mut app = settled_app(tmp.path());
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

    #[test]
    fn fs_change_refreshes_listing_and_preserves_selection() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("alpha.txt"), b"a").unwrap();
        fs::write(tmp.path().join("beta.txt"), b"b").unwrap();
        let mut app = settled_app(tmp.path());
        app.select_next();
        assert_eq!(app.selected_entry().unwrap().name, "beta.txt");

        fs::write(tmp.path().join("gamma.txt"), b"c").unwrap();
        assert!(app.apply_fs_change(FsChange));
        settle(&mut app);
        assert_eq!(app.selected_entry().unwrap().name, "beta.txt");
        assert!(app.entries.iter().any(|entry| entry.name == "gamma.txt"));
    }

    #[test]
    fn read_only_directory_error_is_non_fatal() {
        let tmp = TempDir::new().unwrap();
        let read_only = tmp.path().join("read_only");
        fs::create_dir(&read_only).unwrap();
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();
        let probe = read_only.join("probe");
        let writable = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .is_ok();
        if let Ok(()) = fs::remove_file(&probe) {}

        if !writable {
            let mut app = settled_app(&read_only);
            app.handle_key(key(KeyCode::Char('a')));
            type_text(&mut app, "new.txt");
            app.handle_key(key(KeyCode::Enter));
            settle(&mut app);
            assert!(app.modal.is_none());
            assert!(app.status_error.is_some());
            assert!(app.entries.is_empty());
        }

        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn special_files_and_broken_symlinks_are_safe() {
        let tmp = TempDir::new().unwrap();
        let listener = std::os::unix::net::UnixListener::bind(tmp.path().join("sock")).unwrap();
        std::os::unix::fs::symlink("missing", tmp.path().join("broken.png")).unwrap();
        let mut app = settled_app(tmp.path());

        let sock_index = app
            .entries
            .iter()
            .position(|entry| entry.name == "sock")
            .unwrap();
        assert!(app.entries[sock_index].is_special);
        app.selected = sock_index;
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
        match &app.modal {
            Some(ModalState::Metadata { info, note }) => {
                assert_eq!(info.kind, FileKind::Special.label());
                assert!(note.contains("Special file"));
            }
            other => panic!("expected metadata modal, got {other:?}"),
        }
        app.handle_key(key(KeyCode::Esc));

        let broken_index = app
            .entries
            .iter()
            .position(|entry| entry.name == "broken.png")
            .unwrap();
        assert!(app.entries[broken_index].is_symlink);
        app.selected = broken_index;
        assert!(!app.enter_selected());
        drop(listener);
    }

    #[test]
    fn tabs_keep_independent_cwd_and_history() {
        let tmp = fixture();
        let mut app = settled_app(tmp.path());
        app.select_first(); // alpha
        assert!(app.enter_selected());
        settle(&mut app);
        let alpha_cwd = app.cwd.clone();

        app.handle_key(key(KeyCode::Char('t')));
        settle(&mut app);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active_tab, 1);
        assert_eq!(app.cwd, alpha_cwd);

        // Second tab navigates to the parent independently.
        app.handle_key(key(KeyCode::Char('h')));
        settle(&mut app);
        assert_eq!(app.cwd, crate::fs::normalize_path(tmp.path()));

        app.handle_key(key(KeyCode::Tab));
        settle(&mut app);
        assert_eq!(app.active_tab, 0);
        assert_eq!(app.cwd, alpha_cwd);

        // Back/forward history is per tab.
        app.handle_key(key(KeyCode::Char('[')));
        settle(&mut app);
        assert_eq!(app.cwd, crate::fs::normalize_path(tmp.path()));
        assert_eq!(app.selected_entry().unwrap().name, "alpha");
        app.handle_key(key(KeyCode::Char(']')));
        settle(&mut app);
        assert_eq!(app.cwd, alpha_cwd);

        assert_eq!(app.tabs.len(), 2);
        app.handle_key(key(KeyCode::Char('w')));
        settle(&mut app);
        assert_eq!(app.tabs.len(), 1);
    }

    #[test]
    fn history_back_and_forward_via_alt_arrows() {
        let tmp = fixture();
        let mut app = settled_app(tmp.path());
        app.select_first();
        assert!(app.enter_selected());
        settle(&mut app);
        let alpha_cwd = app.cwd.clone();
        let root = crate::fs::normalize_path(tmp.path());

        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
        settle(&mut app);
        assert_eq!(app.cwd, root);
        assert_eq!(app.selected_entry().unwrap().name, "alpha");

        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        settle(&mut app);
        assert_eq!(app.cwd, alpha_cwd);
    }

    #[test]
    fn command_cd_navigates_relative_and_absolute() {
        let tmp = fixture();
        let mut app = settled_app(tmp.path());
        let root = crate::fs::normalize_path(tmp.path());

        app.handle_key(key(KeyCode::Char(':')));
        assert!(matches!(
            app.modal,
            Some(ModalState::Input {
                purpose: InputPurpose::Command,
                ..
            })
        ));
        type_text(&mut app, "cd alpha");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert_eq!(
            app.cwd,
            crate::fs::normalize_path(&tmp.path().join("alpha"))
        );

        app.handle_key(key(KeyCode::Char(':')));
        type_text(&mut app, &format!("path {}", root.display()));
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert_eq!(app.cwd, root);
    }

    #[test]
    fn incremental_filter_narrows_entries_and_esc_restores() {
        let tmp = fixture();
        let mut app = settled_app(tmp.path());
        assert_eq!(app.entries.len(), 3);

        app.handle_key(key(KeyCode::Char('/')));
        assert!(app.filter_input.is_some());
        type_text(&mut app, "al");
        assert_eq!(app.filter.as_deref(), Some("al"));
        assert_eq!(app.entries.len(), 1);
        assert_eq!(app.entries[0].name, "alpha");

        app.handle_key(key(KeyCode::Enter));
        assert!(app.filter_input.is_none());
        assert_eq!(app.filter.as_deref(), Some("al"));
        assert_eq!(app.entries.len(), 1);

        app.handle_key(key(KeyCode::Esc));
        assert!(app.filter.is_none());
        assert_eq!(app.entries.len(), 3);
    }

    #[test]
    fn filter_next_previous_selection_works() {
        let tmp = fixture();
        let mut app = settled_app(tmp.path());
        app.handle_key(key(KeyCode::Char('/')));
        type_text(&mut app, "a");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.entries.len(), 3);
        app.select_first();
        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(app.selected, 1);
        app.handle_key(key(KeyCode::Char('N')));
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn marks_range_and_batch_helpers() {
        let tmp = fixture();
        let mut app = settled_app(tmp.path());
        let alpha = app.entries[0].path.clone();
        let beta = app.entries[1].path.clone();

        app.select_first();
        app.handle_key(key(KeyCode::Char(' ')));
        assert!(app.marks.contains(&alpha));
        assert_eq!(app.marks.len(), 1);

        app.handle_key(key(KeyCode::Char('V')));
        app.handle_key(key(KeyCode::Char('j')));
        assert!(app.marks.contains(&alpha));
        assert!(app.marks.contains(&beta));
        assert_eq!(app.marks.len(), 2);
        app.handle_key(key(KeyCode::Char('V')));
        assert_eq!(app.marks.len(), 2);

        app.handle_key(key(KeyCode::Char(' ')));
        assert!(!app.marks.contains(&beta));
        assert_eq!(app.marks.len(), 1);

        app.handle_key(key(KeyCode::Char('A')));
        assert_eq!(app.marks.len(), 3);
        app.handle_key(key(KeyCode::Char('I')));
        assert!(app.marks.is_empty());
        app.handle_key(key(KeyCode::Char('C')));
        assert!(app.marks.is_empty());
    }

    #[test]
    fn batch_delete_consumes_marks() {
        let tmp = TempDir::new().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(tmp.path().join(name), b"x").unwrap();
        }
        let mut app = settled_app(tmp.path());
        app.set_trash_root(tmp.path().join(".kuro-trash"));
        app.handle_key(key(KeyCode::Char('A')));
        assert_eq!(app.marks.len(), 3);
        app.handle_key(key(KeyCode::Char('D')));
        match &app.modal {
            Some(ModalState::ConfirmDelete { paths, .. }) => assert_eq!(paths.len(), 3),
            other => panic!("expected delete confirmation, got {other:?}"),
        }
        app.handle_key(key(KeyCode::Char('y')));
        settle(&mut app);
        assert!(app.entries.is_empty());
        assert!(app.marks.is_empty());
        for name in ["a.txt", "b.txt", "c.txt"] {
            assert!(!tmp.path().join(name).exists());
        }
    }

    #[test]
    fn batch_clipboard_copies_marked_entries() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.txt"), b"a").unwrap();
        fs::write(tmp.path().join("b.txt"), b"b").unwrap();
        fs::create_dir(tmp.path().join("dest")).unwrap();
        let mut app = settled_app(tmp.path());

        let a = app
            .entries
            .iter()
            .position(|entry| entry.name == "a.txt")
            .unwrap();
        app.selected = a;
        app.handle_key(key(KeyCode::Char(' ')));
        let b = app
            .entries
            .iter()
            .position(|entry| entry.name == "b.txt")
            .unwrap();
        app.selected = b;
        app.handle_key(key(KeyCode::Char(' ')));
        assert_eq!(app.marks.len(), 2);

        app.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(&app.clipboard, Some(Clipboard::Copy(paths)) if paths.len() == 2));
        assert!(app.marks.is_empty());

        let dest = app
            .entries
            .iter()
            .position(|entry| entry.name == "dest")
            .unwrap();
        app.selected = dest;
        assert!(app.enter_selected());
        settle(&mut app);
        app.handle_key(key(KeyCode::Char('p')));
        settle(&mut app);
        assert!(tmp.path().join("dest/a.txt").is_file());
        assert!(tmp.path().join("dest/b.txt").is_file());
    }

    #[test]
    fn sort_keys_cycle_and_reverse_applies() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.zip"), b"1").unwrap();
        fs::write(tmp.path().join("b.rs"), b"333").unwrap();
        fs::write(tmp.path().join("c.txt"), b"22").unwrap();
        let mut app = settled_app(tmp.path());
        let names = |app: &AppState| -> Vec<String> {
            app.entries.iter().map(|entry| entry.name.clone()).collect()
        };
        assert_eq!(names(&app), vec!["a.zip", "b.rs", "c.txt"]);

        app.handle_key(key(KeyCode::Char('S')));
        assert_eq!(names(&app), vec!["c.txt", "b.rs", "a.zip"]);

        app.handle_key(key(KeyCode::Char('s')));
        assert_eq!(app.sort.key, crate::fs::SortKey::Size);
        assert!(app.sort.reverse);
        assert_eq!(names(&app), vec!["b.rs", "c.txt", "a.zip"]);

        app.handle_key(key(KeyCode::Char('S')));
        assert_eq!(names(&app), vec!["a.zip", "c.txt", "b.rs"]);

        app.handle_key(key(KeyCode::Char('o')));
        assert!(!app.sort.dirs_first);
    }

    #[test]
    fn help_overlay_opens_and_any_key_closes() {
        let tmp = TempDir::new().unwrap();
        let mut app = settled_app(tmp.path());
        app.handle_key(key(KeyCode::Char('?')));
        assert!(matches!(app.views.last(), Some(View::Help)));
        app.handle_key(key(KeyCode::Char('x')));
        assert!(app.is_browsing());
    }

    #[test]
    fn recursive_search_streams_results_and_jumps() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("sub/needle_target.txt"), b"x").unwrap();
        let mut app = settled_app(tmp.path());

        app.handle_key(key(KeyCode::Char('f')));
        type_text(&mut app, "needle");
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.views.last(), Some(View::Search(_))));

        let rx = app.search_results().expect("search worker available");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let update = rx
                .recv_timeout(remaining)
                .expect("search update should arrive");
            let applied = app.apply_search_update(update);
            if applied
                && let Some(View::Search(state)) = app.views.last()
                && state.done
            {
                assert_eq!(state.results.len(), 1);
                break;
            }
        }

        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert_eq!(app.cwd, crate::fs::normalize_path(&tmp.path().join("sub")));
        assert_eq!(app.selected_entry().unwrap().name, "needle_target.txt");
    }

    #[test]
    fn mouse_click_double_click_and_wheel_scroll() {
        let tmp = fixture();
        let mut app = settled_app(tmp.path());
        app.set_terminal_size(120, 30);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('M'))),
            Action::SetMouseCapture(true)
        );
        assert!(app.mouse_enabled);

        let area = Rect::new(0, 0, 120, 30);
        let inner = ui::current_list_inner(area, 1);
        let second_row = inner.y + 1;
        let click = |kind| MouseEvent {
            kind,
            column: inner.x,
            row: second_row,
            modifiers: KeyModifiers::NONE,
        };

        app.handle_mouse(click(MouseEventKind::Down(MouseButton::Left)));
        assert_eq!(app.selected, 1);
        assert_eq!(app.selected_entry().unwrap().name, "beta");

        // Double click within the threshold enters the directory.
        app.handle_mouse(click(MouseEventKind::Down(MouseButton::Left)));
        settle(&mut app);
        assert_eq!(app.cwd, crate::fs::normalize_path(&tmp.path().join("beta")));

        app.handle_key(key(KeyCode::Char('h')));
        settle(&mut app);
        assert_eq!(app.selected_entry().unwrap().name, "beta");
        let before = app.selected;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: inner.x,
            row: inner.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.selected, (before + 1) % app.entries.len());
    }

    fn pump_until_conflict(app: &mut AppState) -> (PathBuf, PathBuf) {
        let dir_rx = app
            .directory_results()
            .expect("directory worker should be available");
        let op_rx = app
            .operation_results()
            .expect("operation worker should be available");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(ModalState::Conflict { source, dest }) = app.modal.clone() {
                return (source, dest);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            crossbeam_channel::select! {
                recv(op_rx) -> message => {
                    let event = message.expect("operation event should arrive");
                    app.apply_op_event(event);
                }
                recv(dir_rx) -> message => {
                    let result = message.expect("directory snapshot should arrive");
                    app.apply_dir_result(result);
                }
                default(remaining) => panic!("timed out waiting for conflict modal"),
            }
        }
    }

    fn find_index(app: &AppState, name: &str) -> usize {
        app.entries
            .iter()
            .position(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("entry {name} not found"))
    }

    #[test]
    fn trash_move_supports_undo_and_redo() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("doomed.txt");
        fs::write(&file, b"data").unwrap();
        let mut app = settled_app(tmp.path());
        app.set_trash_root(tmp.path().join(".kuro-trash"));

        app.handle_key(key(KeyCode::Char('D')));
        app.handle_key(key(KeyCode::Char('y')));
        settle(&mut app);
        assert!(!file.exists());
        assert!(app.entries.is_empty());
        assert!(tmp.path().join(".kuro-trash/files").is_dir());

        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert_eq!(fs::read(&file).unwrap(), b"data");
        assert_eq!(app.selected_entry().unwrap().name, "doomed.txt");
        assert!(app.status_message.as_deref().unwrap().contains("Undone"));

        app.handle_key(key(KeyCode::Char('U')));
        settle(&mut app);
        assert!(!file.exists());
        assert!(app.entries.is_empty());
        assert!(app.status_message.as_deref().unwrap().contains("Redone"));

        // A second undo uses the updated trash record from the redo.
        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert!(file.exists());
    }

    #[test]
    fn permanent_delete_requires_shift_confirm_and_is_not_undoable() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("gone.txt"), b"x").unwrap();
        let mut app = settled_app(tmp.path());
        app.set_trash_root(tmp.path().join(".kuro-trash"));

        app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT));
        assert!(matches!(
            app.modal,
            Some(ModalState::ConfirmDelete {
                permanent: true,
                ..
            })
        ));
        app.handle_key(key(KeyCode::Char('y')));
        settle(&mut app);
        assert!(!tmp.path().join("gone.txt").exists());
        assert!(!tmp.path().join(".kuro-trash").exists());

        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert!(!tmp.path().join("gone.txt").exists());
        assert_eq!(app.status_message.as_deref(), Some("Nothing to undo"));
    }

    #[test]
    fn undo_redo_create_and_rename() {
        let tmp = TempDir::new().unwrap();
        let mut app = settled_app(tmp.path());

        app.handle_key(key(KeyCode::Char('a')));
        type_text(&mut app, "new.txt");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert!(tmp.path().join("new.txt").is_file());

        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert!(!tmp.path().join("new.txt").exists());
        app.handle_key(key(KeyCode::Char('U')));
        settle(&mut app);
        assert!(tmp.path().join("new.txt").is_file());

        app.handle_key(key(KeyCode::Char('r')));
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(&mut app, "renamed.txt");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert!(tmp.path().join("renamed.txt").is_file());
        assert!(!tmp.path().join("new.txt").exists());

        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert!(tmp.path().join("new.txt").is_file());
        assert!(!tmp.path().join("renamed.txt").exists());
        app.handle_key(key(KeyCode::Char('U')));
        settle(&mut app);
        assert!(tmp.path().join("renamed.txt").is_file());
    }

    #[test]
    fn copy_conflict_modal_apply_all_overwrite() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.txt"), b"new-a").unwrap();
        fs::write(tmp.path().join("b.txt"), b"new-b").unwrap();
        fs::create_dir(tmp.path().join("dest")).unwrap();
        fs::write(tmp.path().join("dest/a.txt"), b"old-a").unwrap();
        fs::write(tmp.path().join("dest/b.txt"), b"old-b").unwrap();
        let mut app = settled_app(tmp.path());

        let a = find_index(&app, "a.txt");
        app.selected = a;
        app.handle_key(key(KeyCode::Char(' ')));
        let b = find_index(&app, "b.txt");
        app.selected = b;
        app.handle_key(key(KeyCode::Char(' ')));
        app.handle_key(key(KeyCode::Char('y')));

        let dest_index = find_index(&app, "dest");
        app.selected = dest_index;
        assert!(app.enter_selected());
        settle(&mut app);
        app.handle_key(key(KeyCode::Char('p')));

        let (source, dest) = pump_until_conflict(&mut app);
        assert_eq!(source.file_name().unwrap(), "a.txt");
        assert_eq!(dest.parent().unwrap(), app.cwd.as_path());
        // Apply-to-all overwrite.
        app.handle_key(key(KeyCode::Char('O')));
        settle(&mut app);
        assert_eq!(fs::read(tmp.path().join("dest/a.txt")).unwrap(), b"new-a");
        assert_eq!(fs::read(tmp.path().join("dest/b.txt")).unwrap(), b"new-b");
        assert!(app.clipboard.is_none());
    }

    #[test]
    fn conflict_rename_and_skip_choices() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.txt"), b"new").unwrap();
        fs::create_dir(tmp.path().join("dest")).unwrap();
        fs::write(tmp.path().join("dest/a.txt"), b"old").unwrap();
        let mut app = settled_app(tmp.path());
        let a = find_index(&app, "a.txt");
        app.selected = a;
        app.handle_key(key(KeyCode::Char('y')));
        let dest_index = find_index(&app, "dest");
        app.selected = dest_index;
        assert!(app.enter_selected());
        settle(&mut app);
        app.handle_key(key(KeyCode::Char('p')));
        pump_until_conflict(&mut app);
        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app);
        assert_eq!(fs::read(tmp.path().join("dest/a.txt")).unwrap(), b"old");
        assert_eq!(fs::read(tmp.path().join("dest/a_1.txt")).unwrap(), b"new");

        // Next copy conflict skipped leaves destination untouched.
        app.handle_key(key(KeyCode::Char('h')));
        settle(&mut app);
        let a = find_index(&app, "a.txt");
        app.selected = a;
        app.handle_key(key(KeyCode::Char('y')));
        let dest_index = find_index(&app, "dest");
        app.selected = dest_index;
        assert!(app.enter_selected());
        settle(&mut app);
        // Remove a_1 so only a.txt conflicts, then paste.
        fs::remove_file(tmp.path().join("dest/a_1.txt")).unwrap();
        app.handle_key(key(KeyCode::Char('p')));
        pump_until_conflict(&mut app);
        app.handle_key(key(KeyCode::Char('s')));
        settle(&mut app);
        assert_eq!(fs::read(tmp.path().join("dest/a.txt")).unwrap(), b"old");
        assert!(!tmp.path().join("dest/a_1.txt").exists());
        assert!(app.clipboard.is_some());
    }

    #[test]
    fn cancel_during_conflict_leaves_destination_untouched() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.txt"), b"new").unwrap();
        fs::create_dir(tmp.path().join("dest")).unwrap();
        fs::write(tmp.path().join("dest/a.txt"), b"old").unwrap();
        let mut app = settled_app(tmp.path());
        let a = find_index(&app, "a.txt");
        app.selected = a;
        app.handle_key(key(KeyCode::Char('y')));
        let dest_index = find_index(&app, "dest");
        app.selected = dest_index;
        assert!(app.enter_selected());
        settle(&mut app);
        app.handle_key(key(KeyCode::Char('p')));
        pump_until_conflict(&mut app);
        app.handle_key(key(KeyCode::Esc));
        settle(&mut app);
        assert_eq!(fs::read(tmp.path().join("dest/a.txt")).unwrap(), b"old");
        assert!(app.status_message.as_deref().unwrap().contains("cancel"));
    }

    #[test]
    fn batch_rename_modal_live_preview_and_undo_redo() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.txt"), b"A").unwrap();
        fs::write(tmp.path().join("b.txt"), b"B").unwrap();
        let mut app = settled_app(tmp.path());
        app.handle_key(key(KeyCode::Char('A')));
        app.handle_key(key(KeyCode::Char('B')));
        match &app.modal {
            Some(ModalState::BatchRename { preview, error, .. }) => {
                assert!(error.is_none());
                assert!(preview.is_empty());
            }
            other => panic!("expected batch rename modal, got {other:?}"),
        }
        type_text(&mut app, "item_{n}{ext}");
        match &app.modal {
            Some(ModalState::BatchRename { preview, error, .. }) => {
                assert!(error.is_none(), "{error:?}");
                assert!(preview.iter().any(|line| line == "a.txt -> item_1.txt"));
                assert!(preview.iter().any(|line| line == "b.txt -> item_2.txt"));
            }
            other => panic!("expected batch rename modal, got {other:?}"),
        }
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert!(!tmp.path().join("a.txt").exists());
        assert_eq!(fs::read(tmp.path().join("item_1.txt")).unwrap(), b"A");
        assert_eq!(fs::read(tmp.path().join("item_2.txt")).unwrap(), b"B");

        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert!(tmp.path().join("a.txt").is_file());
        assert!(tmp.path().join("b.txt").is_file());
        assert!(!tmp.path().join("item_1.txt").exists());
        app.handle_key(key(KeyCode::Char('U')));
        settle(&mut app);
        assert!(tmp.path().join("item_1.txt").is_file());
        assert!(!tmp.path().join("a.txt").exists());
    }

    #[test]
    fn batch_rename_modal_blocks_invalid_expression() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.txt"), b"A").unwrap();
        let mut app = settled_app(tmp.path());
        app.handle_key(key(KeyCode::Char('A')));
        app.handle_key(key(KeyCode::Char('B')));
        type_text(&mut app, "bad/{name}");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert!(matches!(app.modal, Some(ModalState::BatchRename { .. })));
        assert!(tmp.path().join("a.txt").is_file());
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
    }

    #[test]
    fn permissions_modal_changes_chmod_and_undo_redo() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("secret.txt");
        fs::write(&file, b"x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let mut app = settled_app(tmp.path());

        app.handle_key(key(KeyCode::Char('P')));
        match &app.modal {
            Some(ModalState::Permissions { value, error, .. }) => {
                assert_eq!(value, "0644");
                assert!(error.is_none());
            }
            other => panic!("expected permissions modal, got {other:?}"),
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(&mut app, "600");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert_eq!(
            fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert_eq!(
            fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o777,
            0o644
        );
        app.handle_key(key(KeyCode::Char('U')));
        settle(&mut app);
        assert_eq!(
            fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn symlink_modal_creates_and_undoes_link() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("target.txt"), b"data").unwrap();
        let mut app = settled_app(tmp.path());
        let link = tmp.path().join("link");

        app.handle_key(key(KeyCode::Char('L')));
        type_text(&mut app, "target.txt");
        app.handle_key(key(KeyCode::Tab));
        type_text(&mut app, "link");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("target.txt"));

        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert!(fs::symlink_metadata(&link).is_err());
        app.handle_key(key(KeyCode::Char('U')));
        settle(&mut app);
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn touch_updates_modified_time() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("old.txt");
        fs::write(&file, b"x").unwrap();
        let handle = fs::OpenOptions::new().write(true).open(&file).unwrap();
        handle
            .set_times(fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
            .unwrap();
        drop(handle);
        assert_eq!(
            fs::metadata(&file).unwrap().modified().unwrap(),
            std::time::UNIX_EPOCH
        );

        let mut app = settled_app(tmp.path());
        app.handle_key(key(KeyCode::Char('T')));
        settle(&mut app);
        assert!(fs::metadata(&file).unwrap().modified().unwrap() > std::time::UNIX_EPOCH);
    }

    #[test]
    fn duplicate_entry_creates_unique_copy_with_undo_redo() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.txt"), b"data").unwrap();
        let mut app = settled_app(tmp.path());
        app.handle_key(key(KeyCode::Char('c')));
        settle(&mut app);
        assert_eq!(fs::read(tmp.path().join("a_1.txt")).unwrap(), b"data");
        assert_eq!(app.selected_entry().unwrap().name, "a_1.txt");

        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert!(!tmp.path().join("a_1.txt").exists());
        app.handle_key(key(KeyCode::Char('U')));
        settle(&mut app);
        assert!(tmp.path().join("a_1.txt").exists());
    }

    #[test]
    fn copy_path_and_name_actions_for_osc52() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.txt"), b"x").unwrap();
        let mut app = settled_app(tmp.path());
        app.select_first();
        let full_path = app.selected_entry().unwrap().path.clone();
        assert_eq!(
            app.handle_key(key(KeyCode::Char('Y'))),
            Action::CopyToClipboard(full_path.to_string_lossy().into_owned())
        );
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT)),
            Action::CopyToClipboard("a.txt".to_string())
        );
    }

    #[test]
    fn move_paste_supports_undo_redo() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("moved.txt"), b"data").unwrap();
        fs::create_dir(tmp.path().join("dest")).unwrap();
        let mut app = settled_app(tmp.path());

        let file_index = find_index(&app, "moved.txt");
        app.selected = file_index;
        app.handle_key(key(KeyCode::Char('d')));
        let dest_index = find_index(&app, "dest");
        app.selected = dest_index;
        assert!(app.enter_selected());
        settle(&mut app);
        app.handle_key(key(KeyCode::Char('p')));
        settle(&mut app);
        assert!(!tmp.path().join("moved.txt").exists());
        assert!(tmp.path().join("dest/moved.txt").is_file());

        app.handle_key(key(KeyCode::Char('u')));
        settle(&mut app);
        assert!(tmp.path().join("moved.txt").is_file());
        assert!(!tmp.path().join("dest/moved.txt").exists());
        app.handle_key(key(KeyCode::Char('U')));
        settle(&mut app);
        assert!(!tmp.path().join("moved.txt").exists());
        assert!(tmp.path().join("dest/moved.txt").is_file());
    }
}
