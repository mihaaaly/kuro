//! Pure command parser and completion helpers for command mode (`:`).

use std::path::{Path, PathBuf};

use crate::fs::SortKey;
use crate::ui::theme::BUILTIN_THEMES;

use super::ops::expand_tilde;

/// One entry in the static command table used for help, completion, and errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandInfo {
    pub name: &'static str,
    pub usage: &'static str,
}

pub const COMMAND_TABLE: &[CommandInfo] = &[
    CommandInfo {
        name: "cd",
        usage: "cd <path>",
    },
    CommandInfo {
        name: "path",
        usage: "path <path>",
    },
    CommandInfo {
        name: "tabnew",
        usage: "tabnew [path]",
    },
    CommandInfo {
        name: "mkdir",
        usage: "mkdir <name>",
    },
    CommandInfo {
        name: "touch",
        usage: "touch <name>",
    },
    CommandInfo {
        name: "sort",
        usage: "sort <name|size|mtime|extension> [reverse]",
    },
    CommandInfo {
        name: "filter",
        usage: "filter <pattern>",
    },
    CommandInfo {
        name: "theme",
        usage: "theme <name>",
    },
    CommandInfo {
        name: "open",
        usage: "open <path>",
    },
    CommandInfo {
        name: "select",
        usage: "select <path>",
    },
    CommandInfo {
        name: "root",
        usage: "root",
    },
    CommandInfo {
        name: "trash",
        usage: "trash list",
    },
    CommandInfo {
        name: "rename-editor",
        usage: "rename-editor",
    },
    CommandInfo {
        name: "bookmark",
        usage: "bookmark <char> [path]",
    },
    CommandInfo {
        name: "bookmarks",
        usage: "bookmarks",
    },
    CommandInfo {
        name: "jump",
        usage: "jump <char>",
    },
    CommandInfo {
        name: "z",
        usage: "z <query...>",
    },
    CommandInfo {
        name: "zi",
        usage: "zi [query]",
    },
    CommandInfo {
        name: "send",
        usage: "send [target]",
    },
    CommandInfo {
        name: "shell",
        usage: "shell <cmd>",
    },
    CommandInfo {
        name: "q",
        usage: "q",
    },
    CommandInfo {
        name: "quit",
        usage: "quit",
    },
];

pub const SORT_KEY_NAMES: &[&str] = &["name", "size", "mtime", "extension"];

const PATH_COMMANDS: &[&str] = &["cd", "path", "tabnew", "open", "select", "mkdir", "touch"];
/// Maximum directory entries inspected per completion pass so giant directories
/// never stall interactive typing.
const MAX_COMPLETION_SCAN_ENTRIES: usize = 4096;

/// Parsed command mode input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Cd { path: Option<String> },
    TabNew { path: Option<String> },
    Mkdir { name: String },
    Touch { name: String },
    Sort { key: SortKey, reverse: bool },
    Filter { pattern: Option<String> },
    Theme { name: String },
    Open { path: String },
    Select { path: String },
    Root,
    TrashList,
    RenameEditor,
    Bookmark { key: char, path: Option<String> },
    Bookmarks,
    Jump { key: char },
    FrecencyJump { query: String },
    FrecencyInteractive { query: String },
    SendToPane { target: Option<String> },
    Shell { command: String },
    Quit,
}

