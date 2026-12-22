//! 3-column layout, list panes, preview placeholder, and status bar.

pub mod list;
pub mod modal;
pub mod preview;
pub mod viewer;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::AppState;
use crate::fs;

/// Splits a terminal area into the three columns plus the status bar.
fn split_areas(area: Rect) -> (Rect, Rect, Rect, Rect) {
    let [main_area, status_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
    let [parent_area, current_area, preview_area] = Layout::horizontal([
        Constraint::Percentage(25),
        Constraint::Percentage(35),
        Constraint::Percentage(40),
    ])
    .areas(main_area);
    (parent_area, current_area, preview_area, status_area)
}

/// Area inside the preview pane's borders, used to size image previews.
pub fn preview_inner_area(terminal_area: Rect) -> Rect {
    let (_, _, preview_area, _) = split_areas(terminal_area);
    let x = preview_area.x.saturating_add(1);
    let y = preview_area.y.saturating_add(1);
    let width = preview_area.width.saturating_sub(2);
    let height = preview_area.height.saturating_sub(2);
    Rect::new(x, y, width, height)
}

/// Renders the full application frame: either the 3-column browse view or
/// the top fullscreen view, with any modal overlay on top.
pub fn render(frame: &mut Frame, app: &mut AppState) {
    if app.is_browsing() {
        render_browse(frame, app);
    } else {
        viewer::render(frame, app);
    }
    if let Some(modal) = &app.modal {
        modal::render(frame, modal);
    }
}

fn render_browse(frame: &mut Frame, app: &AppState) {
    let (parent_area, current_area, preview_area, status_area) = split_areas(frame.area());

    list::render(
        frame,
        parent_area,
        "Parent",
        &app.parent_entries,
        app.parent_selected(),
    );
    let current_selected = if app.entries.is_empty() {
        None
    } else {
        Some(app.selected)
    };
    list::render(
        frame,
        current_area,
        "Current",
        &app.entries,
        current_selected,
    );
    preview::render(frame, preview_area, app);
    render_status_bar(frame, status_area, app);
}

fn render_status_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let mut spans = Vec::new();
    if let Some(error) = &app.status_error {
        spans.push(Span::styled(
            format!(" {error} "),
            Style::default().fg(Color::White).bg(Color::Red),
        ));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(
        app.cwd.display().to_string(),
        Style::default().add_modifier(Modifier::BOLD),
    ));

    if let Some(entry) = app.selected_entry() {
        spans.push(Span::raw(" │ "));
        let kind = if entry.is_dir { "dir" } else { "file" };
        spans.push(Span::raw(format!("{kind} ")));
        spans.push(Span::raw(entry.permissions_string()));
        if !entry.is_dir {
            spans.push(Span::raw(" "));
            spans.push(Span::raw(fs::format_size(entry.size)));
        }
    }

    if let Some(clipboard) = &app.clipboard {
        let name = clipboard
            .path()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| clipboard.path().display().to_string());
        spans.push(Span::raw(format!(" │ [{}: {name}]", clipboard.label())));
    }
    if app.show_hidden {
        spans.push(Span::raw(" │ [hidden]"));
    }
    if !app.entries.is_empty() {
        spans.push(Span::raw(format!(
            " │ {}/{}",
            app.selected + 1,
            app.entries.len()
        )));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}
