use super::*;
use crate::fs::watcher::FsChange;
use crate::preview::worker::{PdfRenderResult, PreviewResult, WorkerResult};
use crate::ui::modal::InputPurpose;
use crate::viewer::View;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::fs;
use std::os::unix::fs::PermissionsExt;

use ratatui::text::Line;

use crate::preview::PreviewRegistry;
use crate::test_support::{fixture, key, settle_app as settle, settled_app};
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn parent_child_navigation_remembers_position() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    let names: Vec<&str> = app.tab().entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "beta", "zeta.txt"]);

    // j moves down, k back up, G/g jump to ends.
    app.handle_key(key(KeyCode::Char('j')));
    assert_eq!(app.tab().selected, 1);
    app.handle_key(key(KeyCode::Char('G')));
    assert_eq!(app.tab().selected, 2);
    app.handle_key(key(KeyCode::Home));
    assert_eq!(app.tab().selected, 0);

    // Entering a regular file is a no-op.
    app.select_last();
    assert!(!app.enter_selected());
    assert_eq!(app.tab().cwd, crate::fs::normalize_path(tmp.path()));

    // Enter the first directory via `l`.
    app.select_first();
    app.handle_key(key(KeyCode::Char('l')));
    settle(&mut app);
    assert_eq!(
        app.tab().cwd,
        crate::fs::normalize_path(&tmp.path().join("alpha"))
    );
    assert_eq!(app.tab().entries.len(), 1);
    assert_eq!(app.tab().entries[0].name, "nested.txt");

    // Parent column highlights the directory we are inside.
    let parent_selected = app.parent_selected().unwrap();
    assert_eq!(app.tab().parent_entries[parent_selected].name, "alpha");

    // `h` returns to the parent and reselects "alpha".
    app.handle_key(key(KeyCode::Char('h')));
    settle(&mut app);
    assert_eq!(app.tab().cwd, crate::fs::normalize_path(tmp.path()));
    assert_eq!(app.selected_entry().unwrap().name, "alpha");
}

#[test]
fn selection_wraps_and_empty_dirs_are_safe() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir(tmp.path().join("empty")).unwrap();
    let mut app = settled_app(tmp.path());
    app.select_last();
    app.select_next();
    assert_eq!(app.tab().selected, 0);
    app.select_previous();
    assert_eq!(app.tab().selected, 0);

    app.enter_selected();
    settle(&mut app);
    assert!(app.tab().entries.is_empty());
    app.select_next();
    app.select_previous();
    app.select_last();
    assert_eq!(app.tab().selected, 0);
    assert!(app.selected_entry().is_none());
}

#[test]
fn root_has_no_parent_navigation() {
    let mut app = settled_app(Path::new("/"));
    assert_eq!(app.tab().cwd, PathBuf::from("/"));
    assert!(!app.leave_to_parent());
    assert_eq!(app.tab().cwd, PathBuf::from("/"));
}

#[test]
fn hidden_toggle_preserves_selection() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    app.select_last(); // zeta.txt
    app.handle_key(key(KeyCode::Char('.')));
    settle(&mut app);
    assert!(app.tab().show_hidden);
    assert!(app.tab().entries.iter().any(|e| e.name == ".hidden"));
    assert_eq!(app.selected_entry().unwrap().name, "zeta.txt");
    app.handle_key(key(KeyCode::Char('.')));
    settle(&mut app);
    assert!(!app.tab().show_hidden);
    assert!(!app.tab().entries.iter().any(|e| e.name == ".hidden"));
}

#[test]
fn permission_denied_directory_is_reported_not_fatal() {
    let tmp = fixture();
    let denied = tmp.path().join("denied");
    fs::create_dir(&denied).unwrap();
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
    // Skip if the current user can still read it (e.g. running as root).
    let readable = fs::read_dir(&denied).is_ok();

    let mut app = settled_app(tmp.path());
    if !readable {
        let idx = app
            .tab()
            .entries
            .iter()
            .position(|e| e.name == "denied")
            .unwrap();
        app.tab_mut().selected = idx;
        assert!(app.enter_selected());
        settle(&mut app);
        assert_eq!(app.tab().cwd, crate::fs::normalize_path(tmp.path()));
        assert!(app.tab().status_error.is_some());
    }

    fs::set_permissions(&denied, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn quit_keys_return_quit() {
    let tmp = TempDir::new().unwrap();
    let mut app = settled_app(tmp.path());
    assert_eq!(app.handle_key(key(KeyCode::Char('q'))), Action::Quit);
    assert_eq!(
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Action::Quit
    );
    assert_eq!(app.handle_key(key(KeyCode::Char('j'))), Action::Continue);
}

#[test]
fn preview_scrolling_is_half_page_and_clamped() {
    let tmp = TempDir::new().unwrap();
    let mut app = settled_app(tmp.path());
    app.tab_mut().preview = PreviewContent::Text {
        lines: (0..100).map(|i| Line::raw(format!("line {i}"))).collect(),
        truncated: false,
    };
    app.set_terminal_size(app.terminal_width, 25); // inner height 22 -> step 11, max scroll 78
    assert_eq!(app.max_preview_scroll(), 78);

    let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
    app.handle_key(ctrl('d'));
    assert_eq!(app.tab().preview_scroll, 11);
    app.handle_key(ctrl('d'));
    assert_eq!(app.tab().preview_scroll, 22);
    app.handle_key(ctrl('u'));
    assert_eq!(app.tab().preview_scroll, 11);
    for _ in 0..20 {
        app.handle_key(ctrl('d'));
    }
    assert_eq!(app.tab().preview_scroll, 78);
    for _ in 0..20 {
        app.handle_key(ctrl('u'));
    }
    assert_eq!(app.tab().preview_scroll, 0);
}

#[test]
fn stale_preview_results_are_ignored() {
    let tmp = TempDir::new().unwrap();
    let mut app = settled_app(tmp.path());
    app.tab_mut().preview_generation = 5;
    app.tab_mut().preview = PreviewContent::Loading;

    let stale = PreviewResult {
        generation: 4,
        content: PreviewContent::Error("stale".to_string()),
        kind: FileKind::Binary,
        mime: None,
    };
    assert!(!app.apply_preview_result(stale));
    assert!(matches!(app.tab().preview, PreviewContent::Loading));

    let fresh = PreviewResult {
        generation: 5,
        content: PreviewContent::Error("fresh".to_string()),
        kind: FileKind::Text,
        mime: None,
    };
    assert!(app.apply_preview_result(fresh));
    assert!(matches!(&app.tab().preview, PreviewContent::Error(msg) if msg == "fresh"));
    assert_eq!(app.tab().preview_kind, FileKind::Text);
}

fn type_text(app: &mut AppState, text: &str) {
    for ch in text.chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
}

fn run_command_line(app: &mut AppState, text: &str) -> Action {
    app.handle_key(key(KeyCode::Char(':')));
    type_text(app, text);
    app.handle_key(key(KeyCode::Enter))
}

#[test]
fn enter_on_text_requests_editor_when_configured() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    app.set_editor(Some("vi".to_string()));
    app.select_last();
    let expected = app.selected_entry().unwrap().path.clone();
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::OpenEditor(expected)
    );
}

#[test]
fn enter_on_text_opens_pager_without_editor() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("notes.txt"), b"hello\nworld\n").unwrap();
    let mut app = settled_app(tmp.path());
    app.select_first();
    assert_eq!(app.tab().preview_kind, FileKind::Text);
    app.tab_mut().preview = PreviewContent::Text {
        lines: vec![Line::raw("hello"), Line::raw("world")],
        truncated: false,
    };
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    match app.views.last() {
        Some(View::Pager(pager)) => {
            assert_eq!(pager.name, "notes.txt");
            assert_eq!(pager.line_count(), 2);
            assert!(!pager.loading);
        }
        _ => panic!("expected pager view"),
    }
}

#[test]
fn enter_on_image_opens_fullscreen_viewer_and_esc_closes() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("image.png"), b"not-a-real-image").unwrap();
    fs::write(tmp.path().join("other.png"), b"also-not").unwrap();
    let mut app = settled_app(tmp.path());

    app.select_first();
    assert_eq!(app.tab().preview_kind, FileKind::Image);
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    match app.views.last() {
        Some(View::ImageViewer(state)) => {
            assert_eq!(
                state.current_path(),
                Some(
                    fs::canonicalize(tmp.path().join("image.png"))
                        .unwrap()
                        .as_path()
                )
            );
            assert_eq!(state.images.len(), 2);
        }
        _ => panic!("expected image viewer view"),
    }

    // `r` rotates, `n` switches images, and `q` returns to Browse.
    app.handle_key(key(KeyCode::Char('r')));
    match app.views.last() {
        Some(View::ImageViewer(state)) => assert_eq!(state.rotation, 1),
        _ => panic!("expected image viewer view"),
    }
    app.handle_key(key(KeyCode::Char('n')));
    match app.views.last() {
        Some(View::ImageViewer(state)) => {
            assert_eq!(state.index, 1);
            assert_eq!(state.rotation, 0);
        }
        _ => panic!("expected image viewer view"),
    }
    app.handle_key(key(KeyCode::Char('q')));
    assert!(app.is_browsing());
    assert!(app.take_needs_clear());
}

#[test]
fn enter_on_binary_and_pdf_opens_builtin_viewers() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("data.bin"), b"\0binary data").unwrap();
    fs::write(tmp.path().join("doc.pdf"), b"%PDF-1.7\n").unwrap();
    let mut app = settled_app(tmp.path());

    app.select_first(); // data.bin
    app.tab_mut().preview_kind = FileKind::Binary;
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.views.last(), Some(View::HexViewer(_))));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.is_browsing());

    app.select_next(); // doc.pdf
    app.tab_mut().preview_kind = FileKind::Pdf;
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.views.last(), Some(View::PdfViewer(_))));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.is_browsing());

    // `x` opens the hex viewer on any regular file.
    assert_eq!(app.handle_key(key(KeyCode::Char('x'))), Action::Continue);
    assert!(matches!(app.views.last(), Some(View::HexViewer(_))));
}

#[test]
fn enter_on_executable_requires_confirmation_then_runs() {
    let tmp = TempDir::new().unwrap();
    let tool = tmp.path().join("tool");
    fs::write(&tool, b"#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let mut app = settled_app(tmp.path());
    app.select_first();
    assert_eq!(app.tab().preview_kind, FileKind::Executable);
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.modal, Some(ModalState::ConfirmRun { .. })));

    app.handle_key(key(KeyCode::Char('n')));
    assert!(app.modal.is_none());

    app.handle_key(key(KeyCode::Enter));
    assert_eq!(
        app.handle_key(key(KeyCode::Char('y'))),
        Action::RunExecutable(fs::canonicalize(tool).unwrap())
    );
}

#[test]
fn pager_search_input_and_navigation_keys() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("notes.txt"), b"alpha\nneedle\nomega\n").unwrap();
    let mut app = settled_app(tmp.path());
    // Keep a small pager viewport so vertical scrolling is observable.
    app.set_terminal_size(40, 4);
    app.select_first();
    app.tab_mut().preview = PreviewContent::Text {
        lines: vec![
            Line::raw("alpha"),
            Line::raw("needle"),
            Line::raw("omega"),
            Line::raw("four"),
            Line::raw("five"),
        ],
        truncated: false,
    };
    app.handle_key(key(KeyCode::Enter));
    assert!(!app.is_browsing());

    app.handle_key(key(KeyCode::Char('/')));
    type_text(&mut app, "needle");
    app.handle_key(key(KeyCode::Enter));
    match app.views.last() {
        Some(View::Pager(pager)) => {
            assert_eq!(pager.current_match_line(), Some(1));
            assert_eq!(pager.scroll_y, 0);
            assert!(pager.search_input.is_none());
        }
        _ => panic!("expected pager view"),
    }

    app.handle_key(key(KeyCode::Char('G')));
    match app.views.last() {
        Some(View::Pager(pager)) => assert_eq!(pager.scroll_y, 2),
        _ => panic!("expected pager view"),
    }
    app.handle_key(key(KeyCode::Char('g')));
    app.handle_key(key(KeyCode::Char('j')));
    match app.views.last() {
        Some(View::Pager(pager)) => assert_eq!(pager.scroll_y, 1),
        _ => panic!("expected pager view"),
    }
    app.handle_key(key(KeyCode::Esc));
    assert!(app.is_browsing());
}

