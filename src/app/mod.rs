//! Application state, tabs, navigation history, marks, key dispatch, and
//! mouse handling.

pub mod command;
mod input;
mod modal;
mod nav;
mod ops;
mod results;
mod selection;
mod session;
mod tabs;
#[cfg(test)]
mod tests;
mod views;

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crossbeam_channel::Receiver;
use lru::LruCache;
use ratatui::layout::{Rect, Size};

use crate::bookmarks::BookmarkStore;
use crate::config::{
    CommandSpec, CompiledAction, Config, ExternalHandlers, HandlerRegistry, KeyMap,
};
use crate::frecency::FrecencyStore;
use crate::fs::content_search::{ContentSearchUpdate, ContentSearchWorker};
use crate::fs::dir::{DirResult, DirectoryWorker};
use crate::fs::dir_size::{DIR_SIZE_CACHE_CAPACITY, DirSizeUpdate, DirSizeValue, DirSizeWorker};
use crate::fs::git::{GitResult, GitStatus, GitWorker};
use crate::fs::op_worker::{JournalOp, OpEvent, OperationWorker};
use crate::fs::ops::OpProgress;
use crate::fs::search::{SearchUpdate, SearchWorker};
use crate::fs::watcher::FsWatcher;
use crate::fs::{FileEntry, SortConfig, matches_filter};
use crate::open::FileKind;
use crate::preview::PreviewContent;
use crate::preview::archive_worker::{ArchiveResult, ArchiveWorker};
use crate::preview::image;
use crate::preview::worker::PreviewWorker;
use crate::ui;
use crate::ui::modal::ModalState;
use crate::ui::theme::Theme;
use crate::viewer::View;

