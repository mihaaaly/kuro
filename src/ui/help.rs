//! Keybinding help overlay.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

/// Static keybinding reference shown by `?`. Remains the single source of
/// truth until the configurable keymap arrives in Milestone 10.
pub const KEYBINDINGS: &[(&str, &str)] = &[
    ("j/k, ↓/↑", "move selection"),
    ("h/l, ←/→", "parent / enter directory"),
    ("Enter", "open file or enter directory"),
    ("g/G", "first / last entry"),
    ("Space", "toggle mark"),
    ("V", "range-select marks"),
    ("A / I / C", "mark all / invert / clear marks"),
    ("/", "filter current directory"),
    ("n/N", "next / previous match"),
    ("f", "recursive filename search"),
    (":", "command (:cd <path>, :path)"),
    ("~", "jump to home directory"),
    ("t / w", "new tab / close tab"),
    ("Tab / S-Tab", "cycle tabs"),
    ("[ / ]", "history back / forward"),
    ("Alt+←/→", "history back / forward"),
    ("s / S / o", "sort key / reverse / dirs-first"),
    ("a / r", "new file or dir / rename"),
    ("y / d / p", "copy / cut / paste (marks aware)"),
    ("c", "duplicate marked/selected entry"),
    ("D / Shift+D", "move to trash / permanent delete"),
    ("u / U", "undo / redo journal"),
    ("B", "batch rename marked entries (live preview)"),
    ("P", "change permissions (octal chmod)"),
    ("L", "create symbolic link"),
    ("T", "touch selected entry"),
    (
        "Y / Alt+Y",
        "copy path / filename to terminal clipboard (OSC 52)",
    ),
    (".", "toggle hidden files"),
    ("Ctrl+d/u", "scroll preview"),
    ("M", "toggle mouse capture"),
    ("?", "this help"),
    ("q / Ctrl+C", "quit"),
];

/// Renders the keybinding overlay centered on the screen.
pub fn render(frame: &mut Frame, area: Rect) {
    let width = area.width.saturating_sub(4).clamp(1, 76);
    let height = area.height.saturating_sub(2).clamp(3, 30);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width.min(area.width),
        height.min(area.height),
    );
    frame.render_widget(Clear, rect);

    let key_width = KEYBINDINGS
        .iter()
        .map(|(keys, _)| keys.len())
        .max()
        .unwrap_or(0)
        .max(10);
    let mut lines = Vec::new();
    for (keys, description) in KEYBINDINGS {
        lines.push(Line::from(vec![
            ratatui::text::Span::styled(
                format!(" {keys:<key_width$}  "),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            ratatui::text::Span::raw(*description),
        ]));
    }
    lines.push(Line::styled(
        " Press any key to close",
        Style::default().fg(Color::DarkGray),
    ));

    let block = Block::bordered().title("Help — keybindings");
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), rect);
}
