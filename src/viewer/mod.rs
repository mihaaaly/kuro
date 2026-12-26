//! Fullscreen view state (text pager, search panel, image viewer, hex viewer,
//! archive viewer, PDF viewer, trash view, and help overlay).
//!
//! Pure state and navigation logic — rendering lives in `crate::ui::viewer` and
//! `crate::ui::help`.

mod archive;
mod bookmarks;
mod content_search;
mod hex;
mod image;
mod pager;
mod pdf;
mod search;
mod trash;

pub use archive::ArchiveViewerState;
pub use bookmarks::{BookmarksViewState, FrecencyViewState};
pub use content_search::ContentSearchPanelState;
pub use hex::HexViewerState;
pub use image::ImageViewerState;
pub use pager::{PagerState, line_text};
pub use pdf::PdfViewerState;
pub use search::SearchPanelState;
pub use trash::TrashViewState;

/// A screen in the app's view stack.
pub enum View {
    Browse,
    ImageViewer(ImageViewerState),
    Pager(PagerState),
    HexViewer(HexViewerState),
    ArchiveViewer(ArchiveViewerState),
    PdfViewer(PdfViewerState),
    Search(SearchPanelState),
    ContentSearch(ContentSearchPanelState),
    Trash(TrashViewState),
    Bookmarks(BookmarksViewState),
    Frecency(FrecencyViewState),
    Help(usize),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::archive::{ArchiveEntry, ArchiveListing};
    use crate::preview::hex::HexPage;
    use crate::preview::image::ZoomMode;
    use ratatui::layout::Size;
    use ratatui::text::Line;
    use std::path::PathBuf;

    fn viewer_with_images(count: usize) -> ImageViewerState {
        let images = (0..count)
            .map(|idx| PathBuf::from(format!("/tmp/{idx}.png")))
            .collect();
        ImageViewerState::new(images, 0, Size::new(80, 23))
    }

    #[test]
    fn image_viewer_zoom_and_rotation_controls() {
        let mut state = viewer_with_images(1);
        assert!(
            !state.zoom_in(),
            "zoom requires a rendered frame for fit scale"
        );
        assert!(!state.zoom_fit());
        assert!(state.zoom_100());
        assert_eq!(state.zoom, ZoomMode::Manual(1.0));
        assert!(!state.zoom_100());

        state.rotate_clockwise();
        assert_eq!(state.rotation, 1);
        state.rotate_clockwise();
        state.rotate_clockwise();
        state.rotate_clockwise();
        assert_eq!(state.rotation, 0);
        state.rotate_counterclockwise();
        assert_eq!(state.rotation, 3);
    }

    #[test]
    fn image_viewer_next_prev_wraps_and_resets() {
        let mut state = viewer_with_images(3);
        state.rotation = 2;
        state.zoom = ZoomMode::Manual(2.0);
        state.pan = (10, 20);

        assert!(state.next_image());
        assert_eq!(state.index, 1);
        assert_eq!(state.rotation, 0);
        assert_eq!(state.zoom, ZoomMode::Fit);
        assert_eq!(state.pan, (0, 0));
        assert!(state.image.is_none());

        assert!(state.previous_image());
        assert_eq!(state.index, 0);
        assert!(state.previous_image());
        assert_eq!(state.index, 2);
    }

    #[test]
    fn image_viewer_single_image_does_not_switch() {
        let mut state = viewer_with_images(1);
        assert!(!state.next_image());
        assert!(!state.previous_image());
        assert_eq!(state.index, 0);
    }

    fn pager_with_lines() -> PagerState {
        let mut pager = PagerState::new(
            PathBuf::from("/tmp/notes.txt"),
            "notes.txt".to_string(),
            5,
            20,
        );
        let lines = vec![
            Line::raw("alpha"),
            Line::raw("beta needle"),
            Line::raw("gamma"),
            Line::raw("delta NEEDLE"),
            Line::raw("epsilon"),
            Line::raw("zeta"),
        ];
        pager.set_content(lines, false);
        pager
    }

