//! Fullscreen archive browser state.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ratatui::layout::Size;

use crate::preview::PreviewContent;
use crate::preview::archive::{ArchiveEntry, ArchiveListing};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveNode {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub is_symlink: bool,
}

/// Builds the immediate children of `cwd` inside an archive listing.
pub fn archive_nodes(entries: &[ArchiveEntry], cwd: &str) -> Vec<ArchiveNode> {
    let prefix = if cwd.is_empty() {
        String::new()
    } else {
        format!("{cwd}/")
    };
    let mut nodes: BTreeMap<String, ArchiveNode> = BTreeMap::new();
    for entry in entries {
        let relative = if prefix.is_empty() {
            entry.path.as_str()
        } else if let Some(rest) = entry.path.strip_prefix(&prefix) {
            rest
        } else {
            continue;
        };
        if relative.is_empty() {
            continue;
        }
        if let Some((dir_name, _)) = relative.split_once('/') {
            let path = if cwd.is_empty() {
                dir_name.to_string()
            } else {
                format!("{cwd}/{dir_name}")
            };
            nodes.entry(dir_name.to_string()).or_insert(ArchiveNode {
                name: dir_name.to_string(),
                path,
                is_dir: true,
                size: 0,
                is_symlink: false,
            });
        } else {
            nodes
                .entry(relative.to_string())
                .or_insert_with(|| ArchiveNode {
                    name: relative.to_string(),
                    path: entry.path.clone(),
                    is_dir: entry.is_dir,
                    size: entry.size,
                    is_symlink: entry.is_symlink,
                });
        }
    }
    let mut nodes: Vec<ArchiveNode> = nodes.into_values().collect();
    nodes.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    nodes
}

/// State of the archive browser view.
pub struct ArchiveViewerState {
    pub archive_path: PathBuf,
    pub name: String,
    pub dest_dir: PathBuf,
    pub format: String,
    pub entries: Vec<ArchiveEntry>,
    pub nodes: Vec<ArchiveNode>,
    pub truncated: bool,
    pub skipped_unsafe: usize,
    /// Current virtual directory inside the archive (empty string = root).
    pub cwd: String,
    pub selected: usize,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: u64,
    pub preview: PreviewContent,
    pub preview_generation: u64,
    pub preview_target: Option<String>,
    pub preview_loading: bool,
    pub extracting: bool,
    pub extract_generation: u64,
    pub status: Option<String>,
    pub viewport: Size,
}

impl ArchiveViewerState {
    pub fn new(archive_path: PathBuf, name: String, dest_dir: PathBuf, viewport: Size) -> Self {
        Self {
            archive_path,
            name,
            dest_dir,
            format: String::new(),
            entries: Vec::new(),
            nodes: Vec::new(),
            truncated: false,
            skipped_unsafe: 0,
            cwd: String::new(),
            selected: 0,
            loading: true,
            error: None,
            generation: 0,
            preview: PreviewContent::Empty,
            preview_generation: 0,
            preview_target: None,
            preview_loading: false,
            extracting: false,
            extract_generation: 0,
            status: None,
            viewport,
        }
    }

    pub fn apply_listing(&mut self, listing: ArchiveListing) {
        self.format = listing.format;
        self.entries = listing.entries;
        self.truncated = listing.truncated;
        self.skipped_unsafe = listing.skipped_unsafe;
        self.loading = false;
        self.error = None;
        self.rebuild_nodes();
    }

    pub fn set_error(&mut self, message: String) {
        self.loading = false;
        self.error = Some(message);
        self.entries.clear();
        self.nodes.clear();
    }

    pub fn rebuild_nodes(&mut self) {
        self.nodes = archive_nodes(&self.entries, &self.cwd);
        self.selected = self.selected.min(self.nodes.len().saturating_sub(1));
    }

    pub fn selected_node(&self) -> Option<&ArchiveNode> {
        self.nodes.get(self.selected)
    }

    pub fn move_selection(&mut self, delta: isize) -> bool {
        let len = self.nodes.len();
        if len == 0 {
            self.selected = 0;
            return false;
        }
        let step = delta.unsigned_abs() % len;
        let next = if delta >= 0 {
            (self.selected + step) % len
        } else {
            (self.selected + len - step) % len
        };
        let changed = next != self.selected;
        self.selected = next;
        changed
    }

    pub fn select_first(&mut self) -> bool {
        let changed = self.selected != 0;
        self.selected = 0;
        changed
    }

    pub fn select_last(&mut self) -> bool {
        let last = self.nodes.len().saturating_sub(1);
        let changed = self.selected != last;
        self.selected = last;
        changed
    }

    /// Enters the selected virtual directory. Returns false for files.
    pub fn enter_selected(&mut self) -> bool {
        let Some(node) = self.selected_node().cloned() else {
            return false;
        };
        if !node.is_dir {
            return false;
        }
        self.cwd = node.path;
        self.selected = 0;
        self.preview = PreviewContent::Empty;
        self.preview_target = None;
        self.rebuild_nodes();
        true
    }

    pub fn go_parent(&mut self) -> bool {
        if self.cwd.is_empty() {
            return false;
        }
        let previous = self.cwd.clone();
        let parent = self
            .cwd
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_string())
            .unwrap_or_default();
        let child_name = previous.rsplit('/').next().unwrap_or_default().to_string();
        self.cwd = parent;
        self.preview = PreviewContent::Empty;
        self.preview_target = None;
        self.rebuild_nodes();
        if let Some(index) = self.nodes.iter().position(|node| node.name == child_name) {
            self.selected = index;
        }
        true
    }

    pub fn previewable_selected(&self) -> Option<&ArchiveNode> {
        let node = self.selected_node()?;
        if node.is_dir || node.is_symlink {
            None
        } else {
            Some(node)
        }
    }

    pub fn apply_preview(
        &mut self,
        generation: u64,
        entry_path: &str,
        result: Result<PreviewContent, String>,
    ) -> bool {
        if generation != self.preview_generation
            || self.preview_target.as_deref() != Some(entry_path)
        {
            return false;
        }
        self.preview_loading = false;
        match result {
            Ok(content) => {
                self.preview = content;
                self.status = None;
            }
            Err(err) => {
                self.preview = PreviewContent::Error(err);
            }
        }
        true
    }

    pub fn finish_extract(
        &mut self,
        generation: u64,
        entry_path: &str,
        result: Result<PathBuf, String>,
    ) -> Option<Result<PathBuf, String>> {
        if generation != self.extract_generation {
            return None;
        }
        self.extracting = false;
        match result {
            Ok(path) => {
                self.status = Some(format!("Extracted {entry_path} → {}", path.display()));
                Some(Ok(path))
            }
            Err(err) => {
                self.status = Some(format!("Extract failed: {err}"));
                Some(Err(err))
            }
        }
    }
}
