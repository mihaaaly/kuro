//! TOML configuration, keybinding remapping, themes, and terminal-only
//! handler registry.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Deserialize;

use crate::fs::{FileEntry, SortConfig, SortKey};
use crate::open::FileKind;
use crate::ui::theme::{self, ColorDepth, Theme};

pub const CONFIG_VERSION: u32 = 1;
pub const MAX_PREVIEW_TEXT_BYTES: usize = 8 * 1024 * 1024;

/// Top-level configuration loaded from `~/.config/kuro/config.toml` or
/// `--config <path>`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    pub hidden_files: bool,
    pub follow_symlinks: bool,
    /// `None` falls back to `KURO_MOUSE`; `Some` overrides it.
    pub mouse: Option<bool>,
    /// Editor command; falls back to `$EDITOR` when absent.
    pub editor: Option<String>,
    pub sort: SortSettings,
    pub layout: LayoutSettings,
    pub preview: PreviewSettings,
    pub delete: DeleteSettings,
    pub theme: ThemeSettings,
    pub keybindings: BTreeMap<String, StringList>,
    pub handlers: Vec<HandlerConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            hidden_files: false,
            follow_symlinks: true,
            mouse: None,
            editor: None,
            sort: SortSettings::default(),
            layout: LayoutSettings::default(),
            preview: PreviewSettings::default(),
            delete: DeleteSettings::default(),
            theme: ThemeSettings::default(),
            keybindings: BTreeMap::new(),
            handlers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SortSettings {
    pub key: String,
    pub reverse: bool,
    pub dirs_first: bool,
}

