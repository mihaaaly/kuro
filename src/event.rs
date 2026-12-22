//! Unified application events.

use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, unbounded};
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

struct InputControl {
    /// Held by the reader around poll/read so `pause` can wait for it to stop
    /// touching stdin before an external program takes over the terminal.
    gate: Mutex<()>,
    paused: Mutex<bool>,
    resume: Condvar,
}

/// Handle to the background terminal input reader thread.
pub struct InputHandle {
    receiver: Receiver<AppEvent>,
    control: Arc<InputControl>,
}

impl InputHandle {
    /// Channel on which terminal events arrive.
    pub fn receiver(&self) -> &Receiver<AppEvent> {
        &self.receiver
    }

    /// Stops the reader from touching stdin and waits until it is safe for
    /// another process to use the terminal.
    pub fn pause(&self) {
        *self
            .control
            .paused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        let _gate = self
            .control
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }

    /// Lets the reader resume polling stdin.
    pub fn resume(&self) {
        *self
            .control
            .paused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = false;
        self.control.resume.notify_all();
    }
}

/// Spawns a thread that polls terminal input and forwards meaningful events
/// through a channel. The main loop selects on this channel alongside preview
/// results, so it wakes only when something actually happened.
pub fn spawn_input_thread() -> io::Result<InputHandle> {
    let (tx, rx) = unbounded();
    let control = Arc::new(InputControl {
        gate: Mutex::new(()),
        paused: Mutex::new(false),
        resume: Condvar::new(),
    });
    let thread_control = Arc::clone(&control);
    std::thread::Builder::new()
        .name("input-reader".into())
        .spawn(move || input_loop(tx, thread_control))?;
    Ok(InputHandle {
        receiver: rx,
        control,
    })
}

fn input_loop(tx: Sender<AppEvent>, control: Arc<InputControl>) {
    loop {
        let gate = control
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let paused = *control
            .paused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if paused {
            drop(gate);
            let mut paused = control
                .paused
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while *paused {
                paused = control
                    .resume
                    .wait(paused)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            continue;
        }

        match event::poll(Duration::from_millis(100)) {
            Ok(true) => match event::read() {
                Ok(raw) => {
                    drop(gate);
                    if let Some(event) = AppEvent::from_terminal_event(raw)
                        && tx.send(event).is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            },
            Ok(false) => {}
            Err(_) => break,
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
