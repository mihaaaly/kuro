//! Property-based and fuzz-ish tests for pure logic, config parsing, and
//! malformed media/archive/PDF inputs.

#![cfg(test)]

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use crossterm::event::{KeyCode, KeyModifiers};
use proptest::prelude::*;
use tempfile::TempDir;

use crate::app::command;
use crate::config::{CommandSpec, Config, KeyChord, default_config_text};
use crate::fs::content_search::parse_rg_line;
use crate::fs::git::{GitStatus, parse_porcelain_status};
use crate::fs::journal::{encode_journal, parse_journal};
use crate::fs::op_worker::{JournalEntry, JournalOp};
use crate::fs::rename::{plan_batch_rename, validate_name};
use crate::fs::trash::{parse_trash_info, percent_decode, percent_encode_path};
use crate::fs::{FileEntry, SortConfig, SortKey, lexical_normalize, matches_filter};
use crate::preview::archive::list_archive;
use crate::preview::hex::parse_hex_query;
use crate::preview::image::{decode_image_bytes, probe_image_metadata};
use crate::preview::pdf::{
    PdfTools, parse_pdfinfo_pages, preview_summary_lines, sniff_pdf_page_count,
};
use crate::session::{
    SESSION_VERSION, SessionData, SessionHistoryEntry, SessionSort, SessionTab, encode_session,
    parse_session,
};

fn entry_strategy() -> impl Strategy<Value = FileEntry> {
    (
        "[A-Za-z0-9_.-]{0,12}",
        prop_oneof![Just("txt"), Just("rs"), Just(""), Just("TXT")],
        prop::bool::ANY,
        0u64..10_000,
        0i64..100_000,
    )
        .prop_map(|(stem, ext, is_dir, size, mtime)| {
            let name = if ext.is_empty() {
                stem.clone()
            } else {
                format!("{stem}.{ext}")
            };
            FileEntry {
                path: PathBuf::from("/virtual").join(&name),
                name,
                is_dir,
                size: if is_dir { 0 } else { size },
                mtime,
                mode: 0o644,
                is_symlink: false,
                is_special: false,
            }
        })
}

fn bool_strategy() -> impl Strategy<Value = bool> {
    any::<bool>()
}

fn string_strategy() -> impl Strategy<Value = String> {
    any::<String>()
}