impl Default for SortSettings {
    fn default() -> Self {
        Self {
            key: "name".to_string(),
            reverse: false,
            dirs_first: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LayoutSettings {
    /// Number of tabs opened at startup (1–8).
    pub tabs: usize,
    /// Show the preview pane when terminal width allows it.
    pub preview: bool,
    /// Show the parent column when terminal width allows it.
    pub parent: bool,
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self {
            tabs: 1,
            preview: true,
            parent: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PreviewSettings {
    pub text_max_bytes: usize,
    pub cache_entries: usize,
    pub image_cache_entries: usize,
    pub pdf_cache_pages: usize,
}

impl Default for PreviewSettings {
    fn default() -> Self {
        Self {
            text_max_bytes: 64 * 1024,
            cache_entries: 32,
            image_cache_entries: 8,
            pdf_cache_pages: 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeleteSettings {
    /// When false, the default delete action asks for permanent deletion.
    pub use_trash: bool,
}

impl Default for DeleteSettings {
    fn default() -> Self {
        Self { use_trash: true }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeSettings {
    pub name: String,
    pub depth: String,
    pub colors: BTreeMap<String, String>,
}

impl Default for ThemeSettings {
    fn default() -> Self {
        Self {
            name: "default".to_string(),
            depth: "auto".to_string(),
            colors: BTreeMap::new(),
        }
    }
}

/// A config value that accepts either one string or a list of strings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum StringList {
    One(String),
    Many(Vec<String>),
}

impl StringList {
    pub fn items(&self) -> Vec<&str> {
        match self {
            Self::One(value) => vec![value.as_str()],
            Self::Many(values) => values.iter().map(String::as_str).collect(),
        }
    }
}

/// One configured handler rule. All specified match fields must match;
/// rules are evaluated in file order and the first match wins.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandlerConfig {
    pub kind: Option<String>,
    pub extension: Option<StringList>,
    pub mime: Option<StringList>,
    pub glob: Option<StringList>,
    pub viewer: Option<String>,
    pub command: Option<StringList>,
    pub shell: Option<bool>,
}

impl Config {
    /// Parses and validates TOML configuration text.
    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Self =
            toml::from_str(text).map_err(|err| format!("config parse error: {err}"))?;
        config.validate()?;
        Ok(config)
    }

    /// Loads config from an explicit path or the default location. A missing
    /// default file returns defaults; a missing explicit file is an error.
    pub fn load(explicit: Option<&Path>) -> Result<Self, String> {
        let path = match explicit {
            Some(path) => path.to_path_buf(),
            None => default_config_path(),
        };
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).map_err(|err| format!("{}: {err}", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && explicit.is_none() => {
                Ok(Self::default())
            }
            Err(err) => Err(format!("{}: {err}", path.display())),
        }
    }

    /// Validates bounds, sort key, theme, keybindings, and handlers.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != CONFIG_VERSION {
            return Err(format!(
                "unsupported config version {} (this build supports version {CONFIG_VERSION})",
                self.version
            ));
        }
        if !(1..=8).contains(&self.layout.tabs) {
            return Err(format!(
                "layout.tabs = {} is out of range (expected 1–8)",
                self.layout.tabs
            ));
        }
        if self.preview.text_max_bytes == 0 || self.preview.text_max_bytes > MAX_PREVIEW_TEXT_BYTES
        {
            return Err(format!(
                "preview.text_max_bytes = {} is out of range (expected 1–{MAX_PREVIEW_TEXT_BYTES})",
                self.preview.text_max_bytes
            ));
        }
        if !(1..=256).contains(&self.preview.cache_entries) {
            return Err(format!(
                "preview.cache_entries = {} is out of range (expected 1–256)",
                self.preview.cache_entries
            ));
        }
        if !(1..=64).contains(&self.preview.image_cache_entries) {
            return Err(format!(
                "preview.image_cache_entries = {} is out of range (expected 1–64)",
                self.preview.image_cache_entries
            ));
        }
        if !(1..=32).contains(&self.preview.pdf_cache_pages) {
            return Err(format!(
                "preview.pdf_cache_pages = {} is out of range (expected 1–32)",
                self.preview.pdf_cache_pages
            ));
        }
        if self
            .editor
            .as_deref()
            .is_some_and(|editor| editor.trim().is_empty())
        {
            return Err("editor must not be an empty string".to_string());
        }
        self.sort_config()?;
        self.theme()?;
        self.keymap()?;
        self.handlers()?;
        Ok(())
    }

    pub fn sort_config(&self) -> Result<SortConfig, String> {
        let key = parse_sort_key(&self.sort.key)?;
        Ok(SortConfig {
            key,
            reverse: self.sort.reverse,
            dirs_first: self.sort.dirs_first,
        })
    }

    pub fn theme(&self) -> Result<Theme, String> {
        let depth = ColorDepth::parse(&self.theme.depth)?;
        theme::built_in(&self.theme.name, depth, &self.theme.colors)
    }

    pub fn keymap(&self) -> Result<KeyMap, String> {
        KeyMap::from_config(&self.keybindings)
    }

    pub fn handlers(&self) -> Result<HandlerRegistry, String> {
        HandlerRegistry::from_config(&self.handlers)
    }
}

fn parse_sort_key(value: &str) -> Result<SortKey, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "name" => Ok(SortKey::Name),
        "size" => Ok(SortKey::Size),
        "mtime" | "modified" => Ok(SortKey::Mtime),
        "extension" | "ext" => Ok(SortKey::Extension),
        other => Err(format!(
            "unknown sort.key '{other}' (expected name, size, mtime, or extension)"
        )),
    }
}

/// Default config path: `$XDG_CONFIG_HOME/kuro/config.toml` or
/// `$HOME/.config/kuro/config.toml`.
pub fn default_config_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("kuro").join("config.toml");
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".config")
            .join("kuro")
            .join("config.toml");
    }
    PathBuf::from(".config").join("kuro").join("config.toml")
}

