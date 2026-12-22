//! Preview pane. Milestone 1 renders a metadata placeholder; asynchronous
//! content previews arrive in later milestones.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Paragraph};

use crate::app::AppState;
use crate::fs;

/// Renders the placeholder preview pane for the currently selected entry.
pub fn render(frame: &mut Frame, area: Rect, app: &AppState) {
    let block = Block::bordered().title("Preview");
    let Some(entry) = app.selected_entry() else {
        let text = Text::from(vec![Line::styled(
            "No selection",
            Style::default().fg(Color::DarkGray),
        )]);
        frame.render_widget(Paragraph::new(text).block(block), area);
        return;
    };

    let kind = if entry.is_dir { "Directory" } else { "File" };
    let size = if entry.is_dir {
        "-".to_string()
    } else {
        fs::format_size(entry.size)
    };
    let lines = vec![
        Line::styled(
            entry.name.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Line::raw(""),
        Line::raw(format!("Type: {kind}")),
        Line::raw(format!("Size: {size}")),
        Line::raw(format!("Permissions: {}", entry.permissions_string())),
        Line::raw(format!("Path: {}", entry.path.display())),
        Line::raw(""),
        Line::styled(
            "Content previews arrive in milestone 2.",
            Style::default().fg(Color::DarkGray),
        ),
    ];
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), area);
}
