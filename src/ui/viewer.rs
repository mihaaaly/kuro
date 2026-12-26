//! Fullscreen image viewer and read-only text pager rendering.

use std::collections::HashSet;
use std::path::PathBuf;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, ResizeEncodeRender, StatefulImage};

use crate::app::AppState;
use crate::fs;
use crate::preview::PreviewContent;
use crate::preview::hex::HEX_BYTES_PER_ROW;
use crate::preview::image::ZoomMode;
use crate::ui::theme::Theme;
use crate::ui::{help, list, preview};
use crate::viewer::{
    ArchiveViewerState, BookmarksViewState, ContentSearchPanelState, FrecencyViewState,
    HexViewerState, ImageViewerState, PagerState, PdfViewerState, SearchPanelState, TrashViewState,
    View,
};

/// Cell area available for a fullscreen view's content (everything except
/// the one-line status bar).
pub fn content_area(area: Rect) -> Rect {
    let [content, _status] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
    content
}

/// Renders the top fullscreen view (if it is not `Browse`).
pub fn render(frame: &mut Frame, app: &mut AppState) {
    let area = frame.area();
    let theme = app.theme;
    let help_rows = if matches!(app.views.last(), Some(View::Help(_))) {
        Some(app.keymap.help_entries())
    } else {
        None
    };
    let content_search_marks = if matches!(app.views.last(), Some(View::ContentSearch(_))) {
        app.tab().marks.clone()
    } else {
        HashSet::new()
    };
    let Some(view) = app.views.last_mut() else {
        return;
    };
    match view {
        View::Browse => {}
        View::ImageViewer(state) => render_image_viewer(frame, state, area, theme),
        View::Pager(state) => render_pager(frame, state, area, theme),
        View::HexViewer(state) => render_hex_viewer(frame, state, area, theme),
        View::ArchiveViewer(state) => render_archive_viewer(frame, state, area, theme),
        View::PdfViewer(state) => render_pdf_viewer(frame, state, area, theme),
        View::Search(state) => render_search_panel(frame, state, area, theme),
        View::ContentSearch(state) => {
            render_content_search_panel(frame, state, area, theme, &content_search_marks)
        }
        View::Trash(state) => render_trash_view(frame, state, area, theme),
        View::Bookmarks(state) => render_bookmarks_view(frame, state, area, theme),
        View::Frecency(state) => render_frecency_view(frame, state, area, theme),
        View::Help(scroll) => help::render(
            frame,
            area,
            help_rows.as_deref().unwrap_or(&[]),
            *scroll,
            theme,
        ),
    }
}

fn render_trash_view(frame: &mut Frame, state: &mut TrashViewState, area: Rect, theme: Theme) {
    let [header, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);

    let root_summary = if state.root_count > 1 {
        format!(
            "{} item(s) across {} roots ",
            state.entries.len(),
            state.root_count
        )
    } else {
        format!(
            "{} item(s) in {} ",
            state.entries.len(),
            state.root.display()
        )
    };
    let mut header_spans = vec![
        Span::styled(" Trash ", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(root_summary),
    ];
    if let Some(error) = &state.error {
        header_spans.push(Span::styled(
            format!("{error} "),
            Style::default().fg(theme.error),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(header_spans)), header);

    let height = usize::from(body.height);
    let offset = list::visible_offset(state.entries.len(), Some(state.selected), height);
    let end = (offset + height).min(state.entries.len());
    let lines: Vec<Line<'static>> = state.entries[offset..end]
        .iter()
        .enumerate()
        .map(|(row, entry)| {
            let index = offset + row;
            let marker = if index == state.selected { "> " } else { "  " };
            let style = if index == state.selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            let origin = entry
                .trash_root()
                .map(|root| root.display().to_string())
                .unwrap_or_default();
            let mut spans = vec![
                Span::styled(marker.to_string(), style),
                Span::styled(entry.original.display().to_string(), style),
                Span::styled(
                    format!("  {}", entry.deletion_date),
                    Style::default().fg(theme.muted),
                ),
            ];
            if !origin.is_empty() {
                spans.push(Span::styled(
                    format!("  {origin}"),
                    Style::default().fg(theme.muted),
                ));
            }
            Line::from(spans)
        })
        .collect();
    if lines.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "(trash is empty)",
                Style::default().fg(theme.muted),
            )),
            body,
        );
    } else {
        frame.render_widget(Paragraph::new(Text::from(lines)), body);
    }

    let position = if state.entries.is_empty() {
        0
    } else {
        state.selected + 1
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(format!(" {position}/{} · ", state.entries.len())),
            Span::styled(
                "j/k select · Enter restore · r refresh · Esc/q close",
                Style::default().fg(theme.muted),
            ),
        ])),
        status,
    );
}