/// Generates the documented default config file content.
pub fn default_config_text() -> String {
    format!(
        r##"# kuro configuration file (version {CONFIG_VERSION})
# Everything kuro opens stays in the terminal; GUI openers are rejected.

version = {CONFIG_VERSION}
hidden_files = false
follow_symlinks = true
mouse = false
# editor = "vim"  # overrides $EDITOR

[sort]
key = "name"        # name | size | mtime | extension
reverse = false
dirs_first = true

[layout]
tabs = 1            # 1-8
preview = true
parent = true

[preview]
text_max_bytes = 65536
cache_entries = 32
image_cache_entries = 8
pdf_cache_pages = 4

[delete]
use_trash = true

[theme]
name = "default"    # default | light | high-contrast | solarized
depth = "auto"      # auto | truecolor | 256 | 16

# [theme.colors]
# accent = "#89b4fa"

# Remap keys by action name (strings or arrays of key chords):
# [keybindings]
# move_down = ["j", "Down"]
# help = "?"

# Handler registry: first matching rule wins. Use either `viewer` (internal)
# or `command` (argv array without shell, or string with shell = true).
# Internal viewers: image, pager, hex, archive, pdf, metadata, editor.
# Placeholders: {{path}}, {{dir}}, {{name}}, {{selected}}.
#
# [[handlers]]
# glob = "*.log"
# viewer = "pager"
#
# [[handlers]]
# extension = "mp3"
# command = ["mpv", "--vo=tct", "{{path}}"]
"##
    )
}

/// Writes the default config to `path` without overwriting an existing file.
pub fn write_default_config(path: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                format!("{}: already exists (not overwriting)", path.display())
            } else {
                format!("{}: {err}", path.display())
            }
        })?;
    file.write_all(default_config_text().as_bytes())
        .map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(path.to_path_buf())
}

// ---------------------------------------------------------------------------
// Keybindings
// ---------------------------------------------------------------------------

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
    Permissions,
    Symlink,
    Touch,
    CopyPath,
    Filter,
    NextMatch,
    PreviousMatch,
    Search,
    HexView,
    Help,
    Command,
    JumpHome,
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
            Self::Permissions,
            Self::Symlink,
            Self::Touch,
            Self::CopyPath,
            Self::Filter,
            Self::NextMatch,
            Self::PreviousMatch,
            Self::Search,
            Self::HexView,
            Self::Help,
            Self::Command,
            Self::JumpHome,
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
            Self::Cancel,
            Self::Quit,
        ]
    }

    pub fn name(self) -> &'static str {
        match self {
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
            Self::Permissions => "permissions",
            Self::Symlink => "symlink",
            Self::Touch => "touch",
            Self::CopyPath => "copy_path",
            Self::Filter => "filter",
            Self::NextMatch => "next_match",
            Self::PreviousMatch => "previous_match",
            Self::Search => "search",
            Self::HexView => "hex_view",
            Self::Help => "help",
            Self::Command => "command",
            Self::JumpHome => "jump_home",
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
            Self::Permissions => "change permissions",
            Self::Symlink => "create symbolic link",
            Self::Touch => "touch entry",
            Self::CopyPath => "copy path to terminal clipboard",
            Self::Filter => "filter current directory",
            Self::NextMatch => "next filter match",
            Self::PreviousMatch => "previous filter match",
            Self::Search => "recursive filename search",
            Self::HexView => "open in hex viewer",
            Self::Help => "keybinding help",
            Self::Command => "command mode (:cd, :path)",
            Self::JumpHome => "jump to home directory",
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
        }
    }

    fn default_keys(self) -> &'static [&'static str] {
        match self {
            Self::Quit => &["q", "Ctrl+c"],
            Self::Cancel => &["Esc"],
            Self::MoveDown => &["j", "Down"],
            Self::MoveUp => &["k", "Up"],
            Self::Parent => &["h", "Left"],
            Self::EnterOrOpen => &["l", "Right", "Enter"],
            Self::HistoryBack => &["[", "Alt+Left"],
            Self::HistoryForward => &["]", "Alt+Right"],
            Self::First => &["g"],
            Self::Last => &["G"],
            Self::ToggleHidden => &["."],
            Self::NewEntry => &["a"],
            Self::Rename => &["r"],
            Self::Copy => &["y"],
            Self::CopyNames => &["Alt+y"],
            Self::Cut => &["d"],
            Self::Paste => &["p"],
            Self::Duplicate => &["c"],
            Self::Trash => &["D"],
            Self::DeletePermanent => &["Shift+D"],
            Self::Undo => &["u"],
            Self::Redo => &["U"],
            Self::BatchRename => &["B"],
            Self::Permissions => &["P"],
            Self::Symlink => &["L"],
            Self::Touch => &["T"],
            Self::CopyPath => &["Y"],
            Self::Filter => &["/"],
            Self::NextMatch => &["n"],
            Self::PreviousMatch => &["N"],
            Self::Search => &["f"],
            Self::HexView => &["x"],
            Self::Help => &["?"],
            Self::Command => &[":"],
            Self::JumpHome => &["~"],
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
        }
    }
}

