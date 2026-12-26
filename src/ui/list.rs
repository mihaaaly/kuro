//! Directory list pane widget with marks, filter highlighting, truncation
//! and explicit scroll indicators.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use lru::LruCache;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};

use crate::fs::FileEntry;
use crate::fs::dir_size::{DirSizeValue, format_compact_size};
use crate::fs::git::GitStatus;
use crate::ui::theme::Theme;

/// Extra decorations rendered alongside a listing.
pub struct ListDecor<'a> {
    pub selected: Option<usize>,
    pub marks: &'a HashSet<PathBuf>,
    pub filter: Option<&'a str>,
    pub statuses: &'a HashMap<PathBuf, GitStatus>,
    pub dir_sizes: Option<&'a LruCache<(PathBuf, i64), DirSizeValue>>,
    pub empty_text: &'a str,
}

/// Deterministic first-visible-row offset for a window of `height` rows
/// centered around the selection. Shared with mouse hit-testing so clicks
/// always match rendered rows.
pub fn visible_offset(len: usize, selected: Option<usize>, height: usize) -> usize {
    if height == 0 || len <= height {
        return 0;
    }
    let selected = selected.unwrap_or(0).min(len.saturating_sub(1));
    selected.saturating_sub(height / 2).min(len - height)
}

/// Number of visible rows inside a bordered pane.
pub fn inner_height(area: Rect) -> usize {
    usize::from(area.height.saturating_sub(2))
}

fn inner_width(area: Rect) -> usize {
    usize::from(area.width.saturating_sub(2))
}

fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn highlight_name(
    name: &str,
    query: Option<&str>,
    base: Style,
    match_color: Color,
) -> Vec<Span<'static>> {
    let Some(query) = query.filter(|query| !query.is_empty()) else {
        return vec![Span::styled(name.to_string(), base)];
    };
    let lower_name = name.to_lowercase();
    let lower_query = query.to_lowercase();
    // Only highlight when lowercasing preserved byte offsets so slicing the
    // original string is always on valid boundaries.
    if lower_name.len() != name.len() || lower_query.is_empty() {
        return vec![Span::styled(name.to_string(), base)];
    }
    let match_style = base.fg(match_color).add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    let mut cursor = 0;
    while let Some(found) = lower_name[cursor..].find(&lower_query) {
        let start = cursor + found;
        let end = start + lower_query.len();
        if start > cursor {
            spans.push(Span::styled(name[cursor..start].to_string(), base));
        }
        spans.push(Span::styled(name[start..end].to_string(), match_style));
        cursor = end;
    }
    if cursor < name.len() {
        spans.push(Span::styled(name[cursor..].to_string(), base));
    }
    if spans.is_empty() {
        spans.push(Span::styled(name.to_string(), base));
    }
    spans
}

/// Renders a bordered directory listing with optional marking, filtering and
/// a highlighted row.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    entries: &[FileEntry],
    decor: &ListDecor,
    theme: Theme,
) {
    let selected = decor.selected;
    let height = inner_height(area);
    let width = inner_width(area);
    let offset = visible_offset(entries.len(), selected, height);
    let end = (offset + height).min(entries.len());

    let indicators = format!(
        "{}{}",
        if offset > 0 { " ↑" } else { "" },
        if end < entries.len() { " ↓" } else { "" }
    );
    let title = truncate_with_ellipsis(
        &format!(
            "{title} [{}-{}/{}]{indicators}",
            range_start(entries.len(), offset, end),
            end,
            entries.len()
        ),
        usize::from(area.width.saturating_sub(2)),
    );
    let block = Block::bordered()
        .border_style(Style::default().fg(theme.border))
        .title(title);

    if entries.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                decor.empty_text.to_string(),
                Style::default().fg(theme.muted),
            ))
            .block(block),
            area,
        );
        return;
    }

    let text_width = width.saturating_sub(4);
    let show_badges = !decor.statuses.is_empty();
    let items: Vec<ListItem> = entries[offset..end]
        .iter()
        .map(|entry| {
            let marked = decor.marks.contains(&entry.path);
            let base_style = if entry.is_dir {
                Style::default()
                    .fg(theme.directory)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let mut spans = vec![Span::styled(
                if marked { "● " } else { "  " }.to_string(),
                Style::default().fg(theme.mark).add_modifier(Modifier::BOLD),
            )];
            if show_badges {
                let (badge, color) = match decor.statuses.get(&entry.path) {
                    Some(status) => (
                        status.symbol(),
                        match status {
                            GitStatus::Modified => theme.warning,
                            GitStatus::Added => theme.success,
                            GitStatus::Untracked => theme.accent,
                            GitStatus::Conflicted => theme.error,
                        },
                    ),
                    None => (' ', theme.muted),
                };
                spans.push(Span::styled(
                    format!("{badge} "),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ));
            }
            let size_col_width = if decor.dir_sizes.is_some() && text_width > 12 {
                8
            } else {
                0
            };
            let name_width =
                text_width.saturating_sub(1 + if show_badges { 2 } else { 0 } + size_col_width);
            let name = truncate_with_ellipsis(&entry.name, name_width);
            let rendered_name_len = name.chars().count() + usize::from(entry.is_dir);
            spans.extend(highlight_name(
                &name,
                decor.filter,
                base_style,
                theme.match_highlight,
            ));
            if entry.is_dir {
                spans.push(Span::styled("/".to_string(), base_style));
            }
            if let Some(cache) = decor.dir_sizes
                && size_col_width > 0
            {
                let size_text = if entry.is_dir {
                    match cache.peek(&(entry.path.clone(), entry.mtime)) {
                        Some(value) => format_compact_size(value.bytes, value.partial),
                        None => "…".to_string(),
                    }
                } else {
                    format_compact_size(entry.size, false)
                };
                let pad = name_width.saturating_sub(rendered_name_len) + 1;
                spans.push(Span::raw(" ".repeat(pad)));
                spans.push(Span::styled(
                    format!("{size_text:>7}"),
                    Style::default().fg(theme.muted),
                ));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    let visible_selected = selected
        .filter(|selected| *selected >= offset && *selected < end)
        .map(|selected| selected - offset);
    let mut state = ListState::default().with_selected(visible_selected);
    frame.render_stateful_widget(list, area, &mut state);
}

fn range_start(len: usize, offset: usize, end: usize) -> usize {
    if len == 0 || end <= offset {
        0
    } else {
        offset + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_long_names_with_ellipsis() {
        assert_eq!(truncate_with_ellipsis("short", 10), "short");
        assert_eq!(truncate_with_ellipsis("a_very_long_name", 6), "a_ver…");
        assert_eq!(truncate_with_ellipsis("abc", 1), "…");
    }

    #[test]
    fn window_offset_keeps_selection_visible() {
        assert_eq!(visible_offset(10, Some(0), 5), 0);
        assert_eq!(visible_offset(10, Some(9), 5), 5);
        assert_eq!(visible_offset(10, Some(5), 5), 3);
        assert_eq!(visible_offset(3, Some(2), 5), 0);
    }

    #[test]
    fn highlights_case_insensitive_matches() {
        let spans = highlight_name(
            "Report-final.TXT",
            Some("final"),
            Style::default(),
            Color::Yellow,
        );
        let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, "Report-final.TXT");
        assert!(spans.iter().any(|span| {
            span.content.as_ref() == "final" && span.style.fg == Some(Color::Yellow)
        }));
    }
}
