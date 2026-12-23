//! File opening, fullscreen viewers, and worker result application.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Rect, Size};

use crate::config::{HandlerAction, InternalViewer};
use crate::fs::FileEntry;
use crate::fs::content_search::ContentSearchUpdate;
use crate::fs::op_worker::OpKind;
use crate::fs::search::SearchUpdate;
use crate::open::{self, FileKind};
use crate::preview::archive_worker::ArchiveResult;
use crate::preview::hex;
use crate::preview::image;
use crate::preview::worker::{
    HexLoadResult, HexSearchResult, PdfRenderResult, PreviewResult, ViewerRenderResult,
    WorkerResult,
};
use crate::preview::{MetadataInfo, PreviewContent};
use crate::ui::modal::ModalState;
use crate::viewer::{
    ArchiveViewerState, HexViewerState, ImageViewerState, PagerState, PdfViewerState, View,
};

use super::{Action, AppState, PendingIntent};

impl AppState {
    pub(super) fn push_view(&mut self, view: View) {
        self.views.push(view);
        self.needs_clear = true;
    }

    fn pop_view(&mut self) {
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

    pub fn apply_preview_result(&mut self, result: PreviewResult) -> bool {
        if result.generation != self.tab().preview_generation {
            return false;
        }
        let kind = result.kind;
        let mime = result.mime;
        let pdf_page_count = if kind == FileKind::Pdf {
            super::preview_pdf_page_count(&result.content)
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

    fn prefetch_neighbor_previews(&self) {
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

    fn apply_hex_result(&mut self, result: HexLoadResult) -> bool {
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

    fn apply_hex_search_result(&mut self, result: HexSearchResult) -> bool {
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

    fn apply_pdf_result(&mut self, result: PdfRenderResult) -> bool {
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

    fn apply_viewer_result(&mut self, result: ViewerRenderResult) -> bool {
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

    fn attach_preview_to_pager(&mut self) {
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

    pub(super) fn enter_file(&mut self, entry: &FileEntry) -> Action {
        let (kind, mime) = if self.tab().preview_target.as_deref() == Some(entry.path.as_path()) {
            (
                self.tab().preview_kind,
                self.tab()
                    .preview_mime
                    .clone()
                    .or_else(|| open::quick_mime(entry)),
            )
        } else {
            (open::quick_classify(entry), open::quick_mime(entry))
        };
        if entry.is_dir {
            self.enter_selected();
            return Action::Continue;
        }
        if !entry.is_special
            && let Some(handler) = self.handlers.resolve(entry, kind, mime.as_deref()).cloned()
        {
            return self.run_handler(entry, kind, handler);
        }
        if !entry.is_special {
            let external = match kind {
                FileKind::Audio | FileKind::Video => self.external_handlers.media.as_ref(),
                FileKind::Image => self.external_handlers.image.as_ref(),
                FileKind::Pdf => self.external_handlers.pdf.as_ref(),
                _ => None,
            };
            if let Some(spec) = external
                && crate::config::command_available(spec)
            {
                let selected = self.marked_or_selected_paths();
                return self.action_for_command(spec, entry.path.clone(), selected);
            }
        }
        match kind {
            FileKind::Dir => {
                self.enter_selected();
                Action::Continue
            }
            FileKind::Image => {
                self.open_image_viewer(entry);
                Action::Continue
            }
            FileKind::Text => {
                if self.editor.is_some() {
                    Action::OpenEditor(entry.path.clone())
                } else {
                    self.open_pager(entry);
                    Action::Continue
                }
            }
            FileKind::Executable => {
                self.start_run_executable(entry);
                Action::Continue
            }
            FileKind::Pdf => {
                self.open_pdf_viewer(entry);
                Action::Continue
            }
            FileKind::Archive => {
                self.open_archive_viewer(entry);
                Action::Continue
            }
            FileKind::Binary => {
                self.open_hex_viewer(entry);
                Action::Continue
            }
            FileKind::Audio | FileKind::Video => {
                self.open_media_overlay(entry, kind);
                Action::Continue
            }
            FileKind::Special | FileKind::Unsupported => {
                self.open_metadata_overlay(entry, kind);
                Action::Continue
            }
        }
    }

    fn run_handler(&mut self, entry: &FileEntry, kind: FileKind, handler: HandlerAction) -> Action {
        match handler {
            HandlerAction::Internal(viewer) => match viewer {
                InternalViewer::Image => {
                    self.open_image_viewer(entry);
                    Action::Continue
                }
                InternalViewer::Pager => {
                    self.open_pager(entry);
                    Action::Continue
                }
                InternalViewer::Hex => {
                    self.open_hex_viewer(entry);
                    Action::Continue
                }
                InternalViewer::Archive => {
                    self.open_archive_viewer(entry);
                    Action::Continue
                }
                InternalViewer::Pdf => {
                    self.open_pdf_viewer(entry);
                    Action::Continue
                }
                InternalViewer::Metadata => {
                    self.open_metadata_overlay(entry, kind);
                    Action::Continue
                }
                InternalViewer::Editor => {
                    if self.editor.is_some() {
                        Action::OpenEditor(entry.path.clone())
                    } else {
                        self.open_pager(entry);
                        Action::Continue
                    }
                }
            },
            HandlerAction::Command(spec) => {
                let selected = self.marked_or_selected_paths();
                self.action_for_command(&spec, entry.path.clone(), selected)
            }
        }
    }

    fn open_image_viewer(&mut self, entry: &FileEntry) {
        let mut images: Vec<PathBuf> = self
            .tab()
            .entries
            .iter()
            .filter(|candidate| {
                !candidate.is_dir && image::is_supported_image_path(&candidate.path)
            })
            .map(|candidate| candidate.path.clone())
            .collect();
        let index = match images.iter().position(|path| path == &entry.path) {
            Some(index) => index,
            None => {
                images.push(entry.path.clone());
                images.len() - 1
            }
        };
        let content = crate::ui::viewer::content_area(Rect::new(
            0,
            0,
            self.terminal_width,
            self.terminal_height,
        ));
        let viewport = Size::new(content.width, content.height);
        self.push_view(View::ImageViewer(ImageViewerState::new(
            images, index, viewport,
        )));
        self.request_viewer_render();
    }

    pub(super) fn open_hex_selected(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        if entry.is_dir || entry.is_special {
            self.tab_mut().status_error = Some("hex viewer requires a regular file".to_string());
            return;
        }
        self.open_hex_viewer(&entry);
    }

    fn open_hex_viewer(&mut self, entry: &FileEntry) {
        let content = crate::ui::viewer::content_area(Rect::new(
            0,
            0,
            self.terminal_width,
            self.terminal_height,
        ));
        let rows = content.height.max(1) as usize;
        self.push_view(View::HexViewer(HexViewerState::new(
            entry.path.clone(),
            entry.name.clone(),
            rows,
        )));
        self.request_hex_load_at(None);
    }

    fn open_pdf_viewer(&mut self, entry: &FileEntry) {
        let content = crate::ui::viewer::content_area(Rect::new(
            0,
            0,
            self.terminal_width,
            self.terminal_height,
        ));
        let viewport = Size::new(content.width, content.height);
        self.push_view(View::PdfViewer(PdfViewerState::new(
            entry.path.clone(),
            entry.name.clone(),
            viewport,
        )));
        self.request_pdf_render();
    }

    fn open_archive_viewer(&mut self, entry: &FileEntry) {
        let viewport = Size::new(self.terminal_width, self.terminal_height);
        let dest_dir = self.tab().cwd.clone();
        self.push_view(View::ArchiveViewer(ArchiveViewerState::new(
            entry.path.clone(),
            entry.name.clone(),
            dest_dir,
            viewport,
        )));
        self.request_archive_list();
    }

    pub(super) fn request_hex_load_at(&mut self, offset: Option<u64>) {
        let request = {
            let Some(View::HexViewer(state)) = self.views.last_mut() else {
                return;
            };
            if let Some(offset) = offset {
                state.offset = offset - (offset % hex::HEX_BYTES_PER_ROW as u64);
            }
            if state.file_size > 0 {
                let max_offset = ((state.file_size - 1) / hex::HEX_BYTES_PER_ROW as u64)
                    * hex::HEX_BYTES_PER_ROW as u64;
                state.offset = state.offset.min(max_offset);
            }
            state.loading = true;
            state.error = None;
            (state.path.clone(), state.offset, state.rows)
        };
        let Some(worker) = self.worker.as_ref() else {
            if let Some(View::HexViewer(state)) = self.views.last_mut() {
                state.set_error("preview worker is not available".to_string());
            }
            return;
        };
        let generation = worker.request_hex_page(&request.0, request.1, request.2);
        if let Some(View::HexViewer(state)) = self.views.last_mut() {
            state.generation = generation;
        }
    }

    fn request_hex_search(&mut self, needle: Vec<u8>, start: u64) {
        let Some(path) = self.views.last().and_then(|view| match view {
            View::HexViewer(state) => Some(state.path.clone()),
            _ => None,
        }) else {
            return;
        };
        let Some(worker) = self.worker.as_ref() else {
            if let Some(View::HexViewer(state)) = self.views.last_mut() {
                state.search_error("preview worker is not available".to_string());
            }
            return;
        };
        let generation = worker.request_hex_search(&path, &needle, start);
        if let Some(View::HexViewer(state)) = self.views.last_mut() {
            state.generation = generation;
            if let Some(search) = &mut state.search {
                search.searching = true;
            }
        }
    }

    pub(super) fn request_pdf_render(&mut self) {
        let request = {
            let Some(View::PdfViewer(state)) = self.views.last_mut() else {
                return;
            };
            state.loading = true;
            state.error = None;
            (state.path.clone(), state.page, state.render_params())
        };
        let Some(worker) = self.worker.as_ref() else {
            if let Some(View::PdfViewer(state)) = self.views.last_mut() {
                state.loading = false;
                state.error = Some("preview worker is not available".to_string());
            }
            return;
        };
        let generation = worker.request_pdf_page(&request.0, request.1, request.2);
        if let Some(View::PdfViewer(state)) = self.views.last_mut() {
            state.generation = generation;
        }
    }

    fn request_archive_list(&mut self) {
        let Some(archive_path) = self.views.last().and_then(|view| match view {
            View::ArchiveViewer(state) => Some(state.archive_path.clone()),
            _ => None,
        }) else {
            return;
        };
        let Some(worker) = self.archive_worker.as_ref() else {
            if let Some(View::ArchiveViewer(state)) = self.views.last_mut() {
                state.set_error("archive worker is not available".to_string());
            }
            return;
        };
        let generation = worker.request_list(&archive_path);
        if let Some(View::ArchiveViewer(state)) = self.views.last_mut() {
            state.generation = generation;
            state.loading = true;
            state.error = None;
        }
    }

    pub(super) fn request_archive_preview(&mut self, force: bool) {
        let request = {
            let Some(View::ArchiveViewer(state)) = self.views.last_mut() else {
                return;
            };
            let node = state.previewable_selected().cloned();
            let target = node.as_ref().map(|node| node.path.clone());
            if !force
                && target.is_some()
                && state.preview_target == target
                && !matches!(
                    state.preview,
                    PreviewContent::Loading | PreviewContent::Empty
                )
            {
                return;
            }
            match target {
                Some(entry_path) => {
                    let image_size = crate::ui::viewer::archive_preview_inner(state.viewport);
                    state.preview_target = Some(entry_path.clone());
                    state.preview = PreviewContent::Loading;
                    state.preview_loading = true;
                    Some((state.archive_path.clone(), entry_path, image_size))
                }
                None => {
                    state.preview_target = None;
                    state.preview = PreviewContent::Empty;
                    state.preview_loading = false;
                    state.preview_generation = 0;
                    None
                }
            }
        };
        let Some((archive_path, entry_path, image_size)) = request else {
            return;
        };
        let Some(worker) = self.archive_worker.as_ref() else {
            if let Some(View::ArchiveViewer(state)) = self.views.last_mut() {
                state.preview =
                    PreviewContent::Error("archive worker is not available".to_string());
                state.preview_loading = false;
            }
            return;
        };
        let generation = worker.request_preview(&archive_path, &entry_path, image_size);
        if let Some(View::ArchiveViewer(state)) = self.views.last_mut() {
            state.preview_generation = generation;
        }
    }

    fn open_pager(&mut self, entry: &FileEntry) {
        let content = crate::ui::viewer::content_area(Rect::new(
            0,
            0,
            self.terminal_width,
            self.terminal_height,
        ));
        let mut pager = PagerState::new(
            entry.path.clone(),
            entry.name.clone(),
            content.height,
            content.width,
        );
        if self.tab().preview_target.as_deref() == Some(entry.path.as_path()) {
            let preview = self.tab().preview.clone();
            match preview {
                PreviewContent::Text { lines, truncated } => pager.set_content(lines, truncated),
                PreviewContent::Diff { lines, truncated } => {
                    let lines = lines.into_iter().map(ratatui::text::Line::raw).collect();
                    pager.set_content(lines, truncated);
                }
                PreviewContent::Error(message) => pager.set_error(message),
                PreviewContent::Metadata(info) => {
                    pager.set_error(format!("{}: not displayable as text", info.kind))
                }
                _ => {}
            }
        }
        self.push_view(View::Pager(pager));
    }

    fn start_run_executable(&mut self, entry: &FileEntry) {
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::ConfirmRun {
            path: entry.path.clone(),
            name: entry.name.clone(),
        });
    }

    fn open_media_overlay(&mut self, entry: &FileEntry, kind: FileKind) {
        let note = if self.tab().preview_target.as_deref() == Some(entry.path.as_path())
            && let PreviewContent::Text { lines, .. } = &self.tab().preview
        {
            lines
                .iter()
                .map(crate::viewer::line_text)
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            format!(
                "{} — metadata is probed in the terminal preview on the background worker.",
                kind.label()
            )
        };
        self.modal = Some(ModalState::Metadata {
            info: MetadataInfo::from_entry(entry, kind.label()),
            note,
        });
    }

    fn open_metadata_overlay(&mut self, entry: &FileEntry, kind: FileKind) {
        let note = match kind {
            FileKind::Binary => "Binary file — press Enter or x to open the hex viewer.",
            FileKind::Pdf => "PDF — press Enter to open the terminal PDF viewer.",
            FileKind::Archive => "Archive — press Enter to browse/extract in the terminal.",
            FileKind::Special => {
                "Special file (FIFO, socket, or device) — content previews are skipped for safety."
            }
            _ => "No built-in viewer for this file type yet. Preview stays in the terminal.",
        };
        self.modal = Some(ModalState::Metadata {
            info: MetadataInfo::from_entry(entry, kind.label()),
            note: note.to_string(),
        });
    }

    pub(super) fn request_viewer_render(&mut self) {
        let Some(View::ImageViewer(state)) = self.views.last() else {
            return;
        };
        let Some(path) = state.current_path().map(Path::to_path_buf) else {
            return;
        };
        let params = state.render_params();
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let generation = worker.request_viewer(&path, params);
        if let Some(View::ImageViewer(state)) = self.views.last_mut() {
            state.generation = generation;
            state.loading = true;
            state.error = None;
        }
    }

    pub(super) fn handle_view_key(&mut self, key: KeyEvent) -> Action {
        match self.views.last() {
            Some(View::ImageViewer(_)) => self.handle_image_viewer_key(key),
            Some(View::Pager(_)) => self.handle_pager_key(key),
            Some(View::HexViewer(_)) => self.handle_hex_viewer_key(key),
            Some(View::ArchiveViewer(_)) => self.handle_archive_viewer_key(key),
            Some(View::PdfViewer(_)) => self.handle_pdf_viewer_key(key),
            Some(View::Search(_)) => self.handle_search_key(key),
            Some(View::ContentSearch(_)) => self.handle_content_search_key(key),
            Some(View::Trash(_)) => self.handle_trash_key(key),
            Some(View::Help(_)) => self.handle_help_key(key),
            _ => Action::Continue,
        }
    }

    fn handle_trash_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Refresh,
            Restore(crate::fs::trash::TrashMove),
        }
        let mut effect = Effect::None;
        if let Some(View::Trash(state)) = self.views.last_mut() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('j') | KeyCode::Down => state.move_selection(1),
                KeyCode::Char('k') | KeyCode::Up => state.move_selection(-1),
                KeyCode::Char('g') | KeyCode::Home => state.select_first(),
                KeyCode::Char('G') | KeyCode::End => state.select_last(),
                KeyCode::PageDown => state.move_selection(10),
                KeyCode::PageUp => state.move_selection(-10),
                KeyCode::Char('r') => effect = Effect::Refresh,
                KeyCode::Enter => {
                    if let Some(entry) = state.selected_entry() {
                        effect = Effect::Restore(entry.as_move());
                    }
                }
                _ => {}
            }
        }
        match effect {
            Effect::Close => self.pop_view(),
            Effect::Refresh => self.refresh_trash_view(),
            Effect::Restore(record) => {
                self.start_operation(
                    OpKind::RestoreTrash {
                        moves: vec![record],
                    },
                    PendingIntent::Normal,
                );
            }
            Effect::None => {}
        }
        Action::Continue
    }

    fn handle_help_key(&mut self, key: KeyEvent) -> Action {
        let total = crate::ui::help::total_lines(self.keymap.help_entries().len());
        let modal_height = self.terminal_height.saturating_sub(2).clamp(3, 34);
        let list_height = usize::from(modal_height.saturating_sub(2)).saturating_sub(1);
        let max_scroll = total.saturating_sub(list_height);
        let page = list_height.max(1);

        let mut close = false;
        if let Some(View::Help(scroll)) = self.views.last_mut() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Enter => {
                    close = true;
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    *scroll = (*scroll + 1).min(max_scroll);
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *scroll = scroll.saturating_sub(1);
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    *scroll = (*scroll + page).min(max_scroll);
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = (*scroll + (page / 2).max(1)).min(max_scroll);
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(page);
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = scroll.saturating_sub((page / 2).max(1));
                }
                KeyCode::Char('g') | KeyCode::Home => *scroll = 0,
                KeyCode::Char('G') | KeyCode::End => *scroll = max_scroll,
                _ => {}
            }
        }
        if close {
            self.pop_view();
        }
        Action::Continue
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> Action {
        let mut close = false;
        let mut jump = false;
        {
            let Some(View::Search(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => close = true,
                KeyCode::Char('j') | KeyCode::Down => state.move_selection(1),
                KeyCode::Char('k') | KeyCode::Up => state.move_selection(-1),
                KeyCode::Char('g') | KeyCode::Home => state.select_first(),
                KeyCode::Char('G') | KeyCode::End => state.select_last(),
                KeyCode::PageDown => state.move_selection(10),
                KeyCode::PageUp => state.move_selection(-10),
                KeyCode::Enter => jump = true,
                _ => {}
            }
        }
        if close {
            if let Some(worker) = &self.search_worker {
                worker.cancel();
            }
            self.pop_view();
        } else if jump {
            let target = match self.views.last() {
                Some(View::Search(state)) => state.selected_result().cloned(),
                _ => None,
            };
            if let Some(target) = target {
                if let Some(worker) = &self.search_worker {
                    worker.cancel();
                }
                self.pop_view();
                if target.is_dir {
                    self.load_dir(target.path, None);
                } else {
                    let parent = target
                        .path
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| self.tab().cwd.clone());
                    self.load_dir(parent, Some(&target.name));
                }
            }
        }
        Action::Continue
    }

    fn handle_content_search_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Open(PathBuf, usize),
            ToggleMark(PathBuf),
            MarkAll(Vec<PathBuf>),
            InvertMarks(Vec<PathBuf>),
            ClearMarks,
        }
        let mut effect = Effect::None;
        {
            let Some(View::ContentSearch(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('j') | KeyCode::Down | KeyCode::Char('n') => {
                    state.move_selection(1);
                }
                KeyCode::Char('k') | KeyCode::Up | KeyCode::Char('N') => {
                    state.move_selection(-1);
                }
                KeyCode::Char('g') | KeyCode::Home => state.select_first(),
                KeyCode::Char('G') | KeyCode::End => state.select_last(),
                KeyCode::PageDown => state.move_selection(10),
                KeyCode::PageUp => state.move_selection(-10),
                KeyCode::Enter => {
                    if let Some(hit) = state.selected_result() {
                        effect = Effect::Open(hit.path.clone(), hit.line);
                    }
                }
                KeyCode::Char(' ') => {
                    if let Some(hit) = state.selected_result() {
                        effect = Effect::ToggleMark(hit.path.clone());
                    }
                }
                KeyCode::Char('A') => {
                    effect =
                        Effect::MarkAll(state.results.iter().map(|hit| hit.path.clone()).collect());
                }
                KeyCode::Char('I') => {
                    let mut seen = HashSet::new();
                    let paths = state
                        .results
                        .iter()
                        .filter(|hit| seen.insert(hit.path.clone()))
                        .map(|hit| hit.path.clone())
                        .collect();
                    effect = Effect::InvertMarks(paths);
                }
                KeyCode::Char('C') => effect = Effect::ClearMarks,
                _ => {}
            }
        }
        match effect {
            Effect::None => {}
            Effect::Close => self.pop_view(),
            Effect::Open(path, line) => return self.open_content_hit(path, line),
            Effect::ToggleMark(path) => {
                let tab = self.tab_mut();
                tab.range = None;
                if !tab.marks.remove(&path) {
                    tab.marks.insert(path);
                }
            }
            Effect::MarkAll(paths) => {
                let tab = self.tab_mut();
                tab.range = None;
                tab.marks.extend(paths);
            }
            Effect::InvertMarks(paths) => {
                let tab = self.tab_mut();
                tab.range = None;
                for path in paths {
                    if !tab.marks.remove(&path) {
                        tab.marks.insert(path);
                    }
                }
            }
            Effect::ClearMarks => {
                let tab = self.tab_mut();
                tab.range = None;
                tab.marks.clear();
            }
        }
        Action::Continue
    }

    fn open_content_hit(&mut self, path: PathBuf, line: usize) -> Action {
        if self.editor.is_some() {
            return Action::OpenEditorAt { path, line };
        }
        let content = crate::ui::viewer::content_area(Rect::new(
            0,
            0,
            self.terminal_width,
            self.terminal_height,
        ));
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let mut pager = PagerState::new(path.clone(), name, content.height, content.width);
        match crate::preview::text::read_limited_with(&path, self.preview_text_cap) {
            Ok((bytes, truncated)) => match crate::preview::text::decode_text(&bytes, truncated) {
                Some(decoded) => {
                    let text = crate::preview::text::expand_tabs(
                        &decoded.text,
                        crate::preview::text::TAB_WIDTH,
                    );
                    let lines = text
                        .lines()
                        .map(|line| ratatui::text::Line::raw(line.to_string()))
                        .collect();
                    pager.set_content(lines, truncated);
                }
                None => pager.set_error("file is binary; cannot display as text".to_string()),
            },
            Err(err) => pager.set_error(err.to_string()),
        }
        pager.scroll_to_line(line);
        self.push_view(View::Pager(pager));
        Action::Continue
    }

    fn handle_image_viewer_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Render,
        }
        let mut effect = Effect::None;
        {
            let Some(View::ImageViewer(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('+') | KeyCode::Char('=') if state.zoom_in() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('-') | KeyCode::Char('_') if state.zoom_out() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('0') if state.zoom_fit() => effect = Effect::Render,
                KeyCode::Char('1') if state.zoom_100() => effect = Effect::Render,
                KeyCode::Char('r') => {
                    state.rotate_clockwise();
                    effect = Effect::Render;
                }
                KeyCode::Char('R') => {
                    state.rotate_counterclockwise();
                    effect = Effect::Render;
                }
                KeyCode::Char('n') if state.next_image() => effect = Effect::Render,
                KeyCode::Char('p') if state.previous_image() => effect = Effect::Render,
                KeyCode::Char('.') | KeyCode::Char('>') if state.next_frame() => {
                    effect = Effect::Render;
                }
                KeyCode::Char(',') | KeyCode::Char('<') if state.previous_frame() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('i') => state.toggle_metadata(),
                KeyCode::Left | KeyCode::Char('h') if state.pan_by(1, 0) => {
                    effect = Effect::Render;
                }
                KeyCode::Right | KeyCode::Char('l') if state.pan_by(-1, 0) => {
                    effect = Effect::Render;
                }
                KeyCode::Up | KeyCode::Char('k') if state.pan_by(0, 1) => {
                    effect = Effect::Render;
                }
                KeyCode::Down | KeyCode::Char('j') if state.pan_by(0, -1) => {
                    effect = Effect::Render;
                }
                _ => {}
            }
        }
        match effect {
            Effect::None => {}
            Effect::Close => self.pop_view(),
            Effect::Render => self.request_viewer_render(),
        }
        Action::Continue
    }

    fn handle_pager_key(&mut self, key: KeyEvent) -> Action {
        let mut close = false;
        {
            let Some(View::Pager(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            if state.search_input.is_some() {
                match key.code {
                    KeyCode::Esc => state.cancel_search_input(),
                    KeyCode::Enter => state.submit_search(),
                    KeyCode::Backspace => state.pop_search_char(),
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.clear_search_input();
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        state.push_search_char(c);
                    }
                    _ => {}
                }
                return Action::Continue;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => close = true,
                KeyCode::Char('j') | KeyCode::Down => {
                    state.scroll_vertical(1);
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    state.scroll_vertical(-1);
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    state.scroll_page(true);
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    state.scroll_page(false);
                }
                KeyCode::PageDown => {
                    state.scroll_page(true);
                }
                KeyCode::PageUp => {
                    state.scroll_page(false);
                }
                KeyCode::Char('g') | KeyCode::Home => {
                    state.scroll_to_top();
                }
                KeyCode::Char('G') | KeyCode::End => {
                    state.scroll_to_bottom();
                }
                KeyCode::Char('h') | KeyCode::Left => {
                    state.scroll_horizontal(-8);
                }
                KeyCode::Char('l') | KeyCode::Right => {
                    state.scroll_horizontal(8);
                }
                KeyCode::Char('0') => {
                    let delta = -i32::from(state.scroll_x);
                    state.scroll_horizontal(delta);
                }
                KeyCode::Char('/') => state.start_search(),
                KeyCode::Char('n') => {
                    state.jump_match(true);
                }
                KeyCode::Char('N') => {
                    state.jump_match(false);
                }
                KeyCode::Char('#') => {
                    state.toggle_line_numbers();
                }
                KeyCode::Char('w') => {
                    state.toggle_wrap();
                }
                _ => {}
            }
        }
        if close {
            self.pop_view();
        }
        Action::Continue
    }

    fn handle_hex_viewer_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Load,
        }
        let mut effect = Effect::None;
        let mut search_request: Option<(Vec<u8>, u64)> = None;
        {
            let Some(View::HexViewer(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            if state.search_input.is_some() {
                match key.code {
                    KeyCode::Esc => state.cancel_search_input(),
                    KeyCode::Enter => {
                        search_request = state.submit_search();
                    }
                    KeyCode::Backspace => state.pop_search_char(),
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.clear_search_input();
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        state.push_search_char(c);
                    }
                    _ => {}
                }
            } else {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                    KeyCode::Char('j') | KeyCode::Down => {
                        if state.scroll_rows(1) {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        if state.scroll_rows(-1) {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::PageDown | KeyCode::Char(' ') => {
                        if state.scroll_page(true) {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::PageUp => {
                        if state.scroll_page(false) {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::Char('g') | KeyCode::Home => {
                        if state.go_top() {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::Char('G') | KeyCode::End => {
                        if state.go_bottom() {
                            effect = Effect::Load;
                        }
                    }
                    KeyCode::Char('/') => state.start_search(),
                    KeyCode::Char('n') => {
                        search_request = state.repeat_search();
                    }
                    _ => {}
                }
            }
        }
        match effect {
            Effect::None => {}
            Effect::Close => self.pop_view(),
            Effect::Load => self.request_hex_load_at(None),
        }
        if let Some((needle, start)) = search_request {
            self.request_hex_search(needle, start);
        }
        Action::Continue
    }

    fn handle_archive_viewer_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Preview,
            Extract,
        }
        let mut effect = Effect::None;
        {
            let Some(View::ArchiveViewer(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            if state.extracting {
                if key.code == KeyCode::Esc
                    && let Some(worker) = &self.archive_worker
                {
                    worker.cancel_extraction();
                    state.status = Some("Cancelling extraction…".to_string());
                }
                return Action::Continue;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('j') | KeyCode::Down => {
                    if state.move_selection(1) {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    if state.move_selection(-1) {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Char('g') | KeyCode::Home => {
                    if state.select_first() {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Char('G') | KeyCode::End => {
                    if state.select_last() {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
                    if state.enter_selected() || state.previewable_selected().is_some() {
                        effect = Effect::Preview;
                    }
                }
                KeyCode::Char('h') | KeyCode::Backspace | KeyCode::Left if state.go_parent() => {
                    effect = Effect::Preview;
                }
                KeyCode::Char('e') | KeyCode::Char('x') if state.selected_node().is_some() => {
                    effect = Effect::Extract;
                }
                _ => {}
            }
        }
        match effect {
            Effect::None => {}
            Effect::Close => self.pop_view(),
            Effect::Preview => self.request_archive_preview(false),
            Effect::Extract => self.start_archive_extraction(),
        }
        Action::Continue
    }

    fn start_archive_extraction(&mut self) {
        let request = {
            let Some(View::ArchiveViewer(state)) = self.views.last_mut() else {
                return;
            };
            let Some(node) = state.selected_node().cloned() else {
                return;
            };
            if node.is_symlink {
                state.status = Some("Refusing to extract a symbolic link entry".to_string());
                return;
            }
            state.extracting = true;
            state.status = Some(format!("Extracting {}…", node.path));
            (
                state.archive_path.clone(),
                node.path,
                state.dest_dir.clone(),
            )
        };
        let Some(worker) = self.archive_worker.as_ref() else {
            if let Some(View::ArchiveViewer(state)) = self.views.last_mut() {
                state.extracting = false;
                state.status = Some("archive worker is not available".to_string());
            }
            return;
        };
        let generation = worker.request_extract(&request.0, &request.1, &request.2);
        if let Some(View::ArchiveViewer(state)) = self.views.last_mut() {
            state.extract_generation = generation;
        }
    }

    fn handle_pdf_viewer_key(&mut self, key: KeyEvent) -> Action {
        enum Effect {
            None,
            Close,
            Render,
            Scroll,
        }
        let mut effect = Effect::None;
        {
            let Some(View::PdfViewer(state)) = self.views.last_mut() else {
                return Action::Continue;
            };
            let has_image = state.image.is_some();
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => effect = Effect::Close,
                KeyCode::Char('n') | KeyCode::Right | KeyCode::PageDown if state.next_page() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('p') | KeyCode::Left | KeyCode::PageUp if state.previous_page() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('g') | KeyCode::Home if state.first_page() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('G') | KeyCode::End if state.last_page() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('+') | KeyCode::Char('=') if state.zoom_in() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('-') | KeyCode::Char('_') if state.zoom_out() => {
                    effect = Effect::Render;
                }
                KeyCode::Char('0') if state.zoom_fit() => effect = Effect::Render,
                KeyCode::Char('1') if state.zoom_100() => effect = Effect::Render,
                KeyCode::Char('r') => {
                    state.rotate_clockwise();
                    effect = Effect::Render;
                }
                KeyCode::Char('R') => {
                    state.rotate_counterclockwise();
                    effect = Effect::Render;
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    if has_image {
                        if state.pan_by(0, -1) {
                            effect = Effect::Render;
                        }
                    } else {
                        state.scroll_text(1, state.viewport.height as usize);
                        effect = Effect::Scroll;
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    if has_image {
                        if state.pan_by(0, 1) {
                            effect = Effect::Render;
                        }
                    } else {
                        state.scroll_text(-1, state.viewport.height as usize);
                        effect = Effect::Scroll;
                    }
                }
                KeyCode::Char('h') if has_image && state.pan_by(1, 0) => {
                    effect = Effect::Render;
                }
                KeyCode::Char('l') if has_image && state.pan_by(-1, 0) => {
                    effect = Effect::Render;
                }
                _ => {}
            }
        }
        match effect {
            Effect::None | Effect::Scroll => {}
            Effect::Close => self.pop_view(),
            Effect::Render => self.request_pdf_render(),
        }
        Action::Continue
    }

    /// Applies a streaming content-search update if it belongs to an open
    /// content-search panel (even when a viewer such as the pager is stacked
    /// above it).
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
