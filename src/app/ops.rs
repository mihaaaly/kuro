//! File operation lifecycle, clipboard, undo/redo journal, and input submission.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::CommandSpec;
use crate::fs::FileEntry;
use crate::fs::content_search::{ContentSearchOptions, SearchEngine};
use crate::fs::op_worker::{JournalOp, OpEvent, OpKind, OpResult};
use crate::fs::ops::OpProgress;
use crate::fs::rename::{plan_batch_rename, plan_editor_rename};
use crate::ui::modal::{InputPurpose, ModalState, SymlinkFocus};
use crate::viewer::{ContentSearchPanelState, SearchPanelState, TrashViewState, View};

use super::command::{self, Command};
use super::{
    Action, ActiveOperation, AppState, BulkRenameEditorRequest, Clipboard, PendingIntent, PendingOp,
};

impl AppState {
    pub(super) fn start_operation(&mut self, kind: OpKind, intent: PendingIntent) -> bool {
        if self.active_operation.is_some() {
            self.tab_mut().status_error = Some("Operation already in progress".to_string());
            return false;
        }
        let Some(worker) = self.op_worker.as_ref() else {
            self.tab_mut().status_error = Some("Operation worker unavailable".to_string());
            return false;
        };
        let label = kind.label().to_string();
        let id = worker.request(kind);
        self.active_operation = Some(ActiveOperation {
            id,
            label,
            progress: OpProgress::default(),
            cancel_requested: false,
        });
        self.pending_op = Some(PendingOp { id, intent });
        self.tab_mut().status_error = None;
        self.status_message = None;
        true
    }

    pub(super) fn cancel_operation(&mut self) {
        if let Some(operation) = self.active_operation.as_mut() {
            operation.cancel_requested = true;
        }
        if let Some(worker) = self.op_worker.as_ref() {
            worker.cancel_current();
        }
        self.status_message = Some("Cancelling…".to_string());
        self.tab_mut().status_error = None;
    }

    /// Applies an operation event; returns false for stale events.
    pub fn apply_op_event(&mut self, event: OpEvent) -> bool {
        match event {
            OpEvent::Progress {
                op_id,
                label,
                progress,
            } => {
                let Some(operation) = self.active_operation.as_mut() else {
                    return false;
                };
                if operation.id != op_id {
                    return false;
                }
                operation.label = label;
                operation.progress = progress;
                true
            }
            OpEvent::Conflict {
                op_id,
                source,
                dest,
            } => {
                if self.active_operation.as_ref().map(|op| op.id) != Some(op_id) {
                    return false;
                }
                self.modal = Some(ModalState::Conflict { source, dest });
                true
            }
            OpEvent::Finished { op_id, result } => {
                if self.active_operation.as_ref().map(|op| op.id) != Some(op_id) {
                    return false;
                }
                self.active_operation = None;
                let pending = self.pending_op.take();
                if matches!(self.modal, Some(ModalState::Conflict { .. })) {
                    self.modal = None;
                }
                let intent = pending
                    .filter(|pending| pending.id == op_id)
                    .map_or(PendingIntent::Normal, |pending| pending.intent);
                self.finish_operation(intent, result);
                true
            }
        }
    }

