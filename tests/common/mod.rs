//! Shared PTY test harness for driving the real `kuro` binary.

#![cfg(unix)]
#![allow(dead_code)]

use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub fn kuro_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_kuro"))
}

/// Writes a minimal valid config file into `dir`.
pub fn write_config(dir: &Path, extra: &str) -> PathBuf {
    let path = dir.join("kuro-config.toml");
    std::fs::write(&path, format!("version = 1\nmouse = false\n{extra}"))
        .expect("write test config");
    path
}

fn set_winsize(fd: RawFd, cols: u16, rows: u16) {
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let result = unsafe { libc::ioctl(fd, libc::TIOCSWINSZ as _, &ws) };
    assert_eq!(result, 0, "TIOCSWINSZ failed");
}

/// A child process attached to a real pseudoterminal with a vt100 screen
/// parser consuming every byte it writes.
pub struct PtySession {
    master: File,
    child: Child,
    parser: vt100::Parser,
    raw: Vec<u8>,
    eof: bool,
}

impl PtySession {
    pub fn spawn(
        args: &[OsString],
        cwd: &Path,
        cols: u16,
        rows: u16,
        envs: &[(&str, &str)],
    ) -> Self {
        let mut master_fd: RawFd = -1;
        let mut slave_fd: RawFd = -1;
        let result = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(
            result,
            0,
            "openpty failed: {}",
            std::io::Error::last_os_error()
        );
        set_winsize(slave_fd, cols, rows);

        let slave_in = unsafe { File::from_raw_fd(libc::dup(slave_fd)) };
        let slave_out = unsafe { File::from_raw_fd(libc::dup(slave_fd)) };
        let slave_err = unsafe { File::from_raw_fd(slave_fd) };

        let mut command = Command::new(kuro_bin());
        command
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::from(slave_in))
            .stdout(Stdio::from(slave_out))
            .stderr(Stdio::from(slave_err))
            .env("TERM", "xterm-256color")
            .env_remove("TMUX")
            .env_remove("STY")
            .env_remove("EDITOR")
            .env_remove("VISUAL")
            .env_remove("KURO_MOUSE");
        for (key, value) in envs {
            command.env(key, value);
        }
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("spawn kuro under pty");

        let flags = unsafe { libc::fcntl(master_fd, libc::F_GETFL) };
        assert!(flags >= 0, "fcntl F_GETFL failed");
        let result = unsafe { libc::fcntl(master_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
        assert_eq!(result, 0, "fcntl F_SETFL O_NONBLOCK failed");

        let master = unsafe { File::from_raw_fd(master_fd) };
        let parser = vt100::Parser::new(
            NonZeroU16::new(rows.max(1)).unwrap(),
            NonZeroU16::new(cols.max(1)).unwrap(),
            0,
        );
        Self {
            master,
            child,
            parser,
            raw: Vec::new(),
            eof: false,
        }
    }

    pub fn spawn_kuro(
        config: &Path,
        workdir: &Path,
        extra_args: &[OsString],
        cols: u16,
        rows: u16,
    ) -> Self {
        let mut args: Vec<OsString> = vec!["--config".into(), config.into()];
        args.extend(extra_args.iter().cloned());
        args.push(workdir.into());
        Self::spawn(&args, workdir, cols, rows, &[])
    }

    pub fn pid(&self) -> i32 {
        self.child.id().cast_signed()
    }

    pub fn raw_output(&self) -> &[u8] {
        &self.raw
    }

    pub fn raw_lossy(&self) -> String {
        String::from_utf8_lossy(&self.raw).into_owned()
    }

    pub fn screen_text(&self) -> String {
        self.parser.screen().contents()
    }

    pub fn screen_size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (cols.get(), rows.get())
    }

