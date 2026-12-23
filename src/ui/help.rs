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
    (
        "Content search (g)",
        "plain text or re:<regex> · Space mark · n/N next · Enter open:line · Esc cancel",
    ),
    (
        "Command mode",
        "cd tabnew mkdir touch sort filter theme open select root trash list shell q/quit",
    ),
    (
        "Modals/inputs",
        "Enter confirm · Tab complete · ↑/↓ history · Esc cancel · Ctrl+U clear",
    ),
];

/// Total content lines rendered inside the help overlay (excluding the pinned footer).
pub fn total_lines(binding_count: usize) -> usize {
    binding_count + VIEWER_NOTES.len()
}

/// Renders the scrollable keybinding overlay centered on the screen. `bindings`
/// comes from [`crate::config::KeyMap::help_entries`] so remapped keys are shown.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    bindings: &[(String, String)],
    scroll: usize,
    theme: Theme,
) {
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
    let mut lines = Vec::with_capacity(bindings.len() + VIEWER_NOTES.len());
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

    let inner_height = usize::from(rect.height.saturating_sub(2));
    let total = lines.len();
    let list_height = inner_height.saturating_sub(1);
    let max_scroll = total.saturating_sub(list_height);
    let offset = scroll.min(max_scroll);
    let end = (offset + list_height).min(total);

    let mut visible: Vec<Line<'static>> = if list_height > 0 {
        lines.into_iter().skip(offset).take(list_height).collect()
    } else {
        Vec::new()
    };
    if inner_height > 0 {
        visible.push(Line::styled(
            " j/k scroll · g/G top/bottom · q / Esc / ? close",
            Style::default().fg(theme.muted),
        ));
    }

    let mut title = if total > list_height && list_height > 0 {
        format!("Help — keybindings [{}-{end}/{total}]", offset + 1)
    } else {
        "Help — keybindings".to_string()
    };
    if offset > 0 {
        title.push_str(" ↑");
    }
    if end < total {
        title.push_str(" ↓");
    }

    let block = Block::bordered()
        .border_style(Style::default().fg(theme.border))
        .title(title);
    frame.render_widget(Paragraph::new(Text::from(visible)).block(block), rect);
}
