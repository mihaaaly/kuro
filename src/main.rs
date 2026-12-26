//! kuro — a fast, low-resource terminal file manager.

mod app;
mod bookmarks;
mod config;
mod event;
mod frecency;
mod fs;
mod open;
#[cfg(test)]
mod perf_tests;
mod preview;
mod session;
mod signals;
mod state;
mod terminal;
mod tmux;
mod ui;
mod viewer;

#[cfg(test)]
mod docs_tests;
#[cfg(test)]
mod property_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod ui_snapshot_tests;

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crossbeam_channel::Receiver;
use ratatui::DefaultTerminal;
use ratatui_image::picker::Picker;
use ratatui_image::picker::cap_parser::QueryStdioOptions;

use crate::app::{Action, AppState, BulkRenameEditorRequest};
use crate::config::{CommandSpec, Config};
use crate::event::AppEvent;
use crate::fs::content_search::ContentSearchUpdate;
use crate::fs::dir::DirResult;
use crate::fs::dir_size::DirSizeUpdate;
use crate::fs::git::GitResult;
use crate::fs::op_worker::OpEvent;
use crate::fs::search::SearchUpdate;
use crate::fs::watcher::{FsChange, FsWatcher};
use crate::preview::PreviewRegistry;
use crate::preview::archive_worker::{ArchiveResult, ArchiveWorker};
use crate::preview::worker::{PreviewWorker, PreviewWorkerConfig, WorkerResult};
use crate::signals::SignalHandle;

#[derive(Debug, Default, PartialEq, Eq)]
struct CliArgs {
    starts: Vec<PathBuf>,
    select: Option<PathBuf>,
    cwd_file: Option<PathBuf>,
    config: Option<PathBuf>,
    write_config: bool,
    restore: bool,
    print_cwd: bool,
    print_selection: bool,
    help: bool,
    version: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StartTarget {
    dir: PathBuf,
    select: Option<String>,
}

#[derive(Debug)]
struct AppError {
    code: u8,
    message: String,
}

impl From<io::Error> for AppError {
    fn from(err: io::Error) -> Self {
        Self {
            code: 1,
            message: err.to_string(),
        }
    }
}

fn usage_error(message: impl Into<String>) -> AppError {
    AppError {
        code: 2,
        message: message.into(),
    }
}

fn usage_text() -> String {
    format!(
        "kuro {} — terminal-native file manager\n\n\
Usage: kuro [OPTIONS] [PATH ...]\n\n\
Arguments:\n  \
  PATH ...              Start directories/files; extra paths open as tabs\n\n\
Options:\n  \
  --select <PATH>       Preselect an entry in the first tab\n  \
  --cwd-file <PATH>     Write the final working directory to PATH on exit\n  \
  --print-cwd           Print the final working directory on exit\n  \
  --print-selection     Print the final selected path on exit (if any)\n  \
  --config <PATH>       Use an alternate config file\n  \
  --write-config        Write the default config and exit\n  \
  --restore             Restore tabs, sort, theme, and command history from the saved session\n  \
  -h, --help            Print this help and exit\n  \
  -V, --version         Print version and exit\n",
        env!("CARGO_PKG_VERSION")
    )
}

fn parse_args<I>(args: I) -> Result<CliArgs, AppError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut parsed = CliArgs::default();
    let mut iter = args.into_iter().peekable();
    let mut positional_only = false;
    while let Some(arg) = iter.next() {
        let text = arg.to_str();
        if positional_only {
            parsed.starts.push(PathBuf::from(arg));
            continue;
        }
        let take_value = |flag: &str,
                          iter: &mut std::iter::Peekable<I::IntoIter>|
         -> Result<OsString, AppError> {
            iter.next()
                .ok_or_else(|| usage_error(format!("{flag} requires a path")))
        };
        match text {
            Some("--") => {
                positional_only = true;
            }
            Some("--cwd-file") => {
                parsed.cwd_file = Some(PathBuf::from(take_value("--cwd-file", &mut iter)?));
            }
            Some("--config") => {
                parsed.config = Some(PathBuf::from(take_value("--config", &mut iter)?));
            }
            Some("--select") => {
                let value = take_value("--select", &mut iter)?;
                if value.is_empty() {
                    return Err(usage_error("--select requires a non-empty path"));
                }
                parsed.select = Some(PathBuf::from(value));
            }
            Some("--write-config") => parsed.write_config = true,
            Some("--restore") => parsed.restore = true,
            Some("--print-cwd") => parsed.print_cwd = true,
            Some("--print-selection") => parsed.print_selection = true,
            Some("-h" | "--help") => parsed.help = true,
            Some("-V" | "--version") => parsed.version = true,
            Some(other) if other.starts_with('-') && other != "-" => {
                return Err(usage_error(format!("unknown option: {other}")));
            }
            _ => parsed.starts.push(PathBuf::from(arg)),
        }
    }
    Ok(parsed)
}

