//! File opening, fullscreen viewers, and worker result application.

use crate::fs::content_search::ContentSearchUpdate;
use crate::fs::search::SearchUpdate;
use crate::open::FileKind;
use crate::preview::PreviewContent;
use crate::preview::archive_worker::ArchiveResult;
use crate::preview::worker::{
    HexLoadResult, HexSearchResult, PdfRenderResult, PreviewResult, ViewerRenderResult,
    WorkerResult,
};
use crate::viewer::View;

use super::super::AppState;

impl AppState {
    pub fn apply_preview_result(&mut self, result: PreviewResult) -> bool {
        if result.generation != self.tab().preview_generation {
            return false;
        }
        let kind = result.kind;
        let mime = result.mime;
        let pdf_page_count = if kind == FileKind::Pdf {
            super::super::preview_pdf_page_count(&result.content)
        } else {
            None
        };
        {
            let tab = self.tab_mut();
            tab.preview = result.content;
            tab.preview_kind = kind;
            tab.preview_mime = mime;
            tab.preview_scroll = 0;
            if let Some(count) = pdf_page_count {
                tab.preview_pdf_page_count = Some(count);
            }
        }
        self.attach_preview_to_pager();
        self.prefetch_neighbor_previews();
        true
    }

    pub(in crate::app) fn prefetch_neighbor_previews(&self) {
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let tab = self.tab();
        if tab.entries.len() < 2 {
            return;
        }
        let selected = tab.selected.min(tab.entries.len() - 1);
        let mut neighbors = Vec::with_capacity(2);
        if selected + 1 < tab.entries.len() {
            neighbors.push(tab.entries[selected + 1].clone());
        }
        if selected > 0 {
            neighbors.push(tab.entries[selected - 1].clone());
        }
        worker.prefetch(&neighbors, self.preview_image_size());
    }

    /// Applies any worker message, ignoring stale results.
    pub fn apply_worker_result(&mut self, result: WorkerResult) -> bool {
        match result {
            WorkerResult::Preview(result) => self.apply_preview_result(result),
            WorkerResult::Viewer(result) => self.apply_viewer_result(*result),
            WorkerResult::Hex(result) => self.apply_hex_result(*result),
            WorkerResult::HexSearch(result) => self.apply_hex_search_result(*result),
            WorkerResult::Pdf(result) => self.apply_pdf_result(*result),
        }
    }

    pub(in crate::app) fn apply_hex_result(&mut self, result: HexLoadResult) -> bool {
        let Some(View::HexViewer(state)) = self.views.last_mut() else {
            return false;
        };
        if result.generation != state.generation || state.path != result.path {
            return false;
        }
        if state.offset != result.offset {
            return false;
        }
        match result.result {
            Ok(page) => state.apply_page(page),
            Err(error) => state.set_error(error),
        }
        true
    }

    pub(in crate::app) fn apply_hex_search_result(&mut self, result: HexSearchResult) -> bool {
        let matched_offset = {
            let Some(View::HexViewer(state)) = self.views.last_mut() else {
                return false;
            };
            if result.generation != state.generation || state.path != result.path {
                return false;
            }
            match result.result {
                Ok(found) => state.apply_search_result(found),
                Err(error) => {
                    state.search_error(error);
                    None
                }
            }
        };
        if let Some(offset) = matched_offset {
            self.request_hex_load_at(Some(offset));
        }
        true
    }

    pub(in crate::app) fn apply_pdf_result(&mut self, result: PdfRenderResult) -> bool {
        let Some(View::PdfViewer(state)) = self.views.last_mut() else {
            return false;
        };
        if result.generation != state.generation
            || state.path != result.path
            || state.page != result.page
        {
            return false;
        }
        state.apply_result(result.page_count, result.result);
        true
    }