/// Parses a command line (without the leading `:`).
pub fn parse(line: &str) -> Result<Command, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty command".to_string());
    }
    let (name, rest) = match trimmed.find(char::is_whitespace) {
        Some(index) => (&trimmed[..index], trimmed[index..].trim()),
        None => (trimmed, ""),
    };
    match name {
        "cd" | "path" => Ok(Command::Cd {
            path: (!rest.is_empty()).then(|| rest.to_string()),
        }),
        "tabnew" => Ok(Command::TabNew {
            path: (!rest.is_empty()).then(|| rest.to_string()),
        }),
        "mkdir" => {
            if rest.is_empty() {
                return Err("Usage: :mkdir <name>".to_string());
            }
            Ok(Command::Mkdir {
                name: rest.to_string(),
            })
        }
        "touch" => {
            if rest.is_empty() {
                return Err("Usage: :touch <name>".to_string());
            }
            Ok(Command::Touch {
                name: rest.to_string(),
            })
        }
        "sort" => parse_sort(rest),
        "filter" => Ok(Command::Filter {
            pattern: (!rest.is_empty()).then(|| rest.to_string()),
        }),
        "theme" => {
            if rest.is_empty() {
                return Err("Usage: :theme <name>".to_string());
            }
            Ok(Command::Theme {
                name: rest.to_string(),
            })
        }
        "open" => {
            if rest.is_empty() {
                return Err("Usage: :open <path>".to_string());
            }
            Ok(Command::Open {
                path: rest.to_string(),
            })
        }
        "select" => {
            if rest.is_empty() {
                return Err("Usage: :select <path>".to_string());
            }
            Ok(Command::Select {
                path: rest.to_string(),
            })
        }
        "root" => {
            if !rest.is_empty() {
                return Err("Usage: :root".to_string());
            }
            Ok(Command::Root)
        }
        "trash" => match rest {
            "list" => Ok(Command::TrashList),
            "" => Err("Usage: :trash list".to_string()),
            other => Err(format!(
                "Unknown trash subcommand '{other}' (expected: list)"
            )),
        },
        "rename-editor" => {
            if !rest.is_empty() {
                return Err("Usage: :rename-editor".to_string());
            }
            Ok(Command::RenameEditor)
        }
        "bookmark" => {
            let (raw_key, path_rest) = match rest.find(char::is_whitespace) {
                Some(index) => (&rest[..index], rest[index..].trim()),
                None => (rest, ""),
            };
            let mut chars = raw_key.chars();
            let (Some(key), None) = (chars.next(), chars.next()) else {
                return Err("Usage: :bookmark <char> [path]".to_string());
            };
            if !crate::bookmarks::is_valid_key(key) {
                return Err(format!(
                    "Invalid bookmark key '{key}' (expected a-z or 0-9)"
                ));
            }
            Ok(Command::Bookmark {
                key,
                path: (!path_rest.is_empty()).then(|| path_rest.to_string()),
            })
        }
        "bookmarks" => {
            if !rest.is_empty() {
                return Err("Usage: :bookmarks".to_string());
            }
            Ok(Command::Bookmarks)
        }
        "jump" => {
            let mut chars = rest.chars();
            let (Some(key), None) = (chars.next(), chars.next()) else {
                return Err("Usage: :jump <char>".to_string());
            };
            if key != '\'' && !crate::bookmarks::is_valid_key(key) {
                return Err(format!(
                    "Invalid bookmark key '{key}' (expected a-z, 0-9, or ')"
                ));
            }
            Ok(Command::Jump { key })
        }
        "z" => {
            if rest.is_empty() {
                return Err("Usage: :z <query...>".to_string());
            }
            Ok(Command::FrecencyJump {
                query: rest.to_string(),
            })
        }
        "zi" => Ok(Command::FrecencyInteractive {
            query: rest.to_string(),
        }),
        "send" => Ok(Command::SendToPane {
            target: (!rest.is_empty()).then(|| rest.to_string()),
        }),
        "shell" => {
            if rest.is_empty() {
                return Err("Usage: :shell <cmd>".to_string());
            }
            Ok(Command::Shell {
                command: rest.to_string(),
            })
        }
        "q" | "quit" => {
            if !rest.is_empty() {
                return Err(format!("Usage: :{name}"));
            }
            Ok(Command::Quit)
        }
        other => Err(unknown_command_message(other)),
    }
}

fn parse_sort(rest: &str) -> Result<Command, String> {
    let mut parts = rest.split_whitespace();
    let Some(key) = parts.next() else {
        return Err("Usage: :sort <name|size|mtime|extension> [reverse]".to_string());
    };
    let key = match key.to_ascii_lowercase().as_str() {
        "name" => SortKey::Name,
        "size" => SortKey::Size,
        "mtime" | "modified" => SortKey::Mtime,
        "extension" | "ext" => SortKey::Extension,
        other => {
            return Err(format!(
                "Unknown sort key '{other}' (expected name, size, mtime, or extension)"
            ));
        }
    };
    let reverse = match parts.next() {
        Some(arg) if arg.eq_ignore_ascii_case("reverse") => true,
        Some(other) => {
            return Err(format!(
                "Unknown sort option '{other}' (expected 'reverse')"
            ));
        }
        None => false,
    };
    if parts.next().is_some() {
        return Err("Usage: :sort <name|size|mtime|extension> [reverse]".to_string());
    }
    Ok(Command::Sort { key, reverse })
}

