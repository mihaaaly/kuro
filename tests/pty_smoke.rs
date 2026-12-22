//! PTY smoke tests that drive the real `kuro` binary under a pseudoterminal
//! with `TERM=xterm-256color`.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use common::{PtySession, kuro_bin, write_config};
use tempfile::TempDir;

const TIMEOUT: Duration = Duration::from_secs(10);

fn standard_work() -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir_all(work.join("alpha")).unwrap();
    fs::write(work.join("alpha").join("nested.txt"), b"nested").unwrap();
    fs::write(work.join("notes.txt"), b"alpha\nbeta\ngamma\n").unwrap();
    fs::write(work.join("zeta.txt"), b"data").unwrap();
    (tmp, work)
}

fn alt_enters(raw: &[u8]) -> usize {
    raw.windows(8)
        .filter(|window| *window == b"\x1b[?1049h")
        .count()
}

#[test]
fn cli_help_version_and_usage_errors() {
    let tmp = TempDir::new().unwrap();
    let config = write_config(tmp.path(), "");
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();

    let help = Command::new(kuro_bin()).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Usage: kuro"));
    assert!(help_text.contains("--print-selection"));

    let version = Command::new(kuro_bin()).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("kuro "));

    let bad = Command::new(kuro_bin())
        .arg("--definitely-not-a-flag")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown option"));

    let dumb = Command::new(kuro_bin())
        .env("TERM", "dumb")
        .args(["--config".as_ref(), config.as_os_str(), work.as_os_str()])
        .output()
        .unwrap();
    assert_eq!(dumb.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&dumb.stderr);
    assert!(stderr.contains("TERM=dumb"), "stderr: {stderr}");
}

#[test]
fn pty_smoke_launch_navigate_and_print_cwd() {
    let (tmp, work) = standard_work();
    let config = write_config(tmp.path(), "");
    let mut session = PtySession::spawn_kuro(&config, &work, &["--print-cwd".into()], 100, 30);
    let screen = session.wait_for_screen("notes.txt", TIMEOUT);
    assert!(screen.contains("alpha"), "screen: {screen}");
    assert_eq!(session.screen_size(), (100, 30));
    assert!(
        !session.contains_dsr_query(),
        "startup must not issue DSR queries"
    );

    session.send_key("Enter");
    // Waiting for the status bar count `1/1` distinguishes entering `alpha/`
    // (one entry) from the root listing where the preview pane already shows
    // `nested.txt` and a `Preview 1-1/1` title.
    let screen = session.wait_for(TIMEOUT, |screen, _| {
        screen.contains("nested.txt")
            && screen
                .lines()
                .any(|line| line.trim_end().ends_with("│ 1/1"))
    });
    assert!(screen.contains("alpha"), "screen: {screen}");

    session.send_key("q");
    let status = session.wait_exit(TIMEOUT);
    assert!(status.success(), "exit status: {status}");
    let expected = crate_canonical(&work.join("alpha"));
    assert!(
        session.raw_lossy().contains(&expected),
        "raw output should contain printed cwd {expected}\nraw tail:\n{}",
        &session.raw_lossy()[session.raw_lossy().len().saturating_sub(1200)..]
    );
    assert!(session.alt_screen_enters() >= 1);
    assert!(session.alt_screen_leaves() >= 1);
    assert!(
        !session.contains_dsr_query(),
        "navigation must not issue DSR queries"
    );
}

#[test]
fn pty_select_and_cwd_file_exit_modes() {
    let (tmp, work) = standard_work();
    let config = write_config(tmp.path(), "");
    let cwd_file = tmp.path().join("cwd.out");
    let args = vec![
        "--select".into(),
        "notes.txt".into(),
        "--print-selection".into(),
        "--cwd-file".into(),
        cwd_file.clone().into(),
    ];
    let mut session = PtySession::spawn_kuro(&config, &work, &args, 90, 24);
    let screen = session.wait_for_screen("notes.txt", TIMEOUT);
    assert!(screen.contains(">"), "selection marker missing: {screen}");
    session.send_key("q");
    let status = session.wait_exit(TIMEOUT);
    assert!(status.success(), "exit status: {status}");

    let selected = crate_canonical(&work.join("notes.txt"));
    assert!(
        session.raw_lossy().contains(&selected),
        "printed selection should contain {selected}"
    );
    let cwd = fs::read_to_string(&cwd_file).expect("cwd file written");
    assert_eq!(cwd, crate_canonical(&work));
}

