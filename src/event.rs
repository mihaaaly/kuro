//! Unified application events.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};
use crossterm::event::{self, Event, KeyEvent, KeyEventKind, MouseEvent};

/// Maximum number of pending terminal input events buffered for the UI loop.
pub const INPUT_CHANNEL_CAPACITY: usize = 64;

/// Events consumed by the main loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    Input(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
}

impl AppEvent {
    /// Converts a raw terminal event, filtering out key releases and unrelated
    /// terminal events while keeping key repeats for smooth scrolling.
    pub fn from_terminal_event(event: &Event) -> Option<Self> {
        match *event {
            Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                Some(Self::Input(key))
            }
            Event::Mouse(mouse) => Some(Self::Mouse(mouse)),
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
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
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
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        let _gate = self
            .control
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }

    /// Lets the reader resume polling stdin.
    pub fn resume(&self) {
        *self
            .control
            .paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
        self.control.resume.notify_all();
    }

    /// Stops the reader thread and waits for it to exit.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        *self
            .control
            .paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
        self.control.resume.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for InputHandle {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.stop.store(true, Ordering::SeqCst);
            self.control.resume.notify_all();
            if let Some(handle) = self.handle.take() {
                drop(handle);
            }
        } else {
            self.shutdown();
        }
    }
}

/// Spawns a thread that polls terminal input and forwards meaningful events
/// through a channel. The main loop selects on this channel alongside preview
/// results, so it wakes only when something actually happened.
pub fn spawn_input_thread() -> io::Result<InputHandle> {
    let (tx, rx) = bounded(INPUT_CHANNEL_CAPACITY);
    let control = Arc::new(InputControl {
        gate: Mutex::new(()),
        paused: Mutex::new(false),
        resume: Condvar::new(),
    });
    let stop = Arc::new(AtomicBool::new(false));
    let thread_control = Arc::clone(&control);
    let thread_stop = Arc::clone(&stop);
    let handle = std::thread::Builder::new()
        .name("input-reader".into())
        .spawn(move || input_loop(&tx, &thread_control, &thread_stop))?;
    Ok(InputHandle {
        receiver: rx,
        control,
        stop,
        handle: Some(handle),
    })
}

fn input_loop(tx: &Sender<AppEvent>, control: &Arc<InputControl>, stop: &Arc<AtomicBool>) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let gate = control
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let paused = *control
            .paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if paused {
            drop(gate);
            let mut paused = control
                .paused
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while *paused && !stop.load(Ordering::SeqCst) {
                paused = control
                    .resume
                    .wait(paused)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            continue;
        }

        match event::poll(Duration::from_millis(100)) {
            Ok(true) => match event::read() {
                Ok(raw) => {
                    drop(gate);
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Some(event) = AppEvent::from_terminal_event(&raw)
                        && !send_input_event(tx, event, stop)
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

fn send_input_event(tx: &Sender<AppEvent>, mut event: AppEvent, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match tx.send_timeout(event, Duration::from_millis(25)) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(returned)) => event = returned,
            Err(SendTimeoutError::Disconnected(_)) => return false,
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
            AppEvent::from_terminal_event(&Event::Key(press)),
            Some(AppEvent::Input(_))
        ));

        let mut release = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(AppEvent::from_terminal_event(&Event::Key(release)), None);

        let mut repeat = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        repeat.kind = KeyEventKind::Repeat;
        assert!(matches!(
            AppEvent::from_terminal_event(&Event::Key(repeat)),
            Some(AppEvent::Input(_))
        ));
    }

    #[test]
    fn converts_resize_events() {
        assert_eq!(
            AppEvent::from_terminal_event(&Event::Resize(120, 40)),
            Some(AppEvent::Resize(120, 40))
        );
    }
}