#[test]
fn create_file_and_directory_via_input_modal() {
    let tmp = TempDir::new().unwrap();
    let mut app = settled_app(tmp.path());

    app.handle_key(key(KeyCode::Char('a')));
    assert!(matches!(app.modal, Some(ModalState::Input { .. })));
    type_text(&mut app, "new.txt");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(tmp.path().join("new.txt").is_file());
    assert_eq!(app.selected_entry().unwrap().name, "new.txt");
    assert!(app.modal.is_none());

    app.handle_key(key(KeyCode::Char('a')));
    type_text(&mut app, "subdir/");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(tmp.path().join("subdir").is_dir());
    assert_eq!(app.selected_entry().unwrap().name, "subdir");
}

#[test]
fn rename_uses_prefilled_modal_and_ctrl_u_clear() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("old.txt"), b"x").unwrap();
    let mut app = settled_app(tmp.path());

    app.handle_key(key(KeyCode::Char('r')));
    match &app.modal {
        Some(ModalState::Input { value, .. }) => assert_eq!(value, "old.txt"),
        other => panic!("expected input modal, got {other:?}"),
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    type_text(&mut app, "new.txt");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(!tmp.path().join("old.txt").exists());
    assert!(tmp.path().join("new.txt").is_file());
    assert_eq!(app.selected_entry().unwrap().name, "new.txt");
}

#[test]
fn copy_and_move_clipboard_operations() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir(tmp.path().join("dest1")).unwrap();
    fs::create_dir(tmp.path().join("dest2")).unwrap();
    fs::write(tmp.path().join("file.txt"), b"data").unwrap();
    let mut app = settled_app(tmp.path());

    // Copy file.txt into dest1.
    app.select_last();
    assert_eq!(app.selected_entry().unwrap().name, "file.txt");
    app.handle_key(key(KeyCode::Char('y')));
    assert!(matches!(app.clipboard, Some(Clipboard::Copy(_))));
    app.select_first();
    app.handle_key(key(KeyCode::Char('l')));
    settle(&mut app);
    assert_eq!(
        app.tab().cwd,
        crate::fs::normalize_path(&tmp.path().join("dest1"))
    );
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert!(tmp.path().join("dest1").join("file.txt").is_file());
    assert!(tmp.path().join("file.txt").is_file());
    assert!(app.clipboard.is_none());

    // Move file.txt into dest2.
    app.handle_key(key(KeyCode::Char('h')));
    settle(&mut app);
    app.select_last();
    assert_eq!(app.selected_entry().unwrap().name, "file.txt");
    app.handle_key(key(KeyCode::Char('d')));
    assert!(matches!(app.clipboard, Some(Clipboard::Move(_))));
    app.select_first();
    assert_eq!(app.selected_entry().unwrap().name, "dest1");
    app.select_next();
    assert_eq!(app.selected_entry().unwrap().name, "dest2");
    app.handle_key(key(KeyCode::Char('l')));
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert!(!tmp.path().join("file.txt").exists());
    assert!(tmp.path().join("dest2").join("file.txt").is_file());
}

#[test]
fn delete_requires_confirmation() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("doomed.txt"), b"x").unwrap();
    let mut app = settled_app(tmp.path());
    app.set_trash_root(tmp.path().join(".kuro-trash"));

    app.handle_key(key(KeyCode::Char('D')));
    assert!(matches!(app.modal, Some(ModalState::ConfirmDelete { .. })));
    app.handle_key(key(KeyCode::Char('n')));
    assert!(app.modal.is_none());
    assert!(tmp.path().join("doomed.txt").exists());

    app.handle_key(key(KeyCode::Char('D')));
    app.handle_key(key(KeyCode::Char('y')));
    settle(&mut app);
    assert!(app.modal.is_none());
    assert!(!tmp.path().join("doomed.txt").exists());
    assert!(app.tab().entries.is_empty());
    assert!(tmp.path().join(".kuro-trash").is_dir());
}

#[test]
fn attached_worker_delivers_text_preview() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    let worker = PreviewWorker::spawn(PreviewRegistry::new());
    let results = worker.results().clone();
    app.attach_preview_worker(worker);

    // "alpha" directory is selected first; move to zeta.txt (last entry).
    app.select_last();
    assert!(matches!(app.tab().preview, PreviewContent::Loading));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let result = results
            .recv_timeout(remaining)
            .expect("worker should deliver a preview");
        if app.apply_worker_result(result) {
            break;
        }
    }
    assert_eq!(app.tab().preview_kind, FileKind::Text);
    match &app.tab().preview {
        PreviewContent::Text { lines, .. } => {
            let text: String = lines
                .iter()
                .flat_map(|line| line.spans.iter())
                .map(|span| span.content.as_ref())
                .collect();
            assert_eq!(text, "data");
        }
        other => panic!("expected text preview, got {other:?}"),
    }
}

#[test]
fn pager_waiting_for_preview_gets_worker_content() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("notes.txt"), b"hello pager").unwrap();
    let mut app = settled_app(tmp.path());
    let worker = PreviewWorker::spawn(PreviewRegistry::new());
    let results = worker.results().clone();
    app.attach_preview_worker(worker);
    app.select_first();
    assert!(matches!(app.tab().preview, PreviewContent::Loading));

    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.views.last(), Some(View::Pager(pager)) if pager.loading));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let result = results
            .recv_timeout(remaining)
            .expect("worker should deliver a preview");
        if app.apply_worker_result(result) {
            break;
        }
    }
    match app.views.last() {
        Some(View::Pager(pager)) => {
            assert!(!pager.loading);
            assert_eq!(pager.line_count(), 1);
        }
        _ => panic!("expected pager view"),
    }
}

#[test]
fn fs_change_refreshes_listing_and_preserves_selection() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("alpha.txt"), b"a").unwrap();
    fs::write(tmp.path().join("beta.txt"), b"b").unwrap();
    let mut app = settled_app(tmp.path());
    app.select_next();
    assert_eq!(app.selected_entry().unwrap().name, "beta.txt");

    fs::write(tmp.path().join("gamma.txt"), b"c").unwrap();
    assert!(app.apply_fs_change(FsChange));
    settle(&mut app);
    assert_eq!(app.selected_entry().unwrap().name, "beta.txt");
    assert!(
        app.tab()
            .entries
            .iter()
            .any(|entry| entry.name == "gamma.txt")
    );
}

#[test]
fn read_only_directory_error_is_non_fatal() {
    let tmp = TempDir::new().unwrap();
    let read_only = tmp.path().join("read_only");
    fs::create_dir(&read_only).unwrap();
    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();
    let probe = read_only.join("probe");
    let writable = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    if let Ok(()) = fs::remove_file(&probe) {}

    if !writable {
        let mut app = settled_app(&read_only);
        app.handle_key(key(KeyCode::Char('a')));
        type_text(&mut app, "new.txt");
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app);
        assert!(app.modal.is_none());
        assert!(app.tab().status_error.is_some());
        assert!(app.tab().entries.is_empty());
    }

    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn special_files_and_broken_symlinks_are_safe() {
    let tmp = TempDir::new().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(tmp.path().join("sock")).unwrap();
    std::os::unix::fs::symlink("missing", tmp.path().join("broken.png")).unwrap();
    let mut app = settled_app(tmp.path());

    let sock_index = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "sock")
        .unwrap();
    assert!(app.tab().entries[sock_index].is_special);
    app.tab_mut().selected = sock_index;
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    match &app.modal {
        Some(ModalState::Metadata { info, note }) => {
            assert_eq!(info.kind, FileKind::Special.label());
            assert!(note.contains("Special file"));
        }
        other => panic!("expected metadata modal, got {other:?}"),
    }
    app.handle_key(key(KeyCode::Esc));

    let broken_index = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "broken.png")
        .unwrap();
    assert!(app.tab().entries[broken_index].is_symlink);
    app.tab_mut().selected = broken_index;
    assert!(!app.enter_selected());
    drop(listener);
}

#[test]
fn tabs_keep_independent_cwd_and_history() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    app.select_first(); // alpha
    assert!(app.enter_selected());
    settle(&mut app);
    let alpha_cwd = app.tab().cwd.clone();

    app.handle_key(key(KeyCode::Char('t')));
    settle(&mut app);
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active_tab, 1);
    assert_eq!(app.tab().cwd, alpha_cwd);

    // Second tab navigates to the parent independently.
    app.handle_key(key(KeyCode::Char('h')));
    settle(&mut app);
    assert_eq!(app.tab().cwd, crate::fs::normalize_path(tmp.path()));

    app.handle_key(key(KeyCode::Tab));
    settle(&mut app);
    assert_eq!(app.active_tab, 0);
    assert_eq!(app.tab().cwd, alpha_cwd);

    // Back/forward history is per tab.
    app.handle_key(key(KeyCode::Char('[')));
    settle(&mut app);
    assert_eq!(app.tab().cwd, crate::fs::normalize_path(tmp.path()));
    assert_eq!(app.selected_entry().unwrap().name, "alpha");
    app.handle_key(key(KeyCode::Char(']')));
    settle(&mut app);
    assert_eq!(app.tab().cwd, alpha_cwd);

    assert_eq!(app.tabs.len(), 2);
    app.handle_key(key(KeyCode::Char('w')));
    settle(&mut app);
    assert_eq!(app.tabs.len(), 1);
}

#[test]
fn history_back_and_forward_via_alt_arrows() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    app.select_first();
    assert!(app.enter_selected());
    settle(&mut app);
    let alpha_cwd = app.tab().cwd.clone();
    let root = crate::fs::normalize_path(tmp.path());

    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
    settle(&mut app);
    assert_eq!(app.tab().cwd, root);
    assert_eq!(app.selected_entry().unwrap().name, "alpha");

    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
    settle(&mut app);
    assert_eq!(app.tab().cwd, alpha_cwd);
}

#[test]
fn command_cd_navigates_relative_and_absolute() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    let root = crate::fs::normalize_path(tmp.path());

    app.handle_key(key(KeyCode::Char(':')));
    assert!(matches!(
        app.modal,
        Some(ModalState::Input {
            purpose: InputPurpose::Command,
            ..
        })
    ));
    type_text(&mut app, "cd alpha");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(
        app.tab().cwd,
        crate::fs::normalize_path(&tmp.path().join("alpha"))
    );

    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, &format!("path {}", root.display()));
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(app.tab().cwd, root);
}

#[test]
fn incremental_filter_narrows_entries_and_esc_restores() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    assert_eq!(app.tab().entries.len(), 3);

    app.handle_key(key(KeyCode::Char('/')));
    assert!(app.tab().filter_input.is_some());
    type_text(&mut app, "al");
    assert_eq!(app.tab().filter.as_deref(), Some("al"));
    assert_eq!(app.tab().entries.len(), 1);
    assert_eq!(app.tab().entries[0].name, "alpha");

    app.handle_key(key(KeyCode::Enter));
    assert!(app.tab().filter_input.is_none());
    assert_eq!(app.tab().filter.as_deref(), Some("al"));
    assert_eq!(app.tab().entries.len(), 1);

    app.handle_key(key(KeyCode::Esc));
    assert!(app.tab().filter.is_none());
    assert_eq!(app.tab().entries.len(), 3);
}

#[test]
fn filter_next_previous_selection_works() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    app.handle_key(key(KeyCode::Char('/')));
    type_text(&mut app, "a");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.tab().entries.len(), 3);
    app.select_first();
    app.handle_key(key(KeyCode::Char('n')));
    assert_eq!(app.tab().selected, 1);
    app.handle_key(key(KeyCode::Char('N')));
    assert_eq!(app.tab().selected, 0);
}

#[test]
fn marks_range_and_batch_helpers() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    let alpha = app.tab().entries[0].path.clone();
    let beta = app.tab().entries[1].path.clone();

    app.select_first();
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(app.tab().marks.contains(&alpha));
    assert_eq!(app.tab().marks.len(), 1);

    app.handle_key(key(KeyCode::Char('V')));
    app.handle_key(key(KeyCode::Char('j')));
    assert!(app.tab().marks.contains(&alpha));
    assert!(app.tab().marks.contains(&beta));
    assert_eq!(app.tab().marks.len(), 2);
    app.handle_key(key(KeyCode::Char('V')));
    assert_eq!(app.tab().marks.len(), 2);

    app.handle_key(key(KeyCode::Char(' ')));
    assert!(!app.tab().marks.contains(&beta));
    assert_eq!(app.tab().marks.len(), 1);

    app.handle_key(key(KeyCode::Char('A')));
    assert_eq!(app.tab().marks.len(), 3);
    app.handle_key(key(KeyCode::Char('I')));
    assert!(app.tab().marks.is_empty());
    app.handle_key(key(KeyCode::Char('C')));
    assert!(app.tab().marks.is_empty());
}