fn target_for_path(arg: &Path, cwd: &Path) -> StartTarget {
    let resolved = crate::fs::normalize_path(&cwd.join(arg));
    match std::fs::metadata(&resolved) {
        Ok(meta) if meta.is_dir() => StartTarget {
            dir: resolved,
            select: None,
        },
        Ok(_) => StartTarget {
            dir: resolved
                .parent()
                .map_or_else(|| cwd.to_path_buf(), Path::to_path_buf),
            select: resolved
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        },
        Err(_) => StartTarget {
            dir: resolved,
            select: None,
        },
    }
}

fn resolve_targets(cli: &CliArgs, cwd: &Path) -> Vec<StartTarget> {
    let mut targets: Vec<StartTarget> = if cli.starts.is_empty() {
        vec![StartTarget {
            dir: crate::fs::normalize_path(cwd),
            select: None,
        }]
    } else {
        cli.starts
            .iter()
            .map(|arg| target_for_path(arg, cwd))
            .collect()
    };
    if let Some(select) = &cli.select {
        let base = targets
            .first()
            .map_or_else(|| cwd.to_path_buf(), |target| target.dir.clone());
        let path = if select.is_absolute() {
            crate::fs::lexical_normalize(select)
        } else {
            crate::fs::lexical_normalize(&base.join(select))
        };
        let dir = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or(base);
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        targets[0] = StartTarget { dir, select: name };
    }
    targets
}

fn main() -> std::process::ExitCode {
    match real_main() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("kuro: {}", err.message);
            if err.code == 2 {
                eprintln!("Try 'kuro --help' for usage.");
            }
            std::process::ExitCode::from(err.code)
        }
    }
}

