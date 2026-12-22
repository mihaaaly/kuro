//! Lightweight input and confirmation modal overlays.

use std::path::PathBuf;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

/// What an input modal is collecting text for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputPurpose {
    /// Create a file, or a directory when the name ends with `/`.
    NewEntry,
    /// Rename an existing entry within its parent directory.
    Rename { target: PathBuf, old_name: String },
}

/// Active modal overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    Input {
        purpose: InputPurpose,
        value: String,
    },
    ConfirmDelete {
        path: PathBuf,
        name: String,
        is_dir: bool,
    },
}

/// Renders the active modal centered over the main UI.
pub fn render(frame: &mut Frame, modal: &ModalState) {
    let area = frame.area();
    let height = match modal {
        ModalState::Input { .. } => 6,
        ModalState::ConfirmDelete { is_dir, .. } => {
            if *is_dir {
                7
            } else {
                6
            }
        }
    };
    let width = area.width.saturating_sub(4).clamp(1, 64);
    let rect = centered_rect(area, width, height.min(area.height));
    frame.render_widget(Clear, rect);

    let (title, lines) = match modal {
        ModalState::Input { purpose, value } => match purpose {
            InputPurpose::NewEntry => (
                "New entry",
                vec![
                    Line::raw("Name (end with / for a directory):"),
                    Line::styled(
                        format!("{value}\u{2588}"),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Line::styled(
                        "Enter confirm · Esc cancel",
                        Style::default().fg(Color::DarkGray),
                    ),
                ],
            ),
            InputPurpose::Rename { old_name, .. } => (
                "Rename",
                vec![
                    Line::raw(format!("Rename '{old_name}' to:")),
                    Line::styled(
                        format!("{value}\u{2588}"),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Line::styled(
                        "Enter confirm · Esc cancel · Ctrl+U clear",
                        Style::default().fg(Color::DarkGray),
                    ),
                ],
            ),
        },
        ModalState::ConfirmDelete { name, is_dir, .. } => {
            let kind = if *is_dir { "directory" } else { "file" };
            let mut lines = vec![
                Line::styled(
                    format!("Delete {kind} '{name}'?"),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Line::styled(
                    "y confirm · n / Esc cancel",
                    Style::default().fg(Color::DarkGray),
                ),
            ];
            if *is_dir {
                lines.insert(
                    1,
                    Line::styled(
                        "All contents will be removed recursively.",
                        Style::default().fg(Color::Yellow),
                    ),
                );
            }
            ("Confirm delete", lines)
        }
    };

    let block = Block::bordered().title(title);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), rect);
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width.min(area.width), height.min(area.height))
}