#[test]
fn batch_delete_consumes_marks() {
    let tmp = TempDir::new().unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        fs::write(tmp.path().join(name), b"x").unwrap();
    }
    let mut app = settled_app(tmp.path());
    app.set_trash_root(tmp.path().join(".kuro-trash"));
    app.handle_key(key(KeyCode::Char('A')));
    assert_eq!(app.tab().marks.len(), 3);
    app.handle_key(key(KeyCode::Char('D')));
    match &app.modal {
        Some(ModalState::ConfirmDelete { paths, .. }) => assert_eq!(paths.len(), 3),
        other => panic!("expected delete confirmation, got {other:?}"),
    }
    app.handle_key(key(KeyCode::Char('y')));
    settle(&mut app);
    assert!(app.tab().entries.is_empty());
    assert!(app.tab().marks.is_empty());
    for name in ["a.txt", "b.txt", "c.txt"] {
        assert!(!tmp.path().join(name).exists());
    }
}

#[test]
fn batch_clipboard_copies_marked_entries() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"a").unwrap();
    fs::write(tmp.path().join("b.txt"), b"b").unwrap();
    fs::create_dir(tmp.path().join("dest")).unwrap();
    let mut app = settled_app(tmp.path());

    let a = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "a.txt")
        .unwrap();
    app.tab_mut().selected = a;
    app.handle_key(key(KeyCode::Char(' ')));
    let b = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "b.txt")
        .unwrap();
    app.tab_mut().selected = b;
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.tab().marks.len(), 2);

    app.handle_key(key(KeyCode::Char('y')));
    assert!(matches!(&app.clipboard, Some(Clipboard::Copy(paths)) if paths.len() == 2));
    assert!(app.tab().marks.is_empty());

    let dest = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "dest")
        .unwrap();
    app.tab_mut().selected = dest;
    assert!(app.enter_selected());
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert!(tmp.path().join("dest/a.txt").is_file());
    assert!(tmp.path().join("dest/b.txt").is_file());
}

#[test]
fn sort_keys_cycle_and_reverse_applies() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.zip"), b"1").unwrap();
    fs::write(tmp.path().join("b.rs"), b"333").unwrap();
    fs::write(tmp.path().join("c.txt"), b"22").unwrap();
    let mut app = settled_app(tmp.path());
    let names = |app: &AppState| -> Vec<String> {
        app.tab()
            .entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect()
    };
    assert_eq!(names(&app), vec!["a.zip", "b.rs", "c.txt"]);

    app.handle_key(key(KeyCode::Char('S')));
    assert_eq!(names(&app), vec!["c.txt", "b.rs", "a.zip"]);

    app.handle_key(key(KeyCode::Char('s')));
    assert_eq!(app.sort.key, crate::fs::SortKey::Size);
    assert!(app.sort.reverse);
    assert_eq!(names(&app), vec!["b.rs", "c.txt", "a.zip"]);

    app.handle_key(key(KeyCode::Char('S')));
    assert_eq!(names(&app), vec!["a.zip", "c.txt", "b.rs"]);

    app.handle_key(key(KeyCode::Char('o')));
    assert!(!app.sort.dirs_first);
}

#[test]
fn help_overlay_opens_scrolls_and_closes() {
    let tmp = TempDir::new().unwrap();
    let mut app = settled_app(tmp.path());
    app.set_terminal_size(80, 16);
    app.handle_key(key(KeyCode::Char('?')));
    assert!(matches!(app.views.last(), Some(View::Help(0))));

    app.handle_key(key(KeyCode::Char('j')));
    assert!(matches!(app.views.last(), Some(View::Help(1))));

    app.handle_key(key(KeyCode::Char('G')));
    assert!(matches!(app.views.last(), Some(View::Help(scroll)) if *scroll > 1));

    app.handle_key(key(KeyCode::Char('g')));
    assert!(matches!(app.views.last(), Some(View::Help(0))));

    app.handle_key(key(KeyCode::Char('q')));
    assert!(app.is_browsing());
}

#[test]
fn recursive_search_streams_results_and_jumps() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("sub")).unwrap();
    fs::write(tmp.path().join("sub/needle_target.txt"), b"x").unwrap();
    let mut app = settled_app(tmp.path());

    app.handle_key(key(KeyCode::Char('f')));
    type_text(&mut app, "needle");
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.views.last(), Some(View::Search(_))));

    let rx = app.search_results().expect("search worker available");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let update = rx
            .recv_timeout(remaining)
            .expect("search update should arrive");
        let applied = app.apply_search_update(update);
        if applied
            && let Some(View::Search(state)) = app.views.last()
            && state.done
        {
            assert_eq!(state.results.len(), 1);
            break;
        }
    }

    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(
        app.tab().cwd,
        crate::fs::normalize_path(&tmp.path().join("sub"))
    );
    assert_eq!(app.selected_entry().unwrap().name, "needle_target.txt");
}

#[test]
fn content_search_streams_hits_marks_and_opens_at_line() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("sub")).unwrap();
    let mut body = String::new();
    for line in 1..=50 {
        if line == 40 {
            body.push_str("needle target line\n");
        } else {
            let _ = std::fmt::Write::write_fmt(&mut body, format_args!("line {line}\n"));
        }
    }
    let target = tmp.path().join("sub/target.txt");
    fs::write(&target, body).unwrap();
    fs::write(tmp.path().join("other.txt"), "needle here\n").unwrap();
    let mut app = settled_app(tmp.path());
    app.set_terminal_size(60, 10);

    app.handle_key(key(KeyCode::Char('g')));
    assert!(matches!(
        app.modal,
        Some(ModalState::Input {
            purpose: InputPurpose::ContentSearchQuery,
            ..
        })
    ));
    type_text(&mut app, "needle");
    app.handle_key(key(KeyCode::Enter));

    let expected_target = crate::fs::normalize_path(&target);
    let rx = app
        .content_search_results()
        .expect("content search worker available");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let update = rx
            .recv_timeout(remaining)
            .expect("content search update should arrive");
        if app.apply_content_search_update(update)
            && let Some(View::ContentSearch(state)) = app.views.last()
            && state.done
        {
            assert_eq!(state.results.len(), 2);
            assert!(state.scanned_files >= 2);
            break;
        }
    }

    // n/N cycle results.
    let initial = match app.views.last() {
        Some(View::ContentSearch(state)) => state.selected,
        _ => panic!("content search view should be open"),
    };
    app.handle_key(key(KeyCode::Char('n')));
    let next = match app.views.last() {
        Some(View::ContentSearch(state)) => state.selected,
        _ => panic!("content search view should be open"),
    };
    assert_ne!(initial, next);
    app.handle_key(key(KeyCode::Char('N')));
    assert!(matches!(
        app.views.last(),
        Some(View::ContentSearch(state)) if state.selected == initial
    ));

    // Select the nested target hit, mark it, and verify marks survive pruning.
    while let Some(View::ContentSearch(state)) = app.views.last() {
        if state
            .selected_result()
            .is_some_and(|hit| hit.path == expected_target)
        {
            break;
        }
        app.handle_key(key(KeyCode::Char('j')));
    }
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(app.tab().marks.contains(&expected_target));
    assert_eq!(
        app.marked_or_selected_paths(),
        vec![expected_target.clone()]
    );

    // Enter opens the pager scrolled to the hit line when no editor is set.
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    match app.views.last() {
        Some(View::Pager(pager)) => {
            assert_eq!(pager.path, expected_target);
            assert_eq!(pager.scroll_y, 39);
            assert_eq!(pager.line_count(), 50);
        }
        _ => panic!("pager should be open"),
    }
    app.handle_key(key(KeyCode::Esc));
    assert!(matches!(app.views.last(), Some(View::ContentSearch(_))));

    // With an editor configured, Enter requests the editor at the hit line.
    app.set_editor(Some("vi".to_string()));
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::OpenEditorAt {
            path: expected_target,
            line: 40,
        }
    );
    app.handle_key(key(KeyCode::Esc));
    assert!(app.is_browsing());
}

#[test]
fn content_search_escaping_closes_and_ignores_stale_updates() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("notes.txt"), "needle\n").unwrap();
    let mut app = settled_app(tmp.path());
    app.handle_key(key(KeyCode::Char('g')));
    type_text(&mut app, "needle");
    app.handle_key(key(KeyCode::Enter));
    let generation = match app.views.last() {
        Some(View::ContentSearch(state)) => state.generation,
        _ => panic!("content search view should be open"),
    };
    let stale = ContentSearchUpdate {
        generation: generation + 99,
        hits: vec![crate::fs::content_search::ContentSearchHit {
            path: crate::fs::normalize_path(&tmp.path().join("notes.txt")),
            line: 1,
            column: 1,
            text: "needle".to_string(),
            context_before: Vec::new(),
            context_after: Vec::new(),
        }],
        scanned_files: 1,
        scanned_bytes: 7,
        done: true,
        truncated: false,
        error: None,
    };
    assert!(!app.apply_content_search_update(stale));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.is_browsing());
}

#[test]
fn mouse_click_double_click_and_wheel_scroll() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    app.set_terminal_size(120, 30);
    assert_eq!(
        app.handle_key(key(KeyCode::Char('M'))),
        Action::SetMouseCapture(true)
    );
    assert!(app.mouse_enabled);

    let area = Rect::new(0, 0, 120, 30);
    let inner = ui::current_list_inner(area, 1);
    let second_row = inner.y + 1;
    let click = |kind| MouseEvent {
        kind,
        column: inner.x,
        row: second_row,
        modifiers: KeyModifiers::NONE,
    };

    app.handle_mouse(click(MouseEventKind::Down(MouseButton::Left)));
    assert_eq!(app.tab().selected, 1);
    assert_eq!(app.selected_entry().unwrap().name, "beta");

    // Double click within the threshold enters the directory.
    app.handle_mouse(click(MouseEventKind::Down(MouseButton::Left)));
    settle(&mut app);
    assert_eq!(
        app.tab().cwd,
        crate::fs::normalize_path(&tmp.path().join("beta"))
    );

    app.handle_key(key(KeyCode::Char('h')));
    settle(&mut app);
    assert_eq!(app.selected_entry().unwrap().name, "beta");
    let before = app.tab().selected;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: inner.x,
        row: inner.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.tab().selected, (before + 1) % app.tab().entries.len());
}

fn pump_until_conflict(app: &mut AppState) -> (PathBuf, PathBuf) {
    let dir_rx = app
        .directory_results()
        .expect("directory worker should be available");
    let op_rx = app
        .operation_results()
        .expect("operation worker should be available");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(ModalState::Conflict { source, dest }) = app.modal.clone() {
            return (source, dest);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        crossbeam_channel::select! {
            recv(op_rx) -> message => {
                let event = message.expect("operation event should arrive");
                app.apply_op_event(event);
            }
            recv(dir_rx) -> message => {
                let result = message.expect("directory snapshot should arrive");
                app.apply_dir_result(result);
            }
            default(remaining) => panic!("timed out waiting for conflict modal"),
        }
    }
}

fn find_index(app: &AppState, name: &str) -> usize {
    app.tab()
        .entries
        .iter()
        .position(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("entry {name} not found"))
}

#[test]
fn trash_move_supports_undo_and_redo() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("doomed.txt");
    fs::write(&file, b"data").unwrap();
    let mut app = settled_app(tmp.path());
    app.set_trash_root(tmp.path().join(".kuro-trash"));

    app.handle_key(key(KeyCode::Char('D')));
    app.handle_key(key(KeyCode::Char('y')));
    settle(&mut app);
    assert!(!file.exists());
    assert!(app.tab().entries.is_empty());
    assert!(tmp.path().join(".kuro-trash/files").is_dir());

    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert_eq!(fs::read(&file).unwrap(), b"data");
    assert_eq!(app.selected_entry().unwrap().name, "doomed.txt");
    assert!(app.status_message.as_deref().unwrap().contains("Undone"));

    app.handle_key(key(KeyCode::Char('U')));
    settle(&mut app);
    assert!(!file.exists());
    assert!(app.tab().entries.is_empty());
    assert!(app.status_message.as_deref().unwrap().contains("Redone"));

    // A second undo uses the updated trash record from the redo.
    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert!(file.exists());
}

