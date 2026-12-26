//! Input, confirmation, conflict, permissions, symlink, batch-rename, and
//! metadata modal overlays.

use std::collections::HashSet;
use std::path::PathBuf;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::fs;
use crate::preview::MetadataInfo;
use crate::ui::theme::Theme;

/// What an input modal is collecting text for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputPurpose {
    /// Create a file, or a directory when the name ends with `/`.
    NewEntry,
    /// Rename an existing entry within its parent directory.
    Rename { target: PathBuf, old_name: String },
    /// Command-line style jump such as `cd <path>` / `path <path>`.
    Command,
    /// Recursive filename search query.
    SearchQuery,
    /// Recursive file content search query.
    ContentSearchQuery,
}

/// Which field of the two-field symlink modal is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymlinkFocus {
    Target,
    Name,
}

/// Active modal overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    Input {
        purpose: InputPurpose,
        value: String,
    },
    ConfirmDelete {
        paths: Vec<PathBuf>,
        label: String,
        has_dir: bool,
        permanent: bool,
    },
    ConfirmRun {
        path: PathBuf,
        name: String,
    },
    Metadata {
        info: MetadataInfo,
        note: String,
    },
    Conflict {
        source: PathBuf,
        dest: PathBuf,
    },
    Permissions {
        path: PathBuf,
        name: String,
        value: String,
        error: Option<String>,
    },
    Symlink {
        target: String,
        name: String,
        focus: SymlinkFocus,
    },
    BatchRename {
        expression: String,
        preview: Vec<String>,
        error: Option<String>,
        renames: Vec<(PathBuf, PathBuf)>,
        sources: Vec<(PathBuf, String)>,
        existing: HashSet<String>,
        editor_mode: bool,
    },
}

