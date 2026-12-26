//! Deterministic UI snapshot tests using ratatui's `TestBackend`.
//!
//! Snapshots live in `tests/snapshots/` and can be regenerated with
//! `UPDATE_SNAPSHOTS=1 cargo test ui_snapshot`.

#![cfg(test)]

use std::path::PathBuf;

use ratatui::layout::Size;
use ratatui::text::Line;

use crate::app::{ActiveOperation, AppState, Clipboard};
use crate::fs::FileEntry;
use crate::fs::content_search::ContentSearchHit;
use crate::fs::git::GitStatus;
use crate::fs::ops::OpProgress;
use crate::fs::search::SearchMatch;
use crate::fs::trash::TrashListing;
use crate::preview::MetadataInfo;
use crate::preview::PreviewContent;
use crate::preview::archive::{ArchiveEntry, ArchiveListing};
use crate::preview::pdf::PdfPageContent;
use crate::test_support::{
    Fixture, assert_snapshot, render_screen, render_status_row, settled_app, virtualize_root,
};
use crate::ui::modal::{InputPurpose, ModalState, SymlinkFocus};
use crate::viewer::{
    ArchiveViewerState, ContentSearchPanelState, HexViewerState, ImageViewerState, PagerState,
    PdfViewerState, SearchPanelState, TrashViewState, View,
};

fn snapshot_app() -> (Fixture, AppState) {
    let fixture = Fixture::standard();
    let mut app = settled_app(fixture.path());
    let real_root = crate::fs::normalize_path(fixture.path());
    virtualize_root(&mut app, &real_root, "/project");

    // Stable synthetic parent listing for the parent column.
    let tab = app.tab_mut();
    tab.parent_entries = vec![
        FileEntry {
            name: "project".to_string(),
            path: PathBuf::from("/project"),
            is_dir: true,
            size: 0,
            mtime: 0,
            mode: 0o755,
            is_symlink: false,
            is_special: false,
        },
        FileEntry {
            name: "sibling".to_string(),
            path: PathBuf::from("/sibling"),
            is_dir: true,
            size: 0,
            mtime: 0,
            mode: 0o755,
            is_symlink: false,
            is_special: false,
        },
    ];
    tab.status_error = None;
    tab.preview = PreviewContent::Text {
        lines: vec![Line::raw("alpha"), Line::raw("beta"), Line::raw("gamma")],
        truncated: false,
    };
    tab.preview_target = Some(PathBuf::from("/project/notes.txt"));
    tab.preview_scroll = 0;
    if let Some(index) = tab
        .entries
        .iter()
        .position(|entry| entry.name == "notes.txt")
    {
        tab.selected = index;
    }
    app.status_message = None;
    app.config_error = None;
    (fixture, app)
}