#[test]
fn permanent_delete_requires_alt_d_confirm_and_is_not_undoable() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("gone.txt"), b"x").unwrap();
    let mut app = settled_app(tmp.path());
    app.set_trash_root(tmp.path().join(".kuro-trash"));

    // Shift+D (as emitted by real terminals for uppercase D) must trigger Trash, not permanent delete.
    app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT));
    assert!(matches!(
        app.modal,
        Some(ModalState::ConfirmDelete {
            permanent: false,
            ..
        })
    ));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT));
    assert!(matches!(
        app.modal,
        Some(ModalState::ConfirmDelete {
            permanent: true,
            ..
        })
    ));
    app.handle_key(key(KeyCode::Char('y')));
    settle(&mut app);
    assert!(!tmp.path().join("gone.txt").exists());
    assert!(!tmp.path().join(".kuro-trash").exists());

    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert!(!tmp.path().join("gone.txt").exists());
    assert_eq!(app.status_message.as_deref(), Some("Nothing to undo"));
}

#[test]
fn undo_redo_create_and_rename() {
    let tmp = TempDir::new().unwrap();
    let mut app = settled_app(tmp.path());

    app.handle_key(key(KeyCode::Char('a')));
    type_text(&mut app, "new.txt");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(tmp.path().join("new.txt").is_file());

    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert!(!tmp.path().join("new.txt").exists());
    app.handle_key(key(KeyCode::Char('U')));
    settle(&mut app);
    assert!(tmp.path().join("new.txt").is_file());

    app.handle_key(key(KeyCode::Char('r')));
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    type_text(&mut app, "renamed.txt");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(tmp.path().join("renamed.txt").is_file());
    assert!(!tmp.path().join("new.txt").exists());

    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert!(tmp.path().join("new.txt").is_file());
    assert!(!tmp.path().join("renamed.txt").exists());
    app.handle_key(key(KeyCode::Char('U')));
    settle(&mut app);
    assert!(tmp.path().join("renamed.txt").is_file());
}

#[test]
fn copy_conflict_modal_apply_all_overwrite() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"new-a").unwrap();
    fs::write(tmp.path().join("b.txt"), b"new-b").unwrap();
    fs::create_dir(tmp.path().join("dest")).unwrap();
    fs::write(tmp.path().join("dest/a.txt"), b"old-a").unwrap();
    fs::write(tmp.path().join("dest/b.txt"), b"old-b").unwrap();
    let mut app = settled_app(tmp.path());

    let a = find_index(&app, "a.txt");
    app.tab_mut().selected = a;
    app.handle_key(key(KeyCode::Char(' ')));
    let b = find_index(&app, "b.txt");
    app.tab_mut().selected = b;
    app.handle_key(key(KeyCode::Char(' ')));
    app.handle_key(key(KeyCode::Char('y')));

    let dest_index = find_index(&app, "dest");
    app.tab_mut().selected = dest_index;
    assert!(app.enter_selected());
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('p')));

    let (source, dest) = pump_until_conflict(&mut app);
    assert_eq!(source.file_name().unwrap(), "a.txt");
    assert_eq!(dest.parent().unwrap(), app.tab().cwd.as_path());
    // Apply-to-all overwrite.
    app.handle_key(key(KeyCode::Char('O')));
    settle(&mut app);
    assert_eq!(fs::read(tmp.path().join("dest/a.txt")).unwrap(), b"new-a");
    assert_eq!(fs::read(tmp.path().join("dest/b.txt")).unwrap(), b"new-b");
    assert!(app.clipboard.is_none());
}

#[test]
fn conflict_rename_and_skip_choices() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"new").unwrap();
    fs::create_dir(tmp.path().join("dest")).unwrap();
    fs::write(tmp.path().join("dest/a.txt"), b"old").unwrap();
    let mut app = settled_app(tmp.path());
    let a = find_index(&app, "a.txt");
    app.tab_mut().selected = a;
    app.handle_key(key(KeyCode::Char('y')));
    let dest_index = find_index(&app, "dest");
    app.tab_mut().selected = dest_index;
    assert!(app.enter_selected());
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('p')));
    pump_until_conflict(&mut app);
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    assert_eq!(fs::read(tmp.path().join("dest/a.txt")).unwrap(), b"old");
    assert_eq!(fs::read(tmp.path().join("dest/a_1.txt")).unwrap(), b"new");

    // Next copy conflict skipped leaves destination untouched.
    app.handle_key(key(KeyCode::Char('h')));
    settle(&mut app);
    let a = find_index(&app, "a.txt");
    app.tab_mut().selected = a;
    app.handle_key(key(KeyCode::Char('y')));
    let dest_index = find_index(&app, "dest");
    app.tab_mut().selected = dest_index;
    assert!(app.enter_selected());
    settle(&mut app);
    // Remove a_1 so only a.txt conflicts, then paste.
    fs::remove_file(tmp.path().join("dest/a_1.txt")).unwrap();
    app.handle_key(key(KeyCode::Char('p')));
    pump_until_conflict(&mut app);
    app.handle_key(key(KeyCode::Char('s')));
    settle(&mut app);
    assert_eq!(fs::read(tmp.path().join("dest/a.txt")).unwrap(), b"old");
    assert!(!tmp.path().join("dest/a_1.txt").exists());
    assert!(app.clipboard.is_some());
}

#[test]
fn cancel_during_conflict_leaves_destination_untouched() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"new").unwrap();
    fs::create_dir(tmp.path().join("dest")).unwrap();
    fs::write(tmp.path().join("dest/a.txt"), b"old").unwrap();
    let mut app = settled_app(tmp.path());
    let a = find_index(&app, "a.txt");
    app.tab_mut().selected = a;
    app.handle_key(key(KeyCode::Char('y')));
    let dest_index = find_index(&app, "dest");
    app.tab_mut().selected = dest_index;
    assert!(app.enter_selected());
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('p')));
    pump_until_conflict(&mut app);
    app.handle_key(key(KeyCode::Esc));
    settle(&mut app);
    assert_eq!(fs::read(tmp.path().join("dest/a.txt")).unwrap(), b"old");
    assert!(app.status_message.as_deref().unwrap().contains("cancel"));
}

#[test]
fn batch_rename_modal_live_preview_and_undo_redo() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"A").unwrap();
    fs::write(tmp.path().join("b.txt"), b"B").unwrap();
    let mut app = settled_app(tmp.path());
    app.handle_key(key(KeyCode::Char('A')));
    app.handle_key(key(KeyCode::Char('B')));
    match &app.modal {
        Some(ModalState::BatchRename { preview, error, .. }) => {
            assert!(error.is_none());
            assert!(preview.is_empty());
        }
        other => panic!("expected batch rename modal, got {other:?}"),
    }
    type_text(&mut app, "item_{n}{ext}");
    match &app.modal {
        Some(ModalState::BatchRename { preview, error, .. }) => {
            assert!(error.is_none(), "{error:?}");
            assert!(preview.iter().any(|line| line == "a.txt -> item_1.txt"));
            assert!(preview.iter().any(|line| line == "b.txt -> item_2.txt"));
        }
        other => panic!("expected batch rename modal, got {other:?}"),
    }
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(!tmp.path().join("a.txt").exists());
    assert_eq!(fs::read(tmp.path().join("item_1.txt")).unwrap(), b"A");
    assert_eq!(fs::read(tmp.path().join("item_2.txt")).unwrap(), b"B");

    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert!(tmp.path().join("a.txt").is_file());
    assert!(tmp.path().join("b.txt").is_file());
    assert!(!tmp.path().join("item_1.txt").exists());
    app.handle_key(key(KeyCode::Char('U')));
    settle(&mut app);
    assert!(tmp.path().join("item_1.txt").is_file());
    assert!(!tmp.path().join("a.txt").exists());
}

#[test]
fn batch_rename_modal_blocks_invalid_expression() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"A").unwrap();
    let mut app = settled_app(tmp.path());
    app.handle_key(key(KeyCode::Char('A')));
    app.handle_key(key(KeyCode::Char('B')));
    type_text(&mut app, "bad/{name}");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(matches!(app.modal, Some(ModalState::BatchRename { .. })));
    assert!(tmp.path().join("a.txt").is_file());
    app.handle_key(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

#[test]
fn permissions_modal_changes_chmod_and_undo_redo() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("secret.txt");
    fs::write(&file, b"x").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let mut app = settled_app(tmp.path());

    app.handle_key(key(KeyCode::Char('P')));
    match &app.modal {
        Some(ModalState::Permissions { value, error, .. }) => {
            assert_eq!(value, "0644");
            assert!(error.is_none());
        }
        other => panic!("expected permissions modal, got {other:?}"),
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    type_text(&mut app, "600");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(
        fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert_eq!(
        fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o777,
        0o644
    );
    app.handle_key(key(KeyCode::Char('U')));
    settle(&mut app);
    assert_eq!(
        fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn symlink_modal_creates_and_undoes_link() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("target.txt"), b"data").unwrap();
    let mut app = settled_app(tmp.path());
    let link = tmp.path().join("link");

    app.handle_key(key(KeyCode::Char('L')));
    type_text(&mut app, "target.txt");
    app.handle_key(key(KeyCode::Tab));
    type_text(&mut app, "link");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("target.txt"));

    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert!(fs::symlink_metadata(&link).is_err());
    app.handle_key(key(KeyCode::Char('U')));
    settle(&mut app);
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn touch_updates_modified_time() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("old.txt");
    fs::write(&file, b"x").unwrap();
    let handle = fs::OpenOptions::new().write(true).open(&file).unwrap();
    handle
        .set_times(fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
        .unwrap();
    drop(handle);
    assert_eq!(
        fs::metadata(&file).unwrap().modified().unwrap(),
        std::time::UNIX_EPOCH
    );

    let mut app = settled_app(tmp.path());
    app.handle_key(key(KeyCode::Char('T')));
    settle(&mut app);
    assert!(fs::metadata(&file).unwrap().modified().unwrap() > std::time::UNIX_EPOCH);
}

#[test]
fn duplicate_entry_creates_unique_copy_with_undo_redo() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"data").unwrap();
    let mut app = settled_app(tmp.path());
    app.handle_key(key(KeyCode::Char('c')));
    settle(&mut app);
    assert_eq!(fs::read(tmp.path().join("a_1.txt")).unwrap(), b"data");
    assert_eq!(app.selected_entry().unwrap().name, "a_1.txt");

    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert!(!tmp.path().join("a_1.txt").exists());
    app.handle_key(key(KeyCode::Char('U')));
    settle(&mut app);
    assert!(tmp.path().join("a_1.txt").exists());
}

#[test]
fn copy_path_and_name_actions_for_osc52() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"x").unwrap();
    let mut app = settled_app(tmp.path());
    app.select_first();
    let full_path = app.selected_entry().unwrap().path.clone();
    assert_eq!(
        app.handle_key(key(KeyCode::Char('Y'))),
        Action::CopyToClipboard(full_path.to_string_lossy().into_owned())
    );
    assert_eq!(
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT)),
        Action::CopyToClipboard("a.txt".to_string())
    );
}

#[test]
fn move_paste_supports_undo_redo() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("moved.txt"), b"data").unwrap();
    fs::create_dir(tmp.path().join("dest")).unwrap();
    let mut app = settled_app(tmp.path());

    let file_index = find_index(&app, "moved.txt");
    app.tab_mut().selected = file_index;
    app.handle_key(key(KeyCode::Char('d')));
    let dest_index = find_index(&app, "dest");
    app.tab_mut().selected = dest_index;
    assert!(app.enter_selected());
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert!(!tmp.path().join("moved.txt").exists());
    assert!(tmp.path().join("dest/moved.txt").is_file());

    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert!(tmp.path().join("moved.txt").is_file());
    assert!(!tmp.path().join("dest/moved.txt").exists());
    app.handle_key(key(KeyCode::Char('U')));
    settle(&mut app);
    assert!(!tmp.path().join("moved.txt").exists());
    assert!(tmp.path().join("dest/moved.txt").is_file());
}

