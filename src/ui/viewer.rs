//! Fullscreen image viewer and read-only text pager rendering.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, ResizeEncodeRender, StatefulImage};

use crate::app::AppState;
use crate::preview::image::ZoomMode;
use crate::viewer::{ImageViewerState, PagerState, View};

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
    let Some(view) = app.views.last_mut() else {
        return;
    };
    match view {
        View::Browse => {}
        View::ImageViewer(state) => render_image_viewer(frame, state, area),
        View::Pager(state) => render_pager(frame, state, area),
    }
}

fn render_image_viewer(frame: &mut Frame, state: &mut ImageViewerState, area: Rect) {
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
            render_message(frame, image_area, "Rendering image…", Color::Yellow);
        }
    } else if let Some(error) = &state.error {
        render_message(frame, image_area, error, Color::Red);
    } else {
        render_message(frame, image_area, "Loading image…", Color::DarkGray);
    }

    render_image_status(frame, status_area, state);
}

fn render_image_status(frame: &mut Frame, area: Rect, state: &ImageViewerState) {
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
            Style::default().fg(Color::Yellow),
        ));
    }
    if let Some(error) = &state.error {
        spans.push(Span::styled(
            format!("{error} "),
            Style::default().fg(Color::Red),
        ));
    }
    if let Some(image) = &state.image {
        let zoom = match state.zoom {
            ZoomMode::Fit => format!("fit ({:.0}%)", image.scale * 100.0),
            ZoomMode::Manual(scale) => format!("{:.0}%", scale * 100.0),
        };
        spans.push(Span::raw(format!(
            "{}x{} │ {zoom} │ rot {}° │ {}/{} ",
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
        "+/- zoom · 0 fit · 1 100% · r/R rot · hjkl pan · n/p img · q close",
        Style::default().fg(Color::DarkGray),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_pager(frame: &mut Frame, state: &PagerState, area: Rect) {
    let [content, status_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);

    if state.loading {
        render_message(frame, content, "Loading…", Color::DarkGray);
    } else if let Some(error) = &state.error {
        render_message(frame, content, error, Color::Red);
    } else {
        let visible: Vec<Line<'static>> =
            state.lines.iter().skip(state.scroll_y).cloned().collect();
        let paragraph = Paragraph::new(Text::from(visible)).scroll((0, state.scroll_x));
        frame.render_widget(paragraph, content);
    }

    let mut spans = vec![Span::styled(
        format!(" {} ", state.name),
        Style::default().add_modifier(Modifier::BOLD),
    )];
    if state.loading {
        spans.push(Span::styled(
            "loading… ",
            Style::default().fg(Color::Yellow),
        ));
    } else if state.error.is_none() {
        let total = state.line_count();
        let first = if total == 0 { 0 } else { state.scroll_y + 1 };
        spans.push(Span::raw(format!("{first}/{total} ")));
        if state.truncated {
            spans.push(Span::styled(
                "(64 KB cap) ",
                Style::default().fg(Color::Yellow),
            ));
        }
    }
    if let Some(input) = &state.search_input {
        spans.push(Span::styled(
            format!("/{input}\u{2588} "),
            Style::default().fg(Color::Cyan),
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
        "j/k scroll · h/l horiz · / search · n/N match · q close",
        Style::default().fg(Color::DarkGray),
    ));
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