    /// Applies an archive worker message. Returns false for stale results.
    pub fn apply_archive_result(&mut self, result: ArchiveResult) -> bool {
        match result {
            ArchiveResult::List {
                generation,
                path,
                result,
            } => {
                let mut preview_needed = false;
                let handled = {
                    let Some(View::ArchiveViewer(state)) = self.views.last_mut() else {
                        return false;
                    };
                    if state.generation != generation || state.archive_path != path {
                        return false;
                    }
                    match result {
                        Ok(listing) => {
                            state.apply_listing(listing);
                            preview_needed = true;
                        }
                        Err(error) => state.set_error(error),
                    }
                    true
                };
                if handled && preview_needed {
                    self.request_archive_preview(false);
                }
                handled
            }
            ArchiveResult::Preview {
                generation,
                archive_path,
                entry_path,
                result,
            } => {
                let Some(View::ArchiveViewer(state)) = self.views.last_mut() else {
                    return false;
                };
                if state.archive_path != archive_path {
                    return false;
                }
                state.apply_preview(generation, &entry_path, result)
            }
            ArchiveResult::Extract {
                generation,
                archive_path,
                entry_path,
                result,
            } => {
                let extracted = {
                    let Some(View::ArchiveViewer(state)) = self.views.last_mut() else {
                        return false;
                    };
                    if state.archive_path != archive_path {
                        return false;
                    }
                    state.finish_extract(generation, &entry_path, result)
                };
                let Some(outcome) = extracted else {
                    return false;
                };
                if outcome.is_ok() {
                    self.reload_after_external_change();
                }
                true
            }
        }
    }

    pub(in crate::app) fn apply_viewer_result(&mut self, result: ViewerRenderResult) -> bool {
        let Some(View::ImageViewer(state)) = self.views.last_mut() else {
            return false;
        };
        if result.generation != state.generation {
            return false;
        }
        if state.current_path() != Some(result.path.as_path()) {
            return false;
        }
        state.loading = false;
        match result.result {
            Ok(image) => {
                state.pan = image.pan;
                state.frame = image.frame;
                state.frame_count = image.frame_count;
                state.image = Some(image);
                state.error = None;
            }
            Err(error) => {
                state.image = None;
                state.error = Some(error);
            }
        }
        true
    }

    pub(in crate::app) fn attach_preview_to_pager(&mut self) {
        let waiting = matches!(
            self.views.last(),
            Some(View::Pager(pager))
                if pager.loading
                    && self.tab().preview_target.as_deref() == Some(pager.path.as_path())
        );
        if !waiting {
            return;
        }
        let preview = self.tab().preview.clone();
        let Some(View::Pager(pager)) = self.views.last_mut() else {
            return;
        };
        match preview {
            PreviewContent::Text { lines, truncated } => {
                pager.set_content(lines, truncated);
            }
            PreviewContent::Diff { lines, truncated } => {
                let lines = lines.into_iter().map(ratatui::text::Line::raw).collect();
                pager.set_content(lines, truncated);
            }
            PreviewContent::Error(message) => pager.set_error(message),
            PreviewContent::Metadata(info) => {
                pager.set_error(format!("{}: not displayable as text", info.kind));
            }
            _ => {}
        }
    }

    pub fn apply_content_search_update(&mut self, update: ContentSearchUpdate) -> bool {
        let mut updated = false;
        let mut is_top = false;
        let last_index = self.views.len().saturating_sub(1);
        for (index, view) in self.views.iter_mut().enumerate().rev() {
            if let View::ContentSearch(state) = view
                && update.generation == state.generation
            {
                state.results.extend(update.hits);
                state.scanned_files = state.scanned_files.max(update.scanned_files);
                state.scanned_bytes = state.scanned_bytes.max(update.scanned_bytes);
                state.truncated |= update.truncated;
                if update.done {
                    state.done = true;
                }
                if let Some(error) = update.error {
                    state.error = Some(error);
                    state.done = true;
                }
                state.clamp_selection();
                updated = true;
                is_top = index == last_index;
                break;
            }
        }
        updated && is_top
    }

    /// Applies a streaming search update if it belongs to the open panel.
    pub fn apply_search_update(&mut self, update: SearchUpdate) -> bool {
        let Some(View::Search(state)) = self.views.last_mut() else {
            return false;
        };
        if update.generation != state.generation {
            return false;
        }
        state.results.extend(update.matches);
        state.truncated |= update.truncated;
        if update.done {
            state.done = true;
        }
        if let Some(error) = update.error {
            state.error = Some(error);
            state.done = true;
        }
        if state.selected >= state.results.len() {
            state.selected = state.results.len().saturating_sub(1);
        }
        true
    }
}
