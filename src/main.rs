//! kuro — a fast, low-resource terminal file manager.

mod app;
mod event;
mod fs;
mod ui;

use std::io;
use std::path::PathBuf;

use ratatui::DefaultTerminal;

use crate::app::{Action, AppState};
use crate::event::{AppEvent, read_event};

fn main() -> io::Result<()> {
    let start = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut app = AppState::new(&start);
    let mut terminal = ratatui::try_init()?;
    let result = run(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal, app: &mut AppState) -> io::Result<()> {
    loop {
        terminal.draw(|frame| ui::render(frame, app))?;
        match read_event()? {
            AppEvent::Input(key) => {
                if app.handle_key(key) == Action::Quit {
                    return Ok(());
                }
            }
            AppEvent::Resize(_, _) => {}
        }
    }
}
