//! kuro — a fast, low-resource terminal file manager.

mod app;
mod event;
mod fs;
mod preview;
mod ui;

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crossbeam_channel::Receiver;
use ratatui::DefaultTerminal;
use ratatui_image::picker::Picker;
use ratatui_image::picker::cap_parser::QueryStdioOptions;

use crate::app::{Action, AppState};
use crate::event::AppEvent;
use crate::preview::PreviewRegistry;
use crate::preview::worker::{PreviewResult, PreviewWorker};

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
    OpenExternal(PathBuf),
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
        terminal.draw(|frame| ui::render(frame, app))?;
        match wait_for_update(&input_rx, &result_rx, app) {
            Flow::Continue => {}
            Flow::Quit => return Ok(()),
            Flow::OpenEditor(path) => {
                suspend_for_editor(terminal, app, &input, &input_rx, &path)?;
            }
            Flow::OpenExternal(path) => {
                if let Err(err) = open_external(&path) {
                    app.status_error = Some(format!("{}: {err}", path.display()));
                }
            }
        }
    }
}

/// Releases the terminal, runs `$EDITOR`, then restores the TUI.
fn suspend_for_editor(
    terminal: &mut DefaultTerminal,
    app: &mut AppState,
    input: &event::InputHandle,
    input_rx: &Receiver<AppEvent>,
    path: &Path,
) -> io::Result<()> {
    input.pause();
    ratatui::restore();
    let _ = crossterm::execute!(io::stdout(), crossterm::cursor::Show);
    let editor_result = open_in_editor(path);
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
    if let Err(err) = editor_result {
        app.status_error = Some(format!("{}: {err}", path.display()));
    }
    Ok(())
}

/// Opens a non-text file with the system default application. The child is
/// reaped on a detached thread so the TUI stays responsive.
fn open_external(path: &Path) -> io::Result<()> {
    let opener = std::env::var("OPENER")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                "open".to_string()
            } else {
                "xdg-open".to_string()
            }
        });
    let mut parts = opener.split_whitespace();
    let program = parts.next().unwrap_or("xdg-open");
    let mut child = Command::new(program)
        .args(parts)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn open_in_editor(path: &Path) -> io::Result<()> {
    let editor = std::env::var("EDITOR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "vi".to_string());
    let mut parts = editor.split_whitespace();
    let program = parts.next().unwrap_or("vi");
    let status = Command::new(program).args(parts).arg(path).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} exited with {status}")))
    }
}

/// Blocks until an input, resize, or fresh preview result changes app state.
fn wait_for_update(
    input_rx: &Receiver<AppEvent>,
    result_rx: &Receiver<PreviewResult>,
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
                        Action::OpenExternal(path) => Flow::OpenExternal(path),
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
                    && app.apply_preview_result(result)
                {
                    return Flow::Continue;
                }
                // Stale preview result: ignore without redrawing.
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