#[test]
fn pty_editor_round_trip_restores_tui() {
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

    let mut session = PtySession::spawn_kuro(&config, &work, &[], 100, 30);
    session.wait_for_screen("edit.txt", TIMEOUT);
    assert_eq!(session.alt_screen_enters(), 1);

    session.send_key("Enter");
    let marker_path = marker.clone();
    session.wait_for(TIMEOUT, move |screen, raw| {
        marker_path.exists() && alt_enters(raw) >= 2 && screen.contains("edit.txt")
    });
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        crate_canonical(&file),
        "editor should receive the selected file path"
    );
    assert!(
        fs::read_to_string(&file).unwrap().contains("edited"),
        "editor change should be visible on disk"
    );

    session.send_key("q");
    let status = session.wait_exit(TIMEOUT);
    assert!(status.success(), "exit status: {status}");
    assert!(
        session.alt_screen_leaves() >= 2,
        "editor suspension and quit both leave the alternate screen"
    );
    assert!(!session.contains_dsr_query());
}

#[test]
fn pty_signals_restore_alt_screen_and_exit_cleanly() {
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let (tmp, work) = standard_work();
        let config = write_config(tmp.path(), "");
        let mut session = PtySession::spawn_kuro(&config, &work, &[], 90, 24);
        session.wait_for_screen("notes.txt", TIMEOUT);
        session.signal(signal);
        let status = session.wait_exit(TIMEOUT);
        assert!(status.success(), "signal {signal} exit status: {status}");
        assert!(session.alt_screen_leaves() >= 1);
        assert!(!session.contains_dsr_query());
        assert!(
            !session.raw_lossy().contains("panicked"),
            "signal exit should not panic"
        );
    }
}

#[test]
fn pty_resize_redraws_and_keeps_state() {
    let (tmp, work) = standard_work();
    let config = write_config(tmp.path(), "");
    let mut session = PtySession::spawn_kuro(&config, &work, &[], 90, 24);
    session.wait_for_screen("notes.txt", TIMEOUT);
    let before = session.raw_output().len();
    session.resize(120, 36);
    let screen = session.wait_for(TIMEOUT, move |screen, raw| {
        raw.len() > before && screen.contains("notes.txt") && screen.contains("alpha")
    });
    assert_eq!(session.screen_size(), (120, 36));
    assert!(screen.contains("Current:"), "screen: {screen}");

    session.send_key("q");
    let status = session.wait_exit(TIMEOUT);
    assert!(status.success(), "exit status: {status}");
    assert!(!session.contains_dsr_query());
}

#[test]
fn pty_image_viewer_uses_halfblock_fallback() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();
    let png = work.join("sample.png");
    let image = image::RgbaImage::from_fn(16, 16, |x, y| {
        image::Rgba([(x * 16) as u8, (y * 16) as u8, 128, 255])
    });
    image::DynamicImage::ImageRgba8(image).save(&png).unwrap();
    let config = write_config(tmp.path(), "");
    let mut session = PtySession::spawn_kuro(&config, &work, &[], 100, 30);
    session.wait_for_screen("sample.png", TIMEOUT);
    let before_open = session.raw_output().len();

    session.send_key("Enter");
    let screen = session.wait_for(TIMEOUT, |screen, _| {
        screen.contains("sample.png")
            && (screen.contains("fit") || screen.contains("zoom"))
            && (screen.contains('\u{2580}') || screen.contains('\u{2584}'))
    });
    assert!(
        screen.contains("fit") || screen.contains("zoom"),
        "viewer status bar missing: {screen}"
    );
    let viewer_raw = &session.raw_output()[before_open..];
    assert!(
        !viewer_raw.windows(3).any(|window| window == b"\x1b_G"),
        "xterm fallback must not emit Kitty graphics commands"
    );

    session.send_key("q");
    session.wait_for_screen("Current:", TIMEOUT);
    session.send_key("q");
    let status = session.wait_exit(TIMEOUT);
    assert!(status.success(), "exit status: {status}");
}

#[test]
fn pty_startup_latency_is_bounded() {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();
    for index in 0..20 {
        fs::write(work.join(format!("file-{index:02}.txt")), b"data").unwrap();
    }
    let config = write_config(tmp.path(), "");
    let started = Instant::now();
    let mut session = PtySession::spawn_kuro(&config, &work, &[], 100, 30);
    session.wait_for_screen("file-19.txt", TIMEOUT);
    let elapsed = started.elapsed();
    eprintln!("PTY startup latency: {} ms", elapsed.as_millis());
    assert!(
        elapsed < Duration::from_secs(5),
        "startup took {elapsed:?} (budget 5s)"
    );
    session.send_key("q");
    assert!(session.wait_exit(TIMEOUT).success());
}

fn crate_canonical(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}