/// Renders the active modal centered over the main UI.
pub fn render(frame: &mut Frame, modal: &ModalState, theme: Theme, completions: &[String]) {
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
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Line::styled(
                        "Enter confirm · Esc cancel",
                        Style::default().fg(theme.muted),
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
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Line::styled(
                        "Enter confirm · Esc cancel · Ctrl+U clear",
                        Style::default().fg(theme.muted),
                    ),
                ],
            ),
            InputPurpose::Command => {
                let mut lines = vec![
                    Line::raw("cd <path> · tabnew [path] · mkdir <name> · touch <name>"),
                    Line::raw("sort <key> [reverse] · filter <pattern> · theme <name>"),
                    Line::raw("open <path> · select <path> · root · trash list · shell <cmd>"),
                    Line::raw("q · quit"),
                    Line::styled(
                        format!(":{value}\u{2588}"),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                ];
                if !completions.is_empty() {
                    let shown = completions
                        .iter()
                        .take(5)
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join("  ");
                    let suffix = if completions.len() > 5 {
                        format!("  … +{}", completions.len() - 5)
                    } else {
                        String::new()
                    };
                    lines.push(Line::styled(
                        format!("Completions: {shown}{suffix}"),
                        Style::default().fg(theme.muted),
                    ));
                }
                lines.push(Line::styled(
                    "Enter confirm · Tab complete · ↑/↓ history · Esc cancel · Ctrl+U clear",
                    Style::default().fg(theme.muted),
                ));
                ("Command", lines)
            }
            InputPurpose::SearchQuery => (
                "Recursive search",
                vec![
                    Line::raw("Filename contains:"),
                    Line::styled(
                        format!("{value}\u{2588}"),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Line::styled(
                        "Enter search · Esc cancel",
                        Style::default().fg(theme.muted),
                    ),
                ],
            ),
            InputPurpose::ContentSearchQuery => (
                "Content search",
                vec![
                    Line::raw("Text to find (prefix re: for regex):"),
                    Line::styled(
                        format!("{value}\u{2588}"),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Line::styled(
                        "Enter search · Esc cancel · Ctrl+U clear",
                        Style::default().fg(theme.muted),
                    ),
                ],
            ),
        },
        ModalState::ConfirmDelete {
            paths,
            label,
            has_dir,
            permanent,
        } => {
            let kind = if *has_dir { "directory" } else { "file" };
            let target = if paths.len() == 1 {
                format!("{kind} '{label}'")
            } else {
                format!("{} items", paths.len())
            };
            let action = if *permanent {
                format!("Permanently delete {target}?")
            } else {
                format!("Move {target} to trash?")
            };
            let mut lines = vec![
                Line::styled(
                    action,
                    Style::default()
                        .fg(if *permanent {
                            theme.error
                        } else {
                            Color::Reset
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Line::styled(
                    "y confirm · n / Esc cancel",
                    Style::default().fg(theme.muted),
                ),
            ];
            if *has_dir {
                lines.insert(
                    1,
                    Line::styled(
                        if *permanent {
                            "All contents will be removed permanently."
                        } else {
                            "All contents move to trash recursively."
                        },
                        Style::default().fg(theme.warning),
                    ),
                );
            }
            (
                if *permanent {
                    "Confirm permanent delete"
                } else {
                    "Confirm trash"
                },
                lines,
            )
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
                    Style::default().fg(theme.warning),
                ),
                Line::styled(
                    "y confirm · n / Esc cancel",
                    Style::default().fg(theme.muted),
                ),
            ],
        ),
        ModalState::Metadata { info, note } => {
            let size = if info.is_dir {
                "-".to_string()
            } else {
                fs::format_size(info.size)
            };
            let mut lines = vec![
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
            ];
            lines
                .extend(note.lines().map(|line| {
                    Line::styled(line.to_string(), Style::default().fg(theme.warning))
                }));
            lines.push(Line::styled(
                "Esc / q / Enter close",
                Style::default().fg(theme.muted),
            ));
            ("File details", lines)
        }
        ModalState::Conflict { source, dest } => (
            "Destination already exists",
            vec![
                Line::raw(format!("Source: {}", source.display())),
                Line::styled(
                    format!("Destination: {}", dest.display()),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                ),
                Line::raw(""),
                Line::raw("s skip · o overwrite · r rename"),
                Line::raw("S skip all · O overwrite all · R rename all"),
                Line::styled("Esc cancel operation", Style::default().fg(theme.muted)),
            ],
        ),
        ModalState::Permissions {
            name, value, error, ..
        } => {
            let parsed = u32::from_str_radix(value.trim(), 8).ok();
            let mut lines = vec![
                Line::styled(
                    format!("Permissions for '{name}'"),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Line::raw(format!("Mode (octal): {value}\u{2588}")),
            ];
            if let Some(mode) = parsed {
                lines.push(Line::styled(
                    format!("Preview: {} ({:04o})", fs::format_permissions(mode), mode),
                    Style::default().fg(theme.accent),
                ));
            }
            if let Some(error) = error {
                lines.push(Line::styled(
                    error.clone(),
                    Style::default().fg(theme.error),
                ));
            }
            lines.push(Line::styled(
                "Enter apply · Esc cancel",
                Style::default().fg(theme.muted),
            ));
            ("Change permissions", lines)
        }
        ModalState::Symlink {
            target,
            name,
            focus,
        } => {
            let field_style = |active: bool, value: &str| {
                if active {
                    Line::styled(
                        format!("{value}\u{2588}"),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Line::raw(value.to_string())
                }
            };
            (
                "Create symlink",
                vec![
                    Line::raw("Target (path the link points to):"),
                    field_style(*focus == SymlinkFocus::Target, target),
                    Line::raw("Link name (created in current directory):"),
                    field_style(*focus == SymlinkFocus::Name, name),
                    Line::styled(
                        "Tab switch field · Enter create · Esc cancel",
                        Style::default().fg(theme.muted),
                    ),
                ],
            )
        }
        ModalState::BatchRename {
            expression,
            preview,
            error,
            editor_mode,
            ..
        } => {
            let mut lines = if *editor_mode {
                vec![Line::raw("Planned renames from $EDITOR:"), Line::raw("")]
            } else {
                vec![
                    Line::raw("Template ({name} {stem} {ext} {n}) or s/pattern/replacement/:"),
                    Line::styled(
                        format!("{expression}\u{2588}"),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Line::raw(""),
                ]
            };
            if let Some(error) = error {
                lines.push(Line::styled(
                    error.clone(),
                    Style::default().fg(theme.error),
                ));
            } else if preview.is_empty() {
                lines.push(Line::styled(
                    "(no changes yet)",
                    Style::default().fg(theme.muted),
                ));
            } else {
                for line in preview {
                    lines.push(Line::raw(line.clone()));
                }
            }
            lines.push(Line::styled(
                if *editor_mode {
                    "Enter apply · Esc cancel"
                } else {
                    "Enter apply · Esc cancel · Ctrl+U clear"
                },
                Style::default().fg(theme.muted),
            ));
            let title = if *editor_mode {
                "Bulk rename ($EDITOR)"
            } else {
                "Batch rename (marked entries)"
            };
            (title, lines)
        }
    };

    let height = lines.len().saturating_add(2).min(usize::from(area.height));
    let height = u16::try_from(height).unwrap_or(area.height);
    let width = area.width.saturating_sub(4).clamp(1, 78);
    let rect = centered_rect(area, width, height.min(area.height));
    frame.render_widget(Clear, rect);

    let block = Block::bordered()
        .border_style(Style::default().fg(theme.border))
        .title(title);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), rect);
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width.min(area.width), height.min(area.height))
}