#[test]
fn hex_viewer_loads_pages_and_searches_through_worker() {
    let tmp = TempDir::new().unwrap();
    let mut data = vec![b'a'; 64];
    data[40..46].copy_from_slice(b"needle");
    fs::write(tmp.path().join("data.bin"), &data).unwrap();
    let mut app = settled_app(tmp.path());
    let worker = PreviewWorker::spawn(PreviewRegistry::new());
    let results = worker.results().clone();
    app.attach_preview_worker(worker);
    app.select_first();
    app.tab_mut().preview_kind = FileKind::Binary;
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.views.last(), Some(View::HexViewer(_))));
    wait_for_hex_page(&mut app, &results, 0);
    match app.views.last() {
        Some(View::HexViewer(state)) => {
            assert_eq!(state.file_size, 64);
            assert_eq!(state.bytes.len(), 64);
        }
        _ => panic!("expected hex viewer"),
    }

    assert_eq!(app.handle_key(key(KeyCode::Char('j'))), Action::Continue);
    wait_for_hex_page(&mut app, &results, 16);
    assert_eq!(app.handle_key(key(KeyCode::Char('/'))), Action::Continue);
    type_text(&mut app, "needle");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let result = results.recv_timeout(remaining).expect("worker result");
        app.apply_worker_result(result);
        if matches!(
            app.views.last(),
            Some(View::HexViewer(state))
                if state.highlight == Some(40) && !state.loading && state.offset == 32
        ) {
            break;
        }
    }
}

fn wait_for_hex_page(app: &mut AppState, results: &Receiver<WorkerResult>, expected_offset: u64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if matches!(
            app.views.last(),
            Some(View::HexViewer(state))
                if state.offset == expected_offset && !state.loading && state.error.is_none()
        ) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let result = results.recv_timeout(remaining).expect("worker result");
        app.apply_worker_result(result);
    }
}

#[test]
fn pdf_viewer_applies_fallback_text_and_page_results() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("doc.pdf");
    fs::write(&path, b"%PDF-1.7\n").unwrap();
    let mut app = settled_app(tmp.path());
    app.select_first();
    app.tab_mut().preview_kind = FileKind::Pdf;
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.views.last(), Some(View::PdfViewer(_))));
    let generation = match app.views.last() {
        Some(View::PdfViewer(state)) => state.generation,
        _ => unreachable!(),
    };
    let result = WorkerResult::Pdf(Box::new(PdfRenderResult {
        generation,
        path: fs::canonicalize(&path).unwrap(),
        page: 0,
        page_count: 2,
        result: Ok(crate::preview::pdf::PdfPageContent::Text {
            lines: vec![ratatui::text::Line::raw("page one text")],
            truncated: false,
        }),
    }));
    assert!(app.apply_worker_result(result));
    match app.views.last() {
        Some(View::PdfViewer(state)) => {
            assert_eq!(state.page_count, 2);
            assert!(state.text.is_some());
        }
        _ => panic!("expected pdf viewer"),
    }
    assert_eq!(app.handle_key(key(KeyCode::Char('n'))), Action::Continue);
    match app.views.last() {
        Some(View::PdfViewer(state)) => assert_eq!(state.page, 1),
        _ => panic!("expected pdf viewer"),
    }
}

#[test]
fn archive_viewer_browses_previews_and_extracts_entries() {
    let tmp = TempDir::new().unwrap();
    let archive_path = tmp.path().join("sample.zip");
    {
        use std::io::Write;
        let file = fs::File::create(&archive_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file("hello.txt", options).unwrap();
        writer.write_all(b"hello archive").unwrap();
        writer.finish().unwrap();
    }
    let mut app = settled_app(tmp.path());
    app.attach_archive_worker(ArchiveWorker::spawn(
        ratatui_image::picker::Picker::halfblocks(),
    ));
    let archive_rx = app.archive_results().unwrap();
    app.select_first();
    app.tab_mut().preview_kind = FileKind::Archive;
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.views.last(), Some(View::ArchiveViewer(_))));
    wait_for_archive_result(&mut app, &archive_rx);
    loop {
        match app.views.last() {
            Some(View::ArchiveViewer(state))
                if !state.loading && state.nodes.len() == 1 && !state.preview_loading =>
            {
                assert_eq!(state.nodes[0].name, "hello.txt");
                break;
            }
            _ => wait_for_archive_result(&mut app, &archive_rx),
        }
    }
    assert_eq!(app.handle_key(key(KeyCode::Char('e'))), Action::Continue);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let result = archive_rx.recv_timeout(remaining).expect("archive result");
        app.apply_archive_result(result);
        if !matches!(
            app.views.last(),
            Some(View::ArchiveViewer(state)) if state.extracting
        ) {
            break;
        }
    }
    assert_eq!(
        fs::read(tmp.path().join("hello.txt")).unwrap(),
        b"hello archive"
    );
    settle(&mut app);
}

fn wait_for_archive_result(app: &mut AppState, rx: &Receiver<ArchiveResult>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let remaining = deadline.saturating_duration_since(Instant::now());
    let result = rx.recv_timeout(remaining).expect("archive result");
    app.apply_archive_result(result);
}
fn settled_app_with_config(path: &Path, config: Config) -> AppState {
    let mut app = AppState::new_with_config(path, config);
    settle(&mut app);
    app
}

#[test]
fn config_applies_hidden_sort_mouse_tabs_layout_and_keymap() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join(".hidden"), b"secret").unwrap();
    fs::write(tmp.path().join("a.txt"), b"1").unwrap();
    fs::write(tmp.path().join("b.txt"), b"22").unwrap();
    let config = Config::parse(
        r#"
        hidden_files = true
        mouse = true

        [sort]
        key = "size"
        reverse = true
        dirs_first = false

        [layout]
        tabs = 2
        preview = false
        parent = false

        [keybindings]
        move_down = "b"
        "#,
    )
    .unwrap();
    let mut app = settled_app_with_config(tmp.path(), config);
    assert_eq!(app.tabs.len(), 2);
    assert!(app.mouse_enabled);
    assert!(app.tab().show_hidden);
    assert!(!app.show_preview_pane);
    assert!(!app.show_parent_pane);
    assert_eq!(app.sort.key, crate::fs::SortKey::Size);
    assert!(app.sort.reverse);
    assert!(!app.sort.dirs_first);
    assert!(
        app.tab()
            .entries
            .iter()
            .any(|entry| entry.name == ".hidden")
    );
    assert_eq!(
        app.tab()
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec![".hidden", "b.txt", "a.txt"]
    );

    let before = app.tab().selected;
    app.handle_key(key(KeyCode::Char('b')));
    assert_eq!(app.tab().selected, (before + 1) % app.tab().entries.len());
    // The old default binding was replaced.
    let before = app.tab().selected;
    app.handle_key(key(KeyCode::Char('j')));
    assert_eq!(app.tab().selected, before);
}

#[test]
fn configured_handlers_dispatch_to_internal_and_terminal_commands() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("note.log"), b"log").unwrap();
    fs::write(tmp.path().join("file.txt"), b"text").unwrap();
    let config = Config::parse(
        r#"
        [[handlers]]
        glob = "*.log"
        viewer = "pager"

        [[handlers]]
        extension = "txt"
        command = ["echo", "{name}"]
        "#,
    )
    .unwrap();
    let mut app = settled_app_with_config(tmp.path(), config);
    let log_index = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "note.log")
        .unwrap();
    app.tab_mut().selected = log_index;
    app.tab_mut().preview_target = None;
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.views.last(), Some(View::Pager(_))));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.is_browsing());

    let txt_index = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "file.txt")
        .unwrap();
    app.tab_mut().selected = txt_index;
    app.tab_mut().preview_target = None;
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::RunCommand(CommandSpec::Argv(vec![
            "echo".to_string(),
            "file.txt".to_string()
        ]))
    );
}

#[test]
fn config_can_choose_permanent_delete_by_default() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"x").unwrap();
    let config = Config::parse("[delete]\nuse_trash = false").unwrap();
    let mut app = settled_app_with_config(tmp.path(), config);
    app.handle_key(key(KeyCode::Char('D')));
    assert!(matches!(
        app.modal,
        Some(ModalState::ConfirmDelete {
            permanent: true,
            ..
        })
    ));
}

#[test]
fn config_error_survives_successful_directory_listing() {
    let tmp = TempDir::new().unwrap();
    let mut app = AppState::new(tmp.path());
    app.set_config_error("config: invalid theme".to_string());
    settle(&mut app);
    assert!(app.tab().status_error.is_none());
    assert_eq!(app.config_error.as_deref(), Some("config: invalid theme"));
}
#[test]
fn startup_targets_preselect_first_entry_and_extra_tabs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.txt"), b"a").unwrap();
    fs::write(root.join("b.txt"), b"b").unwrap();
    let normalized = crate::fs::normalize_path(root);
    let targets = vec![
        (root.to_path_buf(), Some("b.txt".to_string())),
        (root.to_path_buf(), Some("a.txt".to_string())),
    ];
    let mut app = AppState::new_with_targets(&targets, Config::default());
    settle(&mut app);
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active_tab, 0);
    assert_eq!(app.selected_entry().unwrap().name, "b.txt");
    assert_eq!(app.tab().cwd, normalized);

    assert_eq!(app.handle_key(key(KeyCode::Tab)), Action::Continue);
    settle(&mut app);
    assert_eq!(app.active_tab, 1);
    assert_eq!(app.selected_entry().unwrap().name, "a.txt");
}

#[test]
fn custom_actions_run_expanded_commands_from_keybindings() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.txt"), b"a").unwrap();
    fs::write(root.join("b.txt"), b"b").unwrap();
    let config = Config::parse(
        r#"
        [[actions]]
        name = "show"
        description = "echo details"
        keys = ["F2"]
        command = ["echo", "{name}", "{dir}", "{selected}"]
        "#,
    )
    .unwrap();
    let mut app = settled_app_with_config(root, config);
    let normalized = crate::fs::normalize_path(root);
    let a_index = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "a.txt")
        .unwrap();
    app.tab_mut().selected = a_index;
    app.tab_mut().preview_target = None;
    assert_eq!(
        app.handle_key(key(KeyCode::F(2))),
        Action::RunCommand(CommandSpec::Argv(vec![
            "echo".to_string(),
            "a.txt".to_string(),
            normalized.to_string_lossy().into_owned(),
            normalized.join("a.txt").to_string_lossy().into_owned(),
        ]))
    );

    // Marks feed the {selected} placeholder.
    app.tab_mut().marks.insert(normalized.join("b.txt"));
    let expected_selected = normalized.join("b.txt").to_string_lossy().into_owned();
    assert_eq!(
        app.handle_key(key(KeyCode::F(2))),
        Action::RunCommand(CommandSpec::Argv(vec![
            "echo".to_string(),
            "a.txt".to_string(),
            normalized.to_string_lossy().into_owned(),
            expected_selected,
        ]))
    );
}

#[test]
fn external_media_and_pdf_handlers_use_path_and_fall_back_when_missing() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::write(root.join("song.mp3"), b"not really audio").unwrap();
    fs::write(root.join("doc.pdf"), b"%PDF-1.4").unwrap();
    let config = Config::parse(
        r#"
        [external.media]
        command = ["sh", "-c", "exit 0", "{path}"]

        [external.pdf]
        command = ["sh", "-c", "exit 0", "{path}"]
        "#,
    )
    .unwrap();
    let mut app = settled_app_with_config(root, config);
    let song_index = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "song.mp3")
        .unwrap();
    app.tab_mut().selected = song_index;
    app.tab_mut().preview_target = None;
    let song_path = crate::fs::normalize_path(root).join("song.mp3");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::RunCommand(CommandSpec::Argv(vec![
            "sh".to_string(),
            "-c".to_string(),
            "exit 0".to_string(),
            song_path.to_string_lossy().into_owned(),
        ]))
    );

    app.tab_mut().preview_target = None;
    let pdf_index = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "doc.pdf")
        .unwrap();
    app.tab_mut().selected = pdf_index;
    let pdf_path = crate::fs::normalize_path(root).join("doc.pdf");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Action::RunCommand(CommandSpec::Argv(vec![
            "sh".to_string(),
            "-c".to_string(),
            "exit 0".to_string(),
            pdf_path.to_string_lossy().into_owned(),
        ]))
    );

    // A configured tool that is not on PATH falls back to built-ins.
    let fallback = Config::parse(
        r#"
        [external.media]
        command = ["kuro-no-such-tool-xyz", "{path}"]
        "#,
    )
    .unwrap();
    let mut app = settled_app_with_config(root, fallback);
    let song_index = app
        .tab()
        .entries
        .iter()
        .position(|entry| entry.name == "song.mp3")
        .unwrap();
    app.tab_mut().selected = song_index;
    app.tab_mut().preview_target = None;
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.modal, Some(ModalState::Metadata { .. })));
}