fn real_main() -> Result<(), AppError> {
    let cli = parse_args(std::env::args_os().skip(1))?;
    if cli.help {
        print!("{}", usage_text());
        return Ok(());
    }
    if cli.version {
        println!("kuro {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if cli.write_config {
        let target = cli
            .config
            .clone()
            .unwrap_or_else(config::default_config_path);
        match config::write_default_config(&target) {
            Ok(path) => {
                println!("Wrote default config to {}", path.display());
                return Ok(());
            }
            Err(err) => {
                return Err(AppError {
                    code: 1,
                    message: err,
                });
            }
        }
    }
    if terminal::is_dumb_terminal() {
        return Err(AppError {
            code: 1,
            message: "interactive UI is not supported on TERM=dumb; run in a real terminal"
                .to_string(),
        });
    }
    let (config, config_error) = match Config::load(cli.config.as_deref()) {
        Ok(config) => (config, None),
        Err(err) => (Config::default(), Some(format!("config: {err}"))),
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let targets = resolve_targets(&cli, &cwd);
    let start_tabs: Vec<(PathBuf, Option<String>)> = targets
        .iter()
        .map(|target| (target.dir.clone(), target.select.clone()))
        .collect();
    let picker = if terminal::should_probe_capabilities() {
        Picker::from_query_stdio_with_options(QueryStdioOptions {
            timeout_ms: 250,
            ..Default::default()
        })
        .unwrap_or_else(|_| Picker::halfblocks())
    } else {
        Picker::halfblocks()
    };
    let mut app = AppState::new_with_targets_and_restore(&start_tabs, config.clone(), cli.restore);
    if let Some(error) = config_error {
        app.set_config_error(error);
    }
    app.set_editor(config.editor.clone().or_else(open::configured_editor));
    terminal::install_panic_hook();
    let mut terminal = terminal::init_terminal()?;
    let result = run(&mut terminal, &mut app, picker, &config);
    let restore_result = terminal::restore_terminal();
    let session_result = if result.is_ok() {
        app.save_session()
    } else {
        Ok(())
    };
    let mut output_error = None;
    if result.is_ok() {
        if let Some(path) = &cli.cwd_file
            && let Err(err) = std::fs::write(path, app.tab().cwd.to_string_lossy().as_bytes())
        {
            output_error = Some(err);
        }
        if cli.print_cwd {
            println!("{}", app.tab().cwd.display());
        }
        if cli.print_selection
            && let Some(entry) = app.selected_entry()
        {
            println!("{}", entry.path.display());
        }
    }
    result?;
    restore_result?;
    if let Err(err) = session_result {
        eprintln!("kuro: session: {err}");
    }
    if let Some(err) = output_error {
        return Err(err.into());
    }
    Ok(())
}

enum Flow {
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

struct LoopChannels<'a> {
    input: &'a Receiver<AppEvent>,
    preview: &'a Receiver<WorkerResult>,
    archive: &'a Receiver<ArchiveResult>,
    directory: &'a Receiver<DirResult>,
    dir_size: &'a Receiver<DirSizeUpdate>,
    git: &'a Receiver<GitResult>,
    search: &'a Receiver<SearchUpdate>,
    content_search: &'a Receiver<ContentSearchUpdate>,
    operation: &'a Receiver<OpEvent>,
    fs: &'a Receiver<FsChange>,
    signals: &'a SignalHandle,
}

fn run(
    terminal: &mut DefaultTerminal,
    app: &mut AppState,
    picker: Picker,
    config: &Config,
) -> io::Result<()> {
    let size = terminal.size()?;
    app.set_terminal_size(size.width, size.height);

    let mut input = event::spawn_input_thread()?;
    let input_rx = input.receiver().clone();

    let external_previewers = config.external_previewers().unwrap_or_default();
    let registry = PreviewRegistry::with_picker_and_config_and_previewers(
        picker.clone(),
        config.preview.text_max_bytes,
        config.preview.image_cache_entries,
        external_previewers,
    );
    let worker = PreviewWorker::spawn_with_config(
        registry,
        PreviewWorkerConfig {
            preview_cache_entries: config.preview.cache_entries,
            pdf_page_cache_pages: config.preview.pdf_cache_pages,
            text_max_bytes: config.preview.text_max_bytes,
        },
    );
    let result_rx = worker.results().clone();
    app.attach_preview_worker(worker);
    app.attach_archive_worker(ArchiveWorker::spawn(picker));
    let archive_rx = app
        .archive_results()
        .expect("archive worker should be available");

    let dir_rx = app
        .directory_results()
        .expect("directory worker should be available");
    let dir_size_rx = app
        .dir_size_results()
        .expect("dir-size worker should be available");
    let git_rx = app.git_results().expect("git worker should be available");
    let search_rx = app
        .search_results()
        .expect("search worker should be available");
    let content_search_rx = app
        .content_search_results()
        .expect("content search worker should be available");
    let op_rx = app
        .operation_results()
        .expect("operation worker should be available");
    if app.mouse_enabled
        && let Err(err) = terminal::set_mouse_capture(true)
    {
        app.tab_mut().status_error = Some(format!("mouse capture: {err}"));
    }
    let watcher = FsWatcher::spawn();
    let fs_rx = watcher.updates().clone();
    app.attach_fs_watcher(watcher);

    let signals = match SignalHandle::spawn() {
        Ok(signals) => signals,
        Err(err) => {
            input.shutdown();
            app.shutdown_workers();
            return Err(err);
        }
    };

    let result = main_loop(
        terminal,
        app,
        &input,
        &input_rx,
        &result_rx,
        &archive_rx,
        &dir_rx,
        &dir_size_rx,
        &git_rx,
        &search_rx,
        &content_search_rx,
        &op_rx,
        &fs_rx,
        &signals,
    );

    input.shutdown();
    app.shutdown_workers();
    let mut signals = signals;
    signals.shutdown();
    result
}

#[allow(clippy::too_many_arguments)]
fn main_loop(
    terminal: &mut DefaultTerminal,
    app: &mut AppState,
    input: &event::InputHandle,
    input_rx: &Receiver<AppEvent>,
    preview_rx: &Receiver<WorkerResult>,
    archive_rx: &Receiver<ArchiveResult>,
    dir_rx: &Receiver<DirResult>,
    dir_size_rx: &Receiver<DirSizeUpdate>,
    git_rx: &Receiver<GitResult>,
    search_rx: &Receiver<SearchUpdate>,
    content_search_rx: &Receiver<ContentSearchUpdate>,
    op_rx: &Receiver<OpEvent>,
    fs_rx: &Receiver<FsChange>,
    signals: &SignalHandle,
) -> io::Result<()> {
    let channels = LoopChannels {
        input: input_rx,
        preview: preview_rx,
        archive: archive_rx,
        directory: dir_rx,
        dir_size: dir_size_rx,
        git: git_rx,
        search: search_rx,
        content_search: content_search_rx,
        operation: op_rx,
        fs: fs_rx,
        signals,
    };
    loop {
        if app.take_needs_clear() {
            terminal::force_full_redraw(terminal)?;
        }
        terminal.draw(|frame| ui::render(frame, app))?;
        match wait_for_update(&channels, app) {
            Flow::Continue => {}
            Flow::Quit => return Ok(()),
            Flow::OpenEditor(path) => {
                let editor = app.editor_command();
                if let Err(err) = suspend_and_run(terminal, app, input, input_rx, signals, || {
                    open_in_editor(&path, editor.as_deref())
                }) {
                    app.tab_mut().status_error = Some(format!("{}: {err}", path.display()));
                }
            }
            Flow::OpenEditorAt { path, line } => {
                let editor = app.editor_command();
                if let Err(err) = suspend_and_run(terminal, app, input, input_rx, signals, || {
                    open_in_editor_at(&path, editor.as_deref(), Some(line))
                }) {
                    app.tab_mut().status_error = Some(format!("{}: {err}", path.display()));
                }
            }
            Flow::BulkRenameEditor(request) => {
                let editor = app.editor_command();
                let dir = state::state_dir().unwrap_or_else(|_| std::env::temp_dir());
                let names: Vec<String> = request
                    .sources
                    .iter()
                    .map(|(_, name)| name.clone())
                    .collect();
                match fs::rename::write_editor_rename_file(&dir, &names) {
                    Ok(temp_file) => {
                        let temp_path = temp_file.path().to_path_buf();
                        let edit_result =
                            suspend_and_run(terminal, app, input, input_rx, signals, || {
                                open_in_editor(&temp_path, editor.as_deref())
                            });
                        match edit_result {
                            Ok(()) => match std::fs::read_to_string(&temp_path) {
                                Ok(edited) => {
                                    drop(temp_file);
                                    app.finish_bulk_rename_editor(&request, &edited);
                                }
                                Err(err) => {
                                    drop(temp_file);
                                    app.tab_mut().status_error = Some(format!(
                                        "bulk rename: failed to read temp file: {err}"
                                    ));
                                    app.status_message = None;
                                }
                            },
                            Err(err) => {
                                drop(temp_file);
                                app.tab_mut().status_error =
                                    Some(format!("bulk rename aborted: {err}"));
                                app.status_message = None;
                            }
                        }
                    }
                    Err(err) => {
                        app.tab_mut().status_error =
                            Some(format!("bulk rename: failed to create temp file: {err}"));
                        app.status_message = None;
                    }
                }
            }
            Flow::RunExecutable(path) => {
                let cwd = app.tab().cwd.clone();
                let display_path = path.clone();
                if let Err(err) = suspend_and_run(terminal, app, input, input_rx, signals, || {
                    run_executable(&path, &cwd)
                }) {
                    app.tab_mut().status_error = Some(format!("{}: {err}", display_path.display()));
                }
            }
            Flow::SetMouseCapture(enabled) => {
                if let Err(err) = terminal::set_mouse_capture(enabled) {
                    app.tab_mut().status_error = Some(format!("mouse capture: {err}"));
                }
            }
            Flow::RunCommand(spec) => {
                let cwd = app.tab().cwd.clone();
                if let Err(err) = suspend_and_run(terminal, app, input, input_rx, signals, || {
                    run_command(&spec, &cwd)
                }) {
                    app.tab_mut().status_error = Some(format!("handler: {err}"));
                }
            }
            Flow::RunCommandWithPaths0 {
                template,
                entry,
                selected,
            } => {
                let cwd = app.tab().cwd.clone();
                if let Err(err) = suspend_and_run(terminal, app, input, input_rx, signals, || {
                    let (spec, _paths0_guard) = template.prepare(&entry, &selected, &cwd)?;
                    run_command(&spec, &cwd)
                }) {
                    app.tab_mut().status_error = Some(format!("handler: {err}"));
                }
            }
            Flow::CopyToClipboard(text) => match terminal::copy_to_clipboard(&text) {
                Ok(()) => {
                    app.status_message = Some(format!(
                        "Copied {} path(s) to terminal clipboard (OSC 52)",
                        text.lines().count().max(1)
                    ));
                    app.tab_mut().status_error = None;
                }
                Err(err) => {
                    app.tab_mut().status_error = Some(format!(
                        "OSC 52 clipboard unavailable ({err}); path: {text}"
                    ));
                    app.status_message = None;
                }
            },
        }
    }
}

struct SigintSuppressGuard<'a>(&'a SignalHandle);

impl Drop for SigintSuppressGuard<'_> {
    fn drop(&mut self) {
        self.0.set_ignore_sigint(false);
    }
}

