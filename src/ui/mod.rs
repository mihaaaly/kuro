//! Responsive 3-column layout, tab bar, list panes, preview placeholder, and
//! status bar.

pub mod help;
pub mod list;
pub mod modal;
pub mod preview;
pub mod theme;
pub mod viewer;

use std::collections::HashSet;
use std::path::Path;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::AppState;
use crate::fs;

/// Result of splitting the terminal for the browse view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowseLayout {
    pub parent: Option<Rect>,
    pub current: Rect,
    pub preview: Option<Rect>,
    pub tab_bar: Option<Rect>,
    pub status: Rect,
}

/// Splits the terminal into tab bar (only when multiple tabs are open),
/// responsive columns, and the one-line status bar. Narrow terminals drop
/// the parent column first and the preview column below 50 columns.
pub fn browse_layout(area: Rect, tab_count: usize) -> BrowseLayout {
    browse_layout_with(area, tab_count, true, true)
}

/// Like [`browse_layout`], honoring configured parent/preview pane toggles.
pub fn browse_layout_with(
    area: Rect,
    tab_count: usize,
    show_parent: bool,
    show_preview: bool,
) -> BrowseLayout {
    let mut top = area.y;
    let mut height = area.height;
    let mut tab_bar = None;
    if tab_count > 1 && height > 0 {
        tab_bar = Some(Rect::new(area.x, top, area.width, 1));
        top = top.saturating_add(1);
        height = height.saturating_sub(1);
    }
    let status_height = height.min(1);
    let main_height = height.saturating_sub(status_height);
    let main_area = Rect::new(area.x, top, area.width, main_height);
    let status = Rect::new(
        area.x,
        top.saturating_add(main_height),
        area.width,
        status_height,
    );

    let want_parent = show_parent && main_area.width >= 90;
    let want_preview = show_preview && main_area.width >= 50;
    let (parent, current, preview) = match (want_parent, want_preview) {
        (true, true) => {
            let [parent, current, preview] = Layout::horizontal([
                Constraint::Percentage(25),
                Constraint::Percentage(35),
                Constraint::Percentage(40),
            ])
            .areas(main_area);
            (Some(parent), current, Some(preview))
        }
        (true, false) => {
            let [parent, current] =
                Layout::horizontal([Constraint::Percentage(30), Constraint::Percentage(70)])
                    .areas(main_area);
            (Some(parent), current, None)
        }
        (false, true) => {
            let [current, preview] =
                Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)])
                    .areas(main_area);
            (None, current, Some(preview))
        }
        (false, false) => (None, main_area, None),
    };

    BrowseLayout {
        parent,
        current,
        preview,
        tab_bar,
        status,
    }
}

/// Area inside the preview pane's borders, used to size image previews.
#[allow(dead_code)]
pub fn preview_inner_area(terminal_area: Rect) -> Rect {
    let layout = browse_layout(terminal_area, 1);
    preview_inner(layout)
}

/// Inner area of the preview pane for the current tab count.
#[allow(dead_code)]
pub fn preview_inner_for(terminal_area: Rect, tab_count: usize) -> Rect {
    let layout = browse_layout(terminal_area, tab_count);
    preview_inner(layout)
}

/// Inner preview area honoring configured pane toggles.
pub fn preview_inner_for_layout(
    terminal_area: Rect,
    tab_count: usize,
    show_parent: bool,
    show_preview: bool,
) -> Rect {
    preview_inner(browse_layout_with(
        terminal_area,
        tab_count,
        show_parent,
        show_preview,
    ))
}

fn preview_inner(layout: BrowseLayout) -> Rect {
    let Some(preview_area) = layout.preview else {
        return Rect::new(0, 0, 0, 0);
    };
    Rect::new(
        preview_area.x.saturating_add(1),
        preview_area.y.saturating_add(1),
        preview_area.width.saturating_sub(2),
        preview_area.height.saturating_sub(2),
    )
}

/// Inner area of the current-directory list, used for mouse hit-testing.
#[cfg_attr(not(test), allow(dead_code))]
pub fn current_list_inner(terminal_area: Rect, tab_count: usize) -> Rect {
    let area = browse_layout(terminal_area, tab_count).current;
    Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    )
}