#[test]
fn command_tabnew_opens_path_or_cwd() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    let root = crate::fs::normalize_path(tmp.path());

    assert_eq!(run_command_line(&mut app, "tabnew alpha"), Action::Continue);
    settle(&mut app);
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active_tab, 1);
    assert_eq!(
        app.tab().cwd,
        crate::fs::normalize_path(&tmp.path().join("alpha"))
    );
    assert_eq!(app.tabs[0].cwd, root);

    assert_eq!(run_command_line(&mut app, "tabnew"), Action::Continue);
    settle(&mut app);
    assert_eq!(app.tabs.len(), 3);
    assert_eq!(app.active_tab, 2);
    assert_eq!(
        app.tab().cwd,
        crate::fs::normalize_path(&tmp.path().join("alpha"))
    );

    assert_eq!(
        run_command_line(&mut app, "tabnew missing"),
        Action::Continue
    );
    assert_eq!(app.tabs.len(), 3);
    assert!(app.tab().status_error.is_some());
}

#[test]
fn command_mkdir_and_touch_use_operation_worker() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());

    assert_eq!(
        run_command_line(&mut app, "mkdir created"),
        Action::Continue
    );
    settle(&mut app);
    assert!(tmp.path().join("created").is_dir());
    assert_eq!(app.selected_entry().unwrap().name, "created");

    assert_eq!(
        run_command_line(&mut app, "touch created.txt"),
        Action::Continue
    );
    settle(&mut app);
    assert!(tmp.path().join("created.txt").is_file());
    assert_eq!(app.selected_entry().unwrap().name, "created.txt");
    assert!(app.tab().status_error.is_none());
}

#[test]
fn command_sort_filter_theme_open_select_and_root() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());

    assert_eq!(
        run_command_line(&mut app, "sort name reverse"),
        Action::Continue
    );
    assert_eq!(app.sort.key, crate::fs::SortKey::Name);
    assert!(app.sort.reverse);
    assert_eq!(app.tab().entries[0].name, "beta");

    assert_eq!(run_command_line(&mut app, "filter zeta"), Action::Continue);
    settle(&mut app);
    assert_eq!(app.tab().filter.as_deref(), Some("zeta"));
    assert!(app.tab().filter_input.is_some());
    assert_eq!(app.tab().entries.len(), 1);
    assert_eq!(app.tab().entries[0].name, "zeta.txt");
    app.handle_key(key(KeyCode::Enter));
    assert!(app.tab().filter_input.is_none());
    assert_eq!(app.tab().filter.as_deref(), Some("zeta"));

    assert_eq!(run_command_line(&mut app, "select beta"), Action::Continue);
    assert!(app.tab().filter.is_none());
    assert_eq!(app.selected_entry().unwrap().name, "beta");

    let before_theme = app.theme;
    assert_eq!(run_command_line(&mut app, "theme light"), Action::Continue);
    assert!(app.tab().status_error.is_none());
    assert_eq!(app.config.theme.name, "light");
    assert_ne!(app.theme, before_theme);
    let light_theme = app.theme;
    assert_eq!(
        run_command_line(&mut app, "theme definitely-not-a-theme"),
        Action::Continue
    );
    assert_eq!(app.theme, light_theme);
    assert!(
        app.tab()
            .status_error
            .as_deref()
            .is_some_and(|error| error.contains("unknown theme"))
    );

    assert_eq!(run_command_line(&mut app, "open alpha"), Action::Continue);
    settle(&mut app);
    assert_eq!(
        app.tab().cwd,
        crate::fs::normalize_path(&tmp.path().join("alpha"))
    );

    assert_eq!(
        run_command_line(&mut app, "select nested.txt"),
        Action::Continue
    );
    assert_eq!(app.selected_entry().unwrap().name, "nested.txt");
    assert_eq!(
        run_command_line(&mut app, "select missing.txt"),
        Action::Continue
    );
    assert!(
        app.tab()
            .status_error
            .as_deref()
            .is_some_and(|error| error.contains("No such entry"))
    );

    let root_file = tmp.path().join("zeta.txt");
    assert_eq!(
        run_command_line(&mut app, &format!("open {}", root_file.display())),
        Action::Continue
    );
    assert!(matches!(app.views.last(), Some(View::Pager(_))));

    // Root detection jumps to the nearest project marker.
    fs::write(tmp.path().join("Cargo.toml"), b"[package]\n").unwrap();
    let nested = tmp.path().join("alpha");
    let mut rooted = settled_app(&nested);
    assert_eq!(run_command_line(&mut rooted, "root"), Action::Continue);
    settle(&mut rooted);
    assert_eq!(rooted.tab().cwd, crate::fs::normalize_path(tmp.path()));
    assert_eq!(run_command_line(&mut rooted, "root"), Action::Continue);
    assert!(
        rooted
            .status_message
            .as_deref()
            .is_some_and(|message| message.contains("Already at project root"))
    );
}

#[test]
fn command_open_missing_path_reports_error() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    assert_eq!(
        run_command_line(&mut app, "open no-such-file"),
        Action::Continue
    );
    assert!(
        app.tab()
            .status_error
            .as_deref()
            .is_some_and(|error| error.contains("no-such-file"))
    );
}

#[test]
fn command_shell_preserves_text_and_is_not_expanded() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    assert_eq!(
        run_command_line(&mut app, "shell echo  'a  b' {path}"),
        Action::RunCommand(CommandSpec::Shell("echo  'a  b' {path}".to_string()))
    );
    assert!(app.modal.is_none());
}

#[test]
fn command_quit_aliases_return_quit() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    assert_eq!(run_command_line(&mut app, "q"), Action::Quit);
    assert_eq!(run_command_line(&mut app, "quit"), Action::Quit);
    assert!(app.modal.is_none());
}

#[test]
fn command_unknown_reports_near_match_or_table() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    assert_eq!(run_command_line(&mut app, "them"), Action::Continue);
    assert!(
        app.tab()
            .status_error
            .as_deref()
            .is_some_and(|error| error.contains(":theme"))
    );
    assert_eq!(run_command_line(&mut app, "zzz"), Action::Continue);
    assert!(
        app.tab()
            .status_error
            .as_deref()
            .is_some_and(|error| error.contains(":cd") && error.contains(":quit"))
    );
}

#[test]
fn command_tab_completion_cycles_and_completes_paths() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());

    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, "t");
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(command_input_value(&app), "tabnew");
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(command_input_value(&app), "theme");
    app.handle_key(key(KeyCode::BackTab));
    assert_eq!(command_input_value(&app), "tabnew");
    app.handle_key(key(KeyCode::Char('x')));
    assert_eq!(command_input_value(&app), "tabnewx");
    app.handle_key(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, "cd al");
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(command_input_value(&app), "cd alpha");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(
        app.tab().cwd,
        crate::fs::normalize_path(&tmp.path().join("alpha"))
    );
}

fn command_input_value(app: &AppState) -> String {
    match &app.modal {
        Some(ModalState::Input {
            purpose: InputPurpose::Command,
            value,
        }) => value.clone(),
        other => panic!("expected command input modal, got {other:?}"),
    }
}

#[test]
fn command_history_browses_with_arrows_and_dedups() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    assert_eq!(run_command_line(&mut app, "sort size"), Action::Continue);
    assert_eq!(run_command_line(&mut app, "sort mtime"), Action::Continue);
    assert_eq!(run_command_line(&mut app, "sort mtime"), Action::Continue);
    assert_eq!(app.command_history, vec!["sort size", "sort mtime"]);

    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, "draft");
    app.handle_key(key(KeyCode::Up));
    assert_eq!(command_input_value(&app), "sort mtime");
    app.handle_key(key(KeyCode::Up));
    assert_eq!(command_input_value(&app), "sort size");
    app.handle_key(key(KeyCode::Up));
    assert_eq!(command_input_value(&app), "sort size");
    app.handle_key(key(KeyCode::Down));
    assert_eq!(command_input_value(&app), "sort mtime");
    app.handle_key(key(KeyCode::Down));
    assert_eq!(command_input_value(&app), "draft");
    app.handle_key(key(KeyCode::Down));
    assert_eq!(command_input_value(&app), "draft");
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::Char(':')));
    assert_eq!(command_input_value(&app), "");
    app.handle_key(key(KeyCode::Up));
    assert_eq!(command_input_value(&app), "sort mtime");
    app.handle_key(key(KeyCode::Esc));
}

#[test]
fn jump_root_action_and_command_navigate_to_project_root() {
    let tmp = fixture();
    std::fs::write(tmp.path().join("Cargo.toml"), b"[package]\nname = \"x\"\n").unwrap();
    let mut app = settled_app(tmp.path());
    let root = crate::fs::normalize_path(tmp.path());
    app.load_dir(&root.join("alpha"), None);
    settle(&mut app);
    assert_eq!(app.tab().cwd, root.join("alpha"));

    let action = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT));
    assert_eq!(action, Action::Continue);
    settle(&mut app);
    assert_eq!(app.tab().cwd, root);

    let action = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT));
    assert_eq!(action, Action::Continue);
    settle(&mut app);
    assert!(
        app.status_message
            .as_deref()
            .is_some_and(|message| message.starts_with("Already at project root"))
    );
}

#[test]
fn toggle_diff_action_requires_config_and_toggles_tab_state() {
    let tmp = fixture();
    let mut disabled = settled_app(tmp.path());
    let action = disabled.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT));
    assert_eq!(action, Action::Continue);
    assert!(
        disabled
            .tab()
            .status_error
            .as_deref()
            .is_some_and(|error| error.contains("diff_preview"))
    );
    assert!(!disabled.tab().diff_preview);

    let config = crate::config::Config::parse("[git]\ndiff_preview = true\n").unwrap();
    let mut app = settled_app_with_config(tmp.path(), config);
    assert!(app.tab().diff_preview);
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT));
    assert!(!app.tab().diff_preview);
    assert_eq!(app.status_message.as_deref(), Some("Git diff preview: off"));
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT));
    assert!(app.tab().diff_preview);
    assert_eq!(app.status_message.as_deref(), Some("Git diff preview: on"));
}

#[test]
fn apply_git_result_is_generation_and_directory_guarded() {
    let tmp = fixture();
    let config = crate::config::Config::parse("[git]\nshow_status = true\n").unwrap();
    let mut app = settled_app_with_config(tmp.path(), config);
    let cwd = app.tab().cwd.clone();
    let generation = app.dir_generation;
    let mut statuses = std::collections::HashMap::new();
    let alpha = cwd.join("alpha");
    statuses.insert(alpha.clone(), crate::fs::git::GitStatus::Added);
    let result = crate::fs::git::GitResult {
        generation,
        dir: cwd.clone(),
        statuses,
    };
    assert!(app.apply_git_result(result.clone()));
    assert_eq!(
        app.tab().git_status.get(&alpha),
        Some(&crate::fs::git::GitStatus::Added)
    );

    let stale = crate::fs::git::GitResult {
        generation: generation.saturating_sub(1),
        dir: cwd.clone(),
        statuses: std::collections::HashMap::new(),
    };
    assert!(!app.apply_git_result(stale));
    assert!(app.tab().git_status.contains_key(&alpha));

    let wrong_dir = crate::fs::git::GitResult {
        generation,
        dir: cwd.join("alpha"),
        statuses: std::collections::HashMap::new(),
    };
    assert!(!app.apply_git_result(wrong_dir));
    assert!(app.tab().git_status.contains_key(&alpha));
}

