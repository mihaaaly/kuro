//! Fullscreen view stack management, worker result routing, openers, and view
//! key dispatch.

mod bookmarks;
mod openers;
mod results;
mod search_views;
mod viewer_keys;

use crossterm::event::KeyEvent;

use crate::viewer::View;

use super::{Action, AppState};

impl AppState {
    pub(in crate::app) fn push_view(&mut self, view: View) {
        self.views.push(view);
        self.needs_clear = true;
    }

    pub(in crate::app) fn pop_view(&mut self) {
        if self.views.len() <= 1 {
            return;
        }
        if let Some(View::ArchiveViewer(state)) = self.views.last()
            && state.extracting
            && let Some(worker) = &self.archive_worker
        {
            worker.cancel_extraction();
        }
        if matches!(self.views.last(), Some(View::ContentSearch(_)))
            && let Some(worker) = &self.content_search_worker
        {
            worker.cancel();
        }
        self.views.pop();
        self.needs_clear = true;
        if self.is_browsing() {
            self.request_preview_force();
        }
    }

    pub(in crate::app) fn handle_view_key(&mut self, key: KeyEvent) -> Action {
        match self.views.last() {
            Some(View::ImageViewer(_)) => self.handle_image_viewer_key(key),
            Some(View::Pager(_)) => self.handle_pager_key(key),
            Some(View::HexViewer(_)) => self.handle_hex_viewer_key(key),
            Some(View::ArchiveViewer(_)) => self.handle_archive_viewer_key(key),
            Some(View::PdfViewer(_)) => self.handle_pdf_viewer_key(key),
            Some(View::Search(_)) => self.handle_search_key(key),
            Some(View::ContentSearch(_)) => self.handle_content_search_key(key),
            Some(View::Trash(_)) => self.handle_trash_key(key),
            Some(View::Bookmarks(_)) => self.handle_bookmarks_key(key),
            Some(View::Frecency(_)) => self.handle_frecency_key(key),
            Some(View::Help(_)) => self.handle_help_key(key),
            _ => Action::Continue,
        }
    }
}
