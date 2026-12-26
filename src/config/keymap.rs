//! Key chord parsing/formatting, action identifiers, and keymap resolution.

use std::collections::BTreeMap;
use std::fmt;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::schema::{CompiledAction, StringList};

/// A single key press usable as a keybinding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyChord {
    pub fn parse(input: &str) -> Result<Self, String> {
        let text = input.trim();
        if text.is_empty() {
            return Err("empty key chord".to_string());
        }
        if text == "+" {
            return Ok(Self {
                code: KeyCode::Char('+'),
                modifiers: KeyModifiers::NONE,
            });
        }
        let (mods_part, key_part) = if let Some(prefix) = text.strip_suffix("++") {
            (prefix, "+")
        } else {
            match text.rsplit_once('+') {
                Some((mods, key)) => (mods, key),
                None => ("", text),
            }
        };
        let mut modifiers = KeyModifiers::NONE;
        if !mods_part.is_empty() {
            for modifier in mods_part.split('+') {
                match modifier.trim().to_ascii_lowercase().as_str() {
                    "ctrl" | "control" => modifiers |= KeyModifiers::CONTROL,
                    "alt" | "meta" | "opt" => modifiers |= KeyModifiers::ALT,
                    "shift" => modifiers |= KeyModifiers::SHIFT,
                    "" => return Err(format!("invalid key chord '{input}'")),
                    other => {
                        return Err(format!(
                            "unknown key modifier '{other}' in '{input}' (expected Ctrl, Alt, or Shift)"
                        ));
                    }
                }
            }
        }
        let key_name = key_part.trim();
        if key_name.is_empty() {
            return Err(format!("invalid key chord '{input}'"));
        }
        let lower = key_name.to_ascii_lowercase();
        // `Shift+Tab` is the terminal's BackTab without an explicit modifier.
        if lower == "tab" && modifiers.contains(KeyModifiers::SHIFT) {
            return Ok(Self {
                code: KeyCode::BackTab,
                modifiers: modifiers - KeyModifiers::SHIFT,
            });
        }
        let code = match lower.as_str() {
            "space" => KeyCode::Char(' '),
            "esc" | "escape" => KeyCode::Esc,
            "enter" | "return" => KeyCode::Enter,
            "tab" => KeyCode::Tab,
            "backtab" => KeyCode::BackTab,
            "backspace" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            "insert" | "ins" => KeyCode::Insert,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "pgup" => KeyCode::PageUp,
            "pagedown" | "pgdn" => KeyCode::PageDown,
            name if name.starts_with('f') && name[1..].parse::<u8>().is_ok() => {
                let number = name[1..].parse::<u8>().unwrap_or(0);
                if (1..=12).contains(&number) {
                    KeyCode::F(number)
                } else {
                    return Err(format!("unknown key '{key_name}' in '{input}'"));
                }
            }
            _ => {
                let mut chars = key_name.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => KeyCode::Char(c),
                    _ => {
                        return Err(format!(
                            "unknown key '{key_name}' in '{input}' (use a single character or a key name like Left, Tab, Space)"
                        ));
                    }
                }
            }
        };
        Ok(Self { code, modifiers })
    }

    fn exact_match(&self, key: &KeyEvent) -> bool {
        let mask = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT;
        self.code == key.code && (self.modifiers & mask) == (key.modifiers & mask)
    }

    fn relaxed_match(&self, key: &KeyEvent) -> bool {
        if self.modifiers.contains(KeyModifiers::SHIFT) || self.code != key.code {
            return false;
        }
        let mask = KeyModifiers::CONTROL | KeyModifiers::ALT;
        (self.modifiers & mask) == (key.modifiers & mask)
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            write!(f, "Ctrl+")?;
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            write!(f, "Alt+")?;
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            write!(f, "Shift+")?;
        }
        match self.code {
            KeyCode::Char(' ') => write!(f, "Space"),
            KeyCode::Char(c) => write!(f, "{c}"),
            KeyCode::Esc => write!(f, "Esc"),
            KeyCode::Enter => write!(f, "Enter"),
            KeyCode::Tab => write!(f, "Tab"),
            KeyCode::BackTab => write!(f, "Shift+Tab"),
            KeyCode::Backspace => write!(f, "Backspace"),
            KeyCode::Delete => write!(f, "Delete"),
            KeyCode::Insert => write!(f, "Insert"),
            KeyCode::Left => write!(f, "Left"),
            KeyCode::Right => write!(f, "Right"),
            KeyCode::Up => write!(f, "Up"),
            KeyCode::Down => write!(f, "Down"),
            KeyCode::Home => write!(f, "Home"),
            KeyCode::End => write!(f, "End"),
            KeyCode::PageUp => write!(f, "PageUp"),
            KeyCode::PageDown => write!(f, "PageDown"),
            KeyCode::F(n) => write!(f, "F{n}"),
            other => write!(f, "{other:?}"),
        }
    }
}