fn render_image_viewer(frame: &mut Frame, state: &mut ImageViewerState, area: Rect, theme: Theme) {
    let [image_area, status_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);

    if let Some(image) = state.image.as_mut() {
        let resize = Resize::Fit(None);
        if image
            .protocol
            .needs_resize(&resize, image_area.into())
            .is_none()
        {
            frame.render_stateful_widget(
                StatefulImage::<StatefulProtocol>::new().resize(resize),
                image_area,
                &mut image.protocol,
            );
        } else {
            render_message(frame, image_area, "Rendering image…", theme.warning);
        }
    } else if let Some(error) = &state.error {
        render_message(frame, image_area, error, theme.error);
    } else {
        render_message(frame, image_area, "Loading image…", theme.muted);
    }
    if state.show_metadata {
        render_image_metadata_overlay(frame, image_area, state, theme);
    }

    render_image_status(frame, status_area, state, theme);
}

fn render_image_metadata_overlay(
    frame: &mut Frame,
    area: Rect,
    state: &ImageViewerState,
    theme: Theme,
) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(image) = &state.image
        && let Some(info) = &image.metadata
    {
        lines.push(Line::styled(
            info.path.display().to_string(),
            Style::default().add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::raw(format!("Format: {}", info.format)));
        lines.push(Line::raw(format!(
            "File size: {}",
            fs::format_size(info.file_size)
        )));
        lines.push(Line::raw(format!(
            "Dimensions: {}x{}",
            info.image_size.0, info.image_size.1
        )));
        if image.frame_count > 1 {
            lines.push(Line::raw(format!(
                "Animation: frame {}/{}",
                image.frame + 1,
                image.frame_count
            )));
        }
        for (label, value) in &info.exif {
            lines.push(Line::raw(format!("{label}: {value}")));
        }
        if info.exif.is_empty() {
            lines.push(Line::styled(
                "(no EXIF metadata)",
                Style::default().fg(theme.muted),
            ));
        }
    } else {
        lines.push(Line::styled(
            "Image metadata is loading…",
            Style::default().fg(theme.muted),
        ));
    }
    lines.push(Line::styled(
        "Press i to close metadata",
        Style::default().fg(theme.muted),
    ));
    let width = area.width.saturating_sub(4).clamp(20, 78).min(area.width);
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    );
    frame.render_widget(ratatui::widgets::Clear, rect);
    let block = ratatui::widgets::Block::bordered()
        .border_style(Style::default().fg(theme.border))
        .title("Image metadata");
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