    #[test]
    fn pager_vertical_and_horizontal_scrolling_clamp() {
        let mut pager = pager_with_lines();
        assert!(!pager.loading);
        assert_eq!(pager.scroll_y, 0);
        assert!(pager.scroll_page(true));
        assert_eq!(
            pager.scroll_y, 1,
            "clamped to max 1 for 6 lines in height 5"
        );
        assert!(!pager.scroll_page(true));
        assert!(pager.scroll_vertical(-1));
        assert_eq!(pager.scroll_y, 0);
        assert!(!pager.scroll_to_top());
        assert!(pager.scroll_to_bottom());
        assert_eq!(pager.scroll_y, 1);

        let mut wide = PagerState::new(PathBuf::from("/tmp/wide"), "wide".to_string(), 5, 10);
        wide.set_content(vec![Line::raw("0123456789abcdefghij")], false);
        assert_eq!(wide.max_scroll_x(), 10);
        assert!(wide.scroll_horizontal(100));
        assert_eq!(wide.scroll_x, 10);
        assert!(wide.scroll_horizontal(-100));
        assert_eq!(wide.scroll_x, 0);
    }

    #[test]
    fn pager_search_jumps_between_case_insensitive_matches() {
        let mut pager = pager_with_lines();
        pager.start_search();
        for ch in "needle".chars() {
            pager.push_search_char(ch);
        }
        pager.submit_search();
        let search = pager.search.as_ref().unwrap();
        assert_eq!(search.query, "needle");
        assert_eq!(search.matches, vec![1, 3]);
        assert_eq!(search.current, Some(0));
        assert_eq!(
            pager.scroll_y, 0,
            "first match already fits in the viewport"
        );

        assert!(pager.jump_match(true));
        assert_eq!(pager.current_match_line(), Some(3));
        assert_eq!(pager.scroll_y, 0, "line 3 already fits in the viewport");
        assert!(pager.jump_match(true));
        assert_eq!(pager.current_match_line(), Some(1));
        assert_eq!(pager.scroll_y, 0, "wrapped and scrolled back to line 1");
        assert!(pager.jump_match(false));
        assert_eq!(pager.current_match_line(), Some(3));

        pager.ensure_visible(5);
        assert_eq!(
            pager.scroll_y, 1,
            "line 5 scrolled to the bottom of height 5"
        );
        pager.ensure_visible(0);
        assert_eq!(pager.scroll_y, 0, "line 0 scrolled to the top");
    }

    #[test]
    fn image_viewer_steps_gif_frames_and_toggles_metadata() {
        let mut state = viewer_with_images(2);
        assert!(!state.next_frame());
        state.frame_count = 3;
        assert!(state.next_frame());
        assert_eq!(state.frame, 1);
        assert!(state.previous_frame());
        assert_eq!(state.frame, 0);
        assert!(state.previous_frame());
        assert_eq!(state.frame, 2);
        assert!(!state.show_metadata);
        state.toggle_metadata();
        assert!(state.show_metadata);
        state.next_image();
        assert_eq!(state.frame, 0);
        assert!(!state.show_metadata);
    }

    #[test]
    fn pager_line_number_and_wrap_toggles() {
        let mut pager = pager_with_lines();
        assert!(!pager.line_numbers);
        assert!(!pager.wrap);
        assert!(pager.toggle_line_numbers());
        assert!(pager.toggle_wrap());
        pager.scroll_x = 5;
        // Toggling wrap off keeps state; toggling on resets horizontal scroll.
        assert!(!pager.toggle_wrap());
        pager.scroll_x = 4;
        assert!(pager.toggle_wrap());
        assert_eq!(pager.scroll_x, 0);
    }