/// Payload for a bulk rename session in `$EDITOR`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkRenameEditorRequest {
    pub sources: Vec<(PathBuf, String)>,
    pub existing: HashSet<String>,
    pub excluded_newlines: usize,
}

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
    BulkRenameEditor(BulkRenameEditorRequest),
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

    fn sort_and_rebuild(
        &mut self,
        sort: SortConfig,
        dir_sizes: Option<&LruCache<(PathBuf, i64), DirSizeValue>>,
    ) {
        let selected_path = self
            .entries
            .get(self.selected)
            .map(|entry| entry.path.clone());
        let lookup = |entry: &FileEntry| {
            dir_sizes
                .and_then(|cache| cache.peek(&(entry.path.clone(), entry.mtime)))
                .map(|val| val.bytes)
        };
        sort.apply_with_sizes(&mut self.all_entries, lookup);
        sort.apply_with_sizes(&mut self.parent_entries, lookup);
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

/// Pending single-character bookmark prompt (`m` or `'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingBookmark {
    Set,
    Jump,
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
    pub dir_sizes_enabled: bool,
    pub preview_text_cap: usize,
    pub views: Vec<View>,
    pub status_message: Option<String>,
    pub config_error: Option<String>,
    pub active_operation: Option<ActiveOperation>,
    pub pending_bookmark: Option<PendingBookmark>,
    pub bookmarks: BookmarkStore,
    pub frecency: FrecencyStore,
    bookmarks_path: Option<PathBuf>,
    frecency_path: Option<PathBuf>,
    trash_root: Option<PathBuf>,
    editor: Option<String>,
    session_path: Option<PathBuf>,
    theme_override: Option<String>,
    needs_clear: bool,
    worker: Option<PreviewWorker>,
    archive_worker: Option<ArchiveWorker>,
    dir_worker: Option<DirectoryWorker>,
    dir_size_worker: Option<DirSizeWorker>,
    dir_size_generation: u64,
    dir_size_cache: LruCache<(PathBuf, i64), DirSizeValue>,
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
    std::env::var(name).is_ok_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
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
        let dir_size_worker = DirSizeWorker::spawn();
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
        let dir_sizes_enabled = config.layout.dir_sizes;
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
            dir_sizes_enabled,
            preview_text_cap,
            views: vec![View::Browse],
            status_message: None,
            config_error: None,
            active_operation: None,
            pending_bookmark: None,
            bookmarks: BookmarkStore::default(),
            frecency: FrecencyStore::default(),
            bookmarks_path: None,
            frecency_path: None,
            trash_root: None,
            editor: None,
            session_path: None,
            theme_override: None,
            needs_clear: false,
            worker: None,
            archive_worker: None,
            dir_worker: Some(dir_worker),
            dir_size_worker: Some(dir_size_worker),
            dir_size_generation: 0,
            dir_size_cache: LruCache::new(
                NonZeroUsize::new(DIR_SIZE_CACHE_CAPACITY)
                    .expect("dir size cache capacity is non-zero"),
            ),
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
        let generation = app.request_directory(&start, hidden, start_select, 0, hidden);
        app.startup_generation = Some(generation);
        app.load_persisted_journal();
        app.load_bookmarks();
        app.load_frecency();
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

    /// Channel on which background directory-size results arrive.
    pub fn dir_size_results(&self) -> Option<Receiver<DirSizeUpdate>> {
        self.dir_size_worker
            .as_ref()
            .map(|worker| worker.results().clone())
    }

    /// Cached `(path, mtime) -> DirSizeValue` table for rendering.
    pub fn dir_size_cache(&self) -> &LruCache<(PathBuf, i64), DirSizeValue> {
        &self.dir_size_cache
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
        match crate::fs::journal::load_journal_detailed(&path) {
            Ok(loaded) => {
                self.undo_stack = loaded.ops;
                self.redo_stack.clear();
                if loaded.stale_count > 0 {
                    self.status_message = Some(format!(
                        "journal: {} stale operation(s) skipped",
                        loaded.stale_count
                    ));
                }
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

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_bookmarks_path(&mut self, path: PathBuf) {
        self.bookmarks_path = Some(path);
        self.bookmarks = BookmarkStore::default();
        self.load_bookmarks();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_frecency_path(&mut self, path: PathBuf) {
        self.frecency_path = Some(path);
        self.frecency = FrecencyStore::default();
        self.load_frecency();
    }

    fn resolved_bookmarks_path(&self) -> Option<PathBuf> {
        self.bookmarks_path
            .clone()
            .or_else(|| crate::state::bookmarks_path().ok())
    }

    fn resolved_frecency_path(&self) -> Option<PathBuf> {
        self.frecency_path
            .clone()
            .or_else(|| crate::state::frecency_path().ok())
    }

    fn load_bookmarks(&mut self) {
        let Some(path) = self.resolved_bookmarks_path() else {
            return;
        };
        if let Ok(store) = crate::bookmarks::load_bookmarks(&path) {
            self.bookmarks = store;
        }
    }

    fn save_bookmarks(&mut self) {
        let Some(path) = self.resolved_bookmarks_path() else {
            return;
        };
        if let Err(err) = crate::bookmarks::save_bookmarks(&path, &self.bookmarks) {
            self.tab_mut().status_error = Some(format!("bookmarks: {err}"));
        }
    }

    fn load_frecency(&mut self) {
        let Some(path) = self.resolved_frecency_path() else {
            return;
        };
        if let Ok(store) = crate::frecency::load_frecency(&path) {
            self.frecency = store;
        }
    }

    fn save_frecency(&mut self) {
        let Some(path) = self.resolved_frecency_path() else {
            return;
        };
        if let Err(err) = crate::frecency::save_frecency(&path, &self.frecency)
            && self.tab().status_error.is_none()
        {
            self.tab_mut().status_error = Some(format!("frecency: {err}"));
        }
    }

    pub(super) fn set_bookmark(&mut self, key: char, path: &Path) {
        let normalized = crate::fs::lexical_normalize(path);
        if let Err(err) = self.bookmarks.set(key, normalized.clone()) {
            self.tab_mut().status_error = Some(err);
            self.status_message = None;
            return;
        }
        self.tab_mut().status_error = None;
        self.status_message = Some(format!("Bookmark '{key}' -> {}", normalized.display()));
        self.save_bookmarks();
    }

    pub(super) fn delete_bookmark(&mut self, key: char) {
        if self.bookmarks.remove(key).is_some() {
            self.status_message = Some(format!("Removed bookmark '{key}'"));
            self.tab_mut().status_error = None;
            self.save_bookmarks();
        }
    }

    pub(super) fn jump_to_bookmark(&mut self, key: char) {
        if key == '\'' {
            if !self.history_back() {
                self.status_message = Some("No previous directory in history".to_string());
            }
            return;
        }
        let Some(target) = self.bookmarks.get(key).cloned() else {
            self.tab_mut().status_error = Some(format!("No bookmark '{key}'"));
            self.status_message = None;
            return;
        };
        if !target.is_dir() {
            self.tab_mut().status_error = Some(format!(
                "Bookmark '{key}' directory missing: {}",
                target.display()
            ));
            self.status_message = None;
            return;
        }
        self.tab_mut().status_error = None;
        self.status_message = None;
        self.load_dir(&target, None);
    }

    pub(super) fn open_bookmarks_view(&mut self) {
        let entries = self.bookmarks.list();
        self.push_view(View::Bookmarks(crate::viewer::BookmarksViewState::new(
            entries,
        )));
    }

    pub(super) fn record_frecency_visit(&mut self, path: &Path) {
        if !self.config.history.frecency {
            return;
        }
        let mut trash_roots = Vec::new();
        if let Some(root) = &self.trash_root {
            trash_roots.push(root.clone());
        } else if let Ok(home) = crate::fs::trash::default_trash_root() {
            trash_roots.push(home);
        }
        let now = crate::frecency::now_secs();
        if self.frecency.record_visit(path, now, &trash_roots) {
            self.save_frecency();
        }
    }

    pub(super) fn frecency_jump(&mut self, query: &str) {
        let now = crate::frecency::now_secs();
        let matches: Vec<PathBuf> = self
            .frecency
            .query(query, now)
            .into_iter()
            .map(|(entry, _)| entry.path.clone())
            .collect();
        if let Some(target) = matches.into_iter().find(|path| path.is_dir()) {
            self.tab_mut().status_error = None;
            self.status_message = None;
            self.load_dir(&target, None);
        } else if !self.config.history.frecency && self.frecency.entries().is_empty() {
            self.tab_mut().status_error = Some(
                "No frecency entries (enable [history] frecency = true in config.toml)".to_string(),
            );
            self.status_message = None;
        } else {
            self.tab_mut().status_error = Some(format!("No matching directory for ':z {query}'"));
            self.status_message = None;
        }
    }

    pub(super) fn open_frecency_view(&mut self, query: String) {
        let now = crate::frecency::now_secs();
        let entries = self
            .frecency
            .query(&query, now)
            .into_iter()
            .map(|(entry, score)| (entry.path.clone(), score))
            .collect();
        self.push_view(View::Frecency(crate::viewer::FrecencyViewState::new(
            query, entries,
        )));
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
        if let Some(mut dir_size_worker) = self.dir_size_worker.take() {
            dir_size_worker.shutdown();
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
                | View::Bookmarks(_)
                | View::Frecency(_)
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
}