    /// Drains available PTY output without blocking for more than `timeout`.
    pub fn pump(&mut self, timeout: Duration) {
        if self.eof {
            std::thread::sleep(timeout.min(Duration::from_millis(5)));
            return;
        }
        let fd = self.master.as_raw_fd();
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        let ready = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
        if ready <= 0 {
            return;
        }
        let mut buffer = [0u8; 8192];
        loop {
            match self.master.read(&mut buffer) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(count) => {
                    let bytes = &buffer[..count];
                    self.raw.extend_from_slice(bytes);
                    self.parser.process(bytes);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) if err.raw_os_error() == Some(libc::EIO) => {
                    self.eof = true;
                    break;
                }
                Err(err) => panic!("PTY read failed: {err}"),
            }
        }
    }

    /// Pumps output until the rendered screen or raw stream matches.
    pub fn wait_for(
        &mut self,
        timeout: Duration,
        mut predicate: impl FnMut(&str, &[u8]) -> bool,
    ) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump(Duration::from_millis(20));
            let screen = self.screen_text();
            if predicate(&screen, &self.raw) {
                return screen;
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                // Drain any remaining buffered output before failing.
                self.eof = true;
                panic!(
                    "child exited early with {status}\n--- screen ---\n{screen}\n--- raw tail ---\n{}",
                    tail(&self.raw_lossy(), 2000)
                );
            }
            if Instant::now() >= deadline {
                panic!(
                    "timed out waiting for PTY condition\n--- screen ---\n{screen}\n--- raw tail ---\n{}",
                    tail(&self.raw_lossy(), 2000)
                );
            }
        }
    }

    pub fn wait_for_screen(&mut self, needle: &str, timeout: Duration) -> String {
        self.wait_for(timeout, move |screen, _| screen.contains(needle))
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).expect("write to PTY master");
        self.master.flush().expect("flush PTY master");
    }

    pub fn send_text(&mut self, text: &str) {
        self.send(text.as_bytes());
    }

    pub fn send_key(&mut self, key: &str) {
        match key {
            "Enter" => self.send(b"\r"),
            "Esc" => self.send(b"\x1b"),
            "Tab" => self.send(b"\t"),
            "Backspace" => self.send(b"\x7f"),
            "Up" => self.send(b"\x1b[A"),
            "Down" => self.send(b"\x1b[B"),
            "Right" => self.send(b"\x1b[C"),
            "Left" => self.send(b"\x1b[D"),
            other => self.send(other.as_bytes()),
        }
    }

    pub fn signal(&self, signal: i32) {
        let result = unsafe { libc::kill(self.pid(), signal) };
        assert_eq!(
            result,
            0,
            "kill({signal}) failed: {}",
            std::io::Error::last_os_error()
        );
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        // TIOCSWINSZ on the master sends SIGWINCH to the terminal's foreground
        // process group; sending an extra signal races crossterm's resize handling.
        set_winsize(self.master.as_raw_fd(), cols, rows);
        self.parser.set_size(
            NonZeroU16::new(rows.max(1)).unwrap(),
            NonZeroU16::new(cols.max(1)).unwrap(),
        );
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump(Duration::from_millis(20));
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                // Drain whatever the process wrote before exiting.
                self.eof = false;
                for _ in 0..5 {
                    self.pump(Duration::from_millis(5));
                }
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                panic!(
                    "timed out waiting for child exit\n--- screen ---\n{}\n--- raw tail ---\n{}",
                    self.screen_text(),
                    tail(&self.raw_lossy(), 2000)
                );
            }
        }
    }

    pub fn alt_screen_enters(&self) -> usize {
        count_bytes(&self.raw, b"\x1b[?1049h")
    }

    pub fn alt_screen_leaves(&self) -> usize {
        count_bytes(&self.raw, b"\x1b[?1049l")
    }

    pub fn contains_dsr_query(&self) -> bool {
        self.raw.windows(4).any(|window| window == b"\x1b[6n")
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn count_bytes(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

fn tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    text.chars().skip(count - max_chars).collect()
}