    #[test]
    fn hex_viewer_navigation_clamps_to_file_bounds() {
        let mut state = HexViewerState::new(PathBuf::from("/tmp/data.bin"), "data.bin".into(), 4);
        state.apply_page(HexPage {
            path: PathBuf::from("/tmp/data.bin"),
            file_size: 100,
            offset: 0,
            bytes: vec![0; 64],
        });
        assert!(!state.scroll_rows(-1));
        assert!(state.scroll_rows(1));
        assert_eq!(state.offset, 16);
        assert!(state.scroll_page(true));
        assert_eq!(state.offset, 64);
        assert!(state.go_bottom());
        assert_eq!(state.offset, 96);
        assert!(!state.go_bottom());
        assert!(state.go_top());
        assert_eq!(state.offset, 0);
    }

    #[test]
    fn hex_viewer_search_parses_queries_and_highlights_page() {
        let mut state = HexViewerState::new(PathBuf::from("/tmp/data.bin"), "data.bin".into(), 4);
        state.apply_page(HexPage {
            path: PathBuf::from("/tmp/data.bin"),
            file_size: 32,
            offset: 0,
            bytes: b"hello needle tail".to_vec(),
        });
        state.start_search();
        for ch in "0x6e6565646c65".chars() {
            state.push_search_char(ch);
        }
        let (needle, start) = state.submit_search().unwrap();
        assert_eq!(needle, b"needle");
        assert_eq!(start, 0);
        assert!(state.apply_search_result(Some(6)).is_some());
        assert_eq!(state.highlight_range(), Some((6, 12)));
        assert!(state.repeat_search().is_some());
    }

    #[test]
    fn archive_nodes_navigate_virtual_directories() {
        let entries = vec![
            ArchiveEntry {
                path: "dir/a.txt".to_string(),
                size: 3,
                is_dir: false,
                is_symlink: false,
            },
            ArchiveEntry {
                path: "dir/sub/b.txt".to_string(),
                size: 4,
                is_dir: false,
                is_symlink: false,
            },
            ArchiveEntry {
                path: "top.txt".to_string(),
                size: 5,
                is_dir: false,
                is_symlink: false,
            },
        ];
        let mut state = ArchiveViewerState::new(
            PathBuf::from("/tmp/a.zip"),
            "a.zip".into(),
            PathBuf::from("/tmp"),
            Size::new(100, 30),
        );
        state.apply_listing(ArchiveListing {
            format: "zip".into(),
            entries,
            truncated: false,
            skipped_unsafe: 0,
            single_stream: false,
        });
        assert_eq!(state.nodes.len(), 2);
        assert_eq!(state.nodes[0].name, "dir");
        assert!(state.nodes[0].is_dir);
        assert!(state.enter_selected());
        assert_eq!(state.cwd, "dir");
        assert_eq!(state.nodes.len(), 2);
        assert_eq!(state.nodes[0].name, "sub");
        assert!(state.go_parent());
        assert_eq!(state.cwd, "");
    }

    #[test]
    fn pdf_state_switches_pages_and_handles_text_fallback() {
        let mut state = PdfViewerState::new(
            PathBuf::from("/tmp/doc.pdf"),
            "doc.pdf".into(),
            Size::new(80, 20),
        );
        state.apply_result(
            3,
            Ok(crate::preview::pdf::PdfPageContent::Text {
                lines: vec![Line::raw("page one")],
                truncated: false,
            }),
        );
        assert_eq!(state.page_count, 3);
        assert_eq!(state.text.as_ref().unwrap().len(), 1);
        assert!(state.next_page());
        assert_eq!(state.page, 1);
        assert!(state.loading);
        assert!(state.last_page());
        assert_eq!(state.page, 2);
        assert!(state.first_page());
        assert_eq!(state.page, 0);
        assert!(!state.previous_page());
    }

    #[test]
    fn pager_cancel_and_clear_search_input() {
        let mut pager = pager_with_lines();
        pager.start_search();
        pager.push_search_char('a');
        pager.push_search_char('b');
        pager.pop_search_char();
        assert_eq!(pager.search_input.as_deref(), Some("a"));
        pager.clear_search_input();
        assert_eq!(pager.search_input.as_deref(), Some(""));
        pager.cancel_search_input();
        assert!(pager.search_input.is_none());
        assert!(pager.search.is_none());
    }
}
