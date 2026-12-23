//! Property-based and fuzz-ish tests for pure logic, config parsing, and
//! malformed media/archive/PDF inputs.

#![cfg(test)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use proptest::prelude::*;
use tempfile::TempDir;

use crate::config::{CommandSpec, Config, default_config_text};
use crate::fs::{FileEntry, SortConfig, SortKey, lexical_normalize, matches_filter};
use crate::preview::archive::list_archive;
use crate::preview::image::{decode_image_bytes, probe_image_metadata};
use crate::preview::pdf::{
    PdfTools, parse_pdfinfo_pages, preview_summary_lines, sniff_pdf_page_count,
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
