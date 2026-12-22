//! Unified application events.

use std::io;

use crossbeam_channel::{Receiver, unbounded};
use crossterm::event::{self, Event, KeyEvent, KeyEventKind};

/// Events consumed by the main loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    Input(KeyEvent),
    Resize(u16, u16),
}

impl AppEvent {
    /// Converts a raw terminal event, filtering out releases/repeats and
    /// unrelated terminal events.
    pub fn from_terminal_event(event: Event) -> Option<Self> {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => Some(Self::Input(key)),
            Event::Resize(width, height) => Some(Self::Resize(width, height)),
            _ => None,
        }
    }
}

/// Spawns a thread that blocks on terminal input and forwards meaningful
/// events through a channel. The main loop selects on this channel alongside
/// preview results, so it wakes only when something actually happened.
pub fn spawn_input_thread() -> io::Result<Receiver<AppEvent>> {
    let (tx, rx) = unbounded();
    std::thread::Builder::new()
        .name("input-reader".into())
        .spawn(move || {
            while let Ok(raw) = event::read() {
                if let Some(event) = AppEvent::from_terminal_event(raw)
                    && tx.send(event).is_err()
                {
                    break;
                }
            }
        })?;
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};

    #[test]
    fn filters_key_releases_and_keeps_presses() {
        let mut press = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        press.kind = KeyEventKind::Press;
        assert!(matches!(
            AppEvent::from_terminal_event(Event::Key(press)),
            Some(AppEvent::Input(_))
        ));

        let mut release = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(AppEvent::from_terminal_event(Event::Key(release)), None);
    }

    #[test]
    fn converts_resize_events() {
        assert_eq!(
            AppEvent::from_terminal_event(Event::Resize(120, 40)),
            Some(AppEvent::Resize(120, 40))
        );
    }
}