fn unknown_command_message(name: &str) -> String {
    let names: Vec<&str> = COMMAND_TABLE.iter().map(|info| info.name).collect();
    let near: Vec<&str> = names
        .iter()
        .copied()
        .filter(|candidate| edit_distance(name, candidate) <= 2)
        .collect();
    let full = names
        .iter()
        .map(|name| format!(":{name}"))
        .collect::<Vec<_>>()
        .join(", ");
    if near.is_empty() {
        format!("Unknown command ':{name}' (commands: {full})")
    } else {
        let matches = near
            .iter()
            .map(|name| format!(":{name}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Unknown command ':{name}' — did you mean {matches}? (commands: {full})")
    }
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

/// Returns full-line replacement candidates for prefix completion of `line`.
pub fn complete(line: &str, cwd: &Path) -> Vec<String> {
    let token_start = line
        .char_indices()
        .rfind(|(_, ch)| ch.is_whitespace())
        .map_or(0, |(index, ch)| index + ch.len_utf8());
    let prefix = &line[..token_start];
    let token = &line[token_start..];

    if prefix.trim().is_empty() {
        let mut matches: Vec<String> = COMMAND_TABLE
            .iter()
            .map(|info| info.name)
            .filter(|name| name.starts_with(token))
            .map(str::to_string)
            .collect();
        matches.sort();
        matches.dedup();
        return matches;
    }

    let mut parts = prefix.split_whitespace();
    let Some(command) = parts.next() else {
        return Vec::new();
    };
    let arg_index = parts.count();
    let candidates: Vec<String> = match (command, arg_index) {
        ("trash", 0) => {
            if "list".starts_with(token) {
                vec!["list".to_string()]
            } else {
                Vec::new()
            }
        }
        ("sort", 0) => SORT_KEY_NAMES
            .iter()
            .filter(|key| key.starts_with(token))
            .map(|key| (*key).to_string())
            .collect(),
        ("sort", 1) => {
            if "reverse".starts_with(token) {
                vec!["reverse".to_string()]
            } else {
                Vec::new()
            }
        }
        ("theme", 0) => BUILTIN_THEMES
            .iter()
            .filter(|name| name.starts_with(token))
            .map(|name| (*name).to_string())
            .collect(),
        (command, 0) if PATH_COMMANDS.contains(&command) => {
            path_token_completions(command, token, cwd)
        }
        _ => Vec::new(),
    };
    let mut lines: Vec<String> = candidates
        .into_iter()
        .map(|candidate| format!("{prefix}{candidate}"))
        .collect();
    lines.sort();
    lines.dedup();
    lines
}

fn path_token_completions(command: &str, token: &str, cwd: &Path) -> Vec<String> {
    let dirs_only = matches!(command, "cd" | "path" | "tabnew");
    let (dir_part, file_prefix) = match token.rfind('/') {
        Some(index) => (&token[..=index], &token[index + 1..]),
        None => ("", token),
    };
    let (base, candidate_prefix) = if dir_part.is_empty() {
        (cwd.to_path_buf(), String::new())
    } else if dir_part.starts_with('~') {
        let expanded = expand_tilde(dir_part);
        (PathBuf::from(expanded), dir_part.to_string())
    } else if dir_part.starts_with('/') {
        (PathBuf::from(dir_part), dir_part.to_string())
    } else {
        (cwd.join(dir_part), dir_part.to_string())
    };
    let Ok(entries) = std::fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten().take(MAX_COMPLETION_SCAN_ENTRIES) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(file_prefix) {
            continue;
        }
        if name.starts_with('.') && !file_prefix.starts_with('.') {
            continue;
        }
        if dirs_only && !entry.path().is_dir() {
            continue;
        }
        names.push(format!("{candidate_prefix}{name}"));
    }
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_every_command_form() {
        assert_eq!(
            parse("cd alpha/beta").unwrap(),
            Command::Cd {
                path: Some("alpha/beta".to_string())
            }
        );
        assert_eq!(parse("cd").unwrap(), Command::Cd { path: None });
        assert_eq!(
            parse("path /tmp").unwrap(),
            Command::Cd {
                path: Some("/tmp".to_string())
            }
        );
        assert_eq!(parse("tabnew").unwrap(), Command::TabNew { path: None });
        assert_eq!(
            parse("tabnew my dir").unwrap(),
            Command::TabNew {
                path: Some("my dir".to_string())
            }
        );
        assert_eq!(
            parse("mkdir new").unwrap(),
            Command::Mkdir {
                name: "new".to_string()
            }
        );
        assert_eq!(
            parse("touch notes.txt").unwrap(),
            Command::Touch {
                name: "notes.txt".to_string()
            }
        );
        assert_eq!(
            parse("sort size").unwrap(),
            Command::Sort {
                key: SortKey::Size,
                reverse: false
            }
        );
        assert_eq!(
            parse("sort mtime reverse").unwrap(),
            Command::Sort {
                key: SortKey::Mtime,
                reverse: true
            }
        );
        assert_eq!(
            parse("filter foo bar").unwrap(),
            Command::Filter {
                pattern: Some("foo bar".to_string())
            }
        );
        assert_eq!(parse("filter").unwrap(), Command::Filter { pattern: None });
        assert_eq!(
            parse("theme light").unwrap(),
            Command::Theme {
                name: "light".to_string()
            }
        );
        assert_eq!(
            parse("open ./notes.txt").unwrap(),
            Command::Open {
                path: "./notes.txt".to_string()
            }
        );
        assert_eq!(
            parse("select beta").unwrap(),
            Command::Select {
                path: "beta".to_string()
            }
        );
        assert_eq!(parse("root").unwrap(), Command::Root);
        assert_eq!(
            parse("shell echo  'a  b' {path}").unwrap(),
            Command::Shell {
                command: "echo  'a  b' {path}".to_string()
            }
        );
        assert_eq!(parse("q").unwrap(), Command::Quit);
        assert_eq!(parse("quit").unwrap(), Command::Quit);
        assert_eq!(parse("trash list").unwrap(), Command::TrashList);
    }

    #[test]
    fn reports_usage_errors_and_unknown_commands() {
        assert!(parse("   ").is_err());
        assert!(parse("sort").unwrap_err().contains("Usage"));
        assert!(parse("sort bogus").unwrap_err().contains("bogus"));
        assert!(
            parse("sort size sideways")
                .unwrap_err()
                .contains("sideways")
        );
        assert!(parse("mkdir").unwrap_err().contains("Usage"));
        assert!(parse("touch").unwrap_err().contains("Usage"));
        assert!(parse("theme").unwrap_err().contains("Usage"));
        assert!(parse("open").unwrap_err().contains("Usage"));
        assert!(parse("select").unwrap_err().contains("Usage"));
        assert!(parse("shell").unwrap_err().contains("Usage"));
        assert!(parse("root now").unwrap_err().contains("Usage"));
        assert!(parse("quit now").unwrap_err().contains("Usage"));
        assert!(parse("trash").unwrap_err().contains("Usage"));
        assert!(parse("trash empty").unwrap_err().contains("Unknown trash"));

        let near = parse("them").unwrap_err();
        assert!(near.contains(":theme"), "{near}");
        let far = parse("zzz").unwrap_err();
        assert!(far.contains("commands:"), "{far}");
        for info in COMMAND_TABLE {
            assert!(far.contains(&format!(":{}", info.name)), "{far}");
        }
    }

    #[test]
    fn completes_command_names_and_static_arguments() {
        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path();
        assert_eq!(complete("th", cwd), vec!["theme"]);
        assert_eq!(
            complete("t", cwd),
            vec!["tabnew", "theme", "touch", "trash"]
        );
        assert_eq!(complete("trash l", cwd), vec!["trash list"]);
        assert_eq!(complete("so", cwd), vec!["sort"]);
        assert_eq!(complete("sort s", cwd), vec!["sort size"]);
        assert_eq!(complete("sort size r", cwd), vec!["sort size reverse"]);
        assert_eq!(complete("theme l", cwd), vec!["theme light"]);
        assert!(complete("theme zz", cwd).is_empty());
    }

    #[test]
    fn completes_filesystem_paths_relative_and_absolute() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("alpha")).unwrap();
        std::fs::create_dir(tmp.path().join("alpine")).unwrap();
        std::fs::write(tmp.path().join("alpine/file.txt"), b"x").unwrap();
        std::fs::write(tmp.path().join("alpha_hidden"), b"x").unwrap();
        std::fs::write(tmp.path().join(".secret"), b"x").unwrap();

        assert_eq!(complete("cd al", tmp.path()), vec!["cd alpha", "cd alpine"]);
        assert_eq!(
            complete("open alp", tmp.path()),
            vec!["open alpha", "open alpha_hidden", "open alpine"]
        );
        assert_eq!(
            complete("open alpine/f", tmp.path()),
            vec!["open alpine/file.txt"]
        );
        assert_eq!(complete("select .s", tmp.path()), vec!["select .secret"]);
        assert_eq!(
            complete(&format!("cd {}/al", tmp.path().display()), tmp.path()),
            vec![
                format!("cd {}/alpha", tmp.path().display()),
                format!("cd {}/alpine", tmp.path().display())
            ]
        );
    }

    #[test]
    fn complete_handles_multibyte_whitespace_without_panicking() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("alpha")).unwrap();
        assert_eq!(
            complete("cd\u{00a0}al", tmp.path()),
            vec!["cd\u{00a0}alpha".to_string()]
        );
        assert_eq!(
            complete("sort\u{3000}s", tmp.path()),
            vec!["sort\u{3000}size".to_string()]
        );
    }
}
