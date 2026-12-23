//! Application state, tabs, navigation history, marks, key dispatch, and
//! mouse handling.

pub mod command;
mod modal;
mod ops;
mod session;
#[cfg(test)]
mod tests;
mod views;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Rect, Size};

use crate::config::{
    ActionId, CommandSpec, CompiledAction, Config, ExternalHandlers, HandlerRegistry, KeyMap,
};
use crate::fs::content_search::{ContentSearchUpdate, ContentSearchWorker};
use crate::fs::dir::{DirResult, DirectoryWorker};
use crate::fs::git::{GitResult, GitStatus, GitWorker};
use crate::fs::op_worker::{JournalOp, OpEvent, OperationWorker};
use crate::fs::ops::OpProgress;
use crate::fs::search::{SearchUpdate, SearchWorker};
use crate::fs::watcher::{FsChange, FsWatcher};
use crate::fs::{FileEntry, SortConfig, matches_filter};
use crate::open::{self, FileKind};
use crate::preview::PreviewContent;
use crate::preview::archive_worker::{ArchiveResult, ArchiveWorker};
use crate::preview::image;
use crate::preview::worker::PreviewWorker;
use crate::ui;
use crate::ui::modal::{InputPurpose, ModalState};
use crate::ui::theme::Theme;
use crate::viewer::View;

/// What the main loop should do after a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Continue,
    Quit,
    OpenEditor(PathBuf),
    OpenEditorAt {
        path: PathBuf,
        line: usize,
    },
    RunExecutable(PathBuf),
    SetMouseCapture(bool),
    CopyToClipboard(String),
    RunCommand(CommandSpec),
    RunCommandWithPaths0 {
        template: CommandSpec,
        entry: PathBuf,
        selected: Vec<PathBuf>,
    },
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