/// Releases the terminal, runs `action`, then restores the TUI and refreshes
/// the directory. No DSR queries are issued on return.
fn suspend_and_run(
    terminal: &mut DefaultTerminal,
    app: &mut AppState,
    input: &event::InputHandle,
    input_rx: &Receiver<AppEvent>,
    signals: &SignalHandle,
    action: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    terminal::suspend_tui(input)?;
    signals.set_ignore_sigint(true);
    let _sigint_guard = SigintSuppressGuard(signals);
    let action_result = action();
    drop(_sigint_guard);
    terminal::resume_tui(terminal, input, input_rx)?;
    if app.mouse_enabled {
        let _ = terminal::set_mouse_capture(true);
    }

    let size = terminal.size()?;
    app.set_terminal_size(size.width, size.height);
    app.reload_after_external_change();
    action_result
}

fn open_in_editor(path: &Path, editor: Option<&str>) -> io::Result<()> {
    open_in_editor_at(path, editor, None)
}

fn open_in_editor_at(path: &Path, editor: Option<&str>, line: Option<usize>) -> io::Result<()> {
    let editor =
        editor.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "editor is not set"))?;
    let mut parts = editor.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "editor is empty"))?;
    let mut command = Command::new(program);
    command.args(parts);
    if let Some(line) = line {
        command.arg(format!("+{line}"));
    }
    let status = command.arg(path).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} exited with {status}")))
    }
}

