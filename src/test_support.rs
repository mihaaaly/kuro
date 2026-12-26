//! Shared test utilities: deterministic fixtures, app settling helpers,
//! worker gates, fake previewers, and snapshot rendering helpers.

#![cfg(test)]
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;

use crate::app::AppState;
use crate::config::Config;
use crate::fs::FileEntry;
use crate::preview::{PreviewContent, PreviewContext, Previewer};
use crate::ui;

/// Key event helper for unmodified keys.
pub fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// Key event helper for Ctrl+<char> chords.
pub fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

/// Deterministic temporary-directory fixture builder.
pub struct Fixture {
    tmp: TempDir,
}

impl Fixture {
    pub fn new() -> Self {
        Self {
            tmp: TempDir::new().expect("tempdir"),
        }
    }

    /// A small project tree used by many UI and integration tests.
    pub fn standard() -> Self {
        let fixture = Self::new();
        fixture.dir("alpha");
        fixture.file("alpha/nested.txt", b"nested content\n");
        fixture.dir("beta");
        fixture.dir("docs");
        fixture.file("docs/readme.md", b"# kuro\n\ndocs\n");
        fixture.file("notes.txt", b"alpha\nbeta\ngamma\n");
        fixture.file("zeta.txt", b"data");
        fixture.file(".hidden", b"secret");
        fixture
    }

    pub fn path(&self) -> &Path {
        self.tmp.path()
    }

    pub fn dir(&self, relative: &str) -> PathBuf {
        let path = self.path().join(relative);
        fs::create_dir_all(&path).expect("create fixture dir");
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
        path
    }

    pub fn file(&self, relative: &str, contents: &[u8]) -> PathBuf {
        let path = self.path().join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture parent");
        }
        fs::write(&path, contents).expect("write fixture file");
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o644));
        path
    }

    pub fn executable(&self, relative: &str, contents: &[u8]) -> PathBuf {
        let path = self.file(relative, contents);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod fixture");
        path
    }

    pub fn symlink(&self, relative: &str, target: &Path) -> PathBuf {
        let path = self.path().join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture parent");
        }
        std::os::unix::fs::symlink(target, &path).expect("create fixture symlink");
        path
    }
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

/// Sample fixture matching the original app-module tests.
pub fn fixture() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("alpha")).unwrap();
    fs::write(root.join("alpha").join("nested.txt"), b"nested").unwrap();
    fs::create_dir(root.join("beta")).unwrap();
    fs::write(root.join("zeta.txt"), b"data").unwrap();
    fs::write(root.join(".hidden"), b"secret").unwrap();
    tmp
}

/// Builds a `FileEntry` for a real path without touching the UI path.
pub fn entry_for_path(path: &Path) -> FileEntry {
    let lmeta = fs::symlink_metadata(path).ok();
    let meta = fs::metadata(path).ok();
    let is_symlink = lmeta
        .as_ref()
        .is_some_and(|meta| meta.file_type().is_symlink());
    let is_dir = meta.as_ref().is_some_and(std::fs::Metadata::is_dir);
    let mode = meta
        .as_ref()
        .or(lmeta.as_ref())
        .map_or(0o644, |meta| meta.permissions().mode() & 0o7777);
    FileEntry {
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: path.to_path_buf(),
        is_dir,
        size: if is_dir {
            0
        } else {
            meta.as_ref().map_or(0, std::fs::Metadata::len)
        },
        mtime: 0,
        mode,
        is_symlink,
        is_special: meta.as_ref().is_some_and(|meta| {
            let ty = meta.file_type();
            !ty.is_file() && !ty.is_dir()
        }),
    }
}

/// Builds a synthetic directory entry with a fixed mode for snapshots.
pub fn fake_entry(name: &str, is_dir: bool, size: u64) -> FileEntry {
    FileEntry {
        name: name.to_string(),
        path: PathBuf::from("/project").join(name),
        is_dir,
        size: if is_dir { 0 } else { size },
        mtime: 0,
        mode: if is_dir { 0o755 } else { 0o644 },
        is_symlink: false,
        is_special: false,
    }
}