/// Inner current-list area honoring configured pane toggles.
pub fn current_list_inner_with(
    terminal_area: Rect,
    tab_count: usize,
    show_parent: bool,
    show_preview: bool,
) -> Rect {
    let area = browse_layout_with(terminal_area, tab_count, show_parent, show_preview).current;
    Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    )
}

/// Short breadcrumb-style rendering of a path.
pub fn breadcrumb(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        let text = component.as_os_str().to_string_lossy();
        match component {
            std::path::Component::RootDir => parts.push("/".to_string()),
            _ => parts.push(text.into_owned()),
        }
    }
    if parts.is_empty() {
        return path.display().to_string();
    }
    if parts[0] == "/" {
        if parts.len() == 1 {
            return "/".to_string();
        }
        format!("/{}", parts[1..].join(" › "))
    } else {
        parts.join(" › ")
    }
}

/// Renders the full application frame: either the browse view or the top
/// fullscreen view, with any modal overlay on top.
pub fn render(frame: &mut Frame, app: &mut AppState) {
    if app.is_browsing() {
        render_browse(frame, app);
    } else {
        viewer::render(frame, app);
    }
    if let Some(modal) = app.modal.clone() {
        let completions: Vec<String> = match &modal {
            modal::ModalState::Input {
                purpose: modal::InputPurpose::Command,
                value,
            } => app.command_completions_for_render(value).to_vec(),
            _ => Vec::new(),
        };
        modal::render(frame, &modal, app.theme, &completions);
    }
}

fn render_browse(frame: &mut Frame, app: &AppState) {
    let layout = browse_layout_with(
        frame.area(),
        app.tabs.len(),
        app.show_parent_pane,
        app.show_preview_pane,
    );
    let theme = app.theme;
    if let Some(tab_bar) = layout.tab_bar {
        render_tab_bar(frame, tab_bar, app);
    }

    let tab = app.tab();
    let empty_marks = HashSet::new();
    let empty_statuses = std::collections::HashMap::new();
    if let Some(parent_area) = layout.parent {
        list::render(
            frame,
            parent_area,
            "Parent",
            &tab.parent_entries,
            &list::ListDecor {
                selected: app.parent_selected(),
                marks: &empty_marks,
                filter: None,
                statuses: &empty_statuses,
                dir_sizes: None,
                empty_text: "(empty)",
            },
            theme,
        );
    }
    let current_selected = if tab.entries.is_empty() {
        None
    } else {
        Some(tab.selected)
    };
    let current_title = format!("Current: {}", breadcrumb(&tab.cwd));
    let empty_text = if tab.filter.is_some() {
        "(no matches)"
    } else {
        "(empty)"
    };
    list::render(
        frame,
        layout.current,
        &current_title,
        &tab.entries,
        &list::ListDecor {
            selected: current_selected,
            marks: &tab.marks,
            filter: tab.filter.as_deref(),
            statuses: &tab.git_status,
            dir_sizes: app.dir_sizes_enabled.then_some(app.dir_size_cache()),
            empty_text,
        },
        theme,
    );
    if let Some(preview_area) = layout.preview {
        preview::render(frame, preview_area, app);
    }
    render_status_bar(frame, layout.status, app);
}

