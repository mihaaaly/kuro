//! Keeps user-facing documentation in sync with the CLI, keymap, and config
//! schema, and verifies that documentation examples parse.

use std::collections::BTreeSet;
use std::path::Path;

use crate::config::{
    ActionId, CONFIG_VERSION, Config, KeyMap, MAX_PREVIEW_TEXT_BYTES, default_config_text,
};
use crate::ui::theme::{BUILTIN_THEMES, THEME_ROLES};

const README: &str = include_str!("../README.md");
const KEYBINDINGS: &str = include_str!("../docs/KEYBINDINGS.md");
const CONFIG: &str = include_str!("../docs/CONFIG.md");
const MAN_PAGE: &str = include_str!("../man/kuro.1");
const CHANGELOG: &str = include_str!("../CHANGELOG.md");
const CONTRIBUTING: &str = include_str!("../CONTRIBUTING.md");

/// Extracts the bodies of fenced code blocks tagged with `info` (for example
/// `toml`).
fn code_blocks(text: &str, info: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut lines = text.lines();
    let fence = format!("```{info}");
    while let Some(line) = lines.next() {
        if line.trim() != fence {
            continue;
        }
        let mut body = String::new();
        for line in lines.by_ref() {
            if line.trim() == "```" {
                break;
            }
            body.push_str(line);
            body.push('\n');
        }
        blocks.push(body);
    }
    blocks
}

fn strip_roff(value: &str) -> String {
    value.replace("\\-", "-")
}

const CLI_FLAGS: &[&str] = &[
    "--select",
    "--cwd-file",
    "--print-cwd",
    "--print-selection",
    "--config",
    "--write-config",
    "--restore",
    "--help",
    "--version",
];

#[test]
fn cli_help_readme_and_man_page_list_every_option() {
    let usage = crate::usage_text();
    assert!(usage.contains("-h"));
    assert!(usage.contains("-V"));
    let man = strip_roff(MAN_PAGE);
    for flag in CLI_FLAGS {
        assert!(usage.contains(flag), "--help output is missing {flag}");
        assert!(README.contains(flag), "README is missing {flag}");
        assert!(man.contains(flag), "man page is missing {flag}");
    }
    let version = env!("CARGO_PKG_VERSION");
    assert!(CHANGELOG.contains(&format!("[{version}]")));
    assert!(MAN_PAGE.contains(&format!("kuro {version}")));
}

#[test]
fn keybindings_doc_lists_every_action_default_keys_and_description() {
    let keymap = KeyMap::default();
    for action in ActionId::all() {
        let name = action.name();
        let row = KEYBINDINGS
            .lines()
            .find(|line| line.contains(&format!("`{name}`")))
            .unwrap_or_else(|| panic!("docs/KEYBINDINGS.md is missing action {name}"));
        let keys = keymap.keys_for(*action);
        assert!(!keys.is_empty(), "default keymap should bind {name}");
        for key in keys {
            let label = key.to_string();
            assert!(
                row.contains(&label),
                "docs/KEYBINDINGS.md is missing default key {label} for {name}"
            );
        }
        assert!(
            row.contains(action.description()),
            "docs/KEYBINDINGS.md is missing description for {name}"
        );
    }
    assert!(KEYBINDINGS.contains("Text pager"));
    assert!(KEYBINDINGS.contains("Image viewer"));
    assert!(KEYBINDINGS.contains("Hex viewer"));
    assert!(KEYBINDINGS.contains("Archive browser"));
    assert!(KEYBINDINGS.contains("PDF viewer"));
    assert!(KEYBINDINGS.contains("Content search results"));
    assert!(CONFIG.contains("[search]"));
    assert!(CONFIG.contains("[session]"));
    assert!(CONFIG.contains("[history]"));
}