#[test]
fn trash_view_lists_entries_and_restores_with_rename_conflict_policy() {
    let tmp = TempDir::new().unwrap();
    let trash_root = tmp.path().join("Trash");
    let original = tmp.path().join("note.txt");
    fs::write(&original, b"old-trash-content").unwrap();
    let record = crate::fs::trash::move_to_trash_in(&original, &trash_root).unwrap();
    fs::write(&original, b"new-current-content").unwrap();

    let mut app = settled_app(tmp.path());
    app.set_trash_root(trash_root.clone());
    assert_eq!(run_command_line(&mut app, "trash list"), Action::Continue);
    match app.views.last() {
        Some(View::Trash(state)) => {
            assert_eq!(state.entries.len(), 1);
            assert_eq!(state.entries[0].original, original);
            assert_eq!(state.entries[0].trashed, record.trashed);
        }
        _ => panic!("trash view should be open"),
    }

    app.handle_key(key(KeyCode::Enter));
    crate::test_support::settle_app_with_conflict(&mut app, Some(KeyCode::Char('r')));
    assert!(app.modal.is_none());
    assert_eq!(fs::read(&original).unwrap(), b"new-current-content");
    let mut restored_old = false;
    for entry in fs::read_dir(tmp.path()).unwrap().flatten() {
        let path = entry.path();
        if path != original && path.is_file() && fs::read(&path).unwrap() == b"old-trash-content" {
            restored_old = true;
        }
    }
    assert!(
        restored_old,
        "rename policy should restore to a unique path"
    );
    assert!(
        !crate::fs::trash::list_trash(&trash_root)
            .unwrap()
            .iter()
            .any(|entry| entry.original == original),
        "restored entry should leave the trash"
    );
    match app.views.last() {
        Some(View::Trash(state)) => assert!(state.entries.is_empty()),
        _ => panic!("trash view should remain open after restore"),
    }
    app.handle_key(key(KeyCode::Esc));
    assert!(app.is_browsing());
}

#[test]
fn trash_view_skip_leaves_conflict_entry_and_overwrite_replaces_target() {
    let tmp = TempDir::new().unwrap();
    let trash_root = tmp.path().join("Trash");
    let original = tmp.path().join("item.txt");
    fs::write(&original, b"old").unwrap();
    let record = crate::fs::trash::move_to_trash_in(&original, &trash_root).unwrap();
    fs::write(&original, b"new").unwrap();

    let mut app = settled_app(tmp.path());
    app.set_trash_root(trash_root.clone());
    run_command_line(&mut app, "trash list");
    app.handle_key(key(KeyCode::Enter));
    crate::test_support::settle_app_with_conflict(&mut app, Some(KeyCode::Char('s')));
    assert_eq!(fs::read(&original).unwrap(), b"new");
    assert!(record.trashed.exists());
    match app.views.last() {
        Some(View::Trash(state)) => assert_eq!(state.entries.len(), 1),
        _ => panic!("trash view should remain open"),
    }

    app.handle_key(key(KeyCode::Enter));
    crate::test_support::settle_app_with_conflict(&mut app, Some(KeyCode::Char('o')));
    assert_eq!(fs::read(&original).unwrap(), b"old");
    assert!(!record.trashed.exists());
    match app.views.last() {
        Some(View::Trash(state)) => assert!(state.entries.is_empty()),
        _ => panic!("trash view should remain open"),
    }
}

#[test]
fn persisted_journal_survives_restart_and_undoes_created_entry() {
    let tmp = TempDir::new().unwrap();
    let journal_path = tmp.path().join("state/journal");
    let mut config = Config::default();
    config.history.persist_journal = true;
    let mut app = settled_app_with_config(tmp.path(), config.clone());
    app.set_journal_path(journal_path.clone());
    assert_eq!(
        run_command_line(&mut app, "mkdir created"),
        Action::Continue
    );
    settle(&mut app);
    let created = tmp.path().join("created");
    assert!(created.is_dir());
    let saved = crate::fs::journal::load_journal(&journal_path).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].label, "mkdir");
    app.shutdown_workers();

    let mut restarted = settled_app_with_config(tmp.path(), config.clone());
    restarted.config.history.persist_journal = false;
    restarted.set_journal_path(journal_path.clone());
    restarted.config.history.persist_journal = true;
    restarted.set_journal_path(journal_path.clone());
    assert_eq!(restarted.undo_stack.len(), 1);
    restarted.start_undo();
    settle(&mut restarted);
    assert!(!created.exists());
    restarted.shutdown_workers();
}

#[test]
fn persisted_journal_load_keeps_stale_trash_restore_conflict_safe() {
    let tmp = TempDir::new().unwrap();
    let trash_root = tmp.path().join("Trash");
    let original = tmp.path().join("conflict.txt");
    fs::write(&original, b"old").unwrap();
    let record = crate::fs::trash::move_to_trash_in(&original, &trash_root).unwrap();
    fs::write(&original, b"outside-change").unwrap();
    let op = crate::fs::op_worker::JournalOp {
        label: "trash".to_string(),
        entries: vec![crate::fs::op_worker::JournalEntry::Trashed {
            original: record.original.clone(),
            trashed: record.trashed.clone(),
            info: record.info.clone(),
        }],
    };
    let journal_path = tmp.path().join("state/journal");
    crate::fs::journal::save_journal(&journal_path, &[op]).unwrap();
    let mut app = settled_app(tmp.path());
    app.config.history.persist_journal = true;
    app.set_journal_path(journal_path.clone());
    assert_eq!(app.undo_stack.len(), 1);
    app.start_undo();
    settle(&mut app);
    assert_eq!(fs::read(&original).unwrap(), b"outside-change");
    assert!(record.trashed.exists());
    assert!(app.tab().status_error.is_some());
    app.shutdown_workers();
}

#[test]
fn session_persistence_roundtrips_tabs_history_sort_theme_and_commands() {
    let tmp = TempDir::new().unwrap();
    let root = crate::fs::normalize_path(tmp.path());
    fs::create_dir(root.join("a")).unwrap();
    fs::write(root.join("a").join("a.txt"), b"a").unwrap();
    fs::create_dir(root.join("b")).unwrap();
    fs::write(root.join("b").join("b.txt"), b"b").unwrap();
    let session_path = tmp.path().join("state/session.toml");

    let mut app = settled_app(&root);
    app.set_session_path(session_path.clone());
    app.select_first();
    assert!(app.enter_selected());
    settle(&mut app);
    assert_eq!(app.tab().cwd, root.join("a"));
    // Go back to root so tab 0 carries forward history pointing at `a`.
    app.handle_key(key(KeyCode::Char('[')));
    settle(&mut app);
    assert_eq!(app.tab().cwd, root);
    assert_eq!(app.tab().history.forward.len(), 1);
    assert_eq!(app.tab().history.forward[0].path, root.join("a"));

    assert_eq!(
        run_command_line(&mut app, "sort size reverse"),
        Action::Continue
    );
    settle(&mut app);
    assert_eq!(run_command_line(&mut app, "theme light"), Action::Continue);
    assert_eq!(
        run_command_line(&mut app, &format!("tabnew {}", root.join("b").display())),
        Action::Continue
    );
    settle(&mut app);
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active_tab, 1);
    assert_eq!(app.tab().cwd, root.join("b"));
    assert!(app.tab().entries.iter().any(|entry| entry.name == "b.txt"));
    app.tab_mut().marks.insert(root.join("b/b.txt"));
    app.clipboard = Some(Clipboard::Copy(vec![root.join("b/b.txt")]));
    let expected_selected = app.selected_entry().unwrap().name.clone();
    let expected_history = app.command_history.clone();
    assert!(
        expected_history
            .iter()
            .any(|line| line.contains("theme light"))
    );
    assert!(expected_history.iter().any(|line| line.contains("tabnew")));

    app.save_session_to(&session_path).unwrap();
    let encoded = fs::read_to_string(&session_path).unwrap();
    assert!(!encoded.contains("clipboard"));
    assert!(!encoded.contains("marks"));
    let saved = crate::session::load_session(&session_path)
        .unwrap()
        .unwrap();
    assert_eq!(saved.tabs.len(), 2);
    assert_eq!(saved.active_tab, 1);
    assert_eq!(saved.theme.as_deref(), Some("light"));
    assert_eq!(saved.sort.key, "size");
    assert!(saved.sort.reverse);
    assert_eq!(saved.command_history, expected_history);
    assert!(
        saved.tabs[0]
            .forward
            .iter()
            .any(|entry| entry.path == root.join("a"))
    );
    assert_eq!(
        saved.tabs[1].selected.as_deref(),
        Some(expected_selected.as_str())
    );
    app.shutdown_workers();

    let mut restored = settled_app(&root);
    restored.set_session_path(session_path.clone());
    restored.restore_session_from_file(&session_path).unwrap();
    settle(&mut restored);
    assert_eq!(restored.tabs.len(), 2);
    assert_eq!(restored.active_tab, 1);
    assert_eq!(restored.tab().cwd, root.join("b"));
    assert_eq!(
        restored.selected_entry().map(|entry| entry.name.as_str()),
        Some(expected_selected.as_str())
    );
    assert_eq!(restored.sort.key, crate::fs::SortKey::Size);
    assert!(restored.sort.reverse);
    assert_eq!(restored.config.theme.name, "light");
    assert_eq!(restored.command_history, expected_history);
    assert!(restored.clipboard.is_none());
    assert!(restored.tab().marks.is_empty());
    assert_eq!(restored.tabs[0].cwd, root);
    assert!(
        restored.tabs[0]
            .history
            .forward
            .iter()
            .any(|entry| entry.path == root.join("a"))
    );
    // Navigation history remains usable after restore.
    restored.active_tab = 0;
    restored.refresh_active_tab();
    settle(&mut restored);
    assert_eq!(restored.tab().cwd, root);
    restored.handle_key(key(KeyCode::Char(']')));
    settle(&mut restored);
    assert_eq!(restored.tab().cwd, root.join("a"));
    restored.shutdown_workers();
}

#[test]
fn pdf_preview_pages_step_and_clamp_in_browse_pane() {
    let tmp = TempDir::new().unwrap();
    // Canonicalize the root so the manually set preview target matches the
    // canonical paths produced by directory listings (on macOS /var is a
    // symlink to /private/var).
    let root = crate::fs::normalize_path(tmp.path());
    let path = root.join("doc.pdf");
    fs::write(&path, b"%PDF-1.7\n").unwrap();
    let mut app = settled_app(&root);
    let worker =
        crate::preview::worker::PreviewWorker::spawn(crate::preview::PreviewRegistry::new());
    app.attach_preview_worker(worker);
    {
        let tab = app.tab_mut();
        tab.preview_target = Some(path.clone());
        tab.preview_kind = FileKind::Pdf;
        tab.preview = PreviewContent::Text {
            lines: vec![Line::raw("PDF — 3 page(s), 1 KB")],
            truncated: false,
        };
    }
    assert_eq!(app.tab().preview_pdf_page, 0);
    assert_eq!(app.handle_key(key(KeyCode::PageUp)), Action::Continue);
    assert_eq!(app.tab().preview_pdf_page, 0);
    assert_eq!(app.handle_key(key(KeyCode::PageDown)), Action::Continue);
    assert_eq!(app.tab().preview_pdf_page, 1);
    assert_eq!(app.handle_key(key(KeyCode::PageDown)), Action::Continue);
    assert_eq!(app.tab().preview_pdf_page, 2);
    let generation = app.tab().preview_generation;
    assert_eq!(app.handle_key(key(KeyCode::PageDown)), Action::Continue);
    assert_eq!(app.tab().preview_pdf_page, 2);
    assert_eq!(app.tab().preview_generation, generation);
    assert_eq!(app.handle_key(key(KeyCode::PageUp)), Action::Continue);
    assert_eq!(app.tab().preview_pdf_page, 1);
    app.shutdown_workers();
}