/// Waits for initial directory and any operation events to drain.
pub fn settle_app(app: &mut AppState) {
    settle_app_with_conflict(app, None);
}

/// Like [`settle_app`], optionally answering the first conflict modal with
/// the supplied key.
pub fn settle_app_with_conflict(app: &mut AppState, conflict_key: Option<KeyCode>) {
    let dir_rx = app
        .directory_results()
        .expect("directory worker should be available");
    let op_rx = app
        .operation_results()
        .expect("operation worker should be available");
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.is_loading_directory() || app.is_operation_active() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        crossbeam_channel::select! {
            recv(op_rx) -> message => {
                let event = message.expect("operation event should arrive");
                app.apply_op_event(event);
                if matches!(app.modal, Some(crate::ui::modal::ModalState::Conflict { .. }))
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

/// Creates an app rooted at `path` and waits for its first directory listing.
pub fn settled_app(path: &Path) -> AppState {
    let mut app = AppState::new(path);
    settle_app(&mut app);
    app
}

/// Creates an app rooted at `path` with a supplied configuration.
pub fn settled_app_with_config(path: &Path, config: Config) -> AppState {
    let mut app = AppState::new_with_config(path, config);
    settle_app(&mut app);
    app
}

/// Maps paths under `real_root` into `virtual_root` so rendered output is
/// independent of random temp-directory names.
pub fn virtualize_root(app: &mut AppState, real_root: &Path, virtual_root: &str) {
    let virtual_root = PathBuf::from(virtual_root);
    let map = |path: &Path| map_path(path, real_root, &virtual_root);
    for tab in &mut app.tabs {
        tab.cwd = map(&tab.cwd);
        tab.preview_target = tab.preview_target.as_deref().map(map);
        for entry in tab.all_entries.iter_mut().chain(tab.entries.iter_mut()) {
            entry.path = map(&entry.path);
        }
        for entry in &mut tab.parent_entries {
            entry.path = map(&entry.path);
        }
        tab.git_status = tab
            .git_status
            .drain()
            .map(|(path, status)| (map(&path), status))
            .collect();
        for history in tab
            .history
            .back
            .iter_mut()
            .chain(tab.history.forward.iter_mut())
        {
            history.path = map(&history.path);
        }
    }
}

fn map_path(path: &Path, from: &Path, to: &Path) -> PathBuf {
    match path.strip_prefix(from) {
        Ok(rest) if rest.as_os_str().is_empty() => to.to_path_buf(),
        Ok(rest) => to.join(rest),
        Err(_) => path.to_path_buf(),
    }
}

/// Renders the full UI into a `TestBackend` and returns trimmed lines.
pub fn render_screen(app: &mut AppState, width: u16, height: u16) -> String {
    // Set geometry directly instead of calling `set_terminal_size`, which
    // would dispatch worker requests for resized fullscreen views.
    app.terminal_width = width;
    app.terminal_height = height;
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    terminal
        .draw(|frame| ui::render(frame, app))
        .expect("draw should succeed");
    let buffer = terminal.backend().buffer();
    let mut lines = Vec::with_capacity(usize::from(height));
    for y in 0..height {
        let mut row = String::with_capacity(usize::from(width));
        for x in 0..width {
            if let Some(cell) = buffer.cell((x, y)) {
                row.push_str(cell.symbol());
            }
        }
        lines.push(row.trim_end().to_string());
    }
    while lines.last().is_some_and(std::string::String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

/// Renders only the bottom (status) row of the UI.
pub fn render_status_row(app: &mut AppState, width: u16, height: u16) -> String {
    let screen = render_screen(app, width, height);
    screen
        .lines()
        .nth(usize::from(height).saturating_sub(1))
        .unwrap_or("")
        .to_string()
}

/// Compares `actual` against `tests/snapshots/<name>.snap`.
///
/// Set `UPDATE_SNAPSHOTS=1` locally to rewrite snapshots.
pub fn assert_snapshot(name: &str, actual: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots");
    let path = dir.join(format!("{name}.snap"));
    let normalized = format!("{}\n", actual.trim_end());
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        fs::create_dir_all(&dir).expect("create snapshot dir");
        fs::write(&path, normalized.as_bytes()).expect("write snapshot");
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!(
            "missing snapshot {}; run with UPDATE_SNAPSHOTS=1 to create it",
            path.display()
        )
    });
    if expected != normalized {
        use std::fmt::Write as _;
        let mut message = format!("snapshot mismatch for {}:\n", path.display());
        for (index, (want, got)) in expected.lines().zip(normalized.lines()).enumerate() {
            if want != got {
                let _ = writeln!(
                    message,
                    "line {}:\n  expected: {want:?}\n  actual:   {got:?}",
                    index + 1
                );
                break;
            }
        }
        if expected.lines().count() != normalized.lines().count() {
            let _ = writeln!(
                message,
                "line count: expected {}, actual {}",
                expected.lines().count(),
                normalized.lines().count()
            );
        }
        panic!("{message}");
    }
}

/// Deterministic synchronization gate for worker/previewer tests.
pub struct WorkerGate {
    entered_tx: Sender<()>,
    entered_rx: Receiver<()>,
    release_tx: Sender<()>,
    release_rx: Receiver<()>,
}

impl WorkerGate {
    pub fn new() -> Self {
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        Self {
            entered_tx,
            entered_rx,
            release_tx,
            release_rx,
        }
    }

    /// Signals arrival and blocks until [`WorkerGate::release`] is called.
    pub fn enter_and_wait(&self) {
        let _ = self.entered_tx.send(());
        let _ = self.release_rx.recv();
    }

    /// Waits until a worker reaches the gate.
    pub fn wait_until_entered(&self) -> bool {
        self.entered_rx.recv_timeout(Duration::from_secs(5)).is_ok()
    }

    /// Releases the blocked worker.
    pub fn release(&self) {
        let _ = self.release_tx.send(());
    }
}

impl Default for WorkerGate {
    fn default() -> Self {
        Self::new()
    }
}

/// Configurable fake previewer used to exercise worker ordering/cancellation.
pub struct FakePreviewer {
    tag: String,
    calls: Arc<AtomicUsize>,
    gate: Option<(Arc<WorkerGate>, PathBuf)>,
}

impl FakePreviewer {
    pub fn new(tag: &str) -> Self {
        Self {
            tag: tag.to_string(),
            calls: Arc::new(AtomicUsize::new(0)),
            gate: None,
        }
    }

    pub fn with_gate_for(tag: &str, gate: Arc<WorkerGate>, path: PathBuf) -> Self {
        Self {
            tag: tag.to_string(),
            calls: Arc::new(AtomicUsize::new(0)),
            gate: Some((gate, path)),
        }
    }

    pub fn calls(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.calls)
    }
}

impl Previewer for FakePreviewer {
    fn can_handle(&self, _entry: &FileEntry) -> bool {
        true
    }

    fn preview(&self, entry: &FileEntry) -> PreviewContent {
        self.preview_cancellable(entry, &PreviewContext::default(), &|| false)
    }

    fn preview_with_context(&self, entry: &FileEntry, ctx: &PreviewContext) -> PreviewContent {
        self.preview_cancellable(entry, ctx, &|| false)
    }

    fn preview_cancellable(
        &self,
        entry: &FileEntry,
        _ctx: &PreviewContext,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> PreviewContent {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some((gate, path)) = &self.gate
            && entry.path == *path
        {
            gate.enter_and_wait();
        }
        if cancelled() {
            return PreviewContent::Loading;
        }
        PreviewContent::Error(format!("{}:{}", self.tag, entry.name))
    }
}
