//! Lightweight input, confirmation, and metadata modal overlays.

use std::path::PathBuf;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::fs;
use crate::preview::MetadataInfo;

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
    ConfirmRun {
        path: PathBuf,
        name: String,
    },
    Metadata {
        info: MetadataInfo,
        note: String,
    },
}

/// Renders the active modal centered over the main UI.
pub fn render(frame: &mut Frame, modal: &ModalState) {
    let area = frame.area();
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
        ModalState::ConfirmRun { name, .. } => (
            "Run executable",
            vec![
                Line::styled(
                    format!("Run executable '{name}' in the terminal?"),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Line::styled(
                    "The TUI will be suspended while it runs.",
                    Style::default().fg(Color::Yellow),
                ),
                Line::styled(
                    "y confirm · n / Esc cancel",
                    Style::default().fg(Color::DarkGray),
                ),
            ],
        ),
        ModalState::Metadata { info, note } => {
            let size = if info.is_dir {
                "-".to_string()
            } else {
                fs::format_size(info.size)
            };
            (
                "File details",
                vec![
                    Line::styled(
                        info.name.clone(),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Line::raw(""),
                    Line::raw(format!("Type: {}", info.kind)),
                    Line::raw(format!("Size: {size}")),
                    Line::raw(format!(
                        "Permissions: {}",
                        fs::format_permissions(info.mode)
                    )),
                    Line::raw(format!("Path: {}", info.path.display())),
                    Line::raw(""),
                    Line::styled(note.clone(), Style::default().fg(Color::Yellow)),
                    Line::styled(
                        "Esc / q / Enter close",
                        Style::default().fg(Color::DarkGray),
                    ),
                ],
            )
        }
    };

    let height = lines.len().saturating_add(2).min(usize::from(area.height));
    let height = u16::try_from(height).unwrap_or(area.height);
    let width = area.width.saturating_sub(4).clamp(1, 64);
    let rect = centered_rect(area, width, height.min(area.height));
    frame.render_widget(Clear, rect);

    let block = Block::bordered().title(title);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), rect);
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width.min(area.width), height.min(area.height))
}