#[test]
fn session_restore_skips_missing_directories_and_rejects_corrupt_files() {
    let tmp = TempDir::new().unwrap();
    let root = crate::fs::normalize_path(tmp.path());
    let existing = root.join("kept");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join("item.txt"), b"x").unwrap();
    let missing = root.join("gone");
    let session_path = tmp.path().join("session.toml");
    let data = crate::session::SessionData {
        active_tab: 1,
        tabs: vec![
            crate::session::SessionTab {
                cwd: missing,
                ..Default::default()
            },
            crate::session::SessionTab {
                cwd: existing.clone(),
                selected: Some("item.txt".to_string()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    crate::session::save_session(&session_path, &data).unwrap();

    let mut app = settled_app(&root);
    app.set_session_path(session_path.clone());
    app.restore_session_from_file(&session_path).unwrap();
    assert!(
        app.status_message
            .as_deref()
            .is_some_and(|msg| msg.contains("skipped 1 missing tab(s)")),
        "status_message: {:?}",
        app.status_message
    );
    settle(&mut app);
    assert_eq!(app.tabs.len(), 1);
    assert_eq!(app.active_tab, 0);
    assert_eq!(app.tab().cwd, existing);
    assert_eq!(
        app.selected_entry().map(|entry| entry.name.as_str()),
        Some("item.txt")
    );
    app.shutdown_workers();

    let corrupt_path = tmp.path().join("corrupt.toml");
    fs::write(&corrupt_path, "version = 1\ntabs = [").unwrap();
    let mut untouched = settled_app(&root);
    let before_cwd = untouched.tab().cwd.clone();
    let before_tabs = untouched.tabs.len();
    assert!(untouched.restore_session_from_file(&corrupt_path).is_err());
    assert_eq!(untouched.tab().cwd, before_cwd);
    assert_eq!(untouched.tabs.len(), before_tabs);
    untouched.shutdown_workers();
}

#[test]
fn new_tab_inherits_diff_preview_setting() {
    let tmp = fixture();
    let config = Config::parse("[git]\ndiff_preview = true\n").unwrap();
    let mut app = settled_app_with_config(tmp.path(), config);
    assert!(app.tab().diff_preview);
    assert_eq!(app.handle_key(key(KeyCode::Char('t'))), Action::Continue);
    settle(&mut app);
    assert_eq!(app.tabs.len(), 2);
    assert!(app.tab().diff_preview);
    app.shutdown_workers();
}

#[test]
fn content_search_updates_apply_while_pager_is_open() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("notes.txt");
    fs::write(&file, b"one\nneedle\nthree\n").unwrap();
    let mut app = settled_app(tmp.path());
    app.set_editor(None);

    let mut panel = crate::viewer::ContentSearchPanelState::new(
        tmp.path().to_path_buf(),
        "needle".to_string(),
        42,
    );
    panel
        .results
        .push(crate::fs::content_search::ContentSearchHit {
            path: file.clone(),
            line: 2,
            column: 1,
            text: "needle".to_string(),
            context_before: vec!["one".to_string()],
            context_after: vec!["three".to_string()],
        });
    app.views.push(View::ContentSearch(panel));

    // Open the first hit in the pager while search is still running.
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Continue);
    assert!(matches!(app.views.last(), Some(View::Pager(_))));

    // A streaming completion arrives while the pager is stacked above ContentSearch.
    assert!(
        !app.apply_content_search_update(crate::fs::content_search::ContentSearchUpdate {
            generation: 42,
            hits: vec![crate::fs::content_search::ContentSearchHit {
                path: file,
                line: 3,
                column: 1,
                text: "three".to_string(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            }],
            scanned_files: 1,
            scanned_bytes: 17,
            done: true,
            truncated: false,
            error: None,
        })
    );

    // Closing the pager reveals the completed results instead of hanging on searching.
    assert_eq!(app.handle_key(key(KeyCode::Esc)), Action::Continue);
    match app.views.last() {
        Some(View::ContentSearch(state)) => {
            assert!(state.done);
            assert_eq!(state.results.len(), 2);
        }
        _ => panic!("expected ContentSearch view beneath pager"),
    }
    app.shutdown_workers();
}

#[test]
fn command_completion_render_keeps_active_tab_cycle() {
    let tmp = fixture();
    let mut app = settled_app(tmp.path());
    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, "t");
    assert_eq!(
        app.command_completions_for_render("t"),
        &["tabnew", "theme", "touch", "trash"]
    );
    app.handle_key(key(KeyCode::Tab));
    let ModalState::Input { value, .. } = app.modal.as_ref().unwrap() else {
        panic!("expected command input modal");
    };
    let current = value.clone();
    assert_eq!(current, "tabnew");
    assert_eq!(
        app.command_completions_for_render(&current),
        &["tabnew", "theme", "touch", "trash"]
    );
    app.shutdown_workers();
}

#[test]
fn custom_action_with_paths0_uses_paths0_action_variant() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.txt"), b"a").unwrap();
    fs::write(root.join("b.txt"), b"b").unwrap();
    let config = Config::parse(
        r#"
        [[actions]]
        name = "nul"
        description = "paths0 action"
        keys = ["F3"]
        command = ["xargs", "-0", "-a", "{paths0}", "echo"]
        "#,
    )
    .unwrap();
    let mut app = settled_app_with_config(root, config);
    let normalized = crate::fs::normalize_path(root);
    app.tab_mut().marks.insert(normalized.join("a.txt"));
    app.tab_mut().marks.insert(normalized.join("b.txt"));
    match app.handle_key(key(KeyCode::F(3))) {
        Action::RunCommandWithPaths0 {
            template, selected, ..
        } => {
            assert!(template.uses_paths0());
            assert_eq!(selected.len(), 2);
        }
        other => panic!("expected RunCommandWithPaths0, got {other:?}"),
    }
    app.shutdown_workers();
}

#[test]
fn bulk_rename_editor_flow_applies_renames_and_undoes_cleanly() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("alpha.txt"), b"a").unwrap();
    fs::write(work.join("beta.txt"), b"b").unwrap();
    // Create a file whose name contains a newline to verify exclusion.
    fs::write(work.join("bad\nname.txt"), b"x").unwrap();

    let script = tmp.path().join("fake-editor.sh");
    fs::write(
        &script,
        "#!/bin/sh\nsed 's/alpha.txt/first.txt/; s/beta.txt/second.txt/' \"$1\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut app = settled_app(&work);
    // Without an editor configured, E reports an error.
    app.set_editor(None);
    assert_eq!(app.handle_key(key(KeyCode::Char('E'))), Action::Continue);
    assert!(
        app.tab()
            .status_error
            .as_deref()
            .is_some_and(|msg| msg.contains("$EDITOR"))
    );

    // Configure fake editor and trigger E with no marks -> all visible entries
    // except the newline filename.
    app.set_editor(Some(script.display().to_string()));
    let request = match app.handle_key(key(KeyCode::Char('E'))) {
        Action::BulkRenameEditor(req) => req,
        other => panic!("expected BulkRenameEditor action, got {other:?}"),
    };
    assert_eq!(request.excluded_newlines, 1);
    let names: Vec<String> = request
        .sources
        .iter()
        .map(|(_, name)| name.clone())
        .collect();
    assert_eq!(names, vec!["alpha.txt", "beta.txt"]);

    // Run fake editor through the real temp-file + open_in_editor path.
    let temp_file = crate::fs::rename::write_editor_rename_file(tmp.path(), &names).unwrap();
    let temp_path = temp_file.path().to_path_buf();
    crate::open_in_editor(&temp_path, app.editor_command().as_deref()).unwrap();
    let edited = fs::read_to_string(&temp_path).unwrap();
    drop(temp_file);
    assert!(!temp_path.exists());

    app.finish_bulk_rename_editor(&request, &edited);
    assert!(matches!(
        app.modal,
        Some(ModalState::BatchRename {
            editor_mode: true,
            error: None,
            ..
        })
    ));

    // Confirm modal with Enter and wait for op completion.
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(work.join("first.txt").exists());
    assert!(work.join("second.txt").exists());
    assert!(!work.join("alpha.txt").exists());
    assert!(!work.join("beta.txt").exists());
    assert!(work.join("bad\nname.txt").exists());

    // Undo restores original names.
    app.handle_key(key(KeyCode::Char('u')));
    settle(&mut app);
    assert!(work.join("alpha.txt").exists());
    assert!(work.join("beta.txt").exists());
    assert!(!work.join("first.txt").exists());
    assert!(!work.join("second.txt").exists());

    // Also verify :rename-editor command triggers the same action.
    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, "rename-editor");
    assert!(matches!(
        app.handle_key(key(KeyCode::Enter)),
        Action::BulkRenameEditor(_)
    ));

    app.shutdown_workers();
}

#[test]
fn dir_sizes_toggle_sorts_by_computed_size_and_preserves_selection() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let small = root.join("alpha_small");
    let big = root.join("beta_big");
    fs::create_dir(&small).unwrap();
    fs::create_dir(&big).unwrap();
    fs::write(small.join("a.bin"), vec![0u8; 64]).unwrap();
    fs::write(big.join("b.bin"), vec![0u8; 4096]).unwrap();

    let mut app = settled_app(root);
    assert!(!app.dir_sizes_enabled);
    // Select beta_big and sort by size descending (reverse = true).
    app.select_next();
    assert_eq!(app.selected_entry().unwrap().name, "beta_big");
    app.sort.key = crate::fs::SortKey::Size;
    app.sort.reverse = true;
    app.apply_sorting();
    // Toggle dir sizes on via `z`.
    app.handle_key(key(KeyCode::Char('z')));
    assert!(app.dir_sizes_enabled);

    // Drain dir-size updates until both directories are cached.
    let rx = app.dir_size_results().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if let Ok(update) = rx.recv_timeout(Duration::from_millis(50)) {
            app.apply_dir_size_update(update);
        }
        if app.dir_size_cache().len() >= 2 {
            break;
        }
    }
    assert_eq!(app.dir_size_cache().len(), 2);
    // Biggest dir is now first, and selection stayed on beta_big.
    assert_eq!(app.tab().entries[0].name, "beta_big");
    assert_eq!(app.tab().entries[1].name, "alpha_small");
    assert_eq!(app.selected_entry().unwrap().name, "beta_big");

    // Toggle off via `z`.
    app.handle_key(key(KeyCode::Char('z')));
    assert!(!app.dir_sizes_enabled);
    app.shutdown_workers();
}

#[test]
fn bookmarks_set_jump_jump_back_and_frecency_z_jump() {
    let tmp = TempDir::new().unwrap();
    let dir_a = tmp.path().join("alpha");
    let dir_b = tmp.path().join("beta");
    let dir_c = tmp.path().join("gamma_target");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    fs::create_dir_all(&dir_c).unwrap();

    let mut config = Config::default();
    config.history.frecency = true;
    let mut app = settled_app_with_config(&dir_a, config);
    app.set_bookmarks_path(tmp.path().join("bookmarks.toml"));
    app.set_frecency_path(tmp.path().join("frecency.toml"));

    // Set bookmark 'a' at dir_a via `m` then `a`.
    app.handle_key(key(KeyCode::Char('m')));
    app.handle_key(key(KeyCode::Char('a')));
    assert_eq!(
        app.bookmarks.get('a'),
        Some(&crate::fs::normalize_path(&dir_a))
    );

    // Navigate to dir_b via :cd.
    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, &format!("cd {}", dir_b.display()));
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(app.tab().cwd, crate::fs::normalize_path(&dir_b));

    // Jump back to bookmark 'a' via `'` then `a`.
    app.handle_key(key(KeyCode::Char('\'')));
    app.handle_key(key(KeyCode::Char('a')));
    settle(&mut app);
    assert_eq!(app.tab().cwd, crate::fs::normalize_path(&dir_a));

    // Jump back to previous directory (dir_b) via `'` then `'`.
    app.handle_key(key(KeyCode::Char('\'')));
    app.handle_key(key(KeyCode::Char('\'')));
    settle(&mut app);
    assert_eq!(app.tab().cwd, crate::fs::normalize_path(&dir_b));

    // Open :bookmarks view and delete 'a' with 'd'.
    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, "bookmarks");
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.views.last(), Some(View::Bookmarks(_))));
    app.handle_key(key(KeyCode::Char('d')));
    assert!(app.bookmarks.get('a').is_none());
    app.handle_key(key(KeyCode::Esc));

    // Record a frecency entry directly (since TempDir may live under /tmp which is excluded).
    let normalized_c = crate::fs::normalize_path(&dir_c);
    app.frecency = crate::frecency::parse_frecency(&format!(
        "version = 1\n[[entries]]\npath = {:?}\nscore = 5.0\nlast_access = {}\n",
        normalized_c.to_string_lossy(),
        crate::frecency::now_secs()
    ))
    .unwrap();

    // Jump via `:z gamma`.
    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, "z gamma");
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(app.tab().cwd, normalized_c);

    // Open interactive `:zi gamma`.
    app.handle_key(key(KeyCode::Char(':')));
    type_text(&mut app, "zi gamma");
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.views.last(), Some(View::Frecency(_))));
    app.handle_key(key(KeyCode::Esc));

    app.shutdown_workers();
}
