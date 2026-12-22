//! Keybinding help overlay generated from the active keymap.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::ui::theme::Theme;

/// Static notes for fullscreen viewers whose keys are context-specific.
const VIEWER_NOTES: &[(&str, &str)] = &[
    ("Pager: # / w / n/N", "line numbers / wrap / search matches"),
    (
        "Image viewer",
        "+/- zoom · 0/1 · r/R rot · ,/. GIF frame · i info",
    ),
    (
        "Hex/Archive/PDF",
        "q close · n/p page · e extract archive entry",
    ),
    ("Modals/inputs", "Enter confirm · Esc cancel · Ctrl+U clear"),
];

/// Renders the keybinding overlay centered on the screen. `bindings` comes
/// from [`crate::config::KeyMap::help_entries`] so remapped keys are shown.
pub fn render(frame: &mut Frame, area: Rect, bindings: &[(String, String)], theme: Theme) {
    let width = area.width.saturating_sub(4).clamp(1, 78);
    let height = area.height.saturating_sub(2).clamp(3, 34);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width.min(area.width),
        height.min(area.height),
    );
    frame.render_widget(Clear, rect);

    let key_width = bindings
        .iter()
        .map(|(keys, _)| keys.chars().count())
        .max()
        .unwrap_or(0)
        .max(12);
    let mut lines = Vec::new();
    for (keys, description) in bindings {
        lines.push(Line::from(vec![
            ratatui::text::Span::styled(
                format!(" {keys:<key_width$}  "),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            ratatui::text::Span::raw(description.clone()),
        ]));
    }
    for (keys, description) in VIEWER_NOTES {
        lines.push(Line::from(vec![
            ratatui::text::Span::styled(
                format!(" {keys:<key_width$}  "),
                Style::default()
                    .fg(theme.directory)
                    .add_modifier(Modifier::BOLD),
            ),
            ratatui::text::Span::raw(*description),
        ]));
    }
    lines.push(Line::styled(
        " Press any key to close",
        Style::default().fg(theme.muted),
    ));

    let block = Block::bordered()
        .border_style(Style::default().fg(theme.border))
        .title("Help — keybindings");
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), rect);
}
