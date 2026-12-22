//! Terminal lifecycle: initialization, restore, panic hook, and suspension
//! helpers that never issue cursor-position (DSR) queries.

use std::io;

use crossbeam_channel::Receiver;
use crossterm::cursor::{MoveTo, Show};
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::DefaultTerminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;

use crate::event::{AppEvent, InputHandle};

/// Installs a panic hook that restores the terminal before running the
/// previously installed hook.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore_terminal();
        previous(info);
    }));
}

/// Enables raw mode, enters the alternate screen, and creates the terminal
/// without installing another panic hook.
pub fn init_terminal() -> io::Result<DefaultTerminal> {
    crossterm::terminal::enable_raw_mode()?;
    if let Err(err) = crossterm::execute!(io::stdout(), EnterAlternateScreen) {
        let _ = crossterm::terminal::disable_raw_mode();
        return Err(err);
    }
    let backend = CrosstermBackend::new(io::stdout());
    match ratatui::Terminal::new(backend) {
        Ok(terminal) => Ok(terminal),
        Err(err) => {
            let _ = restore_terminal();
            Err(err)
        }
    }
}

/// Restores the terminal: disables raw mode, leaves the alternate screen,
/// and shows the cursor. Never queries cursor position.
pub fn restore_terminal() -> io::Result<()> {
    let raw_result = crossterm::terminal::disable_raw_mode();
    let screen_result = crossterm::execute!(io::stdout(), LeaveAlternateScreen, Show);
    raw_result?;
    screen_result
}

/// Clears the screen and homes the cursor using plain CSI sequences (no DSR).
pub fn clear_screen() -> io::Result<()> {
    crossterm::execute!(io::stdout(), Clear(ClearType::All), MoveTo(0, 0))
}

/// Resets Ratatui's buffers and clears the screen so the next draw repaints
/// everything without graphics artifacts or DSR queries.
pub fn force_full_redraw(terminal: &mut DefaultTerminal) -> io::Result<()> {
    let size = terminal.size()?;
    terminal.resize(Rect::new(0, 0, size.width, size.height))?;
    clear_screen()
}

/// Releases the terminal for an external terminal program or editor. Pauses
/// the input reader first so it stops touching stdin before raw mode ends.
pub fn suspend_tui(input: &InputHandle) -> io::Result<()> {
    input.pause();
    let result = restore_terminal();
    if result.is_err() {
        input.resume();
    }
    result
}

/// Re-acquires the terminal after an external program or editor finishes,
/// clears stale screen contents without DSR queries, drains input typed while
/// suspended, and resumes input polling.
pub fn resume_tui(
    terminal: &mut DefaultTerminal,
    input: &InputHandle,
    input_rx: &Receiver<AppEvent>,
) -> io::Result<()> {
    match init_terminal() {
        Ok(new_terminal) => {
            *terminal = new_terminal;
            let clear_result = clear_screen();
            while input_rx.try_recv().is_ok() {}
            input.resume();
            clear_result?;
            let size = terminal.size()?;
            terminal.resize(Rect::new(0, 0, size.width, size.height))?;
            Ok(())
        }
        Err(err) => {
            input.resume();
            Err(err)
        }
    }
}