fn render_tab_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let mut spans = Vec::new();
    for (index, tab) in app.tabs.iter().enumerate() {
        let label = tab
            .cwd
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| tab.cwd.display().to_string());
        let text = format!(" {}:{label} ", index + 1);
        let theme = app.theme;
        let style = if index == app.active_tab {
            Style::default()
                .fg(theme.tab_active_fg)
                .bg(theme.tab_active_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.status_fg)
        };
        spans.push(Span::styled(text, style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_status_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let theme = app.theme;
    let tab = app.tab();
    let mut spans = Vec::new();
    if let Some(error) = tab.status_error.as_ref().or(app.config_error.as_ref()) {
        spans.push(Span::styled(
            format!(" {error} "),
            Style::default().fg(Color::White).bg(theme.error),
        ));
        spans.push(Span::raw(" "));
    }
    if let Some(operation) = &app.active_operation {
        let text = if operation.cancel_requested {
            format!(" {} cancelling… ", operation.label)
        } else if operation.progress.bytes_total > 0 {
            format!(
                " {} {}% {}/{} · Esc cancel ",
                operation.label,
                operation.progress.percent(),
                fs::format_size(operation.progress.bytes_done),
                fs::format_size(operation.progress.bytes_total)
            )
        } else {
            format!(
                " {} {}/{} · Esc cancel ",
                operation.label, operation.progress.entries_done, operation.progress.entries_total
            )
        };
        spans.push(Span::styled(
            text,
            Style::default()
                .fg(theme.on_accent)
                .bg(theme.warning)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    if let Some(message) = &app.status_message {
        spans.push(Span::styled(
            format!(" {message} "),
            Style::default()
                .fg(theme.success)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    if let Some(input) = &tab.filter_input {
        spans.push(Span::styled(
            format!(" /{input}█ "),
            Style::default()
                .fg(theme.on_accent)
                .bg(theme.warning)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(
        tab.cwd.display().to_string(),
        Style::default().add_modifier(Modifier::BOLD),
    ));

    if let Some(entry) = app.selected_entry() {
        spans.push(Span::raw(" │ "));
        let kind = if entry.is_dir { "dir" } else { "file" };
        spans.push(Span::raw(format!("{kind} ")));
        spans.push(Span::raw(entry.permissions_string()));
        if !entry.is_dir {
            spans.push(Span::raw(" "));
            spans.push(Span::raw(fs::format_size(entry.size)));
        }
    }

    if let Some(query) = &tab.filter {
        spans.push(Span::raw(format!(" │ /{query}")));
    }
    if !tab.marks.is_empty() {
        spans.push(Span::styled(
            format!(" │ {} marked", tab.marks.len()),
            Style::default().fg(theme.mark).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(clipboard) = &app.clipboard {
        let label = if clipboard.paths().len() > 1 {
            format!("{} items", clipboard.paths().len())
        } else {
            clipboard
                .paths()
                .first()
                .and_then(|path| path.file_name())
                .map_or_else(
                    || "?".to_string(),
                    |name| name.to_string_lossy().into_owned(),
                )
        };
        spans.push(Span::raw(format!(" │ [{}: {label}]", clipboard.label())));
    }
    if tab.show_hidden {
        spans.push(Span::raw(" │ [hidden]"));
    }
    spans.push(Span::raw(format!(" │ sort:{}", app.sort.label())));
    if app.mouse_enabled {
        spans.push(Span::raw(" │ [mouse]"));
    }
    if !tab.entries.is_empty() {
        spans.push(Span::raw(format!(
            " │ {}/{}",
            tab.selected + 1,
            tab.entries.len()
        )));
    }
    if app.tabs.len() > 1 {
        spans.push(Span::raw(format!(
            " │ tab {}/{}",
            app.active_tab + 1,
            app.tabs.len()
        )));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans))
            .style(Style::default().fg(theme.status_fg).bg(theme.status_bg)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responsive_layout_drops_parent_then_preview() {
        let wide = browse_layout(Rect::new(0, 0, 120, 30), 1);
        assert!(wide.parent.is_some());
        assert!(wide.preview.is_some());

        let medium = browse_layout(Rect::new(0, 0, 70, 24), 1);
        assert!(medium.parent.is_none());
        assert!(medium.preview.is_some());

        let narrow = browse_layout(Rect::new(0, 0, 40, 24), 1);
        assert!(narrow.parent.is_none());
        assert!(narrow.preview.is_none());
        assert_eq!(narrow.current.width, 40);
    }

    #[test]
    fn tab_bar_only_takes_space_with_multiple_tabs() {
        let single = browse_layout(Rect::new(0, 0, 100, 20), 1);
        assert!(single.tab_bar.is_none());
        assert_eq!(single.current.height, 19);

        let multi = browse_layout(Rect::new(0, 0, 100, 20), 2);
        assert!(multi.tab_bar.is_some());
        assert_eq!(multi.current.height, 18);
    }

    #[test]
    fn breadcrumb_formats_root_and_nested_paths() {
        assert_eq!(breadcrumb(Path::new("/")), "/");
        assert_eq!(
            breadcrumb(Path::new("/home/user/kuro")),
            "/home › user › kuro"
        );
    }
    #[test]
    fn configured_pane_toggles_hide_parent_and_preview() {
        let no_preview = browse_layout_with(Rect::new(0, 0, 120, 30), 1, true, false);
        assert!(no_preview.parent.is_some());
        assert!(no_preview.preview.is_none());

        let no_parent = browse_layout_with(Rect::new(0, 0, 120, 30), 1, false, true);
        assert!(no_parent.parent.is_none());
        assert!(no_parent.preview.is_some());

        let current_only = browse_layout_with(Rect::new(0, 0, 120, 30), 1, false, false);
        assert!(current_only.parent.is_none());
        assert!(current_only.preview.is_none());
        assert_eq!(current_only.current.width, 120);
    }

    #[test]
    fn renders_all_views_without_panicking_on_tiny_terminals() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("ok.txt"), b"hello").unwrap();
        std::fs::write(tmp.path().join("bad-\x1b[31m\nname.txt"), b"x").unwrap();
        let mut app = crate::app::AppState::new_with_targets(
            &[(tmp.path().to_path_buf(), None)],
            crate::config::Config::default(),
        );
        app.tab_mut().entries = crate::fs::read_dir(tmp.path(), false).unwrap_or_default();

        for (width, height) in [(0, 0), (1, 1), (2, 2), (5, 3), (20, 4), (40, 10), (100, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| render(frame, &mut app)).unwrap();
            app.views.push(crate::viewer::View::Help(0));
            terminal.draw(|frame| render(frame, &mut app)).unwrap();
            app.views.pop();
            let mut content_search = crate::viewer::ContentSearchPanelState::new(
                tmp.path().to_path_buf(),
                "hello".to_string(),
                1,
            );
            content_search.done = true;
            content_search.results = vec![crate::fs::content_search::ContentSearchHit {
                path: tmp.path().join("ok.txt"),
                line: 1,
                column: 1,
                text: "hello".to_string(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            }];
            app.views
                .push(crate::viewer::View::ContentSearch(content_search));
            terminal.draw(|frame| render(frame, &mut app)).unwrap();
            app.views.pop();
            app.views.push(crate::viewer::View::Trash(
                crate::viewer::TrashViewState::new(
                    std::path::PathBuf::from("/Trash"),
                    vec![crate::fs::trash::TrashListing {
                        original: std::path::PathBuf::from("/project/notes.txt"),
                        trashed: std::path::PathBuf::from("/Trash/files/notes.txt"),
                        info: std::path::PathBuf::from("/Trash/info/notes.txt.trashinfo"),
                        deletion_date: "2026-01-02T03:04:05".to_string(),
                    }],
                ),
            ));
            terminal.draw(|frame| render(frame, &mut app)).unwrap();
            app.views.pop();
            app.modal = Some(crate::ui::modal::ModalState::ConfirmRun {
                path: tmp.path().join("ok.txt"),
                name: "ok.txt".to_string(),
            });
            terminal.draw(|frame| render(frame, &mut app)).unwrap();
            app.modal = None;

            let rendered = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>();
            assert!(!rendered.contains('\x1b'));
            assert!(!rendered.contains('\n'));
        }
        app.shutdown_workers();
    }

    #[test]
    fn zero_sized_layouts_use_saturating_math() {
        for area in [
            Rect::new(0, 0, 0, 0),
            Rect::new(0, 0, 1, 1),
            Rect::new(0, 0, 2, 2),
        ] {
            let layout = browse_layout(area, 3);
            assert!(layout.status.y >= area.y);
            assert!(layout.status.height <= area.height);
            assert_eq!(layout.tab_bar.is_some(), area.height > 0 && area.width > 0);
        }
    }
}
