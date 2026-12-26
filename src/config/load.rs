//! Config loading, validation, compilation, and default template generation.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::fs::{SortConfig, SortKey};
use crate::preview::external::{ExternalOutput, ExternalPreviewerSpec};
use crate::ui::theme::{self, ColorDepth, Theme};

use super::command::CommandSpec;
use super::handlers::{HandlerRegistry, parse_matchers, validate_terminal_command};
use super::keymap::{ActionId, KeyChord, KeyMap};
use super::schema::{
    ActionConfig, CONFIG_VERSION, CompiledAction, Config, ExternalCommandConfig, ExternalHandlers,
    ExternalPreviewerConfig, MAX_PREVIEW_TEXT_BYTES, StringList,
};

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
        if !(1..=CONFIG_VERSION).contains(&self.version) {
            return Err(format!(
                "unsupported config version {} (this build supports versions 1–{CONFIG_VERSION})",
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
        self.delete.cross_device_trash()?;
        self.tmux.path_style()?;
        if self.tmux.target.trim().is_empty() {
            return Err("tmux.target must not be empty".to_string());
        }
        crate::fs::content_search::SearchEngine::parse(&self.search.engine)?;
        if !(1..=crate::fs::content_search::MAX_SEARCH_HITS).contains(&self.search.max_hits) {
            return Err(format!(
                "search.max_hits = {} is out of range (expected 1–{})",
                self.search.max_hits,
                crate::fs::content_search::MAX_SEARCH_HITS
            ));
        }
        if self.search.max_file_bytes == 0
            || self.search.max_file_bytes > crate::fs::content_search::MAX_SEARCH_FILE_BYTES
        {
            return Err(format!(
                "search.max_file_bytes = {} is out of range (expected 1–{})",
                self.search.max_file_bytes,
                crate::fs::content_search::MAX_SEARCH_FILE_BYTES
            ));
        }
        if !(1..=crate::fs::content_search::MAX_SEARCH_FILES).contains(&self.search.max_files) {
            return Err(format!(
                "search.max_files = {} is out of range (expected 1–{})",
                self.search.max_files,
                crate::fs::content_search::MAX_SEARCH_FILES
            ));
        }
        self.sort_config()?;
        self.theme()?;
        self.keymap()?;
        self.external_previewers()?;
        self.external_handlers()?;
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

    pub fn compiled_actions(&self) -> Result<Vec<CompiledAction>, String> {
        let mut compiled = Vec::with_capacity(self.actions.len());
        for (index, action) in self.actions.iter().enumerate() {
            compiled.push(
                compile_action(action)
                    .map_err(|err| format!("actions[{index}] ({}): {err}", action.name.trim()))?,
            );
        }
        for (index, action) in compiled.iter().enumerate() {
            if compiled[..index]
                .iter()
                .any(|other| other.name == action.name)
            {
                return Err(format!(
                    "actions[{index}]: duplicate action name '{}'",
                    action.name
                ));
            }
        }
        Ok(compiled)
    }

    pub fn keymap(&self) -> Result<KeyMap, String> {
        let actions = self.compiled_actions()?;
        KeyMap::from_config_with_actions(&self.keybindings, &actions)
    }

    pub fn external_previewers(&self) -> Result<Vec<ExternalPreviewerSpec>, String> {
        self.previewers
            .iter()
            .enumerate()
            .map(|(index, config)| {
                compile_external_previewer(config)
                    .map_err(|err| format!("previewers[{index}]: {err}"))
            })
            .collect()
    }

    pub fn external_handlers(&self) -> Result<ExternalHandlers, String> {
        let compile = |slot: &Option<ExternalCommandConfig>, name: &str| match slot {
            Some(config) => compile_command(&config.command, config.shell, name)
                .map(Some)
                .map_err(|err| format!("external.{name}: {err}")),
            None => Ok(None),
        };
        Ok(ExternalHandlers {
            media: compile(&self.external.media, "media")?,
            image: compile(&self.external.image, "image")?,
            pdf: compile(&self.external.pdf, "pdf")?,
        })
    }

    pub fn handlers(&self) -> Result<HandlerRegistry, String> {
        HandlerRegistry::from_config(&self.handlers)
    }
}

fn compile_action(action: &ActionConfig) -> Result<CompiledAction, String> {
    let name = normalize_action_name(&action.name)?;
    if ActionId::parse(&name).is_ok() {
        return Err(format!("name '{name}' is reserved by a built-in action"));
    }
    let description = action
        .description
        .as_deref()
        .map(str::trim)
        .filter(|description| !description.is_empty())
        .unwrap_or("custom action")
        .to_string();
    if let Some(keys) = &action.keys {
        if keys.items().is_empty() || keys.items().iter().all(|key| key.trim().is_empty()) {
            return Err("keys must not be empty".to_string());
        }
        for key in keys.items() {
            KeyChord::parse(key)?;
        }
    }
    let command = compile_command(&action.command, action.shell, "command")?;
    Ok(CompiledAction {
        name,
        description,
        keys: action.keys.clone(),
        command,
    })
}

fn normalize_action_name(value: &str) -> Result<String, String> {
    let name = value.trim().to_ascii_lowercase().replace('-', "_");
    if name.is_empty() {
        return Err("action name must not be empty".to_string());
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return Err(format!(
            "invalid action name '{value}' (use letters, digits, '_' or '-')"
        ));
    }
    Ok(name)
}

fn compile_external_previewer(
    config: &ExternalPreviewerConfig,
) -> Result<ExternalPreviewerSpec, String> {
    let matchers = parse_matchers(
        &config.kind,
        &config.extension,
        &config.mime,
        &config.glob,
        true,
    )?;
    let output = match &config.output {
        Some(value) => ExternalOutput::parse(value)?,
        None => ExternalOutput::Text,
    };
    let timeout_ms = config.timeout_ms.unwrap_or(2000);
    if !(50..=30_000).contains(&timeout_ms) {
        return Err(format!(
            "timeout_ms = {timeout_ms} is out of range (expected 50–30000)"
        ));
    }
    let default_max = match output {
        ExternalOutput::Text => 64 * 1024,
        ExternalOutput::Image => 4 * 1024 * 1024,
    };
    let max_bytes = config.max_bytes.unwrap_or(default_max);
    if !(1..=16 * 1024 * 1024).contains(&max_bytes) {
        return Err(format!(
            "max_bytes = {max_bytes} is out of range (expected 1–{})",
            16 * 1024 * 1024
        ));
    }
    let command = compile_command(&config.command, config.shell, "command")?;
    Ok(ExternalPreviewerSpec {
        kind: matchers.kind,
        extensions: matchers.extensions,
        mimes: matchers.mimes,
        globs: matchers.globs,
        command,
        output,
        timeout_ms,
        max_bytes,
    })
}

pub(super) fn compile_command(
    command: &StringList,
    shell: Option<bool>,
    label: &str,
) -> Result<CommandSpec, String> {
    let spec = match command {
        StringList::Many(argv) => {
            if shell == Some(true) {
                return Err(
                    "shell = true requires a command string; use argv with shell = false"
                        .to_string(),
                );
            }
            if argv.is_empty() || argv.first().is_some_and(|arg| arg.trim().is_empty()) {
                return Err(format!("{label} argv must not be empty"));
            }
            CommandSpec::Argv(argv.clone())
        }
        StringList::One(line) => {
            if shell != Some(true) {
                return Err(
                    "command string requires shell = true; prefer an argv array without a shell"
                        .to_string(),
                );
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return Err(format!("{label} string must not be empty"));
            }
            CommandSpec::Shell(trimmed.to_string())
        }
    };
    let (program, args) = spec.program_and_args();
    validate_terminal_command(&program, &args)?;
    Ok(spec)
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
dir_sizes = false   # compute recursive apparent directory sizes (toggle with z)

[preview]
text_max_bytes = 65536
cache_entries = 32
image_cache_entries = 8
pdf_cache_pages = 4

[delete]
use_trash = true
cross_device_trash = "home"  # home | refuse

[git]
show_status = false   # git status badges (M/A/?/!)
diff_preview = false  # allow diff preview for modified files

[search]
engine = "builtin"    # builtin | ripgrep
regex = false         # treat queries as regex (or prefix with re:)
max_hits = 1000
max_file_bytes = 1048576
max_files = 20000

[history]
persist_journal = false  # persist undo journal to $XDG_STATE_HOME/kuro/journal
frecency = false         # record visited directories for :z / :zi jumps

[session]
restore = false       # restore tabs/history from $XDG_STATE_HOME/kuro/session.toml

[tmux]
target = "{{last}}"     # default tmux pane target for Alt+s / :send
path_style = "relative"  # relative | absolute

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
# Placeholders: {{path}}, {{dir}}, {{name}}, {{selected}}, {{paths}}, {{paths0}}.
#
# [[handlers]]
# glob = "*.log"
# viewer = "pager"
#
# [[handlers]]
# extension = "mp3"
# command = ["mpv", "--vo=tct", "{{path}}"]

# Custom actions: bind a command template to keys and/or `[keybindings]`.
# [[actions]]
# name = "git-status"
# description = "git status in current directory"
# keys = ["F2"]
# command = ["git", "-C", "{{dir}}", "status"]

# External-command previewers: output = "text" (default) or "image".
# [[previewers]]
# extension = "org"
# command = ["head", "-n", "40", "{{path}}"]
# output = "text"
# timeout_ms = 2000
# max_bytes = 65536

# Optional terminal-safe external openers (ignored when not found in PATH):
# [external.media]
# command = ["mpv", "--vo=tct", "{{path}}"]
# [external.pdf]
# command = ["chafa", "{{path}}"]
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
