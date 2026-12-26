//! TOML configuration schema structs and defaults.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::command::CommandSpec;

pub const CONFIG_VERSION: u32 = 2;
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
    pub git: GitSettings,
    pub search: SearchSettings,
    pub history: HistorySettings,
    pub session: SessionSettings,
    pub tmux: TmuxSettings,
    pub theme: ThemeSettings,
    pub keybindings: BTreeMap<String, StringList>,
    pub actions: Vec<ActionConfig>,
    pub previewers: Vec<ExternalPreviewerConfig>,
    pub handlers: Vec<HandlerConfig>,
    pub external: ExternalSettings,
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
            git: GitSettings::default(),
            search: SearchSettings::default(),
            history: HistorySettings::default(),
            session: SessionSettings::default(),
            tmux: TmuxSettings::default(),
            theme: ThemeSettings::default(),
            keybindings: BTreeMap::new(),
            actions: Vec::new(),
            previewers: Vec::new(),
            handlers: Vec::new(),
            external: ExternalSettings::default(),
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
    /// Compute and display recursive apparent directory sizes in the current pane.
    pub dir_sizes: bool,
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self {
            tabs: 1,
            preview: true,
            parent: true,
            dir_sizes: false,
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

/// Fallback behavior when a per-mount trash directory cannot be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrossDeviceTrash {
    /// Copy into the home trash (default, backward compatible).
    #[default]
    Home,
    /// Refuse the trash operation and suggest permanent deletion.
    Refuse,
}

impl CrossDeviceTrash {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "home" => Ok(Self::Home),
            "refuse" => Ok(Self::Refuse),
            other => Err(format!(
                "invalid delete.cross_device_trash `{other}` (expected `home` or `refuse`)"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeleteSettings {
    /// When false, the default delete action asks for permanent deletion.
    pub use_trash: bool,
    /// Fallback when a per-mount trash directory cannot be created: `"home"` or `"refuse"`.
    pub cross_device_trash: String,
}

impl Default for DeleteSettings {
    fn default() -> Self {
        Self {
            use_trash: true,
            cross_device_trash: "home".to_string(),
        }
    }
}

impl DeleteSettings {
    pub fn cross_device_trash(&self) -> Result<CrossDeviceTrash, String> {
        CrossDeviceTrash::parse(&self.cross_device_trash)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchSettings {
    /// Search engine: "builtin" or "ripgrep" (falls back to builtin).
    pub engine: String,
    /// Treat content-search queries as regular expressions by default.
    pub regex: bool,
    /// Maximum number of hits returned per search.
    pub max_hits: usize,
    /// Maximum bytes read from any single file.
    pub max_file_bytes: usize,
    /// Maximum number of files inspected per search.
    pub max_files: usize,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            engine: "builtin".to_string(),
            regex: false,
            max_hits: 1000,
            max_file_bytes: 1024 * 1024,
            max_files: 20_000,
        }
    }
}

/// Optional persistent journal and frecency settings.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct HistorySettings {
    /// Persist the undo journal to the user state directory across runs.
    pub persist_journal: bool,
    /// Record visited directories for `:z` / `:zi` frecency jumps.
    pub frecency: bool,
}

/// Optional session persistence settings.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SessionSettings {
    /// Restore the saved session on startup (same as `--restore`).
    pub restore: bool,
}

/// Path formatting style for sending paths to a tmux pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TmuxPathStyle {
    #[default]
    Relative,
    Absolute,
}

impl TmuxPathStyle {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "relative" => Ok(Self::Relative),
            "absolute" => Ok(Self::Absolute),
            other => Err(format!(
                "invalid tmux.path_style `{other}` (expected `relative` or `absolute`)"
            )),
        }
    }
}

/// Settings for sending marked/selected paths to a tmux pane (`Alt+s` / `:send`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TmuxSettings {
    /// Default tmux target pane (default: `"{last}"`).
    pub target: String,
    /// `"relative"` (relative to target pane cwd) or `"absolute"`.
    pub path_style: String,
}

impl Default for TmuxSettings {
    fn default() -> Self {
        Self {
            target: "{last}".to_string(),
            path_style: "relative".to_string(),
        }
    }
}

impl TmuxSettings {
    pub fn path_style(&self) -> Result<TmuxPathStyle, String> {
        TmuxPathStyle::parse(&self.path_style)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct GitSettings {
    /// Show compact git status badges next to entries.
    pub show_status: bool,
    /// Allow the selected file preview to switch to a git diff.
    pub diff_preview: bool,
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

/// One configured custom action bound to a key or `[keybindings]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionConfig {
    pub name: String,
    pub description: Option<String>,
    /// Optional default chords; `[keybindings] <name> = ...` overrides them.
    pub keys: Option<StringList>,
    pub command: StringList,
    pub shell: Option<bool>,
}

/// One configured external-command previewer rule.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalPreviewerConfig {
    pub kind: Option<String>,
    pub extension: Option<StringList>,
    pub mime: Option<StringList>,
    pub glob: Option<StringList>,
    pub command: StringList,
    pub shell: Option<bool>,
    /// `text` (default) or `image`.
    pub output: Option<String>,
    pub timeout_ms: Option<u64>,
    pub max_bytes: Option<usize>,
}

/// Optional terminal-safe external commands for media/image/PDF opening.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ExternalSettings {
    pub media: Option<ExternalCommandConfig>,
    pub image: Option<ExternalCommandConfig>,
    pub pdf: Option<ExternalCommandConfig>,
}

/// A configured external command template.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalCommandConfig {
    pub command: StringList,
    pub shell: Option<bool>,
}

/// Validated custom action command and metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledAction {
    pub name: String,
    pub description: String,
    pub keys: Option<StringList>,
    pub command: CommandSpec,
}

/// Compiled optional external openers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExternalHandlers {
    pub media: Option<CommandSpec>,
    pub image: Option<CommandSpec>,
    pub pdf: Option<CommandSpec>,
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