fn render_image_status(frame: &mut Frame, area: Rect, state: &ImageViewerState, theme: Theme) {
    let mut spans = Vec::new();
    if let Some(path) = state.current_path()
        && let Some(name) = path.file_name().and_then(|name| name.to_str())
    {
        spans.push(Span::styled(
            format!(" {name} "),
            Style::default().add_modifier(Modifier::BOLD),
        ));
    }
    if state.loading {
        spans.push(Span::styled(
            "rendering… ",
            Style::default().fg(theme.warning),
        ));
    }
    if let Some(error) = &state.error {
        spans.push(Span::styled(
            format!("{error} "),
            Style::default().fg(theme.error),
        ));
    }
    if let Some(image) = &state.image {
        let zoom = match state.zoom {
            ZoomMode::Fit => format!("fit ({:.0}%)", image.scale * 100.0),
            ZoomMode::Manual(scale) => format!("{:.0}%", scale * 100.0),
        };
        let frame = if image.frame_count > 1 {
            format!(" │ frame {}/{}", image.frame + 1, image.frame_count)
        } else {
            String::new()
        };
        spans.push(Span::raw(format!(
            "{}x{} │ {zoom} │ rot {}°{frame} │ {}/{} ",
            image.image_size.0,
            image.image_size.1,
            state.rotation * 90,
            state.index + 1,
            state.images.len(),
        )));
    } else if !state.images.is_empty() {
        spans.push(Span::raw(format!(
            "{}/{} ",
            state.index + 1,
            state.images.len()
        )));
    }
    spans.push(Span::styled(
        "+/- zoom · 0 fit · 1 100% · r/R rot · hjkl pan · n/p img · ,/. frame · i info · q close",
        Style::default().fg(theme.muted),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_pager(frame: &mut Frame, state: &PagerState, area: Rect, theme: Theme) {
    let [content, status_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);

    if state.loading {
        render_message(frame, content, "Loading…", theme.muted);
    } else if let Some(error) = &state.error {
        render_message(frame, content, error, theme.error);
    } else {
        let total = state.lines.len();
        let number_width = total.to_string().len();
        let highlight_lines: &[usize] = state
            .search
            .as_ref()
            .map_or(&[], |search| search.matches.as_slice());
        let take_limit = if state.wrap {
            total
        } else {
            usize::from(content.height).max(1)
        };
        let visible: Vec<Line<'static>> = state
            .lines
            .iter()
            .enumerate()
            .skip(state.scroll_y)
            .take(take_limit)
            .map(|(index, line)| {
                let mut spans = Vec::with_capacity(line.spans.len() + 1);
                if state.line_numbers {
                    spans.push(Span::styled(
                        format!("{:>number_width$} │ ", index + 1),
                        Style::default().fg(theme.muted),
                    ));
                }
                let is_match = highlight_lines.binary_search(&index).is_ok();
                for span in &line.spans {
                    let mut style = span.style;
                    if is_match {
                        style = style.add_modifier(Modifier::REVERSED);
                    }
                    spans.push(Span::styled(span.content.clone().into_owned(), style));
                }
                Line::from(spans)
            })
            .collect();
        let paragraph = if state.wrap {
            Paragraph::new(Text::from(visible)).wrap(Wrap { trim: false })
        } else {
            Paragraph::new(Text::from(visible)).scroll((0, state.scroll_x))
        };
        frame.render_widget(paragraph, content);
    }

    let mut spans = vec![Span::styled(
        format!(" {} ", state.name),
        Style::default().add_modifier(Modifier::BOLD),
    )];
    if state.loading {
        spans.push(Span::styled(
            "loading… ",
            Style::default().fg(theme.warning),
        ));
    } else if state.error.is_none() {
        let total = state.line_count();
        let first = if total == 0 { 0 } else { state.scroll_y + 1 };
        spans.push(Span::raw(format!("{first}/{total} ")));
        if state.truncated {
            spans.push(Span::styled(
                "(truncated at preview cap) ",
                Style::default().fg(theme.warning),
            ));
        }
        if state.line_numbers {
            spans.push(Span::raw("[lines] "));
        }
        if state.wrap {
            spans.push(Span::raw("[wrap] "));
        }
    }
    if let Some(input) = &state.search_input {
        spans.push(Span::styled(
            format!("/{input}\u{2588} "),
            Style::default().fg(theme.accent),
        ));
    } else if let Some(search) = &state.search {
        let hit = if search.matches.is_empty() {
            0
        } else {
            search.current.unwrap_or(0) + 1
        };
        spans.push(Span::raw(format!(
            "/{} [{hit}/{}] ",
            search.query,
            search.matches.len()
        )));
    }
    spans.push(Span::styled(
        "j/k scroll · h/l horiz · / search · n/N match · # lines · w wrap · q close",
        Style::default().fg(theme.muted),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), status_area);
}

fn render_content_search_panel(
    frame: &mut Frame,
    state: &mut ContentSearchPanelState,
    area: Rect,
    theme: Theme,
    marks: &HashSet<PathBuf>,
) {
    let [header, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);

    let mut header_spans = vec![
        Span::styled(" Content ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(state.query.clone(), Style::default().fg(theme.accent)),
        Span::raw(format!(" in {} ", state.root.display())),
    ];
    if let Some(error) = &state.error {
        header_spans.push(Span::styled(
            format!("{error} "),
            Style::default().fg(theme.error),
        ));
    } else if state.done {
        header_spans.push(Span::raw(format!(
            "{} hit(s){} ",
            state.results.len(),
            if state.truncated { " (truncated)" } else { "" }
        )));
    } else {
        header_spans.push(Span::styled(
            format!(
                "searching… {} hit(s) · {} file(s) scanned ",
                state.results.len(),
                state.scanned_files
            ),
            Style::default().fg(theme.warning),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(header_spans)), header);

    let (list_area, context_area) = if body.height >= 8 {
        let [list, context] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(6)]).areas(body);
        (list, Some(context))
    } else {
        (body, None)
    };

    let height = usize::from(list_area.height);
    let offset = list::visible_offset(state.results.len(), Some(state.selected), height);
    let end = (offset + height).min(state.results.len());
    let lines: Vec<Line<'static>> = state.results[offset..end]
        .iter()
        .enumerate()
        .map(|(row, item)| {
            let index = offset + row;
            let marker = if index == state.selected { "> " } else { "  " };
            let marked = marks.contains(&item.path);
            let mark = if marked { "● " } else { "  " };
            let relative = item.path.strip_prefix(&state.root).map_or_else(
                |_| item.path.display().to_string(),
                |path| path.display().to_string(),
            );
            let style = if index == state.selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            Line::from(vec![
                Span::styled(
                    format!("{marker}{mark}"),
                    if marked {
                        Style::default().fg(theme.accent)
                    } else {
                        style
                    },
                ),
                Span::styled(format!("{relative}:{}:{}", item.line, item.column), style),
                Span::styled(format!("  {}", item.text), Style::default().fg(theme.muted)),
            ])
        })
        .collect();
    if lines.is_empty() && state.done && state.error.is_none() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "(no matches)",
                Style::default().fg(theme.muted),
            )),
            list_area,
        );
    } else if lines.is_empty() && !state.done {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "Searching…",
                Style::default().fg(theme.warning),
            )),
            list_area,
        );
    } else {
        frame.render_widget(Paragraph::new(Text::from(lines)), list_area);
    }

    if let Some(context_area) = context_area {
        let mut context_lines = Vec::new();
        if let Some(hit) = state.selected_result() {
            let relative = hit.path.strip_prefix(&state.root).map_or_else(
                |_| hit.path.display().to_string(),
                |path| path.display().to_string(),
            );
            context_lines.push(Line::styled(
                format!(" Context: {relative}"),
                Style::default()
                    .fg(theme.muted)
                    .add_modifier(Modifier::BOLD),
            ));
            let start_line = hit.line.saturating_sub(hit.context_before.len());
            for (index, line) in hit.context_before.iter().enumerate() {
                context_lines.push(Line::styled(
                    format!("{:>5} │ {line}", start_line + index),
                    Style::default().fg(theme.muted),
                ));
            }
            context_lines.push(Line::styled(
                format!("{:>5} │ {}", hit.line, hit.text),
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            ));
            for (index, line) in hit.context_after.iter().enumerate() {
                context_lines.push(Line::styled(
                    format!("{:>5} │ {line}", hit.line + 1 + index),
                    Style::default().fg(theme.muted),
                ));
            }
        }
        frame.render_widget(Paragraph::new(Text::from(context_lines)), context_area);
    }

    let selected = if state.results.is_empty() {
        0
    } else {
        state.selected + 1
    };
    let progress = if let Some(error) = &state.error {
        error.clone()
    } else if state.done {
        format!(
            "{} hit(s){}",
            state.results.len(),
            if state.truncated { " truncated" } else { "" }
        )
    } else {
        format!(
            "searching… {} hit(s) · {} file(s)",
            state.results.len(),
            state.scanned_files
        )
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(
                " {selected}/{} · {progress} · Space mark · n/N next · Enter open:line · Esc cancel",
                state.results.len()
            ),
            Style::default().fg(theme.muted),
        ))),
        status,
    );
}

