//! Fullscreen text pager state and search helpers.

use std::path::PathBuf;

use ratatui::text::Line;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchState {
    pub query: String,
    pub matches: Vec<usize>,
    pub current: Option<usize>,
}

/// Read-only text pager state.
pub struct PagerState {
    pub path: PathBuf,
    pub name: String,
    pub lines: Vec<Line<'static>>,
    pub truncated: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub scroll_y: usize,
    pub scroll_x: u16,
    pub viewport_height: u16,
    pub viewport_width: u16,
    max_line_chars: usize,
    pub search_input: Option<String>,
    pub search: Option<SearchState>,
    pub line_numbers: bool,
    pub wrap: bool,
}

impl PagerState {
    pub fn new(path: PathBuf, name: String, viewport_height: u16, viewport_width: u16) -> Self {
        Self {
            path,
            name,
            lines: Vec::new(),
            truncated: false,
            loading: true,
            error: None,
            scroll_y: 0,
            scroll_x: 0,
            viewport_height: viewport_height.max(1),
            viewport_width: viewport_width.max(1),
            max_line_chars: 0,
            search_input: None,
            search: None,
            line_numbers: false,
            wrap: false,
        }
    }

    pub fn set_content(&mut self, lines: Vec<Line<'static>>, truncated: bool) {
        self.max_line_chars = lines.iter().map(line_chars).max().unwrap_or_default();
        self.lines = lines;
        self.truncated = truncated;
        self.loading = false;
        self.error = None;
        self.clamp_scroll();
        self.refresh_search_matches();
    }

    pub fn set_error(&mut self, message: String) {
        self.error = Some(message);
        self.loading = false;
        self.lines.clear();
        self.max_line_chars = 0;
        self.scroll_y = 0;
        self.scroll_x = 0;
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn clamp_scroll(&mut self) {
        let max_y = self
            .lines
            .len()
            .saturating_sub(usize::from(self.viewport_height));
        self.scroll_y = self.scroll_y.min(max_y);
        self.scroll_x = self.scroll_x.min(self.max_scroll_x());
    }

    /// Scrolls so the 1-based `line` is near the top of the viewport.
    pub fn scroll_to_line(&mut self, line: usize) {
        let target = line.saturating_sub(1);
        let max_y = self
            .lines
            .len()
            .saturating_sub(usize::from(self.viewport_height));
        self.scroll_y = target.min(max_y);
    }

    pub fn max_scroll_x(&self) -> u16 {
        u16::try_from(
            self.max_line_chars
                .saturating_sub(usize::from(self.viewport_width)),
        )
        .unwrap_or(u16::MAX)
    }

    pub fn scroll_vertical(&mut self, delta: isize) -> bool {
        let max_y = self
            .lines
            .len()
            .saturating_sub(usize::from(self.viewport_height));
        let next = if delta >= 0 {
            self.scroll_y.saturating_add(delta.unsigned_abs())
        } else {
            self.scroll_y.saturating_sub(delta.unsigned_abs())
        };
        let next = next.min(max_y);
        let changed = next != self.scroll_y;
        self.scroll_y = next;
        changed
    }

    pub fn scroll_page(&mut self, down: bool) -> bool {
        let step =
            isize::try_from((usize::from(self.viewport_height) / 2).max(1)).unwrap_or(isize::MAX);
        self.scroll_vertical(if down { step } else { -step })
    }

    pub fn scroll_horizontal(&mut self, delta: i32) -> bool {
        let max_x = i32::from(self.max_scroll_x());
        let next = u16::try_from((i32::from(self.scroll_x) + delta).clamp(0, max_x)).unwrap_or(0);
        let changed = next != self.scroll_x;
        self.scroll_x = next;
        changed
    }

    pub fn scroll_to_top(&mut self) -> bool {
        let changed = self.scroll_y != 0;
        self.scroll_y = 0;
        changed
    }

    pub fn scroll_to_bottom(&mut self) -> bool {
        let bottom = self
            .lines
            .len()
            .saturating_sub(usize::from(self.viewport_height));
        let changed = self.scroll_y != bottom;
        self.scroll_y = bottom;
        changed
    }

    pub fn toggle_line_numbers(&mut self) -> bool {
        self.line_numbers = !self.line_numbers;
        self.line_numbers
    }

    pub fn toggle_wrap(&mut self) -> bool {
        self.wrap = !self.wrap;
        if self.wrap {
            self.scroll_x = 0;
        }
        self.wrap
    }

    pub fn start_search(&mut self) {
        self.search_input = Some(String::new());
    }

    pub fn cancel_search_input(&mut self) {
        self.search_input = None;
    }

    pub fn push_search_char(&mut self, ch: char) {
        if let Some(input) = &mut self.search_input {
            input.push(ch);
        }
    }

    pub fn pop_search_char(&mut self) {
        if let Some(input) = &mut self.search_input {
            input.pop();
        }
    }

    pub fn clear_search_input(&mut self) {
        if let Some(input) = &mut self.search_input {
            input.clear();
        }
    }

    pub fn submit_search(&mut self) {
        let Some(input) = self.search_input.take() else {
            return;
        };
        let query = input.trim().to_string();
        if query.is_empty() {
            self.search = None;
            return;
        }
        let matches = compute_search_matches(&self.lines, &query);
        let current = if matches.is_empty() {
            None
        } else {
            matches
                .iter()
                .position(|&line| line >= self.scroll_y)
                .or(Some(0))
        };
        self.search = Some(SearchState {
            query,
            matches,
            current,
        });
        if let Some(line) = self.current_match_line() {
            self.ensure_visible(line);
        }
    }

    pub fn current_match_line(&self) -> Option<usize> {
        let search = self.search.as_ref()?;
        search
            .current
            .and_then(|idx| search.matches.get(idx).copied())
    }

    /// Moves to the next/previous search match, wrapping around.
    pub fn jump_match(&mut self, forward: bool) -> bool {
        let Some(search) = &mut self.search else {
            return false;
        };
        if search.matches.is_empty() {
            return false;
        }
        let len = search.matches.len();
        let next = match (search.current, forward) {
            (Some(current), true) => (current + 1) % len,
            (Some(current), false) => (current + len - 1) % len,
            (None, true) => 0,
            (None, false) => len - 1,
        };
        search.current = Some(next);
        let line = search.matches[next];
        self.ensure_visible(line);
        true
    }

    pub fn ensure_visible(&mut self, line: usize) {
        let height = usize::from(self.viewport_height.max(1));
        if line < self.scroll_y {
            self.scroll_y = line;
        } else if line >= self.scroll_y + height {
            self.scroll_y = line + 1 - height;
        }
    }

    fn refresh_search_matches(&mut self) {
        let Some(query) = self.search.as_ref().map(|search| search.query.clone()) else {
            return;
        };
        let matches = compute_search_matches(&self.lines, &query);
        if let Some(search) = &mut self.search {
            search.matches = matches;
            search.current = if search.matches.is_empty() {
                None
            } else {
                Some(search.current.unwrap_or(0).min(search.matches.len() - 1))
            };
        }
        if let Some(line) = self.current_match_line() {
            self.ensure_visible(line);
        }
    }
}

fn line_chars(line: &Line<'_>) -> usize {
    line.spans
        .iter()
        .map(|span| span.content.chars().count())
        .sum()
}

pub fn line_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// Finds all lines containing `query` (case-insensitive substring).
pub fn compute_search_matches(lines: &[Line<'_>], query: &str) -> Vec<usize> {
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| {
            let text = line_text(line).to_lowercase();
            text.contains(&needle).then_some(idx)
        })
        .collect()
}