#[test]
fn config_doc_covers_schema_defaults_themes_roles_and_env() {
    assert!(CONFIG.contains(&format!("version = {CONFIG_VERSION}")));
    assert!(CONFIG.contains("8388608"));
    assert_eq!(MAX_PREVIEW_TEXT_BYTES, 8 * 1024 * 1024);
    assert!(CONFIG.contains("65536"));

    // Every key/section emitted by --write-config must be documented.
    for line in default_config_text().lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(section) = trimmed
            .strip_prefix("[[")
            .and_then(|rest| rest.strip_suffix("]]"))
        {
            assert!(
                CONFIG.contains(&format!("[[{section}]]")),
                "docs/CONFIG.md is missing [[{section}]]"
            );
        } else if let Some(section) = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            assert!(
                CONFIG.contains(&format!("[{section}]")),
                "docs/CONFIG.md is missing [{section}]"
            );
        } else if let Some((key, _)) = trimmed.split_once(" = ")
            && !key.is_empty()
            && key
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            assert!(
                CONFIG.contains(key),
                "docs/CONFIG.md is missing config key {key}"
            );
        }
    }

    let schema_terms = [
        "version",
        "hidden_files",
        "follow_symlinks",
        "mouse",
        "editor",
        "[sort]",
        "key",
        "reverse",
        "dirs_first",
        "[layout]",
        "tabs",
        "preview",
        "parent",
        "dir_sizes",
        "[preview]",
        "text_max_bytes",
        "cache_entries",
        "image_cache_entries",
        "pdf_cache_pages",
        "[delete]",
        "use_trash",
        "cross_device_trash",
        "[git]",
        "show_status",
        "diff_preview",
        "[search]",
        "engine",
        "regex",
        "max_hits",
        "max_file_bytes",
        "max_files",
        "[history]",
        "persist_journal",
        "frecency",
        "[session]",
        "restore",
        "[tmux]",
        "target",
        "path_style",
        "XDG_STATE_HOME",
        "[theme]",
        "name",
        "depth",
        "[theme.colors]",
        "[keybindings]",
        "[[handlers]]",
        "kind",
        "extension",
        "mime",
        "glob",
        "viewer",
        "command",
        "shell",
        "[[actions]]",
        "description",
        "keys",
        "[[previewers]]",
        "output",
        "timeout_ms",
        "max_bytes",
        "[external.media]",
        "[external.image]",
        "[external.pdf]",
        "KURO_MOUSE",
        "KURO_TRASH_DIR",
        "EDITOR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "PATH",
        "COLORTERM",
        "TERM",
    ];
    for term in schema_terms {
        assert!(
            CONFIG.contains(term),
            "docs/CONFIG.md is missing schema term {term}"
        );
    }
    for theme in BUILTIN_THEMES {
        assert!(
            CONFIG.contains(theme),
            "docs/CONFIG.md is missing theme {theme}"
        );
    }
    for role in THEME_ROLES {
        assert!(
            CONFIG.contains(role),
            "docs/CONFIG.md is missing theme role {role}"
        );
    }
}

#[test]
fn documented_toml_examples_parse() {
    let mut blocks: Vec<(&str, String)> = Vec::new();
    for block in code_blocks(CONFIG, "toml") {
        blocks.push(("CONFIG", block));
    }
    for block in code_blocks(README, "toml") {
        blocks.push(("README", block));
    }
    assert!(!blocks.is_empty());
    for (source, block) in blocks {
        Config::parse(&block).unwrap_or_else(|err| {
            panic!("invalid TOML example in {source}:\n{block}\nerror: {err}")
        });
    }
    Config::parse(&default_config_text()).expect("--write-config template must parse");
}

fn check_local_links(file: &str, text: &str) {
    let base = Path::new(file).parent().unwrap_or_else(|| Path::new("."));
    let mut missing = BTreeSet::new();
    for line in text.lines() {
        let mut rest = line;
        while let Some((_, after)) = rest.split_once("](") {
            let Some((target, _)) = after.split_once(')') else {
                break;
            };
            rest = after;
            let target = target.trim();
            if target.is_empty()
                || target.starts_with("http://")
                || target.starts_with("https://")
                || target.starts_with("mailto:")
                || target.starts_with('#')
            {
                continue;
            }
            let path_part = target.split('#').next().unwrap_or(target);
            if path_part.is_empty() {
                continue;
            }
            let resolved = base.join(path_part);
            if !resolved.exists() {
                missing.insert(format!("{file}: {target} -> {}", resolved.display()));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "broken local documentation links:\n{}",
        missing.into_iter().collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn local_documentation_links_resolve() {
    check_local_links("README.md", README);
    check_local_links("CONTRIBUTING.md", CONTRIBUTING);
    for (name, text) in [
        ("docs/KEYBINDINGS.md", KEYBINDINGS),
        ("docs/CONFIG.md", CONFIG),
        ("docs/PACKAGING.md", include_str!("../docs/PACKAGING.md")),
        ("docs/TESTING.md", include_str!("../docs/TESTING.md")),
    ] {
        check_local_links(name, text);
    }
}

#[test]
fn man_page_mentions_environment_and_config_paths() {
    let man = strip_roff(MAN_PAGE);
    for term in [
        "config.toml",
        "EDITOR",
        "KURO_MOUSE",
        "KURO_TRASH_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "TERM=dumb",
        "OSC 52",
        "TERMINAL-ONLY",
    ] {
        assert!(man.contains(term), "man page is missing {term}");
    }
}

#[test]
fn keybindings_doc_lists_command_mode_surface() {
    for info in crate::app::command::COMMAND_TABLE {
        let needle = format!(":{}", info.name);
        assert!(
            KEYBINDINGS.contains(&needle),
            "docs/KEYBINDINGS.md is missing command {needle}"
        );
    }
    assert!(README.contains("command mode"));
}