fn run_command(spec: &CommandSpec, cwd: &Path) -> io::Result<()> {
    let mut command = match spec {
        CommandSpec::Argv(argv) => {
            let Some((program, args)) = argv.split_first() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "empty handler command",
                ));
            };
            let mut command = Command::new(program);
            command.args(args);
            command
        }
        CommandSpec::Shell(line) => {
            let mut command = Command::new("sh");
            command.arg("-c").arg(line);
            command
        }
    };
    let display = match spec {
        CommandSpec::Argv(argv) => argv.first().cloned().unwrap_or_default(),
        CommandSpec::Shell(line) => line.clone(),
    };
    let status = command.current_dir(cwd).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{display} exited with {status}")))
    }
}

fn run_executable(path: &Path, cwd: &Path) -> io::Result<()> {
    let status = Command::new(path).current_dir(cwd).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} exited with {status}",
            path.display()
        )))
    }
}

/// Blocks until an input, resize, preview, directory, watcher, or signal
/// event changes app state.
fn wait_for_update(channels: &LoopChannels<'_>, app: &mut AppState) -> Flow {
    let signal_rx = channels.signals.notifications();
    loop {
        crossbeam_channel::select! {
            recv(channels.input) -> message => match message {
                Ok(AppEvent::Input(key)) => {
                    return action_to_flow(app.handle_key(key));
                }
                Ok(AppEvent::Mouse(mouse)) => {
                    return action_to_flow(app.handle_mouse(mouse));
                }
                Ok(AppEvent::Resize(width, height)) => {
                    app.set_terminal_size(width, height);
                    return Flow::Continue;
                }
                Err(_) => return Flow::Quit,
            },
            recv(channels.preview) -> message => {
                if let Ok(result) = message
                    && app.apply_worker_result(result)
                {
                    return Flow::Continue;
                }
                // Stale worker result: ignore without redrawing.
            },
            recv(channels.archive) -> message => {
                if let Ok(result) = message
                    && app.apply_archive_result(result)
                {
                    return Flow::Continue;
                }
                // Stale archive result: ignore without redrawing.
            },
            recv(channels.directory) -> message => {
                if let Ok(result) = message
                    && app.apply_dir_result(result)
                {
                    return Flow::Continue;
                }
                // Stale directory snapshot: ignore without redrawing.
            },
            recv(channels.dir_size) -> message => {
                if let Ok(update) = message
                    && app.apply_dir_size_update(update)
                {
                    return Flow::Continue;
                }
                // Stale directory-size update: ignore without redrawing.
            },
            recv(channels.git) -> message => {
                if let Ok(result) = message
                    && app.apply_git_result(result)
                {
                    return Flow::Continue;
                }
                // Stale git status snapshot: ignore without redrawing.
            },
            recv(channels.search) -> message => {
                if let Ok(update) = message
                    && app.apply_search_update(update)
                {
                    return Flow::Continue;
                }
                // Stale search update: ignore without redrawing.
            },
            recv(channels.content_search) -> message => {
                if let Ok(update) = message
                    && app.apply_content_search_update(update)
                {
                    return Flow::Continue;
                }
                // Stale content-search update: ignore without redrawing.
            },
            recv(channels.operation) -> message => {
                if let Ok(event) = message
                    && app.apply_op_event(event)
                {
                    return Flow::Continue;
                }
                // Stale operation event: ignore without redrawing.
            },
            recv(channels.fs) -> message => {
                if let Ok(change) = message
                    && app.apply_fs_change(change)
                {
                    return Flow::Continue;
                }
            },
            recv(signal_rx) -> message => match message {
                Ok(()) => {
                    let pending = channels.signals.take_pending();
                    if pending.terminate {
                        return Flow::Quit;
                    }
                    if pending.winch {
                        if let Ok((width, height)) = crossterm::terminal::size() {
                            app.set_terminal_size(width, height);
                        }
                        return Flow::Continue;
                    }
                }
                Err(_) => return Flow::Quit,
            },
        }
    }
}

