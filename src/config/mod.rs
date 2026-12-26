//! User configuration: TOML schema, validation, keybindings, command expansion,
//! and terminal handler registry.

mod command;
mod glob;
mod handlers;
mod keymap;
mod load;
mod schema;

pub use command::{CommandSpec, InternalViewer, command_available};
pub(crate) use glob::{glob_match, glob_match_ci};
pub use handlers::{HandlerAction, HandlerRegistry};
#[cfg(test)]
pub use keymap::KeyChord;
pub use keymap::{ActionId, KeyMap};
#[cfg(test)]
pub use load::default_config_text;
pub use load::{default_config_path, write_default_config};
#[cfg(test)]
pub use schema::{CONFIG_VERSION, StringList};
pub use schema::{
    CompiledAction, Config, CrossDeviceTrash, ExternalHandlers, MAX_PREVIEW_TEXT_BYTES,
    TmuxPathStyle,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{FileEntry, SortKey};
    use crate::open::FileKind;
    use crate::preview::external::ExternalOutput;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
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
            move_down = ["b", "Down"]
            help = "F1"
            "#,
        )
        .unwrap();
        let keymap = config.keymap().unwrap();
        let map = KeyMap::from_config(&config.keybindings).unwrap();
        assert_eq!(
            map.action_for(&KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)),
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
            "toggle_dir_sizes".to_string(),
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
        let paths0_file = Path::new("/tmp/kuro-paths0-test");
        let argv = CommandSpec::Argv(vec![
            "tool".to_string(),
            "{path}".to_string(),
            "{dir}".to_string(),
            "{name}".to_string(),
            "{selected}".to_string(),
            "{paths}".to_string(),
            "{paths0}".to_string(),
        ])
        .expand_with_paths0_file(
            Path::new("/tmp/my file.txt"),
            &selected,
            Path::new("/tmp"),
            Some(paths0_file),
        );
        assert_eq!(
            argv,
            CommandSpec::Argv(vec![
                "tool".to_string(),
                "/tmp/my file.txt".to_string(),
                "/tmp".to_string(),
                "my file.txt".to_string(),
                "/tmp/my file.txt\n/tmp/other.txt".to_string(),
                "/tmp/my file.txt\n/tmp/other.txt".to_string(),
                "/tmp/kuro-paths0-test".to_string(),
            ])
        );

        let shell = CommandSpec::Shell("cat {path} {selected} {paths} {paths0}".to_string())
            .expand_with_paths0_file(
                Path::new("/tmp/my file.txt"),
                &selected,
                Path::new("/tmp"),
                Some(paths0_file),
            );
        assert_eq!(
            shell,
            CommandSpec::Shell(
                "cat '/tmp/my file.txt' '/tmp/my file.txt' '/tmp/other.txt' '/tmp/my file.txt'\n'/tmp/other.txt' '/tmp/kuro-paths0-test'".to_string()
            )
        );
    }

    #[test]
    fn prepare_paths0_creates_nul_file_runs_cleanly_and_cleans_up() {
        let selected = vec![
            PathBuf::from("/tmp/a b.txt"),
            PathBuf::from("/tmp/quote'name\nline.txt"),
        ];
        let spec = CommandSpec::Shell("cat {paths0}".to_string());
        let (expanded, temp) = spec
            .prepare(&selected[0], &selected, Path::new("/tmp"))
            .unwrap();
        let temp = temp.expect("paths0 should materialize temp file");
        let temp_path = temp.path().to_path_buf();
        let raw = fs::read(&temp_path).unwrap();
        assert_eq!(raw, b"/tmp/a b.txt\0/tmp/quote'name\nline.txt\0".as_slice());
        let CommandSpec::Shell(line) = expanded else {
            panic!("expected shell spec");
        };
        assert!(!line.contains('\0'));
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(&line)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, raw);
        drop(temp);
        assert!(!temp_path.exists());
    }

    #[test]
    fn placeholders_are_not_reexpanded_and_shell_quotes_hostile_names() {
        let hostile = Path::new("/tmp/{dir}';rm -rf #$(id)\nname.txt");
        let argv = CommandSpec::Argv(vec!["--file={path}".to_string(), "{name}".to_string()])
            .expand(hostile, &[], Path::new("/tmp"));
        assert_eq!(
            argv,
            CommandSpec::Argv(vec![
                "--file=/tmp/{dir}';rm -rf #$(id)\nname.txt".to_string(),
                "{dir}';rm -rf #$(id)\nname.txt".to_string(),
            ])
        );

        let shell =
            CommandSpec::Shell("cat {path}".to_string()).expand(hostile, &[], Path::new("/tmp"));
        let CommandSpec::Shell(line) = shell else {
            panic!("expected shell command");
        };
        assert_eq!(
            line,
            "cat '/tmp/{dir}'\\'';rm -rf #$(id)\nname.txt'".to_string()
        );

        let hostile_paths = vec![
            PathBuf::from("/tmp/{paths}'; echo no.txt"),
            PathBuf::from("/tmp/space name.txt"),
        ];
        let paths0_file = Path::new("/tmp/kuro-paths0-hostile");
        let argv = CommandSpec::Argv(vec![
            "tool".to_string(),
            "{paths}".to_string(),
            "{paths0}".to_string(),
        ])
        .expand_with_paths0_file(
            &hostile_paths[0],
            &hostile_paths,
            Path::new("/tmp"),
            Some(paths0_file),
        );
        assert_eq!(
            argv,
            CommandSpec::Argv(vec![
                "tool".to_string(),
                "/tmp/{paths}'; echo no.txt\n/tmp/space name.txt".to_string(),
                "/tmp/kuro-paths0-hostile".to_string(),
            ])
        );
        let shell = CommandSpec::Shell("tool {paths}".to_string()).expand(
            &hostile_paths[0],
            &hostile_paths,
            Path::new("/tmp"),
        );
        assert_eq!(
            shell,
            CommandSpec::Shell(
                "tool '/tmp/{paths}'\\''; echo no.txt'\n'/tmp/space name.txt'".to_string()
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
    #[test]
    fn custom_actions_validate_and_bind_keys() {
        let config = Config::parse(
            r#"
            [[actions]]
            name = "show-name"
            description = "print selected name"
            keys = ["F2", "b"]
            command = ["echo", "{name}"]

            [[actions]]
            name = "extra"
            command = "printf %s {path}"
            shell = true

            [keybindings]
            extra = "F3"
            "#,
        )
        .unwrap();
        let actions = config.compiled_actions().unwrap();
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].name, "show_name");
        let keymap = config.keymap().unwrap();
        assert_eq!(
            keymap.action_for(&KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE)),
            Some(ActionId::Custom(0))
        );
        assert_eq!(
            keymap.action_for(&KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE)),
            Some(ActionId::Custom(1))
        );
        let help = keymap.help_entries();
        assert!(help.iter().any(|(keys, description)| {
            keys.contains("F2") && description.contains("show_name")
        }));
        assert!(help.iter().any(|(keys, _)| keys.contains("F3")));

        // Conflicting custom binding against a built-in key is rejected.
        assert!(
            Config::parse(
                r#"
                [[actions]]
                name = "bad"
                keys = "q"
                command = ["echo", "x"]
                "#
            )
            .is_err()
        );
        // Duplicate and reserved action names are rejected.
        assert!(
            Config::parse(
                r#"
                [[actions]]
                name = "dup"
                command = ["echo", "x"]
                [[actions]]
                name = "dup"
                command = ["echo", "y"]
                "#
            )
            .is_err()
        );
        assert!(
            Config::parse(
                r#"
                [[actions]]
                name = "quit"
                command = ["echo", "x"]
                "#
            )
            .is_err()
        );
        // GUI openers are rejected in custom actions too.
        assert!(
            Config::parse(
                r#"
                [[actions]]
                name = "gui"
                keys = "F4"
                command = ["xdg-open", "{path}"]
                "#
            )
            .is_err()
        );
        assert!(
            Config::parse(
                r#"
                [[actions]]
                name = "bad-name!"
                keys = "F4"
                command = ["echo", "x"]
                "#
            )
            .is_err()
        );
    }

    #[test]
    fn external_previewers_and_handlers_validate_commands() {
        let config = Config::parse(
            r#"
            [[previewers]]
            extension = ["log", ".txt"]
            glob = "*.log"
            command = ["head", "-n", "5", "{path}"]
            output = "text"
            timeout_ms = 500
            max_bytes = 256

            [[previewers]]
            kind = "image"
            command = "cat {path}"
            shell = true
            output = "image"
            timeout_ms = 3000
            max_bytes = 100000

            [external.media]
            command = ["mpv", "--vo=tct", "{path}"]

            [external.pdf]
            command = ["chafa", "{path}"]
            "#,
        )
        .unwrap();
        let previewers = config.external_previewers().unwrap();
        assert_eq!(previewers.len(), 2);
        assert_eq!(previewers[0].extensions, vec!["log", "txt"]);
        assert_eq!(previewers[0].timeout_ms, 500);
        assert_eq!(previewers[0].max_bytes, 256);
        assert_eq!(previewers[0].output, ExternalOutput::Text);
        assert_eq!(previewers[1].output, ExternalOutput::Image);
        assert!(previewers[1].kind == Some(FileKind::Image));
        let external = config.external_handlers().unwrap();
        assert!(matches!(external.media, Some(CommandSpec::Argv(_))));
        assert!(matches!(external.pdf, Some(CommandSpec::Argv(_))));
        assert!(external.image.is_none());

        for bad in [
            "[[previewers]]\nextension = \"txt\"\ncommand = [\"cat\", \"{path}\"]\noutput = \"video\"",
            "[[previewers]]\nextension = \"txt\"\ncommand = [\"cat\", \"{path}\"]\ntimeout_ms = 10",
            "[[previewers]]\nextension = \"txt\"\ncommand = [\"cat\", \"{path}\"]\nmax_bytes = 0",
            "[[previewers]]\ncommand = [\"cat\", \"{path}\"]",
            "[[previewers]]\nextension = \"txt\"\ncommand = [\"xdg-open\", \"{path}\"]",
            "[[previewers]]\nextension = \"txt\"\ncommand = [\"mpv\", \"{path}\"]",
            "[external.media]\ncommand = [\"mpv\", \"{path}\"]",
            "[external.media]\ncommand = [\"vlc\", \"{path}\"]",
            "[external.pdf]\ncommand = \"chafa {path}\"",
        ] {
            assert!(
                Config::parse(bad).is_err(),
                "expected validation failure for {bad}"
            );
        }
        assert!(
            Config::parse("[external.media]\ncommand = [\"mpv\", \"--vo\", \"tct\", \"{path}\"]")
                .is_ok()
        );
    }

    #[test]
    fn command_availability_checks_path_and_executable_bits() {
        let tmp = TempDir::new().unwrap();
        let tool = tmp.path().join("mytool");
        fs::write(&tool, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(command_available(&CommandSpec::Argv(vec![
            tool.to_string_lossy().into_owned()
        ])));
        assert!(!command_available(&CommandSpec::Argv(vec![
            "kuro-definitely-missing-tool".to_string()
        ])));
        let not_executable = tmp.path().join("plain");
        fs::write(&not_executable, b"x").unwrap();
        fs::set_permissions(&not_executable, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!command_available(&CommandSpec::Argv(vec![
            not_executable.to_string_lossy().into_owned()
        ])));
        assert!(command_available(&CommandSpec::Argv(vec![
            "/bin/sh".to_string()
        ])));
    }

    #[test]
    fn delete_cross_device_trash_validates_modes() {
        let default = Config::default();
        assert_eq!(
            default.delete.cross_device_trash().unwrap(),
            CrossDeviceTrash::Home
        );
        let refuse = Config::parse("[delete]\ncross_device_trash = \"refuse\"").unwrap();
        assert_eq!(
            refuse.delete.cross_device_trash().unwrap(),
            CrossDeviceTrash::Refuse
        );
        let home = Config::parse("[delete]\ncross_device_trash = \"HOME\"").unwrap();
        assert_eq!(
            home.delete.cross_device_trash().unwrap(),
            CrossDeviceTrash::Home
        );
        assert!(Config::parse("[delete]\ncross_device_trash = \"invalid\"").is_err());
    }
}
