//! File operation lifecycle, clipboard, undo/redo journal, and input submission.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::fs::op_worker::{JournalOp, OpEvent, OpKind, OpResult};
use crate::fs::ops::OpProgress;
use crate::fs::rename::plan_batch_rename;
use crate::ui::modal::{InputPurpose, ModalState, SymlinkFocus};
use crate::viewer::{SearchPanelState, View};

use super::{Action, ActiveOperation, AppState, Clipboard, PendingIntent, PendingOp};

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
                    .map(|pending| pending.intent)
                    .unwrap_or(PendingIntent::Normal);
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

        if result.reload {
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
            paths[0]
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| paths[0].display().to_string())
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
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_string_lossy().into_owned())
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

    pub(super) fn submit_input(&mut self, purpose: InputPurpose, raw_value: &str) {
        let value = raw_value.trim();
        if value.is_empty() {
            match purpose {
                InputPurpose::Command | InputPurpose::SearchQuery => return,
                _ => {
                    self.tab_mut().status_error = Some("Name cannot be empty".to_string());
                    return;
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
                    return;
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
                    return;
                }
                if value == old_name {
                    return;
                }
                let dest = target
                    .parent()
                    .map(|parent| parent.join(value))
                    .unwrap_or_else(|| self.tab().cwd.join(value));
                self.start_operation(
                    OpKind::Rename {
                        from: target,
                        to: dest,
                    },
                    PendingIntent::Normal,
                );
            }
            InputPurpose::Command => self.submit_command(value),
            InputPurpose::SearchQuery => {
                let root = self.tab().cwd.clone();
                let query = value.to_string();
                let Some(worker) = self.search_worker.as_ref() else {
                    return;
                };
                let generation = worker.request(&root, &query);
                let state = SearchPanelState::new(root, query, generation);
                self.push_view(View::Search(state));
            }
        }
    }

    fn submit_command(&mut self, value: &str) {
        let mut parts = value.split_whitespace();
        let Some(command) = parts.next() else {
            return;
        };
        let rest = parts.collect::<Vec<_>>().join(" ");
        match command {
            "cd" | "path" => {
                if rest.is_empty() {
                    let cwd = self.tab().cwd.display().to_string();
                    self.tab_mut().status_error = Some(format!("cwd: {cwd}"));
                    return;
                }
                let expanded = expand_tilde(&rest);
                let target = if Path::new(&expanded).is_absolute() {
                    PathBuf::from(expanded)
                } else {
                    self.tab().cwd.join(expanded)
                };
                self.load_dir(target, None);
            }
            _ => {
                self.tab_mut().status_error = Some(format!(
                    "Unknown command ':{command}' (try :cd <path> or :path <path>)"
                ));
            }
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
            }
        };
        self.start_operation(kind, PendingIntent::Normal);
    }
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
