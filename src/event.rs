//! Unified application events.

use std::io;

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

/// Blocks until the next meaningful terminal event arrives.
///
/// Blocking here is what keeps idle CPU at zero: the loop only wakes on input
/// or resize.
pub fn read_event() -> io::Result<AppEvent> {
    loop {
        let raw = event::read()?;
        if let Some(event) = AppEvent::from_terminal_event(raw) {
            return Ok(event);
        }
    }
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