fn render_search_panel(frame: &mut Frame, state: &mut SearchPanelState, area: Rect, theme: Theme) {
    let [header, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);

    let mut header_spans = vec![
        Span::styled(" Search ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(
            format!("f={} ", state.query),
            Style::default().fg(theme.accent),
        ),
        Span::raw(format!("in {} ", state.root.display())),
    ];
    if let Some(error) = &state.error {
        header_spans.push(Span::styled(
            format!("{error} "),
            Style::default().fg(theme.error),
        ));
    } else if state.done {
        header_spans.push(Span::raw(format!(
            "{} result(s){} ",
            state.results.len(),
            if state.truncated { " (truncated)" } else { "" }
        )));
    } else {
        header_spans.push(Span::styled(
            format!("searching… {} found ", state.results.len()),
            Style::default().fg(theme.warning),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(header_spans)), header);

    let height = usize::from(body.height);
    let offset = list::visible_offset(state.results.len(), Some(state.selected), height);
    let end = (offset + height).min(state.results.len());
    let lines: Vec<Line<'static>> = state.results[offset..end]
        .iter()
        .enumerate()
        .map(|(row, item)| {
            let index = offset + row;
            let marker = if index == state.selected { "> " } else { "  " };
            let relative = item.path.strip_prefix(&state.root).map_or_else(
                |_| item.path.display().to_string(),
                |path| path.display().to_string(),
            );
            let style = if index == state.selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else if item.is_dir {
                Style::default().fg(theme.directory)
            } else {
                Style::default()
            };
            Line::styled(format!("{marker}{relative}"), style)
        })
        .collect();
    if lines.is_empty() && state.done && state.error.is_none() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "(no matches)",
                Style::default().fg(theme.muted),
            )),
            body,
        );
    } else {
        frame.render_widget(Paragraph::new(Text::from(lines)), body);
    }

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(
                " {}/{} · j/k move · Enter jump · Esc cancel",
                if state.results.is_empty() {
                    0
                } else {
                    state.selected + 1
                },
                state.results.len()
            ),
            Style::default().fg(theme.muted),
        ))),
        status,
    );
}

