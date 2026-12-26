//! Modal overlay key handling.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::fs::op_worker::{ConflictChoice, OpKind};
use crate::ui::modal::{InputPurpose, ModalState, SymlinkFocus};

use super::command::complete;
use super::ops::expand_tilde;
use super::{Action, AppState, CommandCompletionCycle, PendingIntent};

impl AppState {
    pub(super) fn handle_modal_key(&mut self, key: KeyEvent) -> Action {
        let Some(modal) = self.modal.take() else {
            return Action::Continue;
        };
        match modal {
            ModalState::Input { purpose, mut value } => {
                let is_command = matches!(purpose, InputPurpose::Command);
                match key.code {
                    KeyCode::Esc => {
                        if is_command {
                            self.command_input_reset();
                        }
                        return Action::Continue;
                    }
                    KeyCode::Enter => {
                        if is_command {
                            self.record_command_history(&value);
                        }
                        return self.submit_input(purpose, &value);
                    }
                    KeyCode::Tab if is_command => {
                        self.cycle_command_completion(&mut value, true);
                    }
                    KeyCode::BackTab if is_command => {
                        self.cycle_command_completion(&mut value, false);
                    }
                    KeyCode::Up if is_command => {
                        self.command_history_previous(&mut value);
                    }
                    KeyCode::Down if is_command => {
                        self.command_history_next(&mut value);
                    }
                    KeyCode::Backspace => {
                        value.pop();
                        if is_command {
                            self.command_input_edited();
                        }
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        value.clear();
                        if is_command {
                            self.command_input_edited();
                        }
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        value.push(c);
                        if is_command {
                            self.command_input_edited();
                        }
                    }
                    _ => {}
                }
                self.modal = Some(ModalState::Input { purpose, value });
            }
            ModalState::ConfirmDelete {
                paths,
                label,
                has_dir,
                permanent,
            } => match key.code {
                KeyCode::Char('y' | 'Y') => self.confirm_delete(&paths, permanent),
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {}
                _ => {
                    self.modal = Some(ModalState::ConfirmDelete {
                        paths,
                        label,
                        has_dir,
                        permanent,
                    });
                }
            },
            ModalState::Conflict { source, dest } => {
                let choice = match key.code {
                    KeyCode::Char('s') => Some(ConflictChoice::Skip),
                    KeyCode::Char('o') => Some(ConflictChoice::Overwrite),
                    KeyCode::Char('r') => Some(ConflictChoice::Rename),
                    KeyCode::Char('S') => Some(ConflictChoice::SkipAll),
                    KeyCode::Char('O') => Some(ConflictChoice::OverwriteAll),
                    KeyCode::Char('R') => Some(ConflictChoice::RenameAll),
                    _ => None,
                };
                match choice {
                    Some(choice) => {
                        if let Some(worker) = self.op_worker.as_ref() {
                            worker.resolve_conflict(choice);
                        }
                    }
                    None if key.code == KeyCode::Esc => {
                        self.cancel_operation();
                    }
                    None => {
                        self.modal = Some(ModalState::Conflict { source, dest });
                    }
                }
            }
            ModalState::Permissions {
                path,
                name,
                mut value,
                mut error,
            } => {
                match key.code {
                    KeyCode::Esc => return Action::Continue,
                    KeyCode::Enter => match u32::from_str_radix(value.trim(), 8) {
                        Ok(mode) if mode <= 0o7777 => {
                            self.start_operation(
                                OpKind::Chmod { path, mode },
                                PendingIntent::Normal,
                            );
                            return Action::Continue;
                        }
                        Ok(_) => error = Some("mode must be between 0000 and 7777".to_string()),
                        Err(_) => error = Some("invalid octal mode".to_string()),
                    },
                    KeyCode::Backspace => {
                        value.pop();
                        error = None;
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        value.clear();
                        error = None;
                    }
                    KeyCode::Char(c)
                        if c.is_ascii_digit()
                            && !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        value.push(c);
                        error = None;
                    }
                    _ => {}
                }
                self.modal = Some(ModalState::Permissions {
                    path,
                    name,
                    value,
                    error,
                });
            }
            ModalState::Symlink {
                mut target,
                mut name,
                mut focus,
            } => {
                match key.code {
                    KeyCode::Esc => return Action::Continue,
                    KeyCode::Tab | KeyCode::BackTab => {
                        focus = match focus {
                            SymlinkFocus::Target => SymlinkFocus::Name,
                            SymlinkFocus::Name => SymlinkFocus::Target,
                        };
                    }
                    KeyCode::Enter => {
                        let target_text = target.trim().to_string();
                        let name_text = name.trim().to_string();
                        if target_text.is_empty() || name_text.is_empty() {
                            self.tab_mut().status_error =
                                Some("symlink target and link name are required".to_string());
                        } else if name_text.contains('/') {
                            self.tab_mut().status_error =
                                Some(format!("invalid link name: {name_text}"));
                        } else {
                            let target_path = PathBuf::from(expand_tilde(&target_text));
                            let link = self.tab().cwd.join(&name_text);
                            self.start_operation(
                                OpKind::Symlink {
                                    target: target_path,
                                    link,
                                },
                                PendingIntent::Normal,
                            );
                            return Action::Continue;
                        }
                    }
                    KeyCode::Backspace => match focus {
                        SymlinkFocus::Target => {
                            target.pop();
                        }
                        SymlinkFocus::Name => {
                            name.pop();
                        }
                    },
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        match focus {
                            SymlinkFocus::Target => target.clear(),
                            SymlinkFocus::Name => name.clear(),
                        }
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        match focus {
                            SymlinkFocus::Target => target.push(c),
                            SymlinkFocus::Name => name.push(c),
                        }
                    }
                    _ => {}
                }
                self.modal = Some(ModalState::Symlink {
                    target,
                    name,
                    focus,
                });
            }
            ModalState::BatchRename {
                mut expression,
                preview,
                error,
                renames,
                sources,
                existing,
                editor_mode,
            } => {
                let mut changed = false;
                match key.code {
                    KeyCode::Esc => return Action::Continue,
                    KeyCode::Enter => {
                        if error.is_none() && !renames.is_empty() {
                            self.clear_marks();
                            self.start_operation(
                                OpKind::BatchRename { entries: renames },
                                PendingIntent::Normal,
                            );
                            return Action::Continue;
                        }
                        self.modal = Some(ModalState::BatchRename {
                            expression,
                            preview,
                            error,
                            renames,
                            sources,
                            existing,
                            editor_mode,
                        });
                        return Action::Continue;
                    }
                    KeyCode::Backspace if !editor_mode => {
                        expression.pop();
                        changed = true;
                    }
                    KeyCode::Char('u')
                        if !editor_mode && key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        expression.clear();
                        changed = true;
                    }
                    KeyCode::Char(c)
                        if !editor_mode
                            && !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        expression.push(c);
                        changed = true;
                    }
                    _ => {}
                }
                if changed {
                    self.update_batch_rename_modal(expression, sources, existing);
                } else {
                    self.modal = Some(ModalState::BatchRename {
                        expression,
                        preview,
                        error,
                        renames,
                        sources,
                        existing,
                        editor_mode,
                    });
                }
            }
            ModalState::ConfirmRun { path, name } => match key.code {
                KeyCode::Char('y' | 'Y') => return Action::RunExecutable(path),
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {}
                _ => {
                    self.modal = Some(ModalState::ConfirmRun { path, name });
                }
            },
            ModalState::Metadata { info, note } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {}
                _ => {
                    self.modal = Some(ModalState::Metadata { info, note });
                }
            },
        }
        Action::Continue
    }
    fn command_input_reset(&mut self) {
        self.command_history_index = None;
        self.command_history_draft.clear();
        self.command_completion = None;
        self.command_preview_cache = None;
    }

    fn command_input_edited(&mut self) {
        self.command_input_reset();
    }

    fn record_command_history(&mut self, raw: &str) {
        let entry = raw.trim();
        if !entry.is_empty() && self.command_history.last().map(String::as_str) != Some(entry) {
            self.command_history.push(entry.to_string());
            if self.command_history.len() > 200 {
                self.command_history.remove(0);
            }
        }
        self.command_input_reset();
    }

    fn command_history_previous(&mut self, value: &mut String) {
        if self.command_history.is_empty() {
            return;
        }
        let index = match self.command_history_index {
            Some(0) => 0,
            Some(index) => index - 1,
            None => {
                self.command_history_draft = value.clone();
                self.command_history.len() - 1
            }
        };
        self.command_history_index = Some(index);
        *value = self.command_history[index].clone();
        self.command_completion = None;
    }

    fn command_history_next(&mut self, value: &mut String) {
        match self.command_history_index {
            None => {}
            Some(index) if index + 1 < self.command_history.len() => {
                self.command_history_index = Some(index + 1);
                *value = self.command_history[index + 1].clone();
                self.command_completion = None;
            }
            Some(_) => {
                self.command_history_index = None;
                *value = std::mem::take(&mut self.command_history_draft);
                self.command_completion = None;
            }
        }
    }

    fn cycle_command_completion(&mut self, value: &mut String, forward: bool) {
        if let Some(cycle) = self.command_completion.as_mut() {
            if cycle.candidates.is_empty() {
                self.command_completion = None;
            } else {
                let len = cycle.candidates.len();
                cycle.index = if forward {
                    (cycle.index + 1) % len
                } else {
                    cycle.index.checked_sub(1).unwrap_or(len - 1)
                };
                *value = cycle.candidates[cycle.index].clone();
                self.command_history_index = None;
                self.command_history_draft.clear();
                return;
            }
        }
        let cwd = self.tab().cwd.clone();
        let candidates = complete(value, &cwd);
        if candidates.is_empty() {
            return;
        }
        let position = candidates.iter().position(|candidate| candidate == value);
        let index = match (position, forward) {
            (Some(position), true) => (position + 1) % candidates.len(),
            (Some(position), false) => position.checked_sub(1).unwrap_or(candidates.len() - 1),
            (None, true) => 0,
            (None, false) => candidates.len() - 1,
        };
        *value = candidates[index].clone();
        self.command_completion = Some(CommandCompletionCycle { candidates, index });
        self.command_history_index = None;
        self.command_history_draft.clear();
    }
}
