//! Preview pane renderer. All content is pre-computed on the worker thread;
//! this only maps `PreviewContent` to lines and applies scrolling.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Paragraph};
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, ResizeEncodeRender, StatefulImage};

use crate::app::AppState;
use crate::fs;
use crate::preview::image::ImagePreview;
use crate::preview::text::MAX_PREVIEW_BYTES;
use crate::preview::{MetadataInfo, PreviewContent};
use crate::ui::theme::Theme;

/// Renders the preview pane for the currently selected entry.
pub fn render(frame: &mut Frame, area: Rect, app: &AppState) {
    let tab = app.tab();
    if let PreviewContent::Image(image) = &tab.preview {
        render_image(frame, area, image, app.theme);
        return;
    }

    let inner_height = usize::from(area.height.saturating_sub(2)).max(1);
    let (total, scroll, end, visible) = match &tab.preview {
        PreviewContent::Text { lines, truncated } => {
            let total = lines.len() + usize::from(*truncated);
            let max_scroll = total.saturating_sub(inner_height);
            let scroll = usize::from(tab.preview_scroll).min(max_scroll);
            let end = (scroll + inner_height).min(total);
            let mut visible = Vec::with_capacity(end.saturating_sub(scroll));
            let text_end = end.min(lines.len());
            if scroll < text_end {
                visible.extend(lines[scroll..text_end].iter().cloned());
            }
            if *truncated && end > lines.len() {
                visible.push(Line::styled(
                    format!(
                        "(truncated at {})",
                        fs::format_size(app.preview_text_cap as u64)
                    ),
                    Style::default().fg(app.theme.muted),
                ));
            }
            (total, scroll, end, visible)
        }
        other => {
            let all_lines = build_lines_with(other, app.theme, app.preview_text_cap);
            let total = all_lines.len();
            let max_scroll = total.saturating_sub(inner_height);
            let scroll = usize::from(tab.preview_scroll).min(max_scroll);
            let end = (scroll + inner_height).min(total);
            let visible: Vec<Line<'static>> = all_lines
                .into_iter()
                .skip(scroll)
                .take(inner_height)
                .collect();
            (total, scroll, end, visible)
        }
    };
    let mut title = if total == 0 {
        "Preview".to_string()
    } else {
        format!("Preview {}-{}/{total}", scroll + 1, end)
    };
    if scroll > 0 {
        title.push_str(" ↑");
    }
    if end < total {
        title.push_str(" ↓");
    }
    let block = Block::bordered()
        .border_style(Style::default().fg(app.theme.border))
        .title(title);

    frame.render_widget(Paragraph::new(Text::from(visible)).block(block), area);
}

fn dim(text: impl Into<String>, theme: Theme) -> Line<'static> {
    Line::styled(text.into(), Style::default().fg(theme.muted))
}

fn render_image(frame: &mut Frame, area: Rect, image: &ImagePreview, theme: Theme) {
    let block = Block::bordered()
        .border_style(Style::default().fg(theme.border))
        .title("Preview [image]");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // The image was pre-resized and encoded on the worker thread for this
    // exact pane size. Guard against blocking the UI thread if it is stale.
    let resize = Resize::Fit(None);
    let mut state = image.lock_state();
    if state.needs_resize(&resize, inner.into()).is_none() {
        frame.render_stateful_widget(
            StatefulImage::<StatefulProtocol>::new().resize(resize),
            inner,
            &mut *state,
        );
    } else {
        frame.render_widget(Paragraph::new(dim("Resizing image…", theme)), inner);
    }
}

#[allow(dead_code)]
pub fn build_lines(content: &PreviewContent) -> Vec<Line<'static>> {
    build_lines_with(content, Theme::default(), MAX_PREVIEW_BYTES)
}

/// Builds preview lines with the active theme and configured text cap.
pub fn build_lines_with(
    content: &PreviewContent,
    theme: Theme,
    text_cap: usize,
) -> Vec<Line<'static>> {
    let dim_style = Style::default().fg(theme.muted);
    match content {
        PreviewContent::Empty => vec![Line::styled("No selection", dim_style)],
        PreviewContent::Loading => vec![Line::styled("Loading…", dim_style)],
        PreviewContent::Error(message) => {
            vec![Line::styled(
                message.clone(),
                Style::default().fg(theme.error),
            )]
        }
        PreviewContent::Metadata(info) => metadata_lines(info),
        PreviewContent::Image(_) => vec![Line::styled("Image preview", dim_style)],
        PreviewContent::Directory { entries, truncated } => {
            let mut lines = Vec::with_capacity(entries.len() + usize::from(*truncated));
            if entries.is_empty() {
                lines.push(Line::styled("(empty)", dim_style));
            }
            for entry in entries {
                if entry.is_dir {
                    lines.push(Line::styled(
                        format!("{}/", entry.name),
                        Style::default()
                            .fg(theme.directory)
                            .add_modifier(Modifier::BOLD),
                    ));
                } else {
                    lines.push(Line::raw(entry.name.clone()));
                }
            }
            if *truncated {
                lines.push(Line::styled("(truncated)", dim_style));
            }
            lines
        }
        PreviewContent::Text { lines, truncated } => {
            let mut out = lines.clone();
            if *truncated {
                out.push(Line::styled(
                    format!("(truncated at {})", fs::format_size(text_cap as u64)),
                    dim_style,
                ));
            }
            out
        }
        PreviewContent::Diff { lines, truncated } => {
            let mut out: Vec<Line<'static>> =
                lines.iter().map(|line| diff_line(line, theme)).collect();
            if *truncated {
                out.push(Line::styled(
                    format!("(truncated at {})", fs::format_size(text_cap as u64)),
                    dim_style,
                ));
            }
            out
        }
    }
}

fn diff_line(line: &str, theme: Theme) -> Line<'static> {
    let style = if line.starts_with("+++") || line.starts_with("---") {
        Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::BOLD)
    } else if line.starts_with('+') {
        Style::default().fg(theme.success)
    } else if line.starts_with('-') {
        Style::default().fg(theme.error)
    } else if line.starts_with("@@") {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else if line.starts_with("diff --git") || line.starts_with("index ") {
        Style::default().fg(theme.muted)
    } else {
        Style::default()
    };
    Line::styled(line.to_string(), style)
}

fn metadata_lines(info: &MetadataInfo) -> Vec<Line<'static>> {
    let size = if info.is_dir {
        "-".to_string()
    } else {
        fs::format_size(info.size)
    };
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
    ]
}