fn render_hex_viewer(frame: &mut Frame, state: &HexViewerState, area: Rect, theme: Theme) {
    let [content, status_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
    if let Some(error) = &state.error {
        render_message(frame, content, error, theme.error);
    } else if state.loading && state.bytes.is_empty() {
        render_message(frame, content, "Loading…", theme.muted);
    } else if state.bytes.is_empty() {
        render_message(frame, content, "(empty file)", theme.muted);
    } else {
        let highlight = state.highlight_range();
        let rows = state.rows.min(usize::from(content.height).max(1));
        let mut lines = Vec::with_capacity(rows);
        for row in 0..rows {
            let row_start = row * HEX_BYTES_PER_ROW;
            if row_start >= state.bytes.len() {
                break;
            }
            let row_bytes =
                &state.bytes[row_start..(row_start + HEX_BYTES_PER_ROW).min(state.bytes.len())];
            let offset = state.offset + row_start as u64;
            let mut spans = vec![
                Span::styled(
                    crate::preview::hex::format_offset(offset),
                    Style::default().fg(theme.muted),
                ),
                Span::raw("  "),
            ];
            for col in 0..HEX_BYTES_PER_ROW {
                let is_match = highlight
                    .is_some_and(|(start, end)| row_start + col >= start && row_start + col < end);
                match row_bytes.get(col) {
                    Some(byte) => {
                        let style = if is_match {
                            Style::default()
                                .fg(theme.on_accent)
                                .bg(theme.warning)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        };
                        spans.push(Span::styled(format!("{byte:02x} "), style));
                    }
                    None => spans.push(Span::raw("   ")),
                }
            }
            spans.push(Span::raw(" │ "));
            for col in 0..HEX_BYTES_PER_ROW {
                let is_match = highlight
                    .is_some_and(|(start, end)| row_start + col >= start && row_start + col < end);
                match row_bytes.get(col) {
                    Some(&byte) => {
                        let ch = if (0x20..=0x7e).contains(&byte) {
                            byte as char
                        } else {
                            '.'
                        };
                        let style = if is_match {
                            Style::default()
                                .fg(theme.on_accent)
                                .bg(theme.warning)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        };
                        spans.push(Span::styled(ch.to_string(), style));
                    }
                    None => spans.push(Span::raw(" ")),
                }
            }
            lines.push(Line::from(spans));
        }
        frame.render_widget(Paragraph::new(Text::from(lines)), content);
    }

    let mut spans = vec![Span::styled(
        format!(" {} ", state.name),
        Style::default().add_modifier(Modifier::BOLD),
    )];
    if state.file_size > 0 {
        let percent = ((state.offset as f64 / state.file_size as f64) * 100.0).min(100.0);
        spans.push(Span::raw(format!(
            "{} / {} ({:.0}%) ",
            state.format_offset(),
            fs::format_size(state.file_size),
            percent
        )));
    }
    if state.loading {
        spans.push(Span::styled(
            "loading… ",
            Style::default().fg(theme.warning),
        ));
    }
    if let Some(input) = &state.search_input {
        spans.push(Span::styled(
            format!("/{input}\u{2588} "),
            Style::default().fg(theme.accent),
        ));
    } else if let Some(search) = &state.search {
        if search.searching {
            spans.push(Span::styled(
                format!("/{} searching… ", search.query),
                Style::default().fg(theme.warning),
            ));
        } else if let Some(message) = &search.message {
            spans.push(Span::styled(
                format!("/{} {message} ", search.query),
                Style::default().fg(theme.warning),
            ));
        } else {
            let location = state
                .highlight
                .map(|offset| format!(" @ {}", crate::preview::hex::format_offset(offset)))
                .unwrap_or_default();
            spans.push(Span::raw(format!("/{}{location} ", search.query)));
        }
    }
    spans.push(Span::styled(
        "j/k scroll · PgUp/PgDn page · / search bytes/text · n next · q close",
        Style::default().fg(theme.muted),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), status_area);
}

/// Archive viewer layout: header, list, optional preview pane, footer.
pub fn archive_layout(area: Rect) -> (Rect, Rect, Option<Rect>, Rect) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);
    if body.width >= 70 {
        let [list_area, preview_area] =
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
                .areas(body);
        (header, list_area, Some(preview_area), footer)
    } else {
        (header, body, None, footer)
    }
}

