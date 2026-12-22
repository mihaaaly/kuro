//! Directory list pane widget.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};

use crate::fs::FileEntry;

/// Renders a bordered directory listing with an optional highlighted row.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    entries: &[FileEntry],
    selected: Option<usize>,
) {
    let block = Block::bordered().title(title.to_string());
    if entries.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "(empty)",
                Style::default().fg(Color::DarkGray),
            ))
            .block(block),
            area,
        );
        return;
    }

    let items: Vec<ListItem> = entries
        .iter()
        .map(|entry| {
            let (suffix, style) = if entry.is_dir {
                (
                    "/",
                    Style::default()
                        .fg(Color::Blue)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                ("", Style::default())
            };
            let label = format!("{}{}", entry.name, suffix);
            ListItem::new(Line::from(Span::styled(label, style)))
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    let mut state = ListState::default().with_selected(selected);
    frame.render_stateful_widget(list, area, &mut state);
}
