//! Unix signal handling (SIGINT/SIGTERM/SIGWINCH) delivered to the UI loop.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, bounded};
use signal_hook::consts::signal::{SIGINT, SIGTERM, SIGWINCH};
use signal_hook::iterator::{Handle, Signals};

/// Coalesced pending signal state read by the main loop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingSignals {
    pub terminate: bool,
    pub winch: bool,
}

/// Handle to the signal-listener thread.
pub struct SignalHandle {
    notifications: Receiver<()>,
    pending: Arc<Mutex<PendingSignals>>,
    _notification_keepalive: Sender<()>,
    ignore_sigint: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    close: Option<Handle>,
    join: Option<JoinHandle<()>>,
}

impl SignalHandle {
    /// Installs handlers for SIGINT, SIGTERM, and SIGWINCH and starts a
    /// background thread that records them without blocking.
    pub fn spawn() -> io::Result<Self> {
        let mut signals = Signals::new([SIGINT, SIGTERM, SIGWINCH])?;
        let close = signals.handle();
        let pending = Arc::new(Mutex::new(PendingSignals::default()));
        let (notify_tx, notifications) = bounded::<()>(1);
        let notification_keepalive = notify_tx.clone();
        let ignore_sigint = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_pending = Arc::clone(&pending);
        let thread_ignore_sigint = Arc::clone(&ignore_sigint);
        let thread_stop = Arc::clone(&stop);

        let join = thread::Builder::new()
            .name("signals".into())
            .spawn(move || {
                for signal in &mut signals {
                    if thread_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if signal == SIGINT && thread_ignore_sigint.load(Ordering::SeqCst) {
                        continue;
                    }
                    let mut pending = thread_pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match signal {
                        SIGINT | SIGTERM => pending.terminate = true,
                        SIGWINCH => pending.winch = true,
                        _ => continue,
                    }
                    drop(pending);
                    let _ = notify_tx.try_send(());
                }
            })?;

        Ok(Self {
            notifications,
            pending,
            _notification_keepalive: notification_keepalive,
            ignore_sigint,
            stop,
            close: Some(close),
            join: Some(join),
        })
    }

    /// Suppresses `SIGINT` termination while an interactive child process owns
    /// the foreground terminal (for example `$EDITOR` or a shell handler).
    pub fn set_ignore_sigint(&self, ignore: bool) {
        self.ignore_sigint.store(ignore, Ordering::SeqCst);
    }

    /// Channel that becomes ready when signal state changes.
    pub fn notifications(&self) -> &Receiver<()> {
        &self.notifications
    }

    /// Reads and clears the coalesced pending signals.
    pub fn take_pending(&self) -> PendingSignals {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *pending)
    }

    /// Stops the listener thread and unregisters its signal actions.
    pub fn shutdown(&mut self) {
        if self.join.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(close) = self.close.take() {
            close.close();
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for SignalHandle {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(close) = self.close.take() {
                close.close();
            }
            if let Some(join) = self.join.take() {
                drop(join);
            }
        } else {
            self.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn records_termination_signals_and_ignores_sigint_while_suspended() {
        let signals = SignalHandle::spawn().expect("signal handlers should install");

        signals.set_ignore_sigint(true);
        signal_hook::low_level::raise(SIGINT).expect("raise should succeed");
        assert!(
            signals
                .notifications()
                .recv_timeout(Duration::from_millis(80))
                .is_err()
        );
        assert!(!signals.take_pending().terminate);

        signals.set_ignore_sigint(false);
        signal_hook::low_level::raise(SIGINT).expect("raise should succeed");
        signals
            .notifications()
            .recv_timeout(Duration::from_secs(2))
            .expect("SIGINT should resume after unsuspending");
        assert!(signals.take_pending().terminate);
        assert!(!signals.take_pending().terminate);

        signal_hook::low_level::raise(SIGTERM).expect("raise should succeed");
        signals
            .notifications()
            .recv_timeout(Duration::from_secs(2))
            .expect("signal notification should arrive");
        let pending = signals.take_pending();
        assert!(pending.terminate);
        assert!(!signals.take_pending().terminate);
    }
}