/// Inner cell area used for archive image previews.
pub fn archive_preview_inner(area: Size) -> Size {
    let rect = Rect::new(0, 0, area.width, area.height);
    match archive_layout(rect).2 {
        Some(preview_area) => {
            let width = preview_area.width.saturating_sub(2).max(1);
            let height = preview_area.height.saturating_sub(2).max(1);
            Size::new(width, height)
        }
        None => Size::new(1, 1),
    }
}

fn render_archive_viewer(frame: &mut Frame, state: &ArchiveViewerState, area: Rect, theme: Theme) {
    let (header, list_area, preview_area, footer) = archive_layout(area);
    let cwd = if state.cwd.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", state.cwd)
    };
    let mut header_spans = vec![
        Span::styled(
            format!(" {} ", state.name),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("[{}] ", state.format),
            Style::default().fg(theme.accent),
        ),
        Span::raw(format!("{cwd} ")),
    ];
    if state.loading {
        header_spans.push(Span::styled(
            "loading… ",
            Style::default().fg(theme.warning),
        ));
    } else if state.truncated {
        header_spans.push(Span::styled(
            "(listing truncated) ",
            Style::default().fg(theme.warning),
        ));
    }
    if state.skipped_unsafe > 0 {
        header_spans.push(Span::styled(
            format!("{} unsafe skipped ", state.skipped_unsafe),
            Style::default().fg(theme.warning),
        ));
    }
    if let Some(status) = &state.status {
        header_spans.push(Span::styled(
            format!("{status} "),
            Style::default().fg(theme.success),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(header_spans)), header);

    if let Some(error) = &state.error {
        render_message(frame, list_area, error, theme.error);
    } else {
        let height = usize::from(list_area.height.max(1));
        let offset = list::visible_offset(state.nodes.len(), Some(state.selected), height);
        let end = (offset + height).min(state.nodes.len());
        let lines: Vec<Line<'static>> = state.nodes[offset..end]
            .iter()
            .enumerate()
            .map(|(row, node)| {
                let index = offset + row;
                let marker = if index == state.selected { "> " } else { "  " };
                let suffix = if node.is_dir {
                    "/"
                } else if node.is_symlink {
                    "@"
                } else {
                    ""
                };
                let size = if node.is_dir {
                    String::new()
                } else {
                    format!("  {}", fs::format_size(node.size))
                };
                let style = if index == state.selected {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else if node.is_dir {
                    Style::default()
                        .fg(theme.directory)
                        .add_modifier(Modifier::BOLD)
                } else if node.is_symlink {
                    Style::default().fg(theme.warning)
                } else {
                    Style::default()
                };
                Line::styled(format!("{marker}{}{suffix}{size}", node.name), style)
            })
            .collect();
        if lines.is_empty() && !state.loading {
            frame.render_widget(
                Paragraph::new(Line::styled("(empty)", Style::default().fg(theme.muted))),
                list_area,
            );
        } else {
            frame.render_widget(Paragraph::new(Text::from(lines)), list_area);
        }
    }

    if let Some(preview_area) = preview_area {
        let block = ratatui::widgets::Block::bordered()
            .border_style(Style::default().fg(theme.border))
            .title("Entry preview");
        let inner = block.inner(preview_area);
        frame.render_widget(block, preview_area);
        if inner.width > 0 && inner.height > 0 {
            match &state.preview {
                PreviewContent::Image(image) => {
                    let resize = Resize::Fit(None);
                    let mut protocol = image.lock_state();
                    if protocol.needs_resize(&resize, inner.into()).is_none() {
                        frame.render_stateful_widget(
                            StatefulImage::<StatefulProtocol>::new().resize(resize),
                            inner,
                            &mut *protocol,
                        );
                    } else {
                        frame.render_widget(
                            Paragraph::new(Line::styled(
                                "Resizing image…",
                                Style::default().fg(theme.muted),
                            )),
                            inner,
                        );
                    }
                }
                content => {
                    let lines = preview::build_lines_with(
                        content,
                        theme,
                        crate::preview::text::MAX_PREVIEW_BYTES,
                    );
                    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
                }
            }
        }
    }

    let footer_spans = vec![
        Span::raw(format!(
            " {}/{} ",
            if state.nodes.is_empty() {
                0
            } else {
                state.selected + 1
            },
            state.nodes.len()
        )),
        Span::styled(
            "j/k move · Enter/l open · h/Backspace up · e extract · q close",
            Style::default().fg(theme.muted),
        ),
    ];
    frame.render_widget(Paragraph::new(Line::from(footer_spans)), footer);
}

fn render_pdf_viewer(frame: &mut Frame, state: &mut PdfViewerState, area: Rect, theme: Theme) {
    let [content, status_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
    if let Some(image) = state.image.as_mut() {
        let resize = Resize::Fit(None);
        if image
            .protocol
            .needs_resize(&resize, content.into())
            .is_none()
        {
            frame.render_stateful_widget(
                StatefulImage::<StatefulProtocol>::new().resize(resize),
                content,
                &mut image.protocol,
            );
        } else {
            render_message(frame, content, "Rendering page…", theme.warning);
        }
    } else if let Some(lines) = &state.text {
        let visible: Vec<Line<'static>> = lines
            .iter()
            .skip(state.text_scroll)
            .take(usize::from(content.height).max(1))
            .cloned()
            .collect();
        frame.render_widget(Paragraph::new(Text::from(visible)), content);
    } else if let Some(metadata) = &state.metadata {
        let lines: Vec<Line<'static>> = metadata
            .iter()
            .map(|line| Line::raw(line.clone()))
            .collect();
        frame.render_widget(Paragraph::new(Text::from(lines)), content);
    } else if let Some(error) = &state.error {
        render_message(frame, content, error, theme.error);
    } else {
        render_message(frame, content, "Loading PDF page…", theme.muted);
    }

    let mut spans = vec![Span::styled(
        format!(" {} ", state.name),
        Style::default().add_modifier(Modifier::BOLD),
    )];
    let pages = if state.page_count == 0 {
        "?".to_string()
    } else {
        state.page_count.to_string()
    };
    spans.push(Span::raw(format!(
        "page {}/{} ",
        state.page.saturating_add(1),
        pages
    )));
    if state.loading {
        spans.push(Span::styled(
            "rendering… ",
            Style::default().fg(theme.warning),
        ));
    }
    if let Some(image) = &state.image {
        let zoom = match state.zoom {
            ZoomMode::Fit => format!("fit ({:.0}%)", image.scale * 100.0),
            ZoomMode::Manual(scale) => format!("{:.0}%", scale * 100.0),
        };
        spans.push(Span::raw(format!(
            "{}x{} │ {zoom} │ rot {}° ",
            image.image_size.0,
            image.image_size.1,
            state.rotation * 90
        )));
    }
    if state.text.is_some() {
        spans.push(Span::styled(
            "[text fallback] ",
            Style::default().fg(theme.accent),
        ));
    }
    if state.metadata.is_some() {
        spans.push(Span::styled(
            "[metadata fallback] ",
            Style::default().fg(theme.accent),
        ));
    }
    if state.text_truncated {
        spans.push(Span::styled(
            "(truncated at preview cap) ",
            Style::default().fg(theme.warning),
        ));
    }
    let hints = if state.image.is_some() {
        "n/p page · +/- zoom · 0 fit · 1 100% · r/R rot · hjkl pan · q close"
    } else {
        "n/p page · j/k scroll · q close"
    };
    spans.push(Span::styled(hints, Style::default().fg(theme.muted)));
    frame.render_widget(Paragraph::new(Line::from(spans)), status_area);
}

fn render_message(frame: &mut Frame, area: Rect, message: &str, color: Color) {
    let paragraph = Paragraph::new(Line::styled(
        message.to_string(),
        Style::default().fg(color),
    ))
    .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, area);
}

fn render_bookmarks_view(frame: &mut Frame, state: &BookmarksViewState, area: Rect, theme: Theme) {
    let [header, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" Bookmarks ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(format!("{} slot(s)", state.entries.len())),
        ])),
        header,
    );

    if state.entries.is_empty() {
        render_message(
            frame,
            body,
            "No bookmarks yet (press m <key> or run :bookmark <key> [path]).",
            theme.muted,
        );
    } else {
        let height = usize::from(body.height);
        let offset = list::visible_offset(state.entries.len(), Some(state.selected), height);
        let end = (offset + height).min(state.entries.len());
        let lines: Vec<Line<'static>> = state.entries[offset..end]
            .iter()
            .enumerate()
            .map(|(row, (slot, path))| {
                let index = offset + row;
                let marker = if index == state.selected { "> " } else { "  " };
                let style = if index == state.selected {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                Line::from(vec![
                    Span::styled(format!("{marker}'{slot}'  "), style),
                    Span::styled(path.display().to_string(), style),
                ])
            })
            .collect();
        frame.render_widget(Paragraph::new(Text::from(lines)), body);
    }

    frame.render_widget(
        Paragraph::new(Line::styled(
            " j/k move · Enter jump · d delete · Esc/q close",
            Style::default().fg(theme.muted),
        )),
        status,
    );
}