#[test]
fn snapshot_browse_wide_layout() {
    let (_fixture, mut app) = snapshot_app();
    let screen = render_screen(&mut app, 120, 30);
    assert_snapshot("browse_wide", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_browse_medium_and_narrow_layouts() {
    let (_fixture, mut app) = snapshot_app();
    let medium = render_screen(&mut app, 70, 18);
    assert_snapshot("browse_medium", &medium);
    let narrow = render_screen(&mut app, 40, 10);
    assert_snapshot("browse_narrow", &narrow);
    app.shutdown_workers();
}

#[test]
fn snapshot_multi_tab_bar() {
    let (_fixture, mut app) = snapshot_app();
    app.tabs.push(crate::app::TabState::new_for_test(
        99,
        &PathBuf::from("/other"),
        false,
    ));
    let screen = render_screen(&mut app, 100, 20);
    assert_snapshot("browse_tabs", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_status_bar_indicators() {
    let (_fixture, mut app) = snapshot_app();
    app.status_message = Some("Copied path".to_string());
    app.active_operation = Some(ActiveOperation {
        id: 1,
        label: "Copy".to_string(),
        progress: OpProgress {
            bytes_done: 512,
            bytes_total: 1024,
            entries_done: 1,
            entries_total: 2,
        },
        cancel_requested: false,
    });
    app.clipboard = Some(Clipboard::Copy(vec![PathBuf::from("/project/notes.txt")]));
    app.mouse_enabled = true;
    {
        let tab = app.tab_mut();
        tab.status_error = Some("permission denied".to_string());
        tab.marks.insert(PathBuf::from("/project/alpha"));
        tab.marks.insert(PathBuf::from("/project/beta"));
        tab.show_hidden = true;
        tab.filter = Some("note".to_string());
        tab.entries = tab
            .entries
            .iter()
            .filter(|entry| entry.name.contains("note"))
            .cloned()
            .collect();
        tab.all_entries = tab.entries.clone();
        tab.selected = 0;
        tab.preview = PreviewContent::Loading;
    }

    let row = render_status_row(&mut app, 220, 12);
    assert_snapshot("status_bar_indicators", &row);
    app.shutdown_workers();
}

#[test]
fn snapshot_status_bar_error_only() {
    let (_fixture, mut app) = snapshot_app();
    app.tab_mut().status_error = Some("permission denied: /project/secret".to_string());
    let row = render_status_row(&mut app, 100, 12);
    assert_snapshot("status_bar_error", &row);
    app.shutdown_workers();
}

#[test]
fn snapshot_browse_git_badges() {
    let (_fixture, mut app) = snapshot_app();
    {
        let tab = app.tab_mut();
        tab.git_status
            .insert(PathBuf::from("/project/alpha"), GitStatus::Added);
        tab.git_status
            .insert(PathBuf::from("/project/beta"), GitStatus::Modified);
        tab.git_status
            .insert(PathBuf::from("/project/docs"), GitStatus::Conflicted);
        tab.git_status
            .insert(PathBuf::from("/project/notes.txt"), GitStatus::Untracked);
    }
    let screen = render_screen(&mut app, 100, 20);
    assert_snapshot("browse_git_badges", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_preview_diff() {
    let (_fixture, mut app) = snapshot_app();
    app.tab_mut().preview = PreviewContent::Diff {
        lines: vec![
            "diff --git a/notes.txt b/notes.txt".to_string(),
            "index 1234567..89abcde 100644".to_string(),
            "--- a/notes.txt".to_string(),
            "+++ b/notes.txt".to_string(),
            "@@ -1,3 +1,3 @@".to_string(),
            " alpha".to_string(),
            "-beta".to_string(),
            "+BETA".to_string(),
            " gamma".to_string(),
        ],
        truncated: false,
    };
    let screen = render_screen(&mut app, 100, 20);
    assert_snapshot("preview_diff", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_modal_input_new_entry() {
    let (_fixture, mut app) = snapshot_app();
    app.modal = Some(ModalState::Input {
        purpose: InputPurpose::NewEntry,
        value: "draft/".to_string(),
    });
    let screen = render_screen(&mut app, 80, 24);
    assert_snapshot("modal_input_new_entry", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_modal_input_command_completions() {
    let (_fixture, mut app) = snapshot_app();
    app.modal = Some(ModalState::Input {
        purpose: InputPurpose::Command,
        value: "t".to_string(),
    });
    let screen = render_screen(&mut app, 80, 24);
    assert_snapshot("modal_input_command_completions", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_modal_confirm_delete() {
    let (_fixture, mut app) = snapshot_app();
    app.modal = Some(ModalState::ConfirmDelete {
        paths: vec![PathBuf::from("/project/docs")],
        label: "docs".to_string(),
        has_dir: true,
        permanent: true,
    });
    let screen = render_screen(&mut app, 80, 24);
    assert_snapshot("modal_confirm_delete", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_modal_conflict() {
    let (_fixture, mut app) = snapshot_app();
    app.modal = Some(ModalState::Conflict {
        source: PathBuf::from("/project/notes.txt"),
        dest: PathBuf::from("/project/docs/notes.txt"),
    });
    let screen = render_screen(&mut app, 80, 24);
    assert_snapshot("modal_conflict", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_modal_permissions_and_symlink() {
    let (_fixture, mut app) = snapshot_app();
    app.modal = Some(ModalState::Permissions {
        path: PathBuf::from("/project/notes.txt"),
        name: "notes.txt".to_string(),
        value: "750".to_string(),
        error: None,
    });
    let screen = render_screen(&mut app, 80, 24);
    assert_snapshot("modal_permissions", &screen);

    app.modal = Some(ModalState::Symlink {
        target: "../notes.txt".to_string(),
        name: "link.txt".to_string(),
        focus: SymlinkFocus::Name,
    });
    let screen = render_screen(&mut app, 80, 24);
    assert_snapshot("modal_symlink", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_modal_batch_rename() {
    let (_fixture, mut app) = snapshot_app();
    app.modal = Some(ModalState::BatchRename {
        expression: "{n}_{name}".to_string(),
        preview: vec![
            "notes.txt -> 1_notes.txt".to_string(),
            "zeta.txt -> 2_zeta.txt".to_string(),
        ],
        error: None,
        renames: vec![
            (
                PathBuf::from("/project/notes.txt"),
                PathBuf::from("/project/1_notes.txt"),
            ),
            (
                PathBuf::from("/project/zeta.txt"),
                PathBuf::from("/project/2_zeta.txt"),
            ),
        ],
        sources: Vec::new(),
        existing: Default::default(),
        editor_mode: false,
    });
    let screen = render_screen(&mut app, 80, 24);
    assert_snapshot("modal_batch_rename", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_modal_metadata() {
    let (_fixture, mut app) = snapshot_app();
    app.modal = Some(ModalState::Metadata {
        info: MetadataInfo {
            path: PathBuf::from("/project/archive.bin"),
            name: "archive.bin".to_string(),
            kind: "Binary file".to_string(),
            is_dir: false,
            size: 4096,
            mode: 0o644,
        },
        note: "Preview only in terminal.".to_string(),
    });
    let screen = render_screen(&mut app, 80, 24);
    assert_snapshot("modal_metadata", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_help_view() {
    let (_fixture, mut app) = snapshot_app();
    app.views.push(View::Help(0));
    let screen = render_screen(&mut app, 100, 30);
    assert_snapshot("view_help", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_pager_view() {
    let (_fixture, mut app) = snapshot_app();
    let mut pager = PagerState::new(
        PathBuf::from("/project/notes.txt"),
        "notes.txt".into(),
        20,
        80,
    );
    pager.set_content(
        vec![
            Line::raw("alpha"),
            Line::raw("beta line with a needle"),
            Line::raw("gamma"),
        ],
        false,
    );
    pager.line_numbers = true;
    pager.start_search();
    for ch in "needle".chars() {
        pager.push_search_char(ch);
    }
    pager.submit_search();
    app.views.push(View::Pager(pager));
    let screen = render_screen(&mut app, 80, 16);
    assert_snapshot("view_pager", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_hex_viewer() {
    let (_fixture, mut app) = snapshot_app();
    let mut hex = HexViewerState::new(
        PathBuf::from("/project/data.bin"),
        "data.bin".to_string(),
        12,
    );
    let bytes: Vec<u8> = (0u8..64)
        .map(|b| if b == 10 { 0 } else { b + 32 })
        .collect();
    hex.apply_page(crate::preview::hex::HexPage {
        path: PathBuf::from("/project/data.bin"),
        file_size: 4096,
        offset: 0,
        bytes,
    });
    app.views.push(View::HexViewer(hex));
    let screen = render_screen(&mut app, 100, 16);
    assert_snapshot("view_hex", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_archive_viewer() {
    let (_fixture, mut app) = snapshot_app();
    let mut archive = ArchiveViewerState::new(
        PathBuf::from("/project/pkg.zip"),
        "pkg.zip".to_string(),
        PathBuf::from("/project"),
        Size::new(100, 18),
    );
    archive.apply_listing(ArchiveListing {
        format: "zip".to_string(),
        entries: vec![
            ArchiveEntry {
                path: "docs/".to_string(),
                size: 0,
                is_dir: true,
                is_symlink: false,
            },
            ArchiveEntry {
                path: "docs/readme.md".to_string(),
                size: 128,
                is_dir: false,
                is_symlink: false,
            },
            ArchiveEntry {
                path: "notes.txt".to_string(),
                size: 32,
                is_dir: false,
                is_symlink: false,
            },
        ],
        truncated: false,
        skipped_unsafe: 1,
        single_stream: false,
    });
    archive.preview = PreviewContent::Text {
        lines: vec![Line::raw("# kuro"), Line::raw("docs")],
        truncated: false,
    };
    app.views.push(View::ArchiveViewer(archive));
    let screen = render_screen(&mut app, 100, 18);
    assert_snapshot("view_archive", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_pdf_viewer_fallbacks() {
    let (_fixture, mut app) = snapshot_app();
    let mut pdf = PdfViewerState::new(
        PathBuf::from("/project/manual.pdf"),
        "manual.pdf".to_string(),
        Size::new(80, 16),
    );
    pdf.apply_result(
        3,
        Ok(PdfPageContent::Metadata {
            lines: vec![
                "manual.pdf".to_string(),
                "Type: PDF document".to_string(),
                "Pages: 3".to_string(),
                "Renderer unavailable; showing metadata.".to_string(),
            ],
        }),
    );
    app.views.push(View::PdfViewer(pdf));
    let screen = render_screen(&mut app, 80, 16);
    assert_snapshot("view_pdf_metadata", &screen);

    let mut text_pdf = PdfViewerState::new(
        PathBuf::from("/project/manual.pdf"),
        "manual.pdf".to_string(),
        Size::new(80, 16),
    );
    text_pdf.apply_result(
        3,
        Ok(PdfPageContent::Text {
            lines: vec![Line::raw("Chapter 1"), Line::raw("Terminal-only viewing")],
            truncated: false,
        }),
    );
    app.views.pop();
    app.views.push(View::PdfViewer(text_pdf));
    let screen = render_screen(&mut app, 80, 16);
    assert_snapshot("view_pdf_text", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_search_panel() {
    let (_fixture, mut app) = snapshot_app();
    let mut search = SearchPanelState::new(PathBuf::from("/project"), "notes".to_string(), 1);
    search.done = true;
    search.results = vec![
        SearchMatch {
            path: PathBuf::from("/project/notes.txt"),
            name: "notes.txt".to_string(),
            is_dir: false,
        },
        SearchMatch {
            path: PathBuf::from("/project/alpha/notes-copy.txt"),
            name: "notes-copy.txt".to_string(),
            is_dir: false,
        },
    ];
    search.selected = 1;
    app.views.push(View::Search(search));
    let screen = render_screen(&mut app, 80, 12);
    assert_snapshot("view_search", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_content_search_panel() {
    let (_fixture, mut app) = snapshot_app();
    let mut search =
        ContentSearchPanelState::new(PathBuf::from("/project"), "needle".to_string(), 1);
    search.done = true;
    search.scanned_files = 12;
    search.scanned_bytes = 4096;
    search.results = vec![
        ContentSearchHit {
            path: PathBuf::from("/project/notes.txt"),
            line: 2,
            column: 3,
            text: "  needle here".to_string(),
            context_before: vec!["alpha".to_string()],
            context_after: vec!["beta".to_string(), "gamma".to_string()],
        },
        ContentSearchHit {
            path: PathBuf::from("/project/alpha/nested.txt"),
            line: 7,
            column: 1,
            text: "needle in nested file".to_string(),
            context_before: vec!["context before".to_string()],
            context_after: Vec::new(),
        },
    ];
    app.tab_mut()
        .marks
        .insert(PathBuf::from("/project/notes.txt"));
    app.views.push(View::ContentSearch(search));
    let screen = render_screen(&mut app, 90, 16);
    assert_snapshot("view_content_search", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_trash_view() {
    let (_fixture, mut app) = snapshot_app();
    let state = TrashViewState::new(
        PathBuf::from("/Trash"),
        vec![
            TrashListing {
                original: PathBuf::from("/project/notes.txt"),
                trashed: PathBuf::from("/Trash/files/notes.txt"),
                info: PathBuf::from("/Trash/info/notes.txt.trashinfo"),
                deletion_date: "2026-01-02T03:04:05".to_string(),
            },
            TrashListing {
                original: PathBuf::from("/project/alpha/old-report.pdf"),
                trashed: PathBuf::from("/Trash/files/old-report.pdf"),
                info: PathBuf::from("/Trash/info/old-report.pdf.trashinfo"),
                deletion_date: "2025-12-31T23:59:59".to_string(),
            },
        ],
    );
    app.views.push(View::Trash(state));
    let screen = render_screen(&mut app, 90, 12);
    assert_snapshot("view_trash", &screen);
    app.shutdown_workers();
}

#[test]
fn snapshot_image_viewer_error_state() {
    let (_fixture, mut app) = snapshot_app();
    let mut viewer = ImageViewerState::new(
        vec![
            PathBuf::from("/project/a.png"),
            PathBuf::from("/project/b.png"),
        ],
        1,
        Size::new(80, 30),
    );
    viewer.loading = false;
    viewer.error = Some("unsupported image format".to_string());
    app.views.push(View::ImageViewer(viewer));
    let screen = render_screen(&mut app, 100, 12);
    assert_snapshot("view_image_error", &screen);
    app.shutdown_workers();
}
