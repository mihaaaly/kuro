use super::*;
use crate::preview::worker::{PdfRenderResult, PreviewResult, WorkerResult};
use crate::viewer::View;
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
    app.handle_key(key(KeyCode::Char('g')));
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
        move_down = "z"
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
    app.handle_key(key(KeyCode::Char('z')));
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