    fn finish_operation(&mut self, intent: PendingIntent, result: OpResult) {
        let mut stack_message = None;
        match intent {
            PendingIntent::Normal => {
                if let Some(journal) = result.journal.clone()
                    && !journal.entries.is_empty()
                {
                    self.undo_stack.push(journal);
                    self.redo_stack.clear();
                }
            }
            PendingIntent::Paste => {
                let completed = result
                    .journal
                    .as_ref()
                    .is_some_and(|journal| !journal.entries.is_empty());
                if completed && result.error.is_none() && !result.cancelled {
                    self.clipboard = None;
                }
                if let Some(journal) = result.journal.clone()
                    && !journal.entries.is_empty()
                {
                    self.undo_stack.push(journal);
                    self.redo_stack.clear();
                }
            }
            PendingIntent::Undo(op) => {
                if result.error.is_none() && !result.cancelled {
                    if self.undo_stack.last() == Some(&op) {
                        self.undo_stack.pop();
                    }
                    stack_message = Some(format!("Undone: {}", op.label));
                    self.redo_stack.push(op);
                }
            }
            PendingIntent::Redo(op) => {
                if result.error.is_none() && !result.cancelled {
                    if self.redo_stack.last() == Some(&op) {
                        self.redo_stack.pop();
                    }
                    let updated = result
                        .journal
                        .clone()
                        .map(|journal| JournalOp {
                            label: op.label.clone(),
                            entries: journal.entries,
                        })
                        .unwrap_or(op.clone());
                    stack_message = Some(format!("Redone: {}", op.label));
                    self.undo_stack.push(updated);
                }
            }
        }

        if let Some(error) = result.error {
            self.tab_mut().status_error = Some(error);
            self.status_message = None;
        } else if result.cancelled {
            self.status_message = Some(result.message.unwrap_or_else(|| "Cancelled".to_string()));
            self.tab_mut().status_error = None;
        } else if stack_message.is_some() {
            self.status_message = stack_message;
            self.tab_mut().status_error = None;
        } else if let Some(message) = result.message {
            self.status_message = Some(message);
            self.tab_mut().status_error = None;
        }

        self.save_persisted_journal();

        if result.reload {
            if matches!(self.views.last(), Some(View::Trash(_))) {
                self.refresh_trash_view();
            }
            self.reload_after_change(result.select_name.as_deref());
        }
    }

