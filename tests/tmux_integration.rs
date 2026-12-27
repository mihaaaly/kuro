//! tmux integration tests for the real binary: startup latency, terminal
//! fallback, editor round-trip, resize, and signal exit.
//!
//! Each test uses a private tmux server socket so it never interferes with a
//! developer's or CI's existing tmux sessions. Tests skip cleanly when tmux
//! is not installed.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tempfile::TempDir;

const TIMEOUT: Duration = Duration::from_secs(8);

fn tmux_available() -> bool {
    Command::new("tmux")
        .arg("-V")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn write_config(dir: &Path, extra: &str) -> PathBuf {
    let path = dir.join("kuro-config.toml");
    fs::write(&path, format!("version = 1\nmouse = false\n{extra}")).unwrap();
    path
}

fn shell_quote(value: &Path) -> String {
    format!("'{}'", value.to_string_lossy().replace('\'', "'\\''"))
}

#[derive(Debug)]
struct TmuxSession {
    socket: String,
    name: String,
}

impl TmuxSession {
    fn launch(config: &Path, work: &Path, cols: u16, rows: u16) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let socket = format!("kuro-test-{}-{id}", std::process::id());
        let name = format!("kuro-{id}");
        let command = format!(
            "{} --config {} {}",
            shell_quote(Path::new(env!("CARGO_BIN_EXE_kuro"))),
            shell_quote(config),
            shell_quote(work)
        );
        let output = Command::new("tmux")
            .args(["-L", &socket, "new-session", "-d", "-s", &name])
            .args(["-x", &cols.to_string(), "-y", &rows.to_string()])
            .args(["-c", &work.to_string_lossy(), &command])
            .output()
            .expect("run tmux new-session");
        assert!(
            output.status.success(),
            "tmux new-session failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Self { socket, name }
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new("tmux")
            .arg("-L")
            .arg(&self.socket)
            .args(args)
            .output()
            .expect("run tmux")
    }

    fn capture(&self) -> String {
        let output = self.run(&["capture-pane", "-p", "-t", &self.name]);
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn capture_escaped(&self) -> String {
        let output = self.run(&["capture-pane", "-p", "-e", "-t", &self.name]);
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn send_named(&self, key: &str) {
        let output = self.run(&["send-keys", "-t", &self.name, key]);
        assert!(output.status.success(), "tmux send-keys {key} failed");
    }

    fn resize(&self, cols: u16, rows: u16) {
        let output = self.run(&[
            "resize-window",
            "-t",
            &self.name,
            "-x",
            &cols.to_string(),
            "-y",
            &rows.to_string(),
        ]);
        assert!(
            output.status.success(),
            "tmux resize-window failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn pane_pid(&self) -> i32 {
        let output = self.run(&["display-message", "-p", "-t", &self.name, "#{pane_pid}"]);
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<i32>()
            .expect("pane pid")
    }

    fn pane_size(&self) -> (u16, u16) {
        let output = self.run(&[
            "display-message",
            "-p",
            "-t",
            &self.name,
            "#{pane_width}x#{pane_height}",
        ]);
        let text = String::from_utf8_lossy(&output.stdout);
        let mut parts = text.trim().split('x');
        let width = parts
            .next()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let height = parts
            .next()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        (width, height)
    }

    fn is_alive(&self) -> bool {
        self.run(&["has-session", "-t", &self.name])
            .status
            .success()
    }

    fn wait_for(&self, timeout: Duration, mut predicate: impl FnMut(&str) -> bool) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let capture = self.capture();
            if predicate(&capture) {
                return capture;
            }
            if !self.is_alive() {
                panic!("tmux session exited early\n--- capture ---\n{capture}");
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for tmux pane condition\n--- capture ---\n{capture}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_gone(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.is_alive() {
            if Instant::now() >= deadline {
                panic!(
                    "tmux session still alive\n--- capture ---\n{}",
                    self.capture()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for TmuxSession {
    fn drop(&mut self) {
        let _ = self.run(&["kill-server"]);
    }
}

fn standard_work() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir_all(work.join("alpha")).unwrap();
    fs::write(work.join("alpha").join("nested.txt"), b"nested").unwrap();
    fs::write(work.join("notes.txt"), b"alpha\nbeta\ngamma\n").unwrap();
    fs::write(work.join("zeta.txt"), b"data").unwrap();
    (tmp, work)
}

#[test]
fn tmux_startup_latency_and_clean_quit() {
    if !tmux_available() {
        eprintln!("skipping tmux test: tmux not installed");
        return;
    }
    let (tmp, work) = standard_work();
    let config = write_config(tmp.path(), "");
    let started = Instant::now();
    let session = TmuxSession::launch(&config, &work, 100, 30);
    let capture = session.wait_for(TIMEOUT, |capture| {
        capture.contains("notes.txt") && capture.contains("Current:")
    });
    let elapsed = started.elapsed();
    eprintln!("tmux startup latency: {} ms", elapsed.as_millis());
    assert!(elapsed < Duration::from_secs(5), "startup took {elapsed:?}");
    assert!(capture.contains("alpha"), "capture: {capture}");

    session.send_named("q");
    session.wait_gone(Duration::from_secs(5));
}

#[test]
fn tmux_image_viewer_falls_back_to_halfblocks() {
    if !tmux_available() {
        eprintln!("skipping tmux test: tmux not installed");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();
    let png = work.join("sample.png");
    let image = image::RgbaImage::from_fn(16, 16, |x, y| {
        image::Rgba([
            u8::try_from(x * 16).unwrap(),
            u8::try_from(y * 16).unwrap(),
            180,
            255,
        ])
    });
    image::DynamicImage::ImageRgba8(image).save(&png).unwrap();
    let config = write_config(tmp.path(), "");

    let session = TmuxSession::launch(&config, &work, 110, 30);
    session.wait_for(TIMEOUT, |capture| capture.contains("sample.png"));
    session.send_named("Enter");
    let capture = session.wait_for(TIMEOUT, |capture| {
        capture.contains("sample.png")
            && (capture.contains("fit") || capture.contains("zoom"))
            && (capture.contains('▀') || capture.contains('▄'))
            && !capture.contains("Current:")
    });
    assert!(
        !session.capture_escaped().contains("\u{1b}_G"),
        "tmux fallback must not emit Kitty graphics"
    );
    assert!(capture.contains('▀') || capture.contains('▄'));

    session.send_named("q");
    session.wait_for(TIMEOUT, |capture| capture.contains("Current:"));
    session.send_named("q");
    session.wait_gone(Duration::from_secs(5));
}

#[test]
fn tmux_editor_round_trip_restores_tui() {
    if !tmux_available() {
        eprintln!("skipping tmux test: tmux not installed");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();
    let file = work.join("edit.txt");
    fs::write(&file, b"hello\n").unwrap();
    let marker = tmp.path().join("editor-ran.marker");
    let script = tmp.path().join("fake-editor.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s' \"$1\" > '{}'\necho edited >> \"$1\"\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let config = write_config(tmp.path(), &format!("editor = \"{}\"\n", script.display()));

    let session = TmuxSession::launch(&config, &work, 100, 30);
    session.wait_for(TIMEOUT, |capture| capture.contains("edit.txt"));
    session.send_named("Enter");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let capture = session.capture();
        if marker.exists() && capture.contains("edit.txt") && capture.contains("Current:") {
            break;
        }
        if Instant::now() >= deadline {
            panic!("editor round-trip did not restore TUI\n--- capture ---\n{capture}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(fs::read_to_string(&file).unwrap().contains("edited"));
    session.send_named("q");
    session.wait_gone(Duration::from_secs(5));
}

#[test]
fn tmux_bulk_rename_editor_round_trip_restores_tui() {
    if !tmux_available() {
        eprintln!("skipping tmux test: tmux not installed");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("one.txt"), b"1").unwrap();
    fs::write(work.join("two.txt"), b"2").unwrap();
    let script = tmp.path().join("bulk-editor.sh");
    fs::write(
        &script,
        "#!/bin/sh\nsed 's/one.txt/uno.txt/; s/two.txt/dos.txt/' \"$1\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let config = write_config(tmp.path(), &format!("editor = \"{}\"\n", script.display()));

    let session = TmuxSession::launch(&config, &work, 100, 30);
    session.wait_for(TIMEOUT, |capture| {
        capture.contains("one.txt") && capture.contains("two.txt")
    });
    session.send_named("E");
    session.wait_for(TIMEOUT, |capture| {
        capture.contains("Bulk rename ($EDITOR)") && capture.contains("one.txt -> uno.txt")
    });
    session.send_named("Enter");
    session.wait_for(TIMEOUT, |capture| {
        capture.contains("uno.txt") && capture.contains("dos.txt") && capture.contains("Current:")
    });
    assert!(work.join("uno.txt").exists());
    assert!(work.join("dos.txt").exists());
    assert!(!work.join("one.txt").exists());
    assert!(!work.join("two.txt").exists());

    session.send_named("q");
    session.wait_gone(Duration::from_secs(5));
}

#[test]
fn tmux_send_to_pane_pastes_quoted_relative_paths_without_enter() {
    if !tmux_available() {
        eprintln!("skipping tmux test: tmux not installed");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("alpha.txt"), b"a").unwrap();
    fs::write(work.join("my file.txt"), b"b").unwrap();
    let config = write_config(tmp.path(), "");

    let session = TmuxSession::launch(&config, &work, 120, 30);
    session.wait_for(TIMEOUT, |capture| {
        capture.contains("alpha.txt") && capture.contains("my file.txt")
    });

    // Split a neighbouring pane running `cat` in `work`, then focus back to
    // kuro's pane so `{last}` points at the `cat` pane.
    let split = session.run(&[
        "split-window",
        "-h",
        "-c",
        &work.display().to_string(),
        "-P",
        "-F",
        "#{pane_id}",
        "sh -c 'stty -icanon; cat'",
    ]);
    assert!(split.status.success(), "split-window failed: {split:?}");
    let target_pane = String::from_utf8_lossy(&split.stdout).trim().to_string();

    // Switch focus back to pane 0 (kuro) so `{last}` is `target_pane`.
    let select = session.run(&["select-pane", "-t", "{last}"]);
    assert!(select.status.success(), "select-pane failed: {select:?}");

    // Mark all visible entries (`A`) and send via `Alt+s`.
    session.send_named("A");
    session.send_named("M-s");
    session.wait_for(TIMEOUT, |capture| {
        capture.contains("Sent 2 path(s) to tmux pane {last}")
    });

    // Capture the target pane and verify both paths appear quoted & relative,
    // and no newline/Enter was sent (everything stays on one line).
    let deadline = Instant::now() + TIMEOUT;
    let target_capture = loop {
        let out = session.run(&["capture-pane", "-p", "-t", &target_pane]);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if text.contains("alpha.txt") && text.contains("'my file.txt'") {
            break text;
        }
        if Instant::now() >= deadline {
            panic!("target pane did not receive paths\n--- target ---\n{text}");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let non_empty_lines: Vec<&str> = target_capture
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(
        non_empty_lines.len(),
        1,
        "expected a single line without Enter, got: {non_empty_lines:?}"
    );
    assert!(
        non_empty_lines[0].contains("alpha.txt 'my file.txt'"),
        "unexpected target line: {:?}",
        non_empty_lines[0]
    );

    session.send_named("q");
    let _ = session.run(&["kill-pane", "-t", &target_pane]);
    session.wait_gone(Duration::from_secs(5));
}

#[test]
fn tmux_resize_keeps_ui_responsive() {
    if !tmux_available() {
        eprintln!("skipping tmux test: tmux not installed");
        return;
    }
    let (tmp, work) = standard_work();
    let config = write_config(tmp.path(), "");
    let session = TmuxSession::launch(&config, &work, 100, 30);
    session.wait_for(TIMEOUT, |capture| capture.contains("notes.txt"));

    session.resize(90, 24);
    let deadline = Instant::now() + TIMEOUT;
    while session.pane_size() != (90, 24) {
        if Instant::now() >= deadline {
            panic!("pane did not resize: {:?}", session.pane_size());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    session.wait_for(TIMEOUT, |capture| {
        capture.contains("notes.txt") && capture.contains("Current:")
    });

    session.send_named("q");
    session.wait_gone(Duration::from_secs(5));
}

#[test]
fn tmux_sigterm_exits_cleanly() {
    if !tmux_available() {
        eprintln!("skipping tmux test: tmux not installed");
        return;
    }
    let (tmp, work) = standard_work();
    let config = write_config(tmp.path(), "");
    let session = TmuxSession::launch(&config, &work, 100, 30);
    session.wait_for(TIMEOUT, |capture| capture.contains("notes.txt"));
    let pid = session.pane_pid();
    let result = unsafe { libc::kill(pid, libc::SIGTERM) };
    assert_eq!(result, 0, "kill failed");
    session.wait_gone(Duration::from_secs(5));
    let deadline = Instant::now() + Duration::from_secs(2);
    while unsafe { libc::kill(pid, 0) } == 0 {
        if Instant::now() >= deadline {
            panic!("kuro process {pid} still alive after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