/// Remappable browse-view actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionId {
    Quit,
    Cancel,
    MoveDown,
    MoveUp,
    Parent,
    EnterOrOpen,
    HistoryBack,
    HistoryForward,
    First,
    Last,
    ToggleHidden,
    ToggleDirSizes,
    NewEntry,
    Rename,
    Copy,
    CopyNames,
    Cut,
    Paste,
    Duplicate,
    Trash,
    DeletePermanent,
    Undo,
    Redo,
    BatchRename,
    BulkRenameEditor,
    Permissions,
    Symlink,
    Touch,
    CopyPath,
    SendToPane,
    Filter,
    NextMatch,
    PreviousMatch,
    Search,
    ContentSearch,
    HexView,
    Help,
    Command,
    JumpHome,
    JumpRoot,
    BookmarkSet,
    BookmarkJump,
    ToggleDiff,
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
    SortKey,
    SortReverse,
    SortDirsFirst,
    ToggleMark,
    RangeSelect,
    MarkAll,
    InvertMarks,
    ClearMarks,
    ToggleMouse,
    PreviewScrollDown,
    PreviewScrollUp,
    PreviewPageNext,
    PreviewPagePrevious,
    /// Index into configured custom actions.
    Custom(usize),
}

impl ActionId {
    pub fn all() -> &'static [ActionId] {
        &[
            Self::MoveDown,
            Self::MoveUp,
            Self::Parent,
            Self::EnterOrOpen,
            Self::HistoryBack,
            Self::HistoryForward,
            Self::First,
            Self::Last,
            Self::ToggleHidden,
            Self::ToggleDirSizes,
            Self::NewEntry,
            Self::Rename,
            Self::Copy,
            Self::CopyNames,
            Self::Cut,
            Self::Paste,
            Self::Duplicate,
            Self::Trash,
            Self::DeletePermanent,
            Self::Undo,
            Self::Redo,
            Self::BatchRename,
            Self::BulkRenameEditor,
            Self::Permissions,
            Self::Symlink,
            Self::Touch,
            Self::CopyPath,
            Self::SendToPane,
            Self::Filter,
            Self::NextMatch,
            Self::PreviousMatch,
            Self::Search,
            Self::ContentSearch,
            Self::HexView,
            Self::Help,
            Self::Command,
            Self::JumpHome,
            Self::JumpRoot,
            Self::BookmarkSet,
            Self::BookmarkJump,
            Self::ToggleDiff,
            Self::NewTab,
            Self::CloseTab,
            Self::NextTab,
            Self::PreviousTab,
            Self::SortKey,
            Self::SortReverse,
            Self::SortDirsFirst,
            Self::ToggleMark,
            Self::RangeSelect,
            Self::MarkAll,
            Self::InvertMarks,
            Self::ClearMarks,
            Self::ToggleMouse,
            Self::PreviewScrollDown,
            Self::PreviewScrollUp,
            Self::PreviewPageNext,
            Self::PreviewPagePrevious,
            Self::Cancel,
            Self::Quit,
        ]
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Custom(_) => "custom",
            Self::Quit => "quit",
            Self::Cancel => "cancel",
            Self::MoveDown => "move_down",
            Self::MoveUp => "move_up",
            Self::Parent => "parent",
            Self::EnterOrOpen => "enter",
            Self::HistoryBack => "history_back",
            Self::HistoryForward => "history_forward",
            Self::First => "first",
            Self::Last => "last",
            Self::ToggleHidden => "toggle_hidden",
            Self::ToggleDirSizes => "toggle_dir_sizes",
            Self::NewEntry => "new_entry",
            Self::Rename => "rename",
            Self::Copy => "copy",
            Self::CopyNames => "copy_names",
            Self::Cut => "cut",
            Self::Paste => "paste",
            Self::Duplicate => "duplicate",
            Self::Trash => "trash",
            Self::DeletePermanent => "delete_permanent",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::BatchRename => "batch_rename",
            Self::BulkRenameEditor => "bulk_rename_editor",
            Self::Permissions => "permissions",
            Self::Symlink => "symlink",
            Self::Touch => "touch",
            Self::CopyPath => "copy_path",
            Self::SendToPane => "send_to_pane",
            Self::Filter => "filter",
            Self::NextMatch => "next_match",
            Self::PreviousMatch => "previous_match",
            Self::Search => "search",
            Self::ContentSearch => "content_search",
            Self::HexView => "hex_view",
            Self::Help => "help",
            Self::Command => "command",
            Self::JumpHome => "jump_home",
            Self::JumpRoot => "jump_root",
            Self::BookmarkSet => "bookmark_set",
            Self::BookmarkJump => "bookmark_jump",
            Self::ToggleDiff => "toggle_diff",
            Self::NewTab => "new_tab",
            Self::CloseTab => "close_tab",
            Self::NextTab => "next_tab",
            Self::PreviousTab => "previous_tab",
            Self::SortKey => "sort_key",
            Self::SortReverse => "sort_reverse",
            Self::SortDirsFirst => "sort_dirs_first",
            Self::ToggleMark => "toggle_mark",
            Self::RangeSelect => "range_select",
            Self::MarkAll => "mark_all",
            Self::InvertMarks => "invert_marks",
            Self::ClearMarks => "clear_marks",
            Self::ToggleMouse => "toggle_mouse",
            Self::PreviewScrollDown => "preview_scroll_down",
            Self::PreviewScrollUp => "preview_scroll_up",
            Self::PreviewPageNext => "preview_page_next",
            Self::PreviewPagePrevious => "preview_page_previous",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        let normalized = value.trim().to_ascii_lowercase().replace('-', "_");
        // Accept a few friendly aliases for common actions.
        let canonical = match normalized.as_str() {
            "down" => "move_down",
            "up" => "move_up",
            "open" => "enter",
            "delete" => "trash",
            "permanent_delete" => "delete_permanent",
            "find" => "search",
            "grep" | "content" => "content_search",
            other => other,
        };
        Self::all()
            .iter()
            .copied()
            .find(|action| action.name() == canonical)
            .ok_or_else(|| format!("unknown keybinding action '{value}'"))
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Custom(_) => "custom action",
            Self::Quit => "quit",
            Self::Cancel => "cancel filter/marks/clipboard",
            Self::MoveDown => "move selection down",
            Self::MoveUp => "move selection up",
            Self::Parent => "go to parent directory",
            Self::EnterOrOpen => "enter directory / open file",
            Self::HistoryBack => "history back",
            Self::HistoryForward => "history forward",
            Self::First => "first entry",
            Self::Last => "last entry",
            Self::ToggleHidden => "toggle hidden files",
            Self::ToggleDirSizes => "toggle directory sizes",
            Self::NewEntry => "new file or directory",
            Self::Rename => "rename entry",
            Self::Copy => "copy to file clipboard",
            Self::CopyNames => "copy filename to terminal clipboard",
            Self::Cut => "cut to file clipboard",
            Self::Paste => "paste clipboard",
            Self::Duplicate => "duplicate entry",
            Self::Trash => "delete (trash by default)",
            Self::DeletePermanent => "permanent delete",
            Self::Undo => "undo operation",
            Self::Redo => "redo operation",
            Self::BatchRename => "batch rename marked entries",
            Self::BulkRenameEditor => "bulk rename in $EDITOR",
            Self::Permissions => "change permissions",
            Self::Symlink => "create symbolic link",
            Self::Touch => "touch entry",
            Self::CopyPath => "copy path to terminal clipboard",
            Self::SendToPane => "send paths to tmux pane",
            Self::Filter => "filter current directory",
            Self::NextMatch => "next filter match",
            Self::PreviousMatch => "previous filter match",
            Self::Search => "recursive filename search",
            Self::ContentSearch => "recursive content search",
            Self::HexView => "open in hex viewer",
            Self::Help => "keybinding help",
            Self::Command => "command mode (:cd, :tabnew, :sort, ...)",
            Self::JumpHome => "jump to home directory",
            Self::JumpRoot => "jump to project root",
            Self::BookmarkSet => "set directory bookmark",
            Self::BookmarkJump => "jump to directory bookmark",
            Self::ToggleDiff => "toggle git diff preview",
            Self::NewTab => "new tab",
            Self::CloseTab => "close tab",
            Self::NextTab => "next tab",
            Self::PreviousTab => "previous tab",
            Self::SortKey => "cycle sort key",
            Self::SortReverse => "reverse sort order",
            Self::SortDirsFirst => "toggle directories first",
            Self::ToggleMark => "toggle mark",
            Self::RangeSelect => "range-select marks",
            Self::MarkAll => "mark all visible",
            Self::InvertMarks => "invert marks",
            Self::ClearMarks => "clear marks",
            Self::ToggleMouse => "toggle mouse capture",
            Self::PreviewScrollDown => "scroll preview down",
            Self::PreviewScrollUp => "scroll preview up",
            Self::PreviewPageNext => "next preview page",
            Self::PreviewPagePrevious => "previous preview page",
        }
    }

    fn default_keys(self) -> &'static [&'static str] {
        match self {
            Self::Custom(_) => &[],
            Self::Quit => &["q", "Ctrl+c"],
            Self::Cancel => &["Esc"],
            Self::MoveDown => &["j", "Down"],
            Self::MoveUp => &["k", "Up"],
            Self::Parent => &["h", "Left"],
            Self::EnterOrOpen => &["l", "Right", "Enter"],
            Self::HistoryBack => &["[", "Alt+Left"],
            Self::HistoryForward => &["]", "Alt+Right"],
            Self::First => &["Home"],
            Self::Last => &["G"],
            Self::ToggleHidden => &["."],
            Self::ToggleDirSizes => &["z"],
            Self::NewEntry => &["a"],
            Self::Rename => &["r"],
            Self::Copy => &["y"],
            Self::CopyNames => &["Alt+y"],
            Self::Cut => &["d"],
            Self::Paste => &["p"],
            Self::Duplicate => &["c"],
            Self::Trash => &["D"],
            Self::DeletePermanent => &["Alt+d"],
            Self::Undo => &["u"],
            Self::Redo => &["U"],
            Self::BatchRename => &["B"],
            Self::BulkRenameEditor => &["E"],
            Self::Permissions => &["P"],
            Self::Symlink => &["L"],
            Self::Touch => &["T"],
            Self::CopyPath => &["Y"],
            Self::SendToPane => &["Alt+s"],
            Self::Filter => &["/"],
            Self::NextMatch => &["n"],
            Self::PreviousMatch => &["N"],
            Self::Search => &["f"],
            Self::ContentSearch => &["g"],
            Self::HexView => &["x"],
            Self::Help => &["?"],
            Self::Command => &[":"],
            Self::JumpHome => &["~"],
            Self::JumpRoot => &["Alt+r"],
            Self::BookmarkSet => &["m"],
            Self::BookmarkJump => &["'"],
            Self::ToggleDiff => &["Alt+g"],
            Self::NewTab => &["t"],
            Self::CloseTab => &["w"],
            Self::NextTab => &["Tab"],
            Self::PreviousTab => &["BackTab"],
            Self::SortKey => &["s"],
            Self::SortReverse => &["S"],
            Self::SortDirsFirst => &["o"],
            Self::ToggleMark => &["Space"],
            Self::RangeSelect => &["V"],
            Self::MarkAll => &["A"],
            Self::InvertMarks => &["I"],
            Self::ClearMarks => &["C"],
            Self::ToggleMouse => &["M"],
            Self::PreviewScrollDown => &["Ctrl+d"],
            Self::PreviewScrollUp => &["Ctrl+u"],
            Self::PreviewPageNext => &["PageDown"],
            Self::PreviewPagePrevious => &["PageUp"],
        }
    }
}