    pub(super) fn start_new_entry(&mut self) {
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::NewEntry,
            value: String::new(),
        });
    }

    pub(super) fn start_rename(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Input {
            purpose: InputPurpose::Rename {
                target: entry.path,
                old_name: entry.name.clone(),
            },
            value: entry.name,
        });
    }

    pub(super) fn start_delete(&mut self, permanent: bool) {
        let paths = self.marked_or_selected_paths();
        if paths.is_empty() {
            return;
        }
        let label = if paths.len() == 1 {
            paths[0].file_name().map_or_else(
                || paths[0].display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            )
        } else {
            format!("{} items", paths.len())
        };
        let has_dir = self
            .tab()
            .all_entries
            .iter()
            .any(|entry| entry.is_dir && paths.contains(&entry.path));
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::ConfirmDelete {
            paths,
            label,
            has_dir,
            permanent,
        });
    }

    pub(super) fn start_duplicate(&mut self) {
        let paths = self.marked_or_selected_paths();
        if paths.is_empty() {
            return;
        }
        if self.start_operation(OpKind::Duplicate { paths }, PendingIntent::Normal) {
            self.clear_marks();
        }
    }

    pub(super) fn start_touch(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.start_operation(OpKind::Touch { path: entry.path }, PendingIntent::Normal);
    }

    pub(super) fn start_permissions(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Permissions {
            path: entry.path,
            name: entry.name,
            value: format!("{:04o}", entry.mode & 0o7777),
            error: None,
        });
    }

    pub(super) fn start_symlink(&mut self) {
        self.tab_mut().status_error = None;
        self.modal = Some(ModalState::Symlink {
            target: String::new(),
            name: String::new(),
            focus: SymlinkFocus::Target,
        });
    }

    pub(super) fn start_batch_rename(&mut self) {
        let tab = self.tab();
        if tab.marks.is_empty() {
            self.tab_mut().status_error =
                Some("Mark entries first (Space, V, or A) to batch rename".to_string());
            return;
        }
        let sources: Vec<(PathBuf, String)> = tab
            .all_entries
            .iter()
            .filter(|entry| tab.marks.contains(&entry.path))
            .map(|entry| (entry.path.clone(), entry.name.clone()))
            .collect();
        let existing: HashSet<String> = tab
            .all_entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        self.tab_mut().status_error = None;
        self.update_batch_rename_modal(String::new(), sources, existing);
    }

    pub(super) fn update_batch_rename_modal(
        &mut self,
        expression: String,
        sources: Vec<(PathBuf, String)>,
        existing: HashSet<String>,
    ) {
        let names: Vec<String> = sources.iter().map(|(_, name)| name.clone()).collect();
        let plan = plan_batch_rename(&names, &existing, &expression);
        let renames: Vec<(PathBuf, PathBuf)> = plan
            .renames
            .iter()
            .filter_map(|(old, new)| {
                let source = sources
                    .iter()
                    .find(|(_, name)| name == old)
                    .map(|(path, _)| path.clone())?;
                let parent = source
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf();
                Some((source, parent.join(new)))
            })
            .collect();
        let preview: Vec<String> = plan
            .renames
            .iter()
            .take(12)
            .map(|(old, new)| format!("{old} -> {new}"))
            .collect();
        self.modal = Some(ModalState::BatchRename {
            expression,
            preview,
            error: plan.error,
            renames,
            sources,
            existing,
            editor_mode: false,
        });
    }

    pub(super) fn start_bulk_rename_editor(&mut self) -> Action {
        if self.editor.is_none() {
            self.tab_mut().status_error =
                Some("bulk rename requires $EDITOR or config editor".to_string());
            self.status_message = None;
            return Action::Continue;
        }
        let tab = self.tab();
        let candidates: Vec<(PathBuf, String)> = if tab.marks.is_empty() {
            tab.entries
                .iter()
                .map(|entry| (entry.path.clone(), entry.name.clone()))
                .collect()
        } else {
            tab.all_entries
                .iter()
                .filter(|entry| tab.marks.contains(&entry.path))
                .map(|entry| (entry.path.clone(), entry.name.clone()))
                .collect()
        };
        let mut sources = Vec::with_capacity(candidates.len());
        let mut excluded_newlines = 0usize;
        for (path, name) in candidates {
            if name.contains('\n') || name.contains('\r') {
                excluded_newlines += 1;
            } else {
                sources.push((path, name));
            }
        }
        if sources.is_empty() {
            self.tab_mut().status_error = Some(if excluded_newlines > 0 {
                format!(
                    "Excluded {excluded_newlines} entry name(s) containing newlines; nothing left to rename"
                )
            } else {
                "No entries to rename".to_string()
            });
            self.status_message = None;
            return Action::Continue;
        }
        let existing: HashSet<String> = tab
            .all_entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        self.tab_mut().status_error = None;
        self.status_message = None;
        Action::BulkRenameEditor(BulkRenameEditorRequest {
            sources,
            existing,
            excluded_newlines,
        })
    }

    /// Validates the edited rename list returned by `$EDITOR` and opens the
    /// batch-rename confirmation modal (or reports a status error/message).
    pub fn finish_bulk_rename_editor(&mut self, request: &BulkRenameEditorRequest, edited: &str) {
        let names: Vec<String> = request
            .sources
            .iter()
            .map(|(_, name)| name.clone())
            .collect();
        let plan = plan_editor_rename(&names, &request.existing, edited);
        if let Some(error) = plan.error {
            self.tab_mut().status_error = Some(error);
            self.status_message = None;
            return;
        }
        if plan.renames.is_empty() {
            self.tab_mut().status_error = None;
            self.status_message = Some(if request.excluded_newlines > 0 {
                format!(
                    "No names changed ({} entry name(s) containing newlines excluded)",
                    request.excluded_newlines
                )
            } else {
                "No names changed".to_string()
            });
            return;
        }
        let renames: Vec<(PathBuf, PathBuf)> = plan
            .renames
            .iter()
            .filter_map(|(old, new)| {
                let source = request
                    .sources
                    .iter()
                    .find(|(_, name)| name == old)
                    .map(|(path, _)| path.clone())?;
                let parent = source
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf();
                Some((source, parent.join(new)))
            })
            .collect();
        let mut preview: Vec<String> = plan
            .renames
            .iter()
            .take(12)
            .map(|(old, new)| format!("{old} -> {new}"))
            .collect();
        if plan.renames.len() > 12 {
            preview.push(format!("… +{} more", plan.renames.len() - 12));
        }
        self.tab_mut().status_error = None;
        if request.excluded_newlines > 0 {
            self.status_message = Some(format!(
                "Excluded {} entry name(s) containing newlines",
                request.excluded_newlines
            ));
        }
        self.modal = Some(ModalState::BatchRename {
            expression: String::new(),
            preview,
            error: None,
            renames,
            sources: request.sources.clone(),
            existing: request.existing.clone(),
            editor_mode: true,
        });
    }

    pub(super) fn start_undo(&mut self) {
        let Some(op) = self.undo_stack.last().cloned() else {
            self.status_message = Some("Nothing to undo".to_string());
            self.tab_mut().status_error = None;
            return;
        };
        self.start_operation(
            OpKind::ApplyJournal {
                entries: op.entries.clone(),
                undo: true,
            },
            PendingIntent::Undo(op),
        );
    }

    pub(super) fn start_redo(&mut self) {
        let Some(op) = self.redo_stack.last().cloned() else {
            self.status_message = Some("Nothing to redo".to_string());
            self.tab_mut().status_error = None;
            return;
        };
        self.start_operation(
            OpKind::ApplyJournal {
                entries: op.entries.clone(),
                undo: false,
            },
            PendingIntent::Redo(op),
        );
    }

    pub(super) fn copy_paths_action(&mut self) -> Action {
        self.copy_selection_text(true)
    }

    pub(super) fn send_paths_to_tmux_pane(&mut self, target_override: Option<&str>) {
        let paths = self.marked_or_selected_paths();
        let target = target_override
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(self.config.tmux.target.as_str())
            .to_string();
        let style = self.config.tmux.path_style().unwrap_or_default();
        match crate::tmux::send_paths_to_pane(&paths, &target, style) {
            Ok(_) => {
                self.tab_mut().status_error = None;
                self.status_message = Some(format!(
                    "Sent {} path(s) to tmux pane {target}",
                    paths.len()
                ));
            }
            Err(err) => {
                self.tab_mut().status_error = Some(err);
                self.status_message = None;
            }
        }
    }

    pub(super) fn copy_names_action(&mut self) -> Action {
        self.copy_selection_text(false)
    }

    fn copy_selection_text(&mut self, full_path: bool) -> Action {
        let mut paths = self.marked_or_selected_paths();
        if paths.is_empty() {
            return Action::Continue;
        }
        if self.tab().marks.is_empty()
            && let Some(entry) = self.selected_entry()
        {
            paths = vec![entry.path.clone()];
        }
        let text = paths
            .iter()
            .map(|path| {
                if full_path {
                    path.to_string_lossy().into_owned()
                } else {
                    path.file_name().map_or_else(
                        || path.to_string_lossy().into_owned(),
                        |name| name.to_string_lossy().into_owned(),
                    )
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.tab_mut().status_error = None;
        Action::CopyToClipboard(text)
    }

    pub(super) fn start_clipboard(&mut self, cut: bool) {
        let paths = self.marked_or_selected_paths();
        if paths.is_empty() {
            return;
        }
        self.clipboard = Some(if cut {
            Clipboard::Move(paths)
        } else {
            Clipboard::Copy(paths)
        });
        self.clear_marks();
        self.tab_mut().status_error = None;
    }

    pub(super) fn paste_clipboard(&mut self) {
        let Some(clipboard) = self.clipboard.clone() else {
            return;
        };
        let cwd = self.tab().cwd.clone();
        let sources = clipboard.paths().to_vec();
        if sources.is_empty() {
            return;
        }
        let kind = match clipboard {
            Clipboard::Copy(_) => OpKind::Copy {
                sources,
                dest_dir: cwd,
            },
            Clipboard::Move(_) => OpKind::Move {
                sources,
                dest_dir: cwd,
            },
        };
        self.clear_marks();
        self.start_operation(kind, PendingIntent::Paste);
    }

    pub(super) fn submit_input(&mut self, purpose: InputPurpose, raw_value: &str) -> Action {
        let value = raw_value.trim();
        if value.is_empty() {
            match purpose {
                InputPurpose::Command
                | InputPurpose::SearchQuery
                | InputPurpose::ContentSearchQuery => return Action::Continue,
                _ => {
                    self.tab_mut().status_error = Some("Name cannot be empty".to_string());
                    return Action::Continue;
                }
            }
        }
        match purpose {
            InputPurpose::NewEntry => {
                let (name, is_dir) = match value.strip_suffix('/') {
                    Some(stripped) => (stripped, true),
                    None => (value, false),
                };
                if name.is_empty() || name.contains('/') {
                    self.tab_mut().status_error = Some(format!("Invalid name: {raw_value}"));
                    return Action::Continue;
                }
                let target = self.tab().cwd.join(name);
                self.start_operation(
                    OpKind::Create {
                        path: target,
                        is_dir,
                    },
                    PendingIntent::Normal,
                );
            }
            InputPurpose::Rename { target, old_name } => {
                if value.contains('/') {
                    self.tab_mut().status_error = Some(format!("Invalid name: {raw_value}"));
                    return Action::Continue;
                }
                if value == old_name {
                    return Action::Continue;
                }
                let dest = target
                    .parent()
                    .map_or_else(|| self.tab().cwd.join(value), |parent| parent.join(value));
                self.start_operation(
                    OpKind::Rename {
                        from: target,
                        to: dest,
                    },
                    PendingIntent::Normal,
                );
            }
            InputPurpose::Command => return self.submit_command(value),
            InputPurpose::SearchQuery => {
                let root = self.tab().cwd.clone();
                let query = value.to_string();
                let Some(worker) = self.search_worker.as_ref() else {
                    return Action::Continue;
                };
                let generation = worker.request(&root, &query);
                let state = SearchPanelState::new(root, query, generation);
                self.push_view(View::Search(state));
            }
            InputPurpose::ContentSearchQuery => {
                let root = self.tab().cwd.clone();
                let query = value.to_string();
                let options = ContentSearchOptions {
                    engine: SearchEngine::parse(&self.config.search.engine)
                        .unwrap_or(SearchEngine::Builtin),
                    regex: self.config.search.regex,
                    show_hidden: self.tab().show_hidden,
                    max_hits: self.config.search.max_hits,
                    max_file_bytes: self.config.search.max_file_bytes,
                    max_files: self.config.search.max_files,
                };
                let Some(worker) = self.content_search_worker.as_ref() else {
                    return Action::Continue;
                };
                let generation = worker.request(&root, &query, options);
                let state = ContentSearchPanelState::new(root, query, generation);
                self.push_view(View::ContentSearch(state));
            }
        }
        Action::Continue
    }

    fn submit_command(&mut self, value: &str) -> Action {
        let value = value.trim();
        if value.is_empty() {
            return Action::Continue;
        }
        let command = match command::parse(value) {
            Ok(command) => command,
            Err(message) => {
                if !message.is_empty() {
                    self.tab_mut().status_error = Some(message);
                }
                return Action::Continue;
            }
        };
        self.tab_mut().status_error = None;
        self.dispatch_command(command)
    }

    fn dispatch_command(&mut self, command: Command) -> Action {
        match command {
            Command::Cd { path } => {
                let Some(path) = path else {
                    let cwd = self.tab().cwd.display().to_string();
                    self.tab_mut().status_error = Some(format!("cwd: {cwd}"));
                    return Action::Continue;
                };
                let target = self.resolve_command_path(&path);
                self.load_dir(&target, None);
            }
            Command::TabNew { path } => self.new_tab_at(path),
            Command::Mkdir { name } => {
                let target = self.resolve_command_path(&name);
                self.start_operation(
                    OpKind::Create {
                        path: target,
                        is_dir: true,
                    },
                    PendingIntent::Normal,
                );
            }
            Command::Touch { name } => {
                let target = self.resolve_command_path(&name);
                self.start_operation(OpKind::Touch { path: target }, PendingIntent::Normal);
            }
            Command::Sort { key, reverse } => {
                self.sort.key = key;
                self.sort.reverse = reverse;
                self.apply_sorting();
                self.status_message = Some(format!("Sort: {}", self.sort.label()));
            }
            Command::Filter { pattern } => {
                self.apply_filter_command(pattern);
            }
            Command::Theme { name } => {
                let depth = match crate::ui::theme::ColorDepth::parse(&self.config.theme.depth) {
                    Ok(depth) => depth,
                    Err(message) => {
                        self.tab_mut().status_error = Some(message);
                        return Action::Continue;
                    }
                };
                match crate::ui::theme::built_in(&name, depth, &self.config.theme.colors) {
                    Ok(theme) => {
                        self.theme = theme;
                        self.config.theme.name = name.clone();
                        self.theme_override = Some(name.clone());
                        self.status_message = Some(format!("Theme: {name}"));
                    }
                    Err(message) => {
                        self.tab_mut().status_error = Some(message);
                        self.status_message = None;
                    }
                }
            }
            Command::Open { path } => {
                return self.command_open(&path);
            }
            Command::Select { path } => {
                self.command_select(&path);
            }
            Command::Root => self.jump_to_project_root(),
            Command::TrashList => self.open_trash_view(),
            Command::RenameEditor => return self.start_bulk_rename_editor(),
            Command::Bookmark { key, path } => {
                let target = match path {
                    Some(raw) => self.resolve_command_path(&raw),
                    None => self.tab().cwd.clone(),
                };
                self.set_bookmark(key, &target);
            }
            Command::Bookmarks => self.open_bookmarks_view(),
            Command::Jump { key } => self.jump_to_bookmark(key),
            Command::FrecencyJump { query } => self.frecency_jump(&query),
            Command::FrecencyInteractive { query } => self.open_frecency_view(query),
            Command::SendToPane { target } => self.send_paths_to_tmux_pane(target.as_deref()),
            Command::Shell { command } => {
                return Action::RunCommand(CommandSpec::Shell(command));
            }
            Command::Quit => return Action::Quit,
        }
        Action::Continue
    }

    pub(super) fn open_trash_view(&mut self) {
        let (primary_root, roots) = match self.trash_roots_for_view() {
            Ok(pair) => pair,
            Err(err) => {
                self.tab_mut().status_error = Some(err.to_string());
                self.status_message = None;
                return;
            }
        };
        let root_count = roots.len();
        match crate::fs::trash::list_trash_all(&roots) {
            Ok(entries) => {
                self.tab_mut().status_error = None;
                let count = entries.len();
                let mut state = TrashViewState::new(primary_root, entries);
                state.root_count = root_count;
                self.push_view(View::Trash(state));
                self.status_message = Some(format!("Trash: {count} item(s)"));
            }
            Err(err) => {
                self.tab_mut().status_error = Some(format!("{}: {err}", primary_root.display()));
                self.status_message = None;
            }
        }
    }

    pub(super) fn refresh_trash_view(&mut self) {
        let Some(View::Trash(state)) = self.views.last() else {
            return;
        };
        let selected = state.selected;
        let roots = match self.trash_roots_for_view() {
            Ok((_, roots)) => roots,
            Err(err) => {
                if let Some(View::Trash(state)) = self.views.last_mut() {
                    state.error = Some(err.to_string());
                }
                return;
            }
        };
        let root_count = roots.len();
        match crate::fs::trash::list_trash_all(&roots) {
            Ok(entries) => {
                if let Some(View::Trash(state)) = self.views.last_mut() {
                    state.entries = entries;
                    state.root_count = root_count;
                    state.selected = selected;
                    state.error = None;
                    state.clamp_selection();
                }
            }
            Err(err) => {
                if let Some(View::Trash(state)) = self.views.last_mut() {
                    state.error = Some(err.to_string());
                }
            }
        }
    }

    fn trash_roots_for_view(
        &self,
    ) -> std::io::Result<(PathBuf, Vec<crate::fs::trash::ResolvedTrashRoot>)> {
        if let Some(root) = &self.trash_root {
            let resolved = crate::fs::trash::ResolvedTrashRoot {
                root: root.clone(),
                topdir: crate::fs::trash::infer_topdir_for_trash_root(root),
            };
            Ok((root.clone(), vec![resolved]))
        } else {
            let home = crate::fs::trash::default_trash_root()?;
            let roots = crate::fs::trash::discover_trash_roots(&home);
            Ok((home, roots))
        }
    }

    pub(super) fn jump_to_project_root(&mut self) {
        let cwd = self.tab().cwd.clone();
        match crate::fs::git::project_root(&cwd) {
            Some(root) => {
                if crate::fs::lexical_normalize(&cwd) == crate::fs::lexical_normalize(&root) {
                    self.tab_mut().status_error = None;
                    self.status_message =
                        Some(format!("Already at project root: {}", root.display()));
                } else {
                    self.load_dir(&root, None);
                }
            }
            None => {
                self.tab_mut().status_error =
                    Some(format!("No project root found from {}", cwd.display()));
                self.status_message = None;
            }
        }
    }

    pub(super) fn resolve_command_path(&self, raw: &str) -> PathBuf {
        let expanded = expand_tilde(raw.trim());
        let path = Path::new(&expanded);
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.tab().cwd.join(path)
        };
        crate::fs::lexical_normalize(&joined)
    }

    fn apply_filter_command(&mut self, pattern: Option<String>) {
        let value = pattern.unwrap_or_default();
        {
            let tab = self.tab_mut();
            tab.filter = if value.is_empty() {
                None
            } else {
                Some(value.clone())
            };
            tab.filter_input = Some(value);
        }
        self.rebuild_filtered_preserve();
    }

    fn command_open(&mut self, raw: &str) -> Action {
        let target = self.resolve_command_path(raw);
        match std::fs::metadata(&target) {
            Ok(meta) if meta.is_dir() => {
                self.load_dir(&target, None);
                Action::Continue
            }
            Ok(_) => match crate::fs::entry_for_path(&target) {
                Ok(entry) if entry.is_dir => {
                    let path = entry.path;
                    self.load_dir(&path, None);
                    Action::Continue
                }
                Ok(entry) => self.enter_file(&entry),
                Err(err) => {
                    self.tab_mut().status_error = Some(format!("{}: {err}", target.display()));
                    Action::Continue
                }
            },
            Err(err) => {
                self.tab_mut().status_error = Some(format!("{}: {err}", target.display()));
                Action::Continue
            }
        }
    }

    fn command_select(&mut self, raw: &str) {
        let resolved = crate::fs::lexical_normalize(&self.resolve_command_path(raw));
        let raw_name = raw.trim().to_string();
        let in_visible = {
            let tab = self.tab();
            tab.entries
                .iter()
                .position(|entry| entry_matches(entry, &resolved, &raw_name))
        };
        if let Some(index) = in_visible {
            self.tab_mut().selected = index;
            self.update_range_marks();
            self.request_preview();
            return;
        }
        let all_index = {
            let tab = self.tab();
            tab.all_entries
                .iter()
                .position(|entry| entry_matches(entry, &resolved, &raw_name))
        };
        if let Some(all_index) = all_index {
            {
                let tab = self.tab_mut();
                tab.filter = None;
                tab.filter_input = None;
                tab.rebuild_filtered();
                let index = tab
                    .entries
                    .iter()
                    .position(|entry| entry_matches(entry, &resolved, &raw_name))
                    .unwrap_or(all_index.min(tab.entries.len().saturating_sub(1)));
                tab.selected = index;
            }
            self.update_range_marks();
            self.request_preview();
        } else {
            self.tab_mut().status_error =
                Some(format!("No such entry in current directory: {raw_name}"));
        }
    }

    pub(super) fn confirm_delete(&mut self, paths: &[PathBuf], permanent: bool) {
        let clipboard_affected = self.clipboard.as_ref().is_some_and(|clipboard| {
            clipboard
                .paths()
                .iter()
                .any(|source| paths.iter().any(|path| source.starts_with(path)))
        });
        if clipboard_affected {
            self.clipboard = None;
        }
        self.clear_marks();
        let kind = if permanent {
            OpKind::DeletePermanent {
                paths: paths.to_vec(),
            }
        } else {
            OpKind::Trash {
                paths: paths.to_vec(),
                trash_root: self.trash_root.clone(),
                cross_device_trash: self.config.delete.cross_device_trash().unwrap_or_default(),
            }
        };
        self.start_operation(kind, PendingIntent::Normal);
    }
}

fn entry_matches(entry: &FileEntry, resolved: &Path, raw_name: &str) -> bool {
    entry.name == raw_name || crate::fs::lexical_normalize(&entry.path) == resolved
}

pub(super) fn expand_tilde(value: &str) -> String {
    if value == "~" {
        return std::env::var("HOME").unwrap_or_else(|_| "~".to_string());
    }
    if let Some(rest) = value.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    value.to_string()
}
