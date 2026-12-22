//! kuro — a fast, low-resource terminal file manager.

mod app;
mod event;
mod fs;
mod open;
mod preview;
mod ui;
mod viewer;

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crossbeam_channel::Receiver;
use ratatui::DefaultTerminal;
use ratatui::layout::Rect;
use ratatui_image::picker::Picker;
use ratatui_image::picker::cap_parser::QueryStdioOptions;

use crate::app::{Action, AppState};
use crate::event::AppEvent;
use crate::preview::PreviewRegistry;
use crate::preview::worker::{PreviewWorker, WorkerResult};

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
    let mut terminal = ratatui::try_init()?;
    let result = run(&mut terminal, &mut app, picker);
    ratatui::restore();
    let write_result = match cli.cwd_file {
        Some(path) => std::fs::write(&path, app.cwd.to_string_lossy().as_bytes()),
        None => Ok(()),
    };
    result?;
    write_result?;
    Ok(())
}

enum Flow {
    Continue,
    Quit,
    OpenEditor(PathBuf),
    RunExecutable(PathBuf),
}

fn run(terminal: &mut DefaultTerminal, app: &mut AppState, picker: Picker) -> io::Result<()> {
    let size = terminal.size()?;
    app.set_terminal_size(size.width, size.height);
    let input = event::spawn_input_thread()?;
    let input_rx = input.receiver().clone();
    let worker = PreviewWorker::spawn(PreviewRegistry::with_picker(picker));
    let result_rx = worker.results().clone();
    app.attach_preview_worker(worker);

    loop {
        if app.take_needs_clear() {
            force_full_redraw(terminal)?;
        }
        terminal.draw(|frame| ui::render(frame, app))?;
        match wait_for_update(&input_rx, &result_rx, app) {
            Flow::Continue => {}
            Flow::Quit => return Ok(()),
            Flow::OpenEditor(path) => {
                if let Err(err) =
                    suspend_and_run(terminal, app, &input, &input_rx, || open_in_editor(&path))
                {
                    app.status_error = Some(format!("{}: {err}", path.display()));
                }
            }
            Flow::RunExecutable(path) => {
                let cwd = app.cwd.clone();
                let display_path = path.clone();
                if let Err(err) = suspend_and_run(terminal, app, &input, &input_rx, || {
                    run_executable(&path, &cwd)
                }) {
                    app.status_error = Some(format!("{}: {err}", display_path.display()));
                }
            }
        }
    }
}

/// Clears the terminal and resets Ratatui's back buffer without issuing a
/// cursor-position (DSR) query. Used when leaving fullscreen views so
/// graphics protocols do not leave artifacts behind.
fn force_full_redraw(terminal: &mut DefaultTerminal) -> io::Result<()> {
    let size = terminal.size()?;
    terminal.resize(Rect::new(0, 0, size.width, size.height))?;
    Ok(())
}

/// Releases the terminal, runs `action`, then restores the TUI and reloads
/// the directory. No DSR queries are issued on return.
fn suspend_and_run(
    terminal: &mut DefaultTerminal,
    app: &mut AppState,
    input: &event::InputHandle,
    input_rx: &Receiver<AppEvent>,
    action: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    input.pause();
    ratatui::restore();
    let _ = crossterm::execute!(io::stdout(), crossterm::cursor::Show);
    let action_result = action();
    *terminal = ratatui::try_init()?;
    crossterm::execute!(
        io::stdout(),
        crossterm::terminal::Clear(crossterm::terminal::ClearType::All)
    )?;
    while input_rx.try_recv().is_ok() {}
    input.resume();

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

/// Blocks until an input, resize, or fresh preview result changes app state.
fn wait_for_update(
    input_rx: &Receiver<AppEvent>,
    result_rx: &Receiver<WorkerResult>,
    app: &mut AppState,
) -> Flow {
    loop {
        crossbeam_channel::select! {
            recv(input_rx) -> message => match message {
                Ok(AppEvent::Input(key)) => {
                    return match app.handle_key(key) {
                        Action::Continue => Flow::Continue,
                        Action::Quit => Flow::Quit,
                        Action::OpenEditor(path) => Flow::OpenEditor(path),
                        Action::RunExecutable(path) => Flow::RunExecutable(path),
                    };
                }
                Ok(AppEvent::Resize(width, height)) => {
                    app.set_terminal_size(width, height);
                    return Flow::Continue;
                }
                Err(_) => return Flow::Quit,
            },
            recv(result_rx) -> message => {
                if let Ok(result) = message
                    && app.apply_worker_result(result)
                {
                    return Flow::Continue;
                }
                // Stale worker result: ignore without redrawing.
            },
        }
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