fn key_strategy() -> impl Strategy<Value = SortKey> {
    prop_oneof![
        Just(SortKey::Name),
        Just(SortKey::Size),
        Just(SortKey::Mtime),
        Just(SortKey::Extension),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn sorting_preserves_entries_is_idempotent_and_groups_dirs(
        entries in prop::collection::vec(entry_strategy(), 0..24),
        key in key_strategy(),
        reverse in bool_strategy(),
        dirs_first in bool_strategy(),
    ) {
        let config = SortConfig { key, reverse, dirs_first };
        let mut sorted = entries.clone();
        config.apply(&mut sorted);

        // Permutation: same multiset of entries.
        let counts = |items: &[FileEntry]| {
            let mut map = BTreeMap::new();
            for item in items {
                *map.entry((item.name.clone(), item.path.clone(), item.is_dir, item.size, item.mtime))
                    .or_insert(0usize) += 1;
            }
            map
        };
        prop_assert_eq!(counts(&entries), counts(&sorted));

        // Idempotence.
        let mut twice = sorted.clone();
        config.apply(&mut twice);
        prop_assert_eq!(&sorted, &twice);

        if dirs_first {
            for pair in sorted.windows(2) {
                prop_assert!(
                    !(!pair[0].is_dir && pair[1].is_dir),
                    "file appeared before directory: {:?} then {:?}",
                    pair[0].name,
                    pair[1].name
                );
            }
        }

        if key == SortKey::Size && !reverse {
            for pair in sorted.windows(2) {
                if dirs_first && pair[0].is_dir != pair[1].is_dir {
                    continue;
                }
                prop_assert!(pair[0].size <= pair[1].size);
            }
        }
    }

    #[test]
    fn filter_is_case_insensitive_substring(
        name in "[A-Za-z0-9_.-]{0,24}",
        query in "[A-Za-z0-9_.-]{0,6}",
    ) {
        prop_assert_eq!(
            matches_filter(&name, &query),
            name.to_lowercase().contains(&query.to_lowercase())
        );
        prop_assert!(matches_filter(&name, ""));
        prop_assert!(matches_filter(&name, &name));
        prop_assert_eq!(
            matches_filter(&name, &query),
            matches_filter(&name.to_uppercase(), &query.to_uppercase())
        );
    }

    #[test]
    fn lexical_normalize_is_idempotent_and_removes_dot_segments(
        segments in prop::collection::vec(
            prop_oneof![Just("a"), Just("b"), Just("dir"), Just("."), Just(".."), Just("...")],
            0..10,
        ),
        absolute in bool_strategy(),
    ) {
        let mut text = String::new();
        if absolute {
            text.push('/');
        }
        text.push_str(&segments.join("/"));
        let normalized = lexical_normalize(Path::new(&text));
        prop_assert!(!normalized.as_os_str().is_empty());
        prop_assert_eq!(&normalized, &lexical_normalize(&normalized));
        if absolute {
            prop_assert!(normalized.is_absolute());
        }
        let components: Vec<Component<'_>> = normalized.components().collect();
        if normalized != Path::new(".") {
            prop_assert!(!components.iter().any(|component| matches!(component, Component::CurDir)));
        }
        for pair in components.windows(2) {
            prop_assert!(
                !(matches!(pair[0], Component::Normal(_))
                    && matches!(pair[1], Component::ParentDir)),
                "unresolved parent segment in {:?}",
                normalized
            );
        }
    }

    #[test]
    fn paths_placeholder_shell_quotes_each_marked_path(
        paths in prop::collection::vec(
            "[A-Za-z0-9 _'\"$`{}();.\n-]{1,24}",
            1..8,
        ),
    ) {
        let marked: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        let entry = PathBuf::from(&paths[0]);
        let cwd = Path::new("/tmp");
        let quoted = marked
            .iter()
            .map(|path| {
                format!(
                    "'{}'",
                    path.to_string_lossy().replace('\'', "'\\''")
                )
            })
            .collect::<Vec<_>>();
        let expected_shell = format!("tool {}", quoted.join("\n"));
        let expanded = CommandSpec::Shell("tool {paths}".to_string())
            .expand(&entry, &marked, cwd);
        prop_assert_eq!(expanded, CommandSpec::Shell(expected_shell));

        let expected_argv = PathBuf::from(paths.join("\n"));
        let expanded = CommandSpec::Argv(vec!["tool".to_string(), "{paths}".to_string()])
            .expand(&entry, &marked, cwd);
        prop_assert_eq!(
            expanded,
            CommandSpec::Argv(vec![
                "tool".to_string(),
                expected_argv.to_string_lossy().into_owned(),
            ])
        );
    }

    #[test]
    fn placeholder_values_are_never_reexpanded(
        parts in prop::collection::vec(
            prop_oneof![
                Just("{path}"),
                Just("{dir}"),
                Just("{name}"),
                Just("{selected}"),
                Just("{paths}"),
                Just("{paths0}"),
                Just("quote'"),
                Just("space "),
                Just("$HOME"),
                Just("plain"),
            ],
            1..8,
        ),
    ) {
        let name = parts.join("");
        let entry = PathBuf::from("/tmp").join(&name);
        let selected = vec![entry.clone(), PathBuf::from("/tmp").join("{paths}")];
        let cwd = Path::new("/tmp");
        let quoted = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
        let entry_text = entry.to_string_lossy();
        let expected = format!(
            "{} {} {}\n{} {}",
            quoted(&entry_text),
            quoted(&name),
            quoted(&selected[0].to_string_lossy()),
            quoted(&selected[1].to_string_lossy()),
            quoted("/tmp"),
        );
        let expanded = CommandSpec::Shell("{path} {name} {paths} {dir}".to_string())
            .expand(&entry, &selected, cwd);
        prop_assert_eq!(expanded, CommandSpec::Shell(expected));
    }

    #[test]
    fn config_parser_never_panics_on_arbitrary_or_truncated_text(
        arbitrary in string_strategy(),
        keep_chars in 0usize..400,
    ) {
        let _ = Config::parse(&arbitrary);

        let default = default_config_text();
        let truncated: String = default.chars().take(keep_chars).collect();
        let _ = Config::parse(&truncated);
    }

    #[test]
    fn malformed_media_archive_and_pdf_inputs_never_panic(
        bytes in prop::collection::vec(prop::num::u8::ANY, 0..512),
        kind in 0usize..5,
    ) {
        let tmp = TempDir::new().unwrap();
        match kind {
            0 => {
                let _ = decode_image_bytes(&bytes);
                let path = tmp.path().join("bad.png");
                fs::write(&path, &bytes).unwrap();
                let _ = probe_image_metadata(&path, (1, 1));
            }
            1 => {
                let path = tmp.path().join("bad.zip");
                fs::write(&path, &bytes).unwrap();
                let _ = list_archive(&path);
            }
            2 => {
                let path = tmp.path().join("bad.tar.gz");
                fs::write(&path, &bytes).unwrap();
                let _ = list_archive(&path);
            }
            3 => {
                let path = tmp.path().join("bad.tar");
                fs::write(&path, &bytes).unwrap();
                let _ = list_archive(&path);
            }
            _ => {
                let path = tmp.path().join("bad.pdf");
                fs::write(&path, &bytes).unwrap();
                let _ = sniff_pdf_page_count(&path);
                let _ = parse_pdfinfo_pages(&bytes);
                let _ = preview_summary_lines(&path, &PdfTools::disabled());
            }
        }
    }
}

fn key_chord_strategy() -> impl Strategy<Value = KeyChord> {
    let code = prop_oneof![
        prop::char::range('a', 'z').prop_map(KeyCode::Char),
        prop::char::range('A', 'Z').prop_map(KeyCode::Char),
        prop::char::range('0', '9').prop_map(KeyCode::Char),
        prop_oneof![
            Just(KeyCode::Char(' ')),
            Just(KeyCode::Char('+')),
            Just(KeyCode::Char('/')),
            Just(KeyCode::Char('?')),
            Just(KeyCode::Char(':')),
            Just(KeyCode::Char('.')),
            Just(KeyCode::Esc),
            Just(KeyCode::Enter),
            Just(KeyCode::Tab),
            Just(KeyCode::BackTab),
            Just(KeyCode::Backspace),
            Just(KeyCode::Delete),
            Just(KeyCode::Insert),
            Just(KeyCode::Left),
            Just(KeyCode::Right),
            Just(KeyCode::Up),
            Just(KeyCode::Down),
            Just(KeyCode::Home),
            Just(KeyCode::End),
            Just(KeyCode::PageUp),
            Just(KeyCode::PageDown),
        ],
        (1u8..=12).prop_map(KeyCode::F),
    ];
    let mods = (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(ctrl, alt, shift)| {
        let mut m = KeyModifiers::NONE;
        if ctrl {
            m |= KeyModifiers::CONTROL;
        }
        if alt {
            m |= KeyModifiers::ALT;
        }
        if shift {
            m |= KeyModifiers::SHIFT;
        }
        m
    });
    (code, mods).prop_filter_map("normalize canonical terminal chords", |(code, mut mods)| {
        match code {
            // BackTab already represents Shift+Tab without SHIFT modifier.
            KeyCode::BackTab => mods.remove(KeyModifiers::SHIFT),
            // Shift+Tab parses as BackTab.
            KeyCode::Tab if mods.contains(KeyModifiers::SHIFT) => return None,
            // Printable characters normalize Shift into uppercase/punctuation.
            KeyCode::Char(ch) if ch != ' ' && mods.contains(KeyModifiers::SHIFT) => return None,
            // Uppercase with Ctrl/Alt normalizes to lowercase in KeyChord::parse.
            KeyCode::Char(ch)
                if ch.is_ascii_uppercase()
                    && (mods.contains(KeyModifiers::CONTROL)
                        || mods.contains(KeyModifiers::ALT)) =>
            {
                return None;
            }
            _ => {}
        }
        Some(KeyChord {
            code,
            modifiers: mods,
        })
    })
}

fn journal_path_strategy() -> impl Strategy<Value = PathBuf> {
    prop::collection::vec(
        "[a-z0-9._-]{1,8}".prop_filter("valid component", |s| s != "." && s != ".."),
        1..4,
    )
    .prop_map(|parts| PathBuf::from(format!("/{}", parts.join("/"))))
}

fn journal_op_strategy() -> impl Strategy<Value = JournalOp> {
    let entry = prop_oneof![
        (journal_path_strategy(), any::<bool>()).prop_map(|(path, is_dir)| {
            JournalEntry::Created {
                path,
                is_dir,
                symlink_target: None,
            }
        }),
        (journal_path_strategy(), journal_path_strategy())
            .prop_map(|(from, to)| JournalEntry::Renamed { from, to }),
        (journal_path_strategy(), journal_path_strategy())
            .prop_map(|(source, dest)| JournalEntry::Copied { source, dest }),
        (journal_path_strategy(), journal_path_strategy())
            .prop_map(|(from, to)| JournalEntry::Moved { from, to }),
        (journal_path_strategy(), 0u32..=0o7777, 0u32..=0o7777).prop_map(
            |(path, old_mode, new_mode)| JournalEntry::Chmod {
                path,
                old_mode,
                new_mode,
            }
        ),
        ("[a-z0-9_-]{1,8}", "[a-z0-9_-]{1,8}").prop_map(|(dir, name)| {
            let original = PathBuf::from(format!("/{dir}/{name}"));
            let trashed = PathBuf::from(format!("/Trash/files/{name}"));
            let info = PathBuf::from(format!("/Trash/info/{name}.trashinfo"));
            JournalEntry::Trashed {
                original,
                trashed,
                info,
            }
        }),
    ];
    ("[a-z ]{1,12}", prop::collection::vec(entry, 1..4))
        .prop_map(|(label, entries)| JournalOp { label, entries })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn key_chord_display_parse_round_trip_and_no_panic(
        chord in key_chord_strategy(),
        arbitrary in string_strategy(),
    ) {
        let rendered = chord.to_string();
        let parsed = KeyChord::parse(&rendered);
        prop_assert_eq!(parsed, Ok(chord), "rendered={:?}", rendered);
        let _ = KeyChord::parse(&arbitrary);
    }

    #[test]
    fn command_parse_and_complete_properties(
        arbitrary in string_strategy(),
        prefix in "[a-z:-]{0,6}",
        sort_key in prop_oneof![
            Just("name"), Just("size"), Just("mtime"), Just("time"), Just("ext"), Just("extension"),
        ],
        upper in any::<bool>(),
    ) {
        let _ = command::parse(&arbitrary);
        let _ = command::complete(&arbitrary, Path::new("/"));

        for candidate in command::complete(&prefix, Path::new("/")) {
            // Command-name completions (single word without spaces) either parse
            // directly or represent commands that take a required argument.
            if !candidate.contains(' ') {
                let result = command::parse(&candidate);
                // Must never panic; zero-arg commands parse cleanly.
                if matches!(candidate.as_str(), "tabnew" | "root" | "q" | "quit" | "filter") {
                    prop_assert!(result.is_ok(), "completion {:?} failed to parse: {:?}", candidate, result);
                }
            }
        }

        let key_text = if upper {
            sort_key.to_ascii_uppercase()
        } else {
            sort_key.to_string()
        };
        let lower_parsed = command::parse(&format!("sort {sort_key}"));
        let cased_parsed = command::parse(&format!("sort {key_text}"));
        prop_assert_eq!(lower_parsed, cased_parsed);
    }

    #[test]
    fn git_porcelain_parser_never_panics_and_round_trips_records(
        arbitrary in prop::collection::vec(any::<u8>(), 0..256),
        raw_name in prop::collection::vec(prop::num::u8::ANY.prop_filter("non-nul non-slash", |&b| b != 0 && b != b'/'), 1..16),
        old_name in prop::collection::vec(prop::num::u8::ANY.prop_filter("non-nul non-slash", |&b| b != 0 && b != b'/'), 1..16),
        code in prop_oneof![
            Just((b' ', b'M', GitStatus::Modified)),
            Just((b'M', b' ', GitStatus::Modified)),
            Just((b'A', b' ', GitStatus::Added)),
            Just((b'?', b'?', GitStatus::Untracked)),
            Just((b'U', b'U', GitStatus::Conflicted)),
            Just((b'R', b' ', GitStatus::Modified)),
        ],
    ) {
        let root = Path::new("/repo");
        let _ = parse_porcelain_status(&arbitrary, root);

        let mut buf = Vec::new();
        buf.push(code.0);
        buf.push(code.1);
        buf.push(b' ');
        buf.extend_from_slice(&raw_name);
        buf.push(0);
        if code.0 == b'R' {
            buf.extend_from_slice(&old_name);
            buf.push(0);
        }
        let map = parse_porcelain_status(&buf, root);
        let expected_path = root.join(OsStr::from_bytes(&raw_name));
        prop_assert_eq!(map.get(&expected_path).copied(), Some(code.2));
    }

    #[test]
    fn parse_rg_line_never_panics_and_round_trips_colons(
        arbitrary in prop::collection::vec(any::<u8>(), 0..256),
        path in "[a-z0-9_:/.-]{1,24}",
        line in 1usize..100_000,
        col in 1usize..10_000,
        text in "[^\r\n\0]{0,40}",
    ) {
        let _ = parse_rg_line(&arbitrary);

        let mut record = Vec::new();
        record.extend_from_slice(path.as_bytes());
        record.push(0);
        record.extend_from_slice(format!("{line}:{col}:{text}\n").as_bytes());
        let parsed = parse_rg_line(&record);
        prop_assert!(parsed.is_some());
        let hit = parsed.unwrap();
        prop_assert_eq!(hit.path, PathBuf::from(&path));
        prop_assert_eq!(hit.line, line);
        prop_assert_eq!(hit.column, col);
        prop_assert_eq!(hit.text, text);
    }

    #[test]
    fn trash_percent_encoding_round_trips_and_parser_never_panics(
        bytes in prop::collection::vec(prop::num::u8::ANY.prop_filter("non-nul", |&b| b != 0), 1..64),
        arbitrary in string_strategy(),
    ) {
        let path = Path::new(OsStr::from_bytes(&bytes));
        let encoded = percent_encode_path(path);
        let decoded = percent_decode(&encoded);
        prop_assert_eq!(decoded, Some(bytes));
        let _ = parse_trash_info(&arbitrary);
    }

    #[test]
    fn session_encode_parse_round_trips_and_handles_truncation(
        tab_count in 1usize..5,
        cmds in prop::collection::vec("[a-z0-9 :/._-]{1,20}", 0..6),
        cut in 0usize..500,
        arbitrary in string_strategy(),
    ) {
        let tabs: Vec<SessionTab> = (0..tab_count)
            .map(|i| SessionTab {
                cwd: PathBuf::from(format!("/project/tab{i}")),
                selected: Some(format!("file_{i}.txt")),
                back: vec![SessionHistoryEntry {
                    path: PathBuf::from("/project"),
                    selected: Some(format!("tab{i}")),
                }],
                forward: Vec::new(),
            })
            .collect();
        let data = SessionData {
            version: SESSION_VERSION,
            active_tab: 0,
            sort: SessionSort::default(),
            theme: Some("dark".to_string()),
            tabs,
            command_history: cmds,
        };
        let encoded = encode_session(&data).unwrap();
        let parsed = parse_session(&encoded).unwrap();
        prop_assert_eq!(parsed, data);

        let truncated: String = encoded.chars().take(cut).collect();
        let _ = parse_session(&truncated);
        let _ = parse_session(&arbitrary);
    }

    #[test]
    fn journal_encode_parse_round_trips_and_rejects_corrupt_paths(
        ops in prop::collection::vec(journal_op_strategy(), 0..5),
        cut in 0usize..400,
        flip_pos in 0usize..400,
        flip_mask in 1u8..=255,
    ) {
        let encoded = encode_journal(&ops);
        let parsed = parse_journal(&encoded).unwrap();
        prop_assert_eq!(parsed, ops);

        let truncated: String = encoded.chars().take(cut).collect();
        if let Ok(decoded) = parse_journal(&truncated) {
            for op in decoded {
                for entry in op.entries {
                    assert_journal_entry_paths_valid(&entry);
                }
            }
        }

        let mut bytes = encoded.into_bytes();
        if !bytes.is_empty() {
            let idx = flip_pos % bytes.len();
            bytes[idx] ^= flip_mask;
            let mutated = String::from_utf8_lossy(&bytes);
            if let Ok(decoded) = parse_journal(&mutated) {
                for op in decoded {
                    for entry in op.entries {
                        assert_journal_entry_paths_valid(&entry);
                    }
                }
            }
        }
    }

    #[test]
    fn batch_rename_plan_targets_are_unique_valid_and_collision_free(
        raw_names in prop::collection::hash_set("[a-z]{1,6}\\.txt", 1..8),
        extra_existing in prop::collection::hash_set("[a-z]{1,6}\\.bak", 0..4),
        expr in prop_oneof![
            Just("s/\\.txt$/.bak/"),
            Just("s/a/b/"),
            Just("{stem}_{n}.{ext}"),
            Just("{name}"),
            Just("fixed_{n}.txt"),
        ],
    ) {
        let names: Vec<String> = raw_names.iter().cloned().collect();
        let mut existing = raw_names.clone();
        existing.extend(extra_existing.iter().cloned());
        let source_set: HashSet<&str> = names.iter().map(String::as_str).collect();

        let plan = plan_batch_rename(&names, &existing, expr);
        if plan.error.is_none() {
            let mut seen_targets = HashSet::new();
            for (from, to) in &plan.renames {
                prop_assert_ne!(from, to, "unchanged name must be skipped");
                prop_assert!(validate_name(to).is_none(), "invalid target name: {:?}", to);
                prop_assert!(seen_targets.insert(to.as_str()), "duplicate target: {:?}", to);
                if existing.contains(to) {
                    prop_assert!(
                        source_set.contains(to.as_str()),
                        "collided with non-source existing name: {:?}",
                        to
                    );
                }
            }
            for skipped in &plan.skipped {
                prop_assert!(!plan.renames.iter().any(|(from, _)| from == skipped));
            }
        }
    }

    #[test]
    fn parse_hex_query_never_panics_and_round_trips_hex_and_ascii(
        arbitrary in string_strategy(),
        bytes in prop::collection::vec(any::<u8>(), 1..16),
        ascii in "[g-zG-Z]{2,16}",
    ) {
        let _ = parse_hex_query(&arbitrary);

        let hex_0x = format!(
            "0x{}",
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        prop_assert_eq!(parse_hex_query(&hex_0x), Some(bytes.clone()));

        let escaped = bytes
            .iter()
            .map(|b| format!("\\x{b:02x}"))
            .collect::<String>();
        prop_assert_eq!(parse_hex_query(&escaped), Some(bytes));

        prop_assert_eq!(parse_hex_query(&ascii), Some(ascii.as_bytes().to_vec()));
    }
}

fn assert_journal_entry_paths_valid(entry: &JournalEntry) {
    let check = |p: &Path| {
        assert!(p.is_absolute(), "non-absolute path in journal: {:?}", p);
        assert!(
            !p.components()
                .any(|c| matches!(c, Component::CurDir | Component::ParentDir)),
            "unnormalized path in journal: {:?}",
            p
        );
    };
    match entry {
        JournalEntry::Created { path, .. } | JournalEntry::Chmod { path, .. } => check(path),
        JournalEntry::Renamed { from, to } | JournalEntry::Moved { from, to } => {
            check(from);
            check(to);
        }
        JournalEntry::Copied { source, dest } => {
            check(source);
            check(dest);
        }
        JournalEntry::Trashed {
            original,
            trashed,
            info,
        } => {
            check(original);
            check(trashed);
            check(info);
        }
        JournalEntry::BatchRenamed { renames } => {
            for (from, to) in renames {
                check(from);
                check(to);
            }
        }
    }
}

#[test]
fn malformed_header_corpus_is_safe() {
    let samples: &[(&str, &[u8])] = &[
        ("empty.png", b""),
        ("truncated.png", b"\x89PNG\r\n\x1a\n"),
        ("fake.png", b"not an image at all"),
        ("truncated.gif", b"GIF89a"),
        ("truncated.jpg", b"\xff\xd8\xff\xe0\x00\x10JFIF"),
        ("empty.zip", b""),
        ("truncated.zip", b"PK\x03\x04"),
        ("garbage.tar", b"not a tar archive"),
        ("empty.pdf", b""),
        ("truncated.pdf", b"%PDF-1.7\n"),
    ];
    let tmp = TempDir::new().unwrap();
    for (name, bytes) in samples {
        let path = tmp.path().join(name);
        fs::write(&path, bytes).unwrap();
        let _ = decode_image_bytes(bytes);
        let _ = probe_image_metadata(&path, (1, 1));
        let _ = list_archive(&path);
        let _ = sniff_pdf_page_count(&path);
        let _ = parse_pdfinfo_pages(bytes);
        let _ = preview_summary_lines(&path, &PdfTools::disabled());
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        ..ProptestConfig::default()
    })]

    #[test]
    fn frecency_best_match_always_contains_all_query_tokens_in_order(
        segments in prop::collection::vec(prop::collection::vec("[a-z0-9_-]{1,8}", 1..4), 1..12),
        tokens in prop::collection::vec("[a-z0-9]{1,4}", 1..4),
    ) {
        let mut store = crate::frecency::FrecencyStore::default();
        let now = 1_000_000i64;
        for (i, segs) in segments.iter().enumerate() {
            let mut path = PathBuf::from("/work");
            for seg in segs {
                path.push(seg);
            }
            store.record_visit(&path, now - i64::try_from(i * 60).unwrap_or(0), &[]);
        }
        let query = tokens.join(" ");
        let matches = store.query(&query, now);
        if let Some((best, _)) = matches.first() {
            let lowered = best.path.to_string_lossy().to_lowercase();
            let lower_tokens: Vec<String> = tokens.iter().map(|t| t.to_lowercase()).collect();
            prop_assert!(
                crate::frecency::tokens_match_in_order(&lowered, &lower_tokens),
                "best match {:?} did not contain tokens {:?} in order",
                best.path,
                tokens
            );
        }
    }
}