fn action_to_flow(action: Action) -> Flow {
    match action {
        Action::Continue => Flow::Continue,
        Action::Quit => Flow::Quit,
        Action::OpenEditor(path) => Flow::OpenEditor(path),
        Action::OpenEditorAt { path, line } => Flow::OpenEditorAt { path, line },
        Action::BulkRenameEditor(request) => Flow::BulkRenameEditor(request),
        Action::RunExecutable(path) => Flow::RunExecutable(path),
        Action::SetMouseCapture(enabled) => Flow::SetMouseCapture(enabled),
        Action::CopyToClipboard(text) => Flow::CopyToClipboard(text),
        Action::RunCommand(spec) => Flow::RunCommand(spec),
        Action::RunCommandWithPaths0 {
            template,
            entry,
            selected,
        } => Flow::RunCommandWithPaths0 {
            template,
            entry,
            selected,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_start_paths_select_cwd_file_and_print_flags() {
        let parsed = parse_args(args(&[
            "--cwd-file",
            "/tmp/cwd",
            "--select",
            "b.txt",
            "--print-cwd",
            "--print-selection",
            "/tmp/a",
            "/tmp/b",
        ]))
        .unwrap();
        assert_eq!(
            parsed.starts,
            vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );
        assert_eq!(parsed.cwd_file, Some(PathBuf::from("/tmp/cwd")));
        assert_eq!(parsed.select, Some(PathBuf::from("b.txt")));
        assert!(parsed.print_cwd);
        assert!(parsed.print_selection);
    }

    #[test]
    fn parses_help_version_and_config_flags() {
        let parsed = parse_args(args(&["--config", "/tmp/kuro.toml", "--write-config"])).unwrap();
        assert_eq!(parsed.config, Some(PathBuf::from("/tmp/kuro.toml")));
        assert!(parsed.write_config);

        assert!(parse_args(args(&["--help"])).unwrap().help);
        assert!(parse_args(args(&["-h"])).unwrap().help);
        assert!(parse_args(args(&["--restore"])).unwrap().restore);
        assert!(
            !parse_args(args(&["--config", "/tmp/kuro.toml"]))
                .unwrap()
                .restore
        );
        assert!(parse_args(args(&["--version"])).unwrap().version);
        assert!(parse_args(args(&["-V"])).unwrap().version);
        assert!(parse_args(args(&["--config"])).is_err());
        assert!(parse_args(args(&["--select"])).is_err());
        assert!(parse_args(args(&["--select", ""])).is_err());
        assert_eq!(parse_args(args(&["--bogus"])).unwrap_err().code, 2);
        let usage = usage_text();
        assert!(usage.contains("--select"));
        assert!(usage.contains("--print-cwd"));
        assert!(usage.contains("--print-selection"));
        assert!(usage.contains("--restore"));
    }

    #[test]
    fn resolves_directory_file_and_extra_start_targets() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = crate::fs::normalize_path(tmp.path());
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("file.txt"), b"x").unwrap();
        let cli = CliArgs {
            starts: vec![
                PathBuf::from("sub"),
                PathBuf::from("file.txt"),
                PathBuf::from("missing"),
            ],
            ..CliArgs::default()
        };
        let targets = resolve_targets(&cli, &root);
        assert_eq!(
            targets[0],
            StartTarget {
                dir: crate::fs::normalize_path(&root.join("sub")),
                select: None,
            }
        );
        assert_eq!(
            targets[1],
            StartTarget {
                dir: crate::fs::normalize_path(&root),
                select: Some("file.txt".to_string()),
            }
        );
        assert_eq!(
            targets[2].dir,
            crate::fs::normalize_path(&root.join("missing"))
        );
        assert_eq!(targets[2].select, None);

        let select_cli = CliArgs {
            starts: vec![],
            select: Some(PathBuf::from("sub")),
            ..CliArgs::default()
        };
        let selected = resolve_targets(&select_cli, &root);
        assert_eq!(
            selected[0],
            StartTarget {
                dir: crate::fs::normalize_path(&root),
                select: Some("sub".to_string()),
            }
        );

        let absolute = CliArgs {
            select: Some(root.join("file.txt")),
            ..CliArgs::default()
        };
        let targets = resolve_targets(&absolute, &root);
        assert_eq!(
            targets[0],
            StartTarget {
                dir: crate::fs::normalize_path(&root),
                select: Some("file.txt".to_string()),
            }
        );
    }
}