/// Extracts the page count embedded in the PDF preview summary header.
fn preview_pdf_page_count(content: &PreviewContent) -> Option<u32> {
    let PreviewContent::Text { lines, .. } = content else {
        return None;
    };
    let first = lines.first()?;
    let text: String = first
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    let rest = text.split("PDF — ").nth(1)?;
    rest.split(" page(s)").next()?.trim().parse::<u32>().ok()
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
    /// Zero-based page requested for paged previews (PDF).
    pub preview_pdf_page: u16,
    /// Known page count for the selected PDF preview, if reported yet.
    pub preview_pdf_page_count: Option<u32>,
    pub preview_target: Option<PathBuf>,
    pub preview_kind: FileKind,
    pub preview_mime: Option<String>,
    pub history: NavHistory,
    pub filter: Option<String>,
    pub filter_input: Option<String>,
    pub marks: HashSet<PathBuf>,
    /// Latest git status snapshot for `cwd`, keyed by absolute path.
    pub git_status: HashMap<PathBuf, GitStatus>,
    /// True once a git status scan has completed for `cwd`.
    pub git_status_loaded: bool,
    /// Whether the preview pane prefers a compact git diff while enabled.
    pub diff_preview: bool,
    /// Selection to apply the first time this tab loads its directory.
    startup_select: Option<String>,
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
            preview_pdf_page: 0,
            preview_pdf_page_count: None,
            preview_target: None,
            preview_kind: FileKind::Unsupported,
            preview_mime: None,
            history: NavHistory::default(),
            filter: None,
            filter_input: None,
            marks: HashSet::new(),
            git_status: HashMap::new(),
            git_status_loaded: false,
            diff_preview: false,
            startup_select: None,
            range: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(id: u64, start: &Path, show_hidden: bool) -> Self {
        Self::new(id, start, show_hidden)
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

#[derive(Debug, Clone)]
struct CommandCompletionCycle {
    candidates: Vec<String>,
    index: usize,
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
    pub config: Config,
    pub keymap: KeyMap,
    pub custom_actions: Vec<CompiledAction>,
    pub handlers: HandlerRegistry,
    pub external_handlers: ExternalHandlers,
    pub theme: Theme,
    pub show_parent_pane: bool,
    pub show_preview_pane: bool,
    pub preview_text_cap: usize,
    pub views: Vec<View>,
    pub status_message: Option<String>,
    pub config_error: Option<String>,
    pub active_operation: Option<ActiveOperation>,
    trash_root: Option<PathBuf>,
    editor: Option<String>,
    session_path: Option<PathBuf>,
    theme_override: Option<String>,
    needs_clear: bool,
    worker: Option<PreviewWorker>,
    archive_worker: Option<ArchiveWorker>,
    dir_worker: Option<DirectoryWorker>,
    git_worker: Option<GitWorker>,
    search_worker: Option<SearchWorker>,
    content_search_worker: Option<ContentSearchWorker>,
    op_worker: Option<OperationWorker>,
    pending_op: Option<PendingOp>,
    undo_stack: Vec<JournalOp>,
    redo_stack: Vec<JournalOp>,
    journal_path: Option<PathBuf>,
    dir_generation: u64,
    pending_dir: Option<PendingDir>,
    startup_generation: Option<u64>,
    startup_fallback: Option<PathBuf>,
    watcher: Option<FsWatcher>,
    watched_roots: Option<(PathBuf, Option<PathBuf>)>,
    next_tab_id: u64,
    last_click: Option<(Instant, usize)>,
    command_history: Vec<String>,
    command_history_index: Option<usize>,
    command_history_draft: String,
    command_completion: Option<CommandCompletionCycle>,
    command_preview_cache: Option<(PathBuf, String, Vec<String>)>,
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
    /// Creates state rooted at `start` using default configuration.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(start: &Path) -> Self {
        Self::new_with_config(start, Config::default())
    }

    /// Creates state rooted at `start` applying the supplied configuration.
    pub fn new_with_config(start: &Path, config: Config) -> Self {
        Self::new_with_targets(&[(start.to_path_buf(), None)], config)
    }

    /// Creates state from one or more startup targets. The first target is
    /// loaded into the active tab; additional targets open in their own tabs
    /// (loaded when first shown).
    pub fn new_with_targets(targets: &[(PathBuf, Option<String>)], config: Config) -> Self {
        Self::new_with_targets_and_restore(targets, config, false)
    }

    /// Creates state and optionally forces session restoration (used by the
    /// `--restore` CLI flag even when `[session] restore` is false).
    pub fn new_with_targets_and_restore(
        targets: &[(PathBuf, Option<String>)],
        config: Config,
        force_restore: bool,
    ) -> Self {
        let default_start = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let (start, start_select) = targets.first().cloned().unwrap_or((default_start, None));
        let dir_worker = DirectoryWorker::spawn_with_follow_symlinks(config.follow_symlinks);
        let git_worker = GitWorker::spawn();
        let search_worker = SearchWorker::spawn();
        let content_search_worker = ContentSearchWorker::spawn();
        let op_worker = OperationWorker::spawn();
        let hidden = config.hidden_files;
        let diff_preview = config.git.diff_preview;
        let tab_count = config.layout.tabs.clamp(1, 8);
        let mut tabs: Vec<TabState> = (0..tab_count)
            .map(|index| TabState::new(index as u64 + 1, &start, hidden))
            .collect();
        for (dir, select) in targets.iter().skip(1) {
            let id = tabs.len() as u64 + 1;
            let mut tab = TabState::new(id, dir, hidden);
            tab.startup_select = select.clone();
            tabs.push(tab);
        }
        for tab in &mut tabs {
            tab.diff_preview = diff_preview;
        }
        let sort = config.sort_config().unwrap_or_default();
        let custom_actions = config.compiled_actions().unwrap_or_default();
        let keymap = KeyMap::from_config_with_actions(&config.keybindings, &custom_actions)
            .unwrap_or_default();
        let handlers = config.handlers().unwrap_or_default();
        let external_handlers = config.external_handlers().unwrap_or_default();
        let theme = config.theme().unwrap_or_default();
        let mouse_enabled = config.mouse.unwrap_or_else(|| env_flag("KURO_MOUSE"));
        let show_parent_pane = config.layout.parent;
        let show_preview_pane = config.layout.preview;
        let preview_text_cap = config.preview.text_max_bytes;
        let next_tab_id = tabs.len() as u64 + 1;
        let mut app = Self {
            tabs,
            active_tab: 0,
            terminal_width: 80,
            terminal_height: 24,
            modal: None,
            clipboard: None,
            sort,
            mouse_enabled,
            config,
            keymap,
            custom_actions,
            handlers,
            external_handlers,
            theme,
            show_parent_pane,
            show_preview_pane,
            preview_text_cap,
            views: vec![View::Browse],
            status_message: None,
            config_error: None,
            active_operation: None,
            trash_root: None,
            editor: None,
            session_path: None,
            theme_override: None,
            needs_clear: false,
            worker: None,
            archive_worker: None,
            dir_worker: Some(dir_worker),
            git_worker: Some(git_worker),
            search_worker: Some(search_worker),
            content_search_worker: Some(content_search_worker),
            op_worker: Some(op_worker),
            pending_op: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            journal_path: None,
            dir_generation: 0,
            pending_dir: None,
            startup_generation: None,
            startup_fallback: std::env::current_dir().ok(),
            watcher: None,
            watched_roots: None,
            next_tab_id,
            last_click: None,
            command_history: Vec::new(),
            command_history_index: None,
            command_history_draft: String::new(),
            command_completion: None,
            command_preview_cache: None,
        };
        let generation = app.request_directory(start, hidden, start_select, 0, hidden);
        app.startup_generation = Some(generation);
        app.load_persisted_journal();
        if force_restore || app.config.session.restore {
            let path = app.resolved_session_path();
            match path {
                Ok(path) => {
                    if let Err(err) = app.restore_session_from_file(&path) {
                        app.tab_mut().status_error = Some(format!("session: {err}"));
                    }
                }
                Err(err) => {
                    app.tab_mut().status_error = Some(format!("session: {err}"));
                }
            }
        }
        app
    }

    pub fn tab(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }

    pub fn tab_mut(&mut self) -> &mut TabState {
        let index = self.active_tab;
        &mut self.tabs[index]
    }

    /// True while a directory snapshot request is outstanding.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_loading_directory(&self) -> bool {
        self.pending_dir.is_some()
    }

    /// Channel on which archive worker results arrive.
    pub fn archive_results(&self) -> Option<Receiver<ArchiveResult>> {
        self.archive_worker
            .as_ref()
            .map(|worker| worker.results().clone())
    }

    /// Channel on which directory snapshots arrive.
    pub fn directory_results(&self) -> Option<Receiver<DirResult>> {
        self.dir_worker
            .as_ref()
            .map(|worker| worker.results().clone())
    }

    /// Channel on which git status snapshots arrive.
    pub fn git_results(&self) -> Option<Receiver<GitResult>> {
        self.git_worker
            .as_ref()
            .map(|worker| worker.results().clone())
    }

    /// Channel on which streaming search updates arrive.
    pub fn search_results(&self) -> Option<Receiver<SearchUpdate>> {
        self.search_worker
            .as_ref()
            .map(|worker| worker.results().clone())
    }

    /// Channel on which streaming content-search updates arrive.
    pub fn content_search_results(&self) -> Option<Receiver<ContentSearchUpdate>> {
        self.content_search_worker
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

    /// Overrides the persistent journal file path and reloads it when journal
    /// persistence is enabled.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_journal_path(&mut self, path: PathBuf) {
        self.journal_path = Some(path);
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.load_persisted_journal();
    }

    fn resolved_journal_path(&self) -> Option<PathBuf> {
        self.journal_path
            .clone()
            .or_else(|| crate::state::journal_path().ok())
    }

    fn load_persisted_journal(&mut self) {
        if !self.config.history.persist_journal {
            return;
        }
        let Some(path) = self.resolved_journal_path() else {
            return;
        };
        match crate::fs::journal::load_journal(&path) {
            Ok(ops) => {
                self.undo_stack = ops;
                self.redo_stack.clear();
            }
            Err(err) => {
                self.status_message = None;
                self.tab_mut().status_error = Some(format!("journal: {err}"));
            }
        }
    }

    pub(super) fn save_persisted_journal(&mut self) {
        if !self.config.history.persist_journal {
            return;
        }
        let Some(path) = self.resolved_journal_path() else {
            return;
        };
        if let Err(err) = crate::fs::journal::save_journal(&path, &self.undo_stack)
            && self.tab().status_error.is_none()
        {
            self.tab_mut().status_error = Some(format!("journal: {err}"));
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
        if let Some(mut archive_worker) = self.archive_worker.take() {
            archive_worker.close();
        }
        if let Some(mut dir_worker) = self.dir_worker.take() {
            dir_worker.shutdown();
        }
        if let Some(mut git_worker) = self.git_worker.take() {
            git_worker.shutdown();
        }
        if let Some(mut search_worker) = self.search_worker.take() {
            search_worker.shutdown();
        }
        if let Some(mut content_search_worker) = self.content_search_worker.take() {
            content_search_worker.shutdown();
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

    /// Configured editor command (config override or `$EDITOR`).
    pub fn editor_command(&self) -> Option<String> {
        self.editor.clone()
    }

    /// Records a configuration load/validation error to surface in the UI.
    pub fn set_config_error(&mut self, error: String) {
        self.config_error = Some(error);
    }

    pub fn is_browsing(&self) -> bool {
        matches!(self.views.last(), Some(View::Browse))
    }

    /// Returns and resets the flag asking the main loop for a full redraw
    /// (used to clear graphics when leaving fullscreen views).
    pub fn take_needs_clear(&mut self) -> bool {
        std::mem::take(&mut self.needs_clear)
    }

    /// Attaches the archive worker used by the archive browser.
    pub fn attach_archive_worker(&mut self, worker: ArchiveWorker) {
        self.archive_worker = Some(worker);
    }

    /// Attaches the background preview worker and requests a preview for the
    /// current selection.
    pub fn attach_preview_worker(&mut self, worker: PreviewWorker) {
        self.worker = Some(worker);
        self.tab_mut().preview_target = None;
        self.request_preview();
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
        let mut hex_resized = false;
        let mut archive_resized = false;
        let content = crate::ui::viewer::content_area(Rect::new(0, 0, width, height));
        if let Some(view) = self.views.last_mut() {
            match view {
                View::Browse
                | View::Search(_)
                | View::ContentSearch(_)
                | View::Trash(_)
                | View::Help(_) => {}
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
                View::HexViewer(state) => {
                    let rows = content.height.max(1) as usize;
                    if state.rows != rows {
                        state.set_rows(rows);
                        hex_resized = true;
                    }
                }
                View::ArchiveViewer(state) => {
                    let viewport = Size::new(width, height);
                    if state.viewport != viewport {
                        state.viewport = viewport;
                        archive_resized = true;
                    }
                }
                View::PdfViewer(state) => {
                    let viewport = Size::new(content.width, content.height);
                    if state.viewport != viewport {
                        state.viewport = viewport;
                        viewer_resized = true;
                    }
                }
            }
        }
        if hex_resized {
            self.request_hex_load_at(None);
        }
        if archive_resized {
            self.request_archive_preview(true);
        }
        if viewer_resized {
            match self.views.last() {
                Some(View::PdfViewer(_)) => self.request_pdf_render(),
                _ => self.request_viewer_render(),
            }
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
        let inner = ui::preview_inner_for_layout(
            area,
            self.tabs.len(),
            self.show_parent_pane,
            self.show_preview_pane,
        );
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
        ui::preview_inner_for_layout(
            area,
            self.tabs.len(),
            self.show_parent_pane,
            self.show_preview_pane,
        )
        .height
        .max(1)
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
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::SearchQuery,
            value: String::new(),
        });
    }

    fn start_content_search_prompt(&mut self) {
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::ContentSearchQuery,
            value: String::new(),
        });
    }

    fn start_command(&mut self) {
        self.tab_mut().status_error = None;
        self.command_history_index = None;
        self.command_history_draft.clear();
        self.command_completion = None;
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
            Err(message) => self.tab_mut().status_error = Some(message),
        }
    }

    fn new_tab(&mut self) {
        self.new_tab_at(None);
    }

    fn new_tab_at(&mut self, path: Option<String>) {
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
        self.request_directory(target, show_hidden, select_name, 0, show_hidden);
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
            let tab = self.tab_mut();
            let startup_select = tab.startup_select.take();
            (
                tab.cwd.clone(),
                tab.show_hidden,
                startup_select.or_else(|| tab.selected().map(|entry| entry.name.clone())),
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
            let visible: HashSet<&PathBuf> =
                tab.all_entries.iter().map(|entry| &entry.path).collect();
            let mut paths: Vec<PathBuf> = tab
                .all_entries
                .iter()
                .filter(|entry| tab.marks.contains(&entry.path))
                .map(|entry| entry.path.clone())
                .collect();
            let mut extras: Vec<PathBuf> = tab
                .marks
                .iter()
                .filter(|path| !visible.contains(path))
                .cloned()
                .collect();
            extras.sort();
            paths.extend(extras);
            return paths;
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
        if let Some(action) = self.keymap.action_for(&key) {
            return self.dispatch_browse_action(action);
        }
        Action::Continue
    }

    fn dispatch_browse_action(&mut self, action: ActionId) -> Action {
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
            ActionId::Permissions => self.start_permissions(),
            ActionId::Symlink => self.start_symlink(),
            ActionId::Touch => self.start_touch(),
            ActionId::CopyPath => return self.copy_paths_action(),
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
            .map(|(_, _, candidates)| candidates.as_slice())
            .unwrap_or(&[])
    }

    fn run_custom_action(&mut self, index: usize) -> Action {
        let Some(action) = self.custom_actions.get(index).cloned() else {
            self.tab_mut().status_error = Some(format!("Unknown custom action #{index}"));
            return Action::Continue;
        };
        let cwd = self.tab().cwd.clone();
        let entry = self
            .selected_entry()
            .map(|entry| entry.path.clone())
            .unwrap_or_else(|| cwd);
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
        if let Some(worker) = &self.archive_worker {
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

    fn toggle_diff_preview(&mut self) {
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

    fn reload_after_change(&mut self, select_name: Option<&str>) {
        let desired = select_name
            .map(str::to_string)
            .or_else(|| self.selected_entry().map(|entry| entry.name.clone()));
        if let Some(worker) = &self.worker {
            worker.invalidate_all();
        }
        if let Some(worker) = &self.archive_worker {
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
        self.tab_mut().preview_pdf_page = 0;
        self.tab_mut().preview_pdf_page_count = None;
        self.request_preview_with_force(true);
    }

    fn preview_page_step(&mut self, next: bool) {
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

    fn request_preview_with_force(&mut self, force: bool) {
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
