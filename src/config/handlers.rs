//! Ordered terminal handler registry and GUI-opener safety validation.

use std::path::Path;

use crate::fs::FileEntry;
use crate::open::FileKind;

use super::command::{CommandSpec, InternalViewer};
use super::glob::{glob_match, glob_match_ci};
use super::load::compile_command;
use super::schema::{HandlerConfig, StringList};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandlerAction {
    Internal(InternalViewer),
    Command(CommandSpec),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HandlerMatchers {
    pub(super) kind: Option<FileKind>,
    pub(super) extensions: Vec<String>,
    pub(super) mimes: Vec<String>,
    pub(super) globs: Vec<String>,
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
                .map(str::to_ascii_lowercase)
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

pub(super) fn parse_handler(handler: &HandlerConfig) -> Result<HandlerRule, String> {
    let matchers = parse_matchers(
        &handler.kind,
        &handler.extension,
        &handler.mime,
        &handler.glob,
        true,
    )?;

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
            HandlerAction::Command(compile_command(command, handler.shell, "command")?)
        }
    };

    Ok(HandlerRule { matchers, action })
}

pub(super) fn parse_matchers(
    kind: &Option<String>,
    extension: &Option<StringList>,
    mime: &Option<StringList>,
    glob: &Option<StringList>,
    require_any: bool,
) -> Result<HandlerMatchers, String> {
    let kind = match kind {
        Some(value) => Some(parse_file_kind(value)?),
        None => None,
    };
    let extensions = match extension {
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
    let mimes = match mime {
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
    let globs = match glob {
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
    if require_any
        && kind.is_none()
        && extensions.is_empty()
        && mimes.is_empty()
        && globs.is_empty()
    {
        return Err("needs at least one matcher (kind, extension, mime, or glob)".to_string());
    }
    Ok(HandlerMatchers {
        kind,
        extensions,
        mimes,
        globs,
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

pub(super) fn validate_terminal_command(program: &str, args: &[String]) -> Result<(), String> {
    if is_gui_opener(program, args) {
        return Err(format!(
            "command '{program}' is a GUI opener; kuro is terminal-only"
        ));
    }
    let base = command_basename(program);
    if base == "mpv" && !has_terminal_mpv_vo(args) {
        return Err(
            "mpv requires a terminal video output such as --vo=tct (GUI output is not allowed)"
                .to_string(),
        );
    }
    Ok(())
}

fn command_basename(program: &str) -> String {
    let base = Path::new(program).file_name().map_or_else(
        || program.to_ascii_lowercase(),
        |name| name.to_string_lossy().to_ascii_lowercase(),
    );
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

fn has_terminal_mpv_vo(args: &[String]) -> bool {
    let terminal = ["tct", "kitty", "sixel", "caca", "aa"];
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--vo=") {
            if terminal.contains(&value) {
                return true;
            }
        } else if arg == "--vo"
            && let Some(value) = iter.next()
            && terminal.contains(&value.as_str())
        {
            return true;
        }
    }
    false
}

fn is_gui_opener(program: &str, args: &[String]) -> bool {
    let base = command_basename(program);
    if matches!(
        base.as_str(),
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
            | "brave"
            | "vivaldi"
            | "opera"
            | "epiphany"
            | "midori"
            | "gimp"
            | "eog"
            | "feh"
            | "display"
            | "gwenview"
            | "lximage-qt"
            | "vlc"
            | "totem"
            | "celluloid"
            | "smplayer"
            | "parole"
            | "mplayer"
    ) {
        return true;
    }
    base == "gio"
        && args
            .first()
            .is_some_and(|arg| matches!(arg.as_str(), "open" | "launch"))
}
