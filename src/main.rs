//! kuro — a fast, low-resource terminal file manager.

mod app;
mod event;
mod fs;
mod preview;
mod ui;

use std::io;
use std::path::PathBuf;

use crossbeam_channel::Receiver;
use ratatui::DefaultTerminal;
use ratatui_image::picker::Picker;

use crate::app::{Action, AppState};
use crate::event::AppEvent;
use crate::preview::PreviewRegistry;
use crate::preview::worker::{PreviewResult, PreviewWorker};

fn main() -> io::Result<()> {
    let start = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    let mut app = AppState::new(&start);
    let mut terminal = ratatui::try_init()?;
    let result = run(&mut terminal, &mut app, picker);
    ratatui::restore();
    result
}

enum Flow {
    Continue,
    Quit,
}

fn run(terminal: &mut DefaultTerminal, app: &mut AppState, picker: Picker) -> io::Result<()> {
    let size = terminal.size()?;
    app.set_terminal_size(size.width, size.height);
    let input_rx = event::spawn_input_thread()?;
    let worker = PreviewWorker::spawn(PreviewRegistry::with_picker(picker));
    let result_rx = worker.results().clone();
    app.attach_preview_worker(worker);

    loop {
        terminal.draw(|frame| ui::render(frame, app))?;
        if let Flow::Quit = wait_for_update(&input_rx, &result_rx, app) {
            return Ok(());
        }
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
                    return if app.handle_key(key) == Action::Quit {
                        Flow::Quit
                    } else {
                        Flow::Continue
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
