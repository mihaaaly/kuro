//! kuro — a fast, low-resource terminal file manager.

mod app;
mod event;
mod fs;
mod open;
mod preview;
mod signals;
mod terminal;
mod ui;
mod viewer;

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crossbeam_channel::Receiver;
use ratatui::DefaultTerminal;
use ratatui_image::picker::Picker;
use ratatui_image::picker::cap_parser::QueryStdioOptions;

use crate::app::{Action, AppState};
use crate::event::AppEvent;
use crate::fs::dir::DirResult;
use crate::fs::op_worker::OpEvent;
use crate::fs::search::SearchUpdate;
use crate::fs::watcher::{FsChange, FsWatcher};
use crate::preview::PreviewRegistry;
use crate::preview::worker::{PreviewWorker, WorkerResult};
use crate::signals::SignalHandle;

#[derive(Debug, Default, PartialEq, Eq)]
struct CliArgs {
    start: Option<PathBuf>,
    cwd_file: Option<PathBuf>,
}

fn parse_args<I>(args: I) -> io::Result<CliArgs>
where
    I: IntoIterator<Item = OsString>,
{
    let mut parsed = CliArgs::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let text = arg.to_str();
        if text == Some("--cwd-file") {
            let Some(value) = iter.next() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--cwd-file requires a path",
                ));
            };
            parsed.cwd_file = Some(PathBuf::from(value));
        } else if parsed.start.is_none() {
            parsed.start = Some(PathBuf::from(arg));
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unexpected argument: {}", arg.to_string_lossy()),
            ));
        }
    }
    Ok(parsed)
}

fn main() -> io::Result<()> {
    let cli = parse_args(std::env::args_os().skip(1))?;
    let start = cli
        .start
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let picker = Picker::from_query_stdio_with_options(QueryStdioOptions {
        timeout_ms: 250,
        ..Default::default()
    })
    .unwrap_or_else(|_| Picker::halfblocks());
    let mut app = AppState::new(&start);
    app.set_editor(open::configured_editor());
    terminal::install_panic_hook();
    let mut terminal = terminal::init_terminal()?;
    let result = run(&mut terminal, &mut app, picker);
    let restore_result = terminal::restore_terminal();
    let write_result = match cli.cwd_file {
        Some(path) => std::fs::write(&path, app.cwd.to_string_lossy().as_bytes()),
        None => Ok(()),
    };
    result?;
    restore_result?;
    write_result?;
    Ok(())
}

enum Flow {
    Continue,
    Quit,
    OpenEditor(PathBuf),
    RunExecutable(PathBuf),
    SetMouseCapture(bool),
    CopyToClipboard(String),
}

struct LoopChannels<'a> {
    input: &'a Receiver<AppEvent>,
    preview: &'a Receiver<WorkerResult>,
    directory: &'a Receiver<DirResult>,
    search: &'a Receiver<SearchUpdate>,
    operation: &'a Receiver<OpEvent>,
    fs: &'a Receiver<FsChange>,
    signals: &'a SignalHandle,
}