fn render_frecency_view(frame: &mut Frame, state: &FrecencyViewState, area: Rect, theme: Theme) {
    let [header, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" Frecency ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("{}\u{2588}", state.query),
                Style::default().fg(theme.accent),
            ),
            Span::raw(format!("  {} match(es)", state.entries.len())),
        ])),
        header,
    );

    if state.entries.is_empty() {
        render_message(
            frame,
            body,
            "No matching directories (enable [history] frecency = true in config.toml).",
            theme.muted,
        );
    } else {
        let height = usize::from(body.height);
        let offset = list::visible_offset(state.entries.len(), Some(state.selected), height);
        let end = (offset + height).min(state.entries.len());
        let lines: Vec<Line<'static>> = state.entries[offset..end]
            .iter()
            .enumerate()
            .map(|(row, (path, score))| {
                let index = offset + row;
                let marker = if index == state.selected { "> " } else { "  " };
                let style = if index == state.selected {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                Line::from(vec![
                    Span::styled(format!("{marker}{score:6.1}  "), style),
                    Span::styled(path.display().to_string(), style),
                ])
            })
            .collect();
        frame.render_widget(Paragraph::new(Text::from(lines)), body);
    }

    frame.render_widget(
        Paragraph::new(Line::styled(
            " Type to filter · Up/Down/Ctrl+j/k move · Enter jump · Ctrl+U clear · Esc close",
            Style::default().fg(theme.muted),
        )),
        status,
    );
}