/// Active keymap mapping chords to actions, with conflict detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyMap {
    bindings: Vec<(KeyChord, ActionId)>,
    /// Custom action names and descriptions in config order.
    custom_actions: Vec<(String, String)>,
}

impl Default for KeyMap {
    fn default() -> Self {
        Self::from_config(&BTreeMap::new()).expect("default keymap is valid")
    }
}

impl KeyMap {
    pub fn from_config(overrides: &BTreeMap<String, StringList>) -> Result<Self, String> {
        Self::from_config_with_actions(overrides, &[])
    }

    pub fn from_config_with_actions(
        overrides: &BTreeMap<String, StringList>,
        custom_actions: &[CompiledAction],
    ) -> Result<Self, String> {
        let mut bindings: Vec<(KeyChord, ActionId)> = Vec::new();
        for action in ActionId::all() {
            for chord in action.default_keys() {
                bindings.push((
                    KeyChord::parse(chord).map_err(|err| format!("{}: {err}", action.name()))?,
                    *action,
                ));
            }
        }
        for (index, action) in custom_actions.iter().enumerate() {
            if let Some(keys) = &action.keys {
                for chord in keys.items() {
                    bindings.push((
                        KeyChord::parse(chord)
                            .map_err(|err| format!("actions[{index}].keys: {err}"))?,
                        ActionId::Custom(index),
                    ));
                }
            }
        }
        for (name, value) in overrides {
            let action = resolve_action_name(name, custom_actions)?;
            let chords = value.items();
            if chords.is_empty() {
                return Err(format!("keybindings.{name} must list at least one key"));
            }
            bindings.retain(|(_, bound)| *bound != action);
            for chord in chords {
                let chord =
                    KeyChord::parse(chord).map_err(|err| format!("keybindings.{name}: {err}"))?;
                bindings.push((chord, action));
            }
        }
        let custom_meta: Vec<(String, String)> = custom_actions
            .iter()
            .map(|action| (action.name.clone(), action.description.clone()))
            .collect();
        let action_label = |action: ActionId| -> String {
            match action {
                ActionId::Custom(index) => custom_meta
                    .get(index)
                    .map_or_else(|| "custom".to_string(), |(name, _)| name.clone()),
                other => other.name().to_string(),
            }
        };
        // Detect conflicting bindings across actions.
        for (index, (chord, action)) in bindings.iter().enumerate() {
            if let Some((_, other)) = bindings[..index]
                .iter()
                .find(|(existing, _)| existing == chord)
                && other != action
            {
                return Err(format!(
                    "keybinding conflict: '{chord}' is bound to both '{}' and '{}'",
                    action_label(*other),
                    action_label(*action)
                ));
            }
        }
        // Deduplicate identical bindings for the same action.
        let mut deduped: Vec<(KeyChord, ActionId)> = Vec::new();
        for binding in bindings {
            if !deduped.contains(&binding) {
                deduped.push(binding);
            }
        }
        Ok(Self {
            bindings: deduped,
            custom_actions: custom_meta,
        })
    }

