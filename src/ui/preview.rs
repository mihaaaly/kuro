//! Preview pane renderer. All content is pre-computed on the worker thread;
//! this only maps `PreviewContent` to lines and applies scrolling.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Paragraph};
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, ResizeEncodeRender, StatefulImage};

use crate::app::AppState;
use crate::fs;
use crate::preview::image::ImagePreview;
use crate::preview::{MetadataInfo, PreviewContent};

/// Renders the preview pane for the currently selected entry.
pub fn render(frame: &mut Frame, area: Rect, app: &AppState) {
    if let PreviewContent::Image(image) = &app.preview {
        render_image(frame, area, image);
        return;
    }

    let all_lines = build_lines(&app.preview);
    let total = all_lines.len();
    let inner_height = usize::from(area.height.saturating_sub(2)).max(1);
    let max_scroll = total.saturating_sub(inner_height);
    let scroll = usize::from(app.preview_scroll).min(max_scroll);
    let end = (scroll + inner_height).min(total);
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
    let block = Block::bordered().title(title);

    let visible: Vec<Line<'static>> = all_lines.into_iter().skip(scroll).collect();
    frame.render_widget(Paragraph::new(Text::from(visible)).block(block), area);
}

fn render_image(frame: &mut Frame, area: Rect, image: &ImagePreview) {
    let block = Block::bordered().title("Preview [image]");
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
        frame.render_widget(Paragraph::new(dim("Resizing image…")), inner);
    }
}

fn dim(text: impl Into<String>) -> Line<'static> {
    Line::styled(text.into(), Style::default().fg(Color::DarkGray))
}

fn build_lines(content: &PreviewContent) -> Vec<Line<'static>> {
    match content {
        PreviewContent::Empty => vec![dim("No selection")],
        PreviewContent::Loading => vec![dim("Loading…")],
        PreviewContent::Error(message) => {
            vec![Line::styled(
                message.clone(),
                Style::default().fg(Color::Red),
            )]
        }
        PreviewContent::Metadata(info) => metadata_lines(info),
        PreviewContent::Image(_) => vec![dim("Image preview")],
        PreviewContent::Directory { entries, truncated } => {
            let mut lines = Vec::with_capacity(entries.len() + usize::from(*truncated));
            if entries.is_empty() {
                lines.push(dim("(empty)"));
            }
            for entry in entries {
                if entry.is_dir {
                    lines.push(Line::styled(
                        format!("{}/", entry.name),
                        Style::default()
                            .fg(Color::Blue)
                            .add_modifier(Modifier::BOLD),
                    ));
                } else {
                    lines.push(Line::raw(entry.name.clone()));
                }
            }
            if *truncated {
                lines.push(dim("(truncated)"));
            }
            lines
        }
        PreviewContent::Text { lines, truncated } => {
            let mut out = lines.clone();
            if *truncated {
                out.push(dim("(truncated at 64 KB)"));
            }
            out
        }
    }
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
