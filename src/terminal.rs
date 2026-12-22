//! Terminal lifecycle: initialization, restore, panic hook, and suspension
//! helpers that never issue cursor-position (DSR) queries.

use std::ffi::OsStr;
use std::io::{self, IsTerminal, Write};

use crossbeam_channel::Receiver;
use crossterm::cursor::{MoveTo, Show};
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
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
    let screen_result = crossterm::execute!(
        io::stdout(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        Show
    );
    raw_result?;
    screen_result
}

/// Enables or disables terminal mouse reporting. Keyboard-only mode keeps
/// capture disabled so terminals do not generate mouse events at all.
pub fn set_mouse_capture(enabled: bool) -> io::Result<()> {
    if enabled {
        crossterm::execute!(io::stdout(), EnableMouseCapture)
    } else {
        crossterm::execute!(io::stdout(), DisableMouseCapture)
    }
}

/// Writes `text` to the terminal clipboard using the OSC 52 sequence. The
/// text travels through the terminal only; no desktop clipboard is touched.
pub fn copy_to_clipboard(text: &str) -> io::Result<()> {
    let sequence = osc52_sequence(text);
    let mut stdout = io::stdout().lock();
    stdout.write_all(sequence.as_bytes())?;
    stdout.flush()
}

/// Formats the OSC 52 escape sequence for `text` (testable pure helper).
pub fn osc52_sequence(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()))
}

/// Minimal standard base64 encoder so clipboard support needs no extra crate.
pub fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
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

/// Returns true when `TERM` identifies a dumb/non-interactive terminal.
pub fn is_dumb_terminal() -> bool {
    is_dumb_term(Some(
        std::env::var_os("TERM")
            .as_deref()
            .unwrap_or(OsStr::new("xterm")),
    ))
}

fn is_dumb_term(term: Option<&OsStr>) -> bool {
    let Some(term) = term.and_then(|value| value.to_str()) else {
        return false;
    };
    term.trim().eq_ignore_ascii_case("dumb")
}

/// Returns whether the terminal capability probe (Kitty/Sixel/iTerm2 query)
/// should run. Probing is skipped for non-TTY output, `TERM=dumb`/unset, and
/// tmux/screen sessions where passthrough may be disabled, falling back to
/// halfblocks immediately instead of waiting on the bounded probe timeout.
pub fn should_probe_capabilities() -> bool {
    let term = std::env::var_os("TERM");
    let multiplexer = std::env::var_os("TMUX").is_some() || std::env::var_os("STY").is_some();
    should_probe_capabilities_for(term.as_deref(), io::stdout().is_terminal(), multiplexer)
}

fn should_probe_capabilities_for(
    term: Option<&OsStr>,
    stdout_is_tty: bool,
    multiplexer: bool,
) -> bool {
    if !stdout_is_tty || multiplexer {
        return false;
    }
    let Some(term) = term.and_then(|value| value.to_str()).map(str::trim) else {
        return false;
    };
    let lower = term.to_ascii_lowercase();
    if lower.is_empty() || matches!(lower.as_str(), "dumb" | "unknown") {
        return false;
    }
    if lower.starts_with("screen") || lower.starts_with("tmux") {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encodes_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"hello world"), "aGVsbG8gd29ybGQ=");
    }

    #[test]
    fn osc52_sequence_wraps_base64() {
        let sequence = osc52_sequence("/tmp/a.txt");
        assert!(sequence.starts_with("\x1b]52;c;"));
        assert!(sequence.ends_with("\x07"));
        assert!(sequence.contains("L3RtcC9hLnR4dA=="));
    }

    #[test]
    fn capability_probe_skips_dumb_non_tty_and_multiplexers() {
        assert!(should_probe_capabilities_for(
            Some(OsStr::new("xterm-kitty")),
            true,
            false
        ));
        assert!(!should_probe_capabilities_for(
            Some(OsStr::new("dumb")),
            true,
            false
        ));
        assert!(!should_probe_capabilities_for(None, true, false));
        assert!(!should_probe_capabilities_for(
            Some(OsStr::new("xterm-256color")),
            false,
            false
        ));
        assert!(!should_probe_capabilities_for(
            Some(OsStr::new("tmux-256color")),
            true,
            false
        ));
        assert!(!should_probe_capabilities_for(
            Some(OsStr::new("screen-256color")),
            true,
            false
        ));
        assert!(!should_probe_capabilities_for(
            Some(OsStr::new("xterm-kitty")),
            true,
            true
        ));
    }

    #[test]
    fn dumb_terminal_detection_is_case_insensitive() {
        assert!(is_dumb_term(Some(OsStr::new("dumb"))));
        assert!(is_dumb_term(Some(OsStr::new(" DUMB "))));
        assert!(!is_dumb_term(Some(OsStr::new("xterm-256color"))));
        assert!(!is_dumb_term(None));
    }
}
