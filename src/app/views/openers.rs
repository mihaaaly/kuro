//! File opening, fullscreen viewers, and worker result application.

use std::path::{Path, PathBuf};

use ratatui::layout::{Rect, Size};

use crate::config::{HandlerAction, InternalViewer};
use crate::fs::FileEntry;
use crate::open::{self, FileKind};
use crate::preview::hex;
use crate::preview::image;
use crate::preview::{MetadataInfo, PreviewContent};
use crate::ui::modal::ModalState;
use crate::viewer::{
    ArchiveViewerState, HexViewerState, ImageViewerState, PagerState, PdfViewerState, View,
};

use super::super::{Action, AppState};

impl AppState {
    pub(in crate::app) fn enter_file(&mut self, entry: &FileEntry) -> Action {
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

    pub(in crate::app) fn run_handler(
        &mut self,
        entry: &FileEntry,
        kind: FileKind,
        handler: HandlerAction,
    ) -> Action {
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

    pub(in crate::app) fn open_image_viewer(&mut self, entry: &FileEntry) {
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

    pub(in crate::app) fn open_hex_selected(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        if entry.is_dir || entry.is_special {
            self.tab_mut().status_error = Some("hex viewer requires a regular file".to_string());
            return;
        }
        self.open_hex_viewer(&entry);
    }

    pub(in crate::app) fn open_hex_viewer(&mut self, entry: &FileEntry) {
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

    pub(in crate::app) fn open_pdf_viewer(&mut self, entry: &FileEntry) {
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

    pub(in crate::app) fn open_archive_viewer(&mut self, entry: &FileEntry) {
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

    pub(in crate::app) fn request_hex_load_at(&mut self, offset: Option<u64>) {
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

    pub(in crate::app) fn request_hex_search(&mut self, needle: &[u8], start: u64) {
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
        let generation = worker.request_hex_search(&path, needle, start);
        if let Some(View::HexViewer(state)) = self.views.last_mut() {
            state.generation = generation;
            if let Some(search) = &mut state.search {
                search.searching = true;
            }
        }
    }

    pub(in crate::app) fn request_pdf_render(&mut self) {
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

    pub(in crate::app) fn request_archive_list(&mut self) {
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

    pub(in crate::app) fn request_archive_preview(&mut self, force: bool) {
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

    pub(in crate::app) fn open_pager(&mut self, entry: &FileEntry) {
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

    pub(in crate::app) fn start_run_executable(&mut self, entry: &FileEntry) {
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::ConfirmRun {
            path: entry.path.clone(),
            name: entry.name.clone(),
        });
    }

    pub(in crate::app) fn open_media_overlay(&mut self, entry: &FileEntry, kind: FileKind) {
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

    pub(in crate::app) fn open_metadata_overlay(&mut self, entry: &FileEntry, kind: FileKind) {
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

    pub(in crate::app) fn request_viewer_render(&mut self) {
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
}