/// Active keymap mapping chords to actions, with conflict detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyMap {
    bindings: Vec<(KeyChord, ActionId)>,
}

impl Default for KeyMap {
    fn default() -> Self {
        Self::from_config(&BTreeMap::new()).expect("default keymap is valid")
    }
}

impl KeyMap {
    pub fn from_config(overrides: &BTreeMap<String, StringList>) -> Result<Self, String> {
        let mut bindings: Vec<(KeyChord, ActionId)> = Vec::new();
        for action in ActionId::all() {
            for chord in action.default_keys() {
                bindings.push((
                    KeyChord::parse(chord).map_err(|err| format!("{}: {err}", action.name()))?,
                    *action,
                ));
            }
        }
        for (name, value) in overrides {
            let action = ActionId::parse(name)?;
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
        // Detect conflicting bindings across actions.
        for (index, (chord, action)) in bindings.iter().enumerate() {
            if let Some((_, other)) = bindings[..index]
                .iter()
                .find(|(existing, _)| existing == chord)
                && other != action
            {
                return Err(format!(
                    "keybinding conflict: '{chord}' is bound to both '{}' and '{}'",
                    other.name(),
                    action.name()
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
        Ok(Self { bindings: deduped })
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
        ActionId::all()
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
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Handler registry
// ---------------------------------------------------------------------------

/// Built-in terminal viewers selectable from config handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InternalViewer {
    Image,
    Pager,
    Hex,
    Archive,
    Pdf,
    Metadata,
    Editor,
}

impl InternalViewer {
    fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "image" | "image_viewer" => Ok(Self::Image),
            "pager" | "text" | "viewer" => Ok(Self::Pager),
            "hex" | "hexviewer" | "hex_viewer" => Ok(Self::Hex),
            "archive" | "archive_viewer" => Ok(Self::Archive),
            "pdf" | "pdf_viewer" => Ok(Self::Pdf),
            "metadata" | "info" => Ok(Self::Metadata),
            "editor" => Ok(Self::Editor),
            other => Err(format!(
                "unknown internal viewer '{other}' (expected image, pager, hex, archive, pdf, metadata, or editor)"
            )),
        }
    }
}

/// Expandable terminal command template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSpec {
    /// Executed directly without a shell.
    Argv(Vec<String>),
    /// Executed with `sh -c` because `shell = true` was configured.
    Shell(String),
}

impl CommandSpec {
    /// Expands placeholders `{path}`, `{dir}`, `{name}`, and `{selected}`.
    /// Shell templates get shell-quoted values; argv templates get raw values.
    pub fn expand(&self, entry: &Path, selected: &[PathBuf], cwd: &Path) -> Self {
        let path = entry.to_string_lossy().into_owned();
        let dir = entry
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(cwd)
            .to_string_lossy()
            .into_owned();
        let name = entry
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        match self {
            Self::Argv(argv) => {
                let selected = if selected.is_empty() {
                    path.clone()
                } else {
                    selected
                        .iter()
                        .map(|path| path.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let selected = if selected.is_empty() {
                    path.clone()
                } else {
                    selected
                };
                Self::Argv(
                    argv.iter()
                        .map(|arg| expand_placeholders(arg, &path, &dir, &name, &selected))
                        .collect(),
                )
            }
            Self::Shell(command) => {
                let paths: Vec<PathBuf> = if selected.is_empty() {
                    vec![entry.to_path_buf()]
                } else {
                    selected.to_vec()
                };
                let selected = paths
                    .iter()
                    .map(|path| shell_quote(&path.to_string_lossy()))
                    .collect::<Vec<_>>()
                    .join(" ");
                let path = shell_quote(&path);
                let dir = shell_quote(&dir);
                let name = shell_quote(&name);
                Self::Shell(expand_placeholders(command, &path, &dir, &name, &selected))
            }
        }
    }

    /// Command words used for GUI-opener validation.
    fn program_and_args(&self) -> (String, Vec<String>) {
        match self {
            Self::Argv(argv) => (
                argv.first().cloned().unwrap_or_default(),
                argv.iter().skip(1).cloned().collect(),
            ),
            Self::Shell(command) => {
                let mut parts = command.split_whitespace();
                let program = parts.next().unwrap_or_default().to_string();
                (program, parts.map(ToString::to_string).collect())
            }
        }
    }
}

fn expand_placeholders(
    template: &str,
    path: &str,
    dir: &str,
    name: &str,
    selected: &str,
) -> String {
    template
        .replace("{path}", path)
        .replace("{dir}", dir)
        .replace("{name}", name)
        .replace("{selected}", selected)
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Handler action: either a built-in viewer or a configured terminal command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandlerAction {
    Internal(InternalViewer),
    Command(CommandSpec),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HandlerMatchers {
    kind: Option<FileKind>,
    extensions: Vec<String>,
    mimes: Vec<String>,
    globs: Vec<String>,
}

impl HandlerMatchers {
    fn matches(&self, entry: &FileEntry, kind: FileKind, mime: Option<&str>) -> bool {
        if let Some(expected) = self.kind
            && expected != kind
        {
            return false;
        }
        if !self.extensions.is_empty() {
            let Some(ext) = entry
                .path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.to_ascii_lowercase())
            else {
                return false;
            };
            if !self.extensions.contains(&ext) {
                return false;
            }
        }
        if !self.mimes.is_empty() {
            let Some(mime) = mime else {
                return false;
            };
            let mime = mime.to_ascii_lowercase();
            if !self
                .mimes
                .iter()
                .any(|pattern| glob_match_ci(pattern, &mime))
            {
                return false;
            }
        }
        if !self.globs.is_empty() {
            let name = entry.name.as_str();
            let full = entry.path.to_string_lossy();
            let matched = self.globs.iter().any(|pattern| {
                if pattern.contains('/') {
                    glob_match(pattern, &full)
                } else {
                    glob_match(pattern, name)
                }
            });
            if !matched {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandlerRule {
    matchers: HandlerMatchers,
    action: HandlerAction,
}

/// Ordered handler rules; the first matching rule wins.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HandlerRegistry {
    rules: Vec<HandlerRule>,
}

impl HandlerRegistry {
    pub fn from_config(handlers: &[HandlerConfig]) -> Result<Self, String> {
        let mut rules = Vec::with_capacity(handlers.len());
        for (index, handler) in handlers.iter().enumerate() {
            rules.push(parse_handler(handler).map_err(|err| format!("handlers[{index}]: {err}"))?);
        }
        Ok(Self { rules })
    }

    /// Resolves the first handler whose configured criteria all match.
    pub fn resolve(
        &self,
        entry: &FileEntry,
        kind: FileKind,
        mime: Option<&str>,
    ) -> Option<&HandlerAction> {
        self.rules
            .iter()
            .find(|rule| rule.matchers.matches(entry, kind, mime))
            .map(|rule| &rule.action)
    }
}

fn parse_handler(handler: &HandlerConfig) -> Result<HandlerRule, String> {
    let kind = match &handler.kind {
        Some(value) => Some(parse_file_kind(value)?),
        None => None,
    };
    let extensions = match &handler.extension {
        Some(list) => {
            let mut out = Vec::new();
            for value in list.items() {
                let trimmed = value.trim().trim_start_matches('.').to_ascii_lowercase();
                if trimmed.is_empty() {
                    return Err("extension matcher must not be empty".to_string());
                }
                out.push(trimmed);
            }
            out
        }
        None => Vec::new(),
    };
    let mimes = match &handler.mime {
        Some(list) => {
            let mut out = Vec::new();
            for value in list.items() {
                let trimmed = value.trim().to_ascii_lowercase();
                if trimmed.is_empty() {
                    return Err("mime matcher must not be empty".to_string());
                }
                out.push(trimmed);
            }
            out
        }
        None => Vec::new(),
    };
    let globs = match &handler.glob {
        Some(list) => {
            let mut out = Vec::new();
            for value in list.items() {
                let trimmed = value.trim().to_string();
                if trimmed.is_empty() {
                    return Err("glob matcher must not be empty".to_string());
                }
                out.push(trimmed);
            }
            out
        }
        None => Vec::new(),
    };
    if kind.is_none() && extensions.is_empty() && mimes.is_empty() && globs.is_empty() {
        return Err(
            "handler needs at least one matcher (kind, extension, mime, or glob)".to_string(),
        );
    }

    let action = match (&handler.viewer, &handler.command) {
        (Some(_), Some(_)) => {
            return Err("set either viewer or command, not both".to_string());
        }
        (None, None) => {
            return Err("handler needs either viewer or command".to_string());
        }
        (Some(viewer), None) => {
            if handler.shell.is_some() {
                return Err("shell = ... is only valid with command".to_string());
            }
            HandlerAction::Internal(InternalViewer::parse(viewer)?)
        }
        (None, Some(command)) => {
            let spec = match command {
                StringList::Many(argv) => {
                    if handler.shell == Some(true) {
                        return Err(
                            "shell = true requires a command string; use argv with shell = false"
                                .to_string(),
                        );
                    }
                    if argv.is_empty() || argv.first().is_some_and(|arg| arg.trim().is_empty()) {
                        return Err("command argv must not be empty".to_string());
                    }
                    CommandSpec::Argv(argv.clone())
                }
                StringList::One(line) => {
                    if handler.shell != Some(true) {
                        return Err(
                            "command string requires shell = true; prefer an argv array without a shell"
                                .to_string(),
                        );
                    }
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        return Err("command string must not be empty".to_string());
                    }
                    CommandSpec::Shell(trimmed.to_string())
                }
            };
            let (program, args) = spec.program_and_args();
            if is_gui_opener(&program, &args) {
                return Err(format!(
                    "command '{program}' is a GUI opener; kuro is terminal-only"
                ));
            }
            HandlerAction::Command(spec)
        }
    };

    Ok(HandlerRule {
        matchers: HandlerMatchers {
            kind,
            extensions,
            mimes,
            globs,
        },
        action,
    })
}

fn parse_file_kind(value: &str) -> Result<FileKind, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "dir" | "directory" => Ok(FileKind::Dir),
        "text" => Ok(FileKind::Text),
        "image" => Ok(FileKind::Image),
        "pdf" => Ok(FileKind::Pdf),
        "archive" => Ok(FileKind::Archive),
        "audio" => Ok(FileKind::Audio),
        "video" => Ok(FileKind::Video),
        "binary" => Ok(FileKind::Binary),
        "executable" => Ok(FileKind::Executable),
        "special" => Ok(FileKind::Special),
        "unsupported" => Ok(FileKind::Unsupported),
        other => Err(format!("unknown file kind '{other}'")),
    }
}

fn is_gui_opener(program: &str, args: &[String]) -> bool {
    let base = Path::new(program)
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| program.to_ascii_lowercase());
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    if matches!(
        base,
        "xdg-open"
            | "open"
            | "gnome-open"
            | "kde-open"
            | "kde-open5"
            | "exo-open"
            | "gvfs-open"
            | "wslview"
            | "explorer"
            | "nautilus"
            | "dolphin"
            | "thunar"
            | "pcmanfm"
            | "firefox"
            | "chromium"
            | "chromium-browser"
            | "google-chrome"
            | "gimp"
            | "eog"
    ) {
        return true;
    }
    base == "gio"
        && args
            .first()
            .is_some_and(|arg| matches!(arg.as_str(), "open" | "launch"))
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            p += 1;
            mark = t;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

fn glob_match_ci(pattern: &str, text: &str) -> bool {
    glob_match(&pattern.to_ascii_lowercase(), &text.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn entry(path: &Path) -> FileEntry {
        FileEntry {
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path: path.to_path_buf(),
            is_dir: false,
            size: 0,
            mode: 0o644,
            is_symlink: false,
            is_special: false,
            mtime: 0,
        }
    }

    #[test]
    fn parses_default_config_and_validates_bounds() {
        let config = Config::parse(&default_config_text()).unwrap();
        assert_eq!(config.version, CONFIG_VERSION);
        assert!(config.validate().is_ok());

        for bad in [
            "layout = { tabs = 0 }",
            "preview = { text_max_bytes = 0 }",
            "preview = { cache_entries = 9999 }",
            "sort = { key = \"bogus\" }",
            "version = 99",
            "theme = { name = \"nope\" }",
        ] {
            assert!(
                Config::parse(bad).is_err(),
                "expected validation failure for {bad}"
            );
        }
        assert!(Config::parse("unknown_option = true").is_err());
    }

    #[test]
    fn writes_default_config_without_overwriting() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("nested").join("config.toml");
        let written = write_default_config(&path).unwrap();
        assert_eq!(written, path);
        assert!(Config::parse(&fs::read_to_string(&path).unwrap()).is_ok());
        assert!(write_default_config(&path).is_err());
    }

    #[test]
    fn keymap_remaps_actions_and_detects_conflicts() {
        let config = Config::parse(
            r#"
            [keybindings]
            move_down = ["z", "Down"]
            help = "F1"
            "#,
        )
        .unwrap();
        let keymap = config.keymap().unwrap();
        let map = KeyMap::from_config(&config.keybindings).unwrap();
        assert_eq!(
            map.action_for(&KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
            Some(ActionId::MoveDown)
        );
        assert_eq!(
            map.action_for(&KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE)),
            Some(ActionId::Help)
        );
        // Old default was replaced.
        assert_eq!(
            map.action_for(&KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
            None
        );
        // Uppercase SHIFT tolerance keeps uppercase actions working.
        let shifted = KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT);
        assert_eq!(map.action_for(&shifted), Some(ActionId::SortReverse));
        assert!(keymap.help_entries().iter().any(|(keys, _)| keys == "F1"));

        let conflict = KeyMap::from_config(&BTreeMap::from([(
            "help".to_string(),
            StringList::One("q".to_string()),
        )]));
        assert!(conflict.unwrap_err().contains("conflict"));
        assert!(
            KeyMap::from_config(&BTreeMap::from([(
                "not_an_action".to_string(),
                StringList::One("z".to_string()),
            )]))
            .is_err()
        );

        let distinct = KeyMap::from_config(&BTreeMap::from([(
            "help".to_string(),
            StringList::Many(vec!["z".to_string(), "Z".to_string()]),
        )]));
        assert!(distinct.is_ok());
    }

    #[test]
    fn handler_resolution_precedence_and_matching() {
        let config = Config::parse(
            r#"
            [[handlers]]
            glob = "*.log"
            viewer = "pager"

            [[handlers]]
            extension = ["log", "txt"]
            mime = "text/*"
            command = ["less", "{path}"]
            "#,
        )
        .unwrap();
        let registry = config.handlers().unwrap();
        let log = entry(Path::new("/tmp/app.log"));
        // First matching rule wins even though the second also matches.
        assert_eq!(
            registry.resolve(&log, FileKind::Text, Some("text/plain")),
            Some(&HandlerAction::Internal(InternalViewer::Pager))
        );

        let txt = entry(Path::new("/tmp/readme.txt"));
        assert_eq!(
            registry.resolve(&txt, FileKind::Text, Some("text/plain")),
            Some(&HandlerAction::Command(CommandSpec::Argv(vec![
                "less".to_string(),
                "{path}".to_string()
            ])))
        );
        // MIME criterion is required for the second rule.
        assert_eq!(
            registry.resolve(&txt, FileKind::Text, Some("image/png")),
            None
        );
        // Kind/extensions match independently.
        let other = entry(Path::new("/tmp/readme.md"));
        assert_eq!(
            registry.resolve(&other, FileKind::Text, Some("text/plain")),
            None
        );
    }

    #[test]
    fn rejects_gui_openers_and_invalid_handlers() {
        for command in [
            r#"command = ["xdg-open", "{path}"]"#,
            r#"command = "gio open {path}"
            shell = true"#,
            r#"command = ["firefox", "{path}"]"#,
        ] {
            let text = format!("[[handlers]]\nextension = \"txt\"\n{command}\n");
            let err = Config::parse(&text).unwrap_err();
            assert!(err.contains("GUI opener"), "{err}");
        }
        assert!(Config::parse("[[handlers]]\nextension = \"txt\"\n").is_err());
        assert!(
            Config::parse(
                "[[handlers]]\nextension = \"txt\"\nviewer = \"pager\"\ncommand = [\"less\"]\n"
            )
            .is_err()
        );
        assert!(
            Config::parse("[[handlers]]\nextension = \"txt\"\ncommand = \"less {path}\"\n")
                .is_err()
        );
    }

    #[test]
    fn expands_command_placeholders_for_argv_and_shell() {
        let selected = vec![
            PathBuf::from("/tmp/my file.txt"),
            PathBuf::from("/tmp/other.txt"),
        ];
        let argv = CommandSpec::Argv(vec![
            "tool".to_string(),
            "{path}".to_string(),
            "{dir}".to_string(),
            "{name}".to_string(),
            "{selected}".to_string(),
        ])
        .expand(Path::new("/tmp/my file.txt"), &selected, Path::new("/tmp"));
        assert_eq!(
            argv,
            CommandSpec::Argv(vec![
                "tool".to_string(),
                "/tmp/my file.txt".to_string(),
                "/tmp".to_string(),
                "my file.txt".to_string(),
                "/tmp/my file.txt\n/tmp/other.txt".to_string(),
            ])
        );

        let shell = CommandSpec::Shell("cat {path} {selected}".to_string()).expand(
            Path::new("/tmp/my file.txt"),
            &selected,
            Path::new("/tmp"),
        );
        assert_eq!(
            shell,
            CommandSpec::Shell(
                "cat '/tmp/my file.txt' '/tmp/my file.txt' '/tmp/other.txt'".to_string()
            )
        );
    }

    #[test]
    fn theme_and_sort_settings_apply() {
        use ratatui::style::Color;
        let config = Config::parse(
            r##"
            [sort]
            key = "size"
            reverse = true
            dirs_first = false

            [theme]
            name = "default"
            depth = "16"
            colors = { accent = "#ff0000" }
            "##,
        )
        .unwrap();
        let sort = config.sort_config().unwrap();
        assert_eq!(sort.key, SortKey::Size);
        assert!(sort.reverse);
        assert!(!sort.dirs_first);
        let theme = config.theme().unwrap();
        assert!(matches!(
            theme.accent,
            Color::Red | Color::LightRed | Color::Yellow | Color::Magenta
        ));
    }

    #[test]
    fn key_chord_parser_handles_common_forms() {
        assert_eq!(KeyChord::parse("Space").unwrap().code, KeyCode::Char(' '));
        assert_eq!(
            KeyChord::parse("Ctrl+c").unwrap().modifiers,
            KeyModifiers::CONTROL
        );
        assert_eq!(KeyChord::parse("Alt+Left").unwrap().code, KeyCode::Left);
        assert_eq!(KeyChord::parse("Shift+Tab").unwrap().code, KeyCode::BackTab);
        assert_eq!(KeyChord::parse("+").unwrap().code, KeyCode::Char('+'));
        assert!(KeyChord::parse("Hyper+x").is_err());
    }

    #[test]
    fn configured_editor_overrides_and_empty_editor_is_invalid() {
        let config = Config::parse("editor = \"nvim\"").unwrap();
        assert_eq!(config.editor.as_deref(), Some("nvim"));
        assert!(Config::parse("editor = \"  \"").is_err());
    }

    #[test]
    fn entry_helper_permissions_compile() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("a.txt");
        fs::write(&path, b"x").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(entry(&path).mode, 0o644);
    }
}