fn run(terminal: &mut DefaultTerminal, app: &mut AppState, picker: Picker) -> io::Result<()> {
    let size = terminal.size()?;
    app.set_terminal_size(size.width, size.height);

    let mut input = event::spawn_input_thread()?;
    let input_rx = input.receiver().clone();

    let worker = PreviewWorker::spawn(PreviewRegistry::with_picker(picker));
    let result_rx = worker.results().clone();
    app.attach_preview_worker(worker);

    let dir_rx = app
        .directory_results()
        .expect("directory worker should be available");
    let search_rx = app
        .search_results()
        .expect("search worker should be available");
    let op_rx = app
        .operation_results()
        .expect("operation worker should be available");
    if app.mouse_enabled
        && let Err(err) = terminal::set_mouse_capture(true)
    {
        app.status_error = Some(format!("mouse capture: {err}"));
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
        terminal, app, &input, &input_rx, &result_rx, &dir_rx, &search_rx, &op_rx, &fs_rx, &signals,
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
    dir_rx: &Receiver<DirResult>,
    search_rx: &Receiver<SearchUpdate>,
    op_rx: &Receiver<OpEvent>,
    fs_rx: &Receiver<FsChange>,
    signals: &SignalHandle,
) -> io::Result<()> {
    let channels = LoopChannels {
        input: input_rx,
        preview: preview_rx,
        directory: dir_rx,
        search: search_rx,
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
                if let Err(err) =
                    suspend_and_run(terminal, app, input, input_rx, || open_in_editor(&path))
                {
                    app.status_error = Some(format!("{}: {err}", path.display()));
                }
            }
            Flow::RunExecutable(path) => {
                let cwd = app.cwd.clone();
                let display_path = path.clone();
                if let Err(err) = suspend_and_run(terminal, app, input, input_rx, || {
                    run_executable(&path, &cwd)
                }) {
                    app.status_error = Some(format!("{}: {err}", display_path.display()));
                }
            }
            Flow::SetMouseCapture(enabled) => {
                if let Err(err) = terminal::set_mouse_capture(enabled) {
                    app.status_error = Some(format!("mouse capture: {err}"));
                }
            }
            Flow::CopyToClipboard(text) => match terminal::copy_to_clipboard(&text) {
                Ok(()) => {
                    app.status_message = Some(format!(
                        "Copied {} path(s) to terminal clipboard (OSC 52)",
                        text.lines().count().max(1)
                    ));
                    app.status_error = None;
                }
                Err(err) => {
                    app.status_error = Some(format!(
                        "OSC 52 clipboard unavailable ({err}); path: {text}"
                    ));
                    app.status_message = None;
                }
            },
        }
    }
}

/// Releases the terminal, runs `action`, then restores the TUI and refreshes
/// the directory. No DSR queries are issued on return.
fn suspend_and_run(
    terminal: &mut DefaultTerminal,
    app: &mut AppState,
    input: &event::InputHandle,
    input_rx: &Receiver<AppEvent>,
    action: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    terminal::suspend_tui(input)?;
    let action_result = action();
    terminal::resume_tui(terminal, input, input_rx)?;
    if app.mouse_enabled {
        let _ = terminal::set_mouse_capture(true);
    }

    let size = terminal.size()?;
    app.set_terminal_size(size.width, size.height);
    app.reload_after_external_change();
    action_result
}

fn open_in_editor(path: &Path) -> io::Result<()> {
    let editor = crate::open::configured_editor()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "$EDITOR is not set"))?;
    let mut parts = editor.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "$EDITOR is empty"))?;
    let status = Command::new(program).args(parts).arg(path).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} exited with {status}")))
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
            recv(channels.directory) -> message => {
                if let Ok(result) = message
                    && app.apply_dir_result(result)
                {
                    return Flow::Continue;
                }
                // Stale directory snapshot: ignore without redrawing.
            },
            recv(channels.search) -> message => {
                if let Ok(update) = message
                    && app.apply_search_update(update)
                {
                    return Flow::Continue;
                }
                // Stale search update: ignore without redrawing.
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
        Action::RunExecutable(path) => Flow::RunExecutable(path),
        Action::SetMouseCapture(enabled) => Flow::SetMouseCapture(enabled),
        Action::CopyToClipboard(text) => Flow::CopyToClipboard(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_start_path_and_cwd_file() {
        let parsed = parse_args(args(&["--cwd-file", "/tmp/cwd", "/tmp/start"])).unwrap();
        assert_eq!(parsed.start, Some(PathBuf::from("/tmp/start")));
        assert_eq!(parsed.cwd_file, Some(PathBuf::from("/tmp/cwd")));

        let parsed = parse_args(args(&["/tmp/start", "--cwd-file", "/tmp/cwd"])).unwrap();
        assert_eq!(parsed.start, Some(PathBuf::from("/tmp/start")));
        assert_eq!(parsed.cwd_file, Some(PathBuf::from("/tmp/cwd")));
    }

    #[test]
    fn rejects_missing_cwd_file_value_and_extra_paths() {
        assert!(parse_args(args(&["--cwd-file"])).is_err());
        assert!(parse_args(args(&["a", "b"])).is_err());
    }
}