    /// Resolves a key event, trying an exact modifier match first and then
    /// tolerating terminals that omit the SHIFT modifier on uppercase chars.
    pub fn action_for(&self, key: &KeyEvent) -> Option<ActionId> {
        if let Some((_, action)) = self
            .bindings
            .iter()
            .find(|(chord, _)| chord.exact_match(key))
        {
            return Some(*action);
        }
        self.bindings
            .iter()
            .find(|(chord, _)| chord.relaxed_match(key))
            .map(|(_, action)| *action)
    }

    pub fn keys_for(&self, action: ActionId) -> Vec<KeyChord> {
        self.bindings
            .iter()
            .filter(|(_, bound)| *bound == action)
            .map(|(chord, _)| *chord)
            .collect()
    }

    /// Generates help rows from the currently active bindings.
    pub fn help_entries(&self) -> Vec<(String, String)> {
        let mut entries: Vec<(String, String)> = ActionId::all()
            .iter()
            .filter_map(|action| {
                let keys = self.keys_for(*action);
                if keys.is_empty() {
                    return None;
                }
                let label = keys
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                Some((label, action.description().to_string()))
            })
            .collect();
        for (index, (name, description)) in self.custom_actions.iter().enumerate() {
            let keys = self.keys_for(ActionId::Custom(index));
            if keys.is_empty() {
                continue;
            }
            let label = keys
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            entries.push((label, format!("{name}: {description}")));
        }
        entries
    }
}

fn resolve_action_name(name: &str, custom_actions: &[CompiledAction]) -> Result<ActionId, String> {
    if let Ok(action) = ActionId::parse(name) {
        return Ok(action);
    }
    let normalized = name.trim().to_ascii_lowercase().replace('-', "_");
    custom_actions
        .iter()
        .position(|action| action.name == normalized)
        .map(ActionId::Custom)
        .ok_or_else(|| format!("unknown keybinding action '{name}'"))
}
