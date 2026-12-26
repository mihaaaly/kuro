//! Bounded, validated persistence for the undo/redo journal.
//!
//! The on-disk format is a small line-oriented text file with hex-encoded
//! paths so arbitrary Unix path bytes round-trip safely. Loading validates the
//! header, bounds, path shape, trash layout, and current path state; replay
//! always goes through the operation worker's normal conflict checks.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use crate::fs::op_worker::{JournalEntry, JournalOp};

pub const JOURNAL_HEADER: &str = "kuro-journal-v1";
pub const MAX_JOURNAL_OPS: usize = 50;
pub const MAX_JOURNAL_ENTRIES_PER_OP: usize = 1000;
pub const MAX_JOURNAL_BYTES: usize = 1024 * 1024;
const MAX_LABEL_BYTES: usize = 256;

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err("odd-length hex value".to_string());
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err("invalid hex digit".to_string()),
    }
}

fn encode_path(path: &Path) -> String {
    encode_hex(path.as_os_str().as_bytes())
}

fn decode_path(text: &str) -> Result<PathBuf, String> {
    let bytes = decode_hex(text)?;
    if bytes.is_empty() || bytes.contains(&0) {
        return Err("invalid path bytes".to_string());
    }
    Ok(PathBuf::from(OsString::from_vec(bytes)))
}

/// Serializes journal operations into the bounded on-disk format, keeping the
/// newest operations that fit within [`MAX_JOURNAL_BYTES`].
pub fn encode_journal(ops: &[JournalOp]) -> String {
    let start = ops.len().saturating_sub(MAX_JOURNAL_OPS);
    let mut kept: Vec<String> = Vec::new();
    let mut body = String::new();
    for op in &ops[start..] {
        if !op_is_encodable(op) {
            continue;
        }
        let encoded = encode_op(op);
        if encoded.len() > MAX_JOURNAL_BYTES {
            continue;
        }
        let mut candidate_len = JOURNAL_HEADER.len() + 1 + body.len() + encoded.len();
        let mut drop_count = 0usize;
        while candidate_len > MAX_JOURNAL_BYTES && drop_count < kept.len() {
            let removed_len = kept[drop_count].len();
            candidate_len -= removed_len;
            drop_count += 1;
        }
        if candidate_len > MAX_JOURNAL_BYTES {
            continue;
        }
        if drop_count > 0 {
            kept.drain(0..drop_count);
            body = kept.concat();
        }
        kept.push(encoded);
        body.push_str(kept.last().expect("just pushed"));
    }
    format!("{JOURNAL_HEADER}\n{body}")
}

fn op_is_encodable(op: &JournalOp) -> bool {
    if op.entries.is_empty() || op.entries.len() > MAX_JOURNAL_ENTRIES_PER_OP {
        return false;
    }
    op.entries.iter().all(|entry| match entry {
        JournalEntry::BatchRenamed { renames } => {
            !renames.is_empty() && renames.len() <= MAX_JOURNAL_ENTRIES_PER_OP
        }
        _ => true,
    })
}

fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn encode_normalized_path(path: &Path) -> String {
    let normalized = crate::fs::lexical_normalize(path);
    encode_path(&normalized)
}

fn encode_op(op: &JournalOp) -> String {
    let mut out = String::new();
    out.push_str("op ");
    out.push_str(&encode_hex(
        truncate_utf8(&op.label, MAX_LABEL_BYTES).as_bytes(),
    ));
    out.push('\n');
    for entry in &op.entries {
        match entry {
            JournalEntry::Created {
                path,
                is_dir,
                symlink_target,
            } => {
                out.push_str("e c ");
                out.push_str(&encode_normalized_path(path));
                out.push(' ');
                out.push(if *is_dir { '1' } else { '0' });
                out.push(' ');
                match symlink_target {
                    Some(target) => out.push_str(&encode_path(target)),
                    None => out.push('-'),
                }
                out.push('\n');
            }
            JournalEntry::Renamed { from, to } => {
                out.push_str("e r ");
                out.push_str(&encode_normalized_path(from));
                out.push(' ');
                out.push_str(&encode_normalized_path(to));
                out.push('\n');
            }
            JournalEntry::Copied { source, dest } => {
                out.push_str("e p ");
                out.push_str(&encode_normalized_path(source));
                out.push(' ');
                out.push_str(&encode_normalized_path(dest));
                out.push('\n');
            }
            JournalEntry::Moved { from, to } => {
                out.push_str("e m ");
                out.push_str(&encode_normalized_path(from));
                out.push(' ');
                out.push_str(&encode_normalized_path(to));
                out.push('\n');
            }
            JournalEntry::Trashed {
                original,
                trashed,
                info,
            } => {
                out.push_str("e t ");
                out.push_str(&encode_normalized_path(original));
                out.push(' ');
                out.push_str(&encode_normalized_path(trashed));
                out.push(' ');
                out.push_str(&encode_normalized_path(info));
                out.push('\n');
            }
            JournalEntry::Chmod {
                path,
                old_mode,
                new_mode,
            } => {
                out.push_str("e h ");
                out.push_str(&encode_normalized_path(path));
                let _ =
                    std::fmt::Write::write_fmt(&mut out, format_args!(" {old_mode} {new_mode}\n"));
            }
            JournalEntry::BatchRenamed { renames } => {
                out.push_str("e b ");
                out.push_str(&renames.len().to_string());
                for (from, to) in renames {
                    out.push(' ');
                    out.push_str(&encode_normalized_path(from));
                    out.push(' ');
                    out.push_str(&encode_normalized_path(to));
                }
                out.push('\n');
            }
        }
    }
    out.push_str("end\n");
    out
}

/// Parses journal text without touching the filesystem. Returned operations
/// have syntactically validated absolute normalized paths.
pub fn parse_journal(text: &str) -> Result<Vec<JournalOp>, String> {
    if text.len() > MAX_JOURNAL_BYTES {
        return Err("journal exceeds size limit".to_string());
    }
    let mut lines = text.lines();
    let Some(header) = lines.next() else {
        return Err("empty journal".to_string());
    };
    if header.trim_end() != JOURNAL_HEADER {
        return Err("unsupported journal header".to_string());
    }
    let mut ops = Vec::new();
    let mut current: Option<JournalOp> = None;
    for line in lines {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        if let Some(raw) = line.strip_prefix("op ") {
            if current.is_some() {
                return Err("nested journal operation".to_string());
            }
            if ops.len() >= MAX_JOURNAL_OPS {
                return Err("too many journal operations".to_string());
            }
            let label_bytes = decode_hex(raw.trim())?;
            if label_bytes.len() > MAX_LABEL_BYTES {
                return Err("journal label too long".to_string());
            }
            let label = String::from_utf8(label_bytes)
                .map_err(|_| "journal label is not UTF-8".to_string())?;
            current = Some(JournalOp {
                label,
                entries: Vec::new(),
            });
            continue;
        }
        if line == "end" {
            let Some(op) = current.take() else {
                return Err("unexpected end marker".to_string());
            };
            ops.push(op);
            continue;
        }
        let Some(op) = current.as_mut() else {
            return Err("entry outside journal operation".to_string());
        };
        if op.entries.len() >= MAX_JOURNAL_ENTRIES_PER_OP {
            return Err("too many journal entries".to_string());
        }
        let entry = parse_entry(line)?;
        op.entries.push(entry);
    }
    if current.is_some() {
        return Err("unterminated journal operation".to_string());
    }
    Ok(ops)
}

fn parse_entry(line: &str) -> Result<JournalEntry, String> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 3 || parts[0] != "e" {
        return Err("malformed journal entry".to_string());
    }
    match parts[1] {
        "c" => {
            if parts.len() != 5 {
                return Err("malformed created entry".to_string());
            }
            let path = decode_path(parts[2])?;
            validate_path(&path)?;
            let is_dir = match parts[3] {
                "1" => true,
                "0" => false,
                _ => return Err("malformed created flag".to_string()),
            };
            let symlink_target = if parts[4] == "-" {
                None
            } else {
                // Symlink targets may legitimately be relative or contain `..`.
                Some(decode_path(parts[4])?)
            };
            Ok(JournalEntry::Created {
                path,
                is_dir,
                symlink_target,
            })
        }
        "r" | "m" | "p" => {
            if parts.len() != 4 {
                return Err("malformed path-pair entry".to_string());
            }
            let path = decode_path(parts[2])?;
            let other = decode_path(parts[3])?;
            validate_path(&path)?;
            validate_path(&other)?;
            Ok(match parts[1] {
                "r" => JournalEntry::Renamed {
                    from: path,
                    to: other,
                },
                "m" => JournalEntry::Moved {
                    from: path,
                    to: other,
                },
                _ => JournalEntry::Copied {
                    source: path,
                    dest: other,
                },
            })
        }
        "t" => {
            if parts.len() != 5 {
                return Err("malformed trash entry".to_string());
            }
            let path = decode_path(parts[2])?;
            let trashed = decode_path(parts[3])?;
            let info = decode_path(parts[4])?;
            validate_path(&path)?;
            validate_path(&trashed)?;
            validate_path(&info)?;
            validate_trash_paths(&path, &trashed, &info)?;
            Ok(JournalEntry::Trashed {
                original: path,
                trashed,
                info,
            })
        }
        "h" => {
            if parts.len() != 5 {
                return Err("malformed chmod entry".to_string());
            }
            let path = decode_path(parts[2])?;
            validate_path(&path)?;
            let old_mode: u32 = parts[3]
                .parse()
                .map_err(|_| "invalid old mode".to_string())?;
            let new_mode: u32 = parts[4]
                .parse()
                .map_err(|_| "invalid new mode".to_string())?;
            if old_mode > 0o7777 || new_mode > 0o7777 {
                return Err("mode out of range".to_string());
            }
            Ok(JournalEntry::Chmod {
                path,
                old_mode,
                new_mode,
            })
        }
        "b" => {
            let count: usize = parts[2]
                .parse()
                .map_err(|_| "invalid batch rename count".to_string())?;
            if count == 0 || count > MAX_JOURNAL_ENTRIES_PER_OP || parts.len() != 3 + count * 2 {
                return Err("malformed batch rename pairs".to_string());
            }
            let mut renames = Vec::with_capacity(count);
            for pair in parts[3..].as_chunks::<2>().0 {
                let from = decode_path(pair[0])?;
                let to = decode_path(pair[1])?;
                validate_path(&from)?;
                validate_path(&to)?;
                renames.push((from, to));
            }
            Ok(JournalEntry::BatchRenamed { renames })
        }
        _ => Err("unknown journal entry kind".to_string()),
    }
}

fn validate_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("journal path is not absolute".to_string());
    }
    let mut has_name = false;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(_) => has_name = true,
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err("journal path is not normalized".to_string());
            }
        }
    }
    if !has_name {
        return Err("journal path refers to filesystem root".to_string());
    }
    Ok(())
}

fn validate_trash_paths(original: &Path, trashed: &Path, info: &Path) -> Result<(), String> {
    let files_dir = trashed
        .parent()
        .ok_or_else(|| "trash path has no parent".to_string())?;
    let info_dir = info
        .parent()
        .ok_or_else(|| "trash info has no parent".to_string())?;
    if files_dir.file_name() != Some(std::ffi::OsStr::new("files"))
        || info_dir.file_name() != Some(std::ffi::OsStr::new("info"))
    {
        return Err("journal trash paths are outside trash layout".to_string());
    }
    let files_root = files_dir
        .parent()
        .ok_or_else(|| "trash files path has no root".to_string())?;
    let info_root = info_dir
        .parent()
        .ok_or_else(|| "trash info path has no root".to_string())?;
    if files_root != info_root {
        return Err("journal trash paths have different roots".to_string());
    }
    if !info
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".trashinfo"))
    {
        return Err("journal trash info has invalid name".to_string());
    }
    if original == trashed {
        return Err("journal trash original equals trashed path".to_string());
    }
    Ok(())
}

fn entry_is_current(entry: &JournalEntry) -> bool {
    match entry {
        JournalEntry::Created { path, .. } => fs::symlink_metadata(path).is_ok(),
        JournalEntry::Renamed { to, .. } | JournalEntry::Moved { to, .. } => {
            fs::symlink_metadata(to).is_ok()
        }
        JournalEntry::Copied { source, dest } => {
            fs::symlink_metadata(source).is_ok() && fs::symlink_metadata(dest).is_ok()
        }
        JournalEntry::Trashed {
            original,
            trashed,
            info,
        } => {
            validate_trash_paths(original, trashed, info).is_ok()
                && fs::symlink_metadata(trashed).is_ok()
                && fs::symlink_metadata(info).is_ok()
        }
        JournalEntry::Chmod { path, .. } => fs::symlink_metadata(path).is_ok(),
        JournalEntry::BatchRenamed { renames } => {
            !renames.is_empty()
                && renames
                    .iter()
                    .all(|(_, to)| fs::symlink_metadata(to).is_ok())
        }
    }
}

/// Result of loading a persisted journal, including how many stale
/// operations were skipped because their targets or mount roots are gone.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedJournal {
    pub ops: Vec<JournalOp>,
    pub stale_count: usize,
}

/// Loads and validates persisted journal operations. Corrupt operations fail;
/// stale operations are skipped and counted in `stale_count` so callers can
/// report them rather than dropping them silently.
pub fn load_journal_detailed(path: &Path) -> Result<LoadedJournal, String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(LoadedJournal::default()),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    if !metadata.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    if metadata.len() > MAX_JOURNAL_BYTES as u64 {
        return Err("journal exceeds size limit".to_string());
    }
    let text = fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let ops = parse_journal(&text)?;
    let mut current = Vec::with_capacity(ops.len());
    let mut stale_count = 0;
    for op in ops {
        if !op.entries.is_empty() && op.entries.iter().all(entry_is_current) {
            current.push(op);
        } else {
            stale_count += 1;
        }
    }
    Ok(LoadedJournal {
        ops: current,
        stale_count,
    })
}

/// Loads and validates persisted journal operations. Corrupt or stale
/// operations are discarded/errored rather than replayed blindly.
#[cfg_attr(not(test), allow(dead_code))]
pub fn load_journal(path: &Path) -> Result<Vec<JournalOp>, String> {
    load_journal_detailed(path).map(|loaded| loaded.ops)
}

/// Persists the newest bounded set of journal operations atomically.
pub fn save_journal(path: &Path, ops: &[JournalOp]) -> Result<(), String> {
    let encoded = encode_journal(ops);
    if encoded.len() > MAX_JOURNAL_BYTES {
        return Err("journal exceeds size limit".to_string());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temp, encoded.as_bytes()).map_err(|err| format!("{}: {err}", temp.display()))?;
    if let Err(err) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("{}: {err}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_ops(tmp: &Path) -> Vec<JournalOp> {
        let created = tmp.join("created.txt");
        fs::write(&created, b"one").unwrap();
        let renamed_from = tmp.join("from name.txt");
        let renamed_to = tmp.join("to name.txt");
        fs::write(&renamed_to, b"two").unwrap();
        fs::write(tmp.join("sym target"), b"t").unwrap();
        let link = tmp.join("link");
        std::os::unix::fs::symlink(tmp.join("sym target"), &link).unwrap();
        vec![
            JournalOp {
                label: "create".to_string(),
                entries: vec![JournalEntry::Created {
                    path: created,
                    is_dir: false,
                    symlink_target: None,
                }],
            },
            JournalOp {
                label: "rename".to_string(),
                entries: vec![
                    JournalEntry::Renamed {
                        from: renamed_from,
                        to: renamed_to,
                    },
                    JournalEntry::Created {
                        path: link,
                        is_dir: false,
                        symlink_target: Some(tmp.join("sym target")),
                    },
                    JournalEntry::Chmod {
                        path: tmp.join("sym target"),
                        old_mode: 0o644,
                        new_mode: 0o600,
                    },
                ],
            },
        ]
    }

    #[test]
    fn journal_roundtrips_arbitrary_paths_and_entries() {
        let tmp = TempDir::new().unwrap();
        let ops = sample_ops(tmp.path());
        let text = encode_journal(&ops);
        let parsed = parse_journal(&text).unwrap();
        assert_eq!(parsed, ops);
        let path = tmp.path().join("state/journal");
        save_journal(&path, &ops).unwrap();
        assert_eq!(load_journal(&path).unwrap(), ops);
    }

    #[test]
    fn journal_roundtrips_batch_rename_relative_symlink_copy_and_move() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let renamed_a_from = dir.join("old_a.txt");
        let renamed_a_to = dir.join("new_a.txt");
        let renamed_b_from = dir.join("old_b.txt");
        let renamed_b_to = dir.join("new_b.txt");
        fs::write(&renamed_a_to, b"a").unwrap();
        fs::write(&renamed_b_to, b"b").unwrap();

        let rel_link = dir.join("rel-link");
        std::os::unix::fs::symlink("../sibling.txt", &rel_link).unwrap();

        let copied_src = dir.join("src.txt");
        let copied_dst = dir.join("dst.txt");
        fs::write(&copied_src, b"s").unwrap();
        fs::write(&copied_dst, b"s").unwrap();

        let moved_from = dir.join("before.txt");
        let moved_to = dir.join("after.txt");
        fs::write(&moved_to, b"m").unwrap();

        let ops = vec![
            JournalOp {
                label: "batch rename".to_string(),
                entries: vec![JournalEntry::BatchRenamed {
                    renames: vec![
                        (renamed_a_from, renamed_a_to),
                        (renamed_b_from, renamed_b_to),
                    ],
                }],
            },
            JournalOp {
                label: "symlink".to_string(),
                entries: vec![JournalEntry::Created {
                    path: rel_link,
                    is_dir: false,
                    symlink_target: Some(PathBuf::from("../sibling.txt")),
                }],
            },
            JournalOp {
                label: "copy and move".to_string(),
                entries: vec![
                    JournalEntry::Copied {
                        source: copied_src,
                        dest: copied_dst,
                    },
                    JournalEntry::Moved {
                        from: moved_from,
                        to: moved_to,
                    },
                ],
            },
        ];

        let journal_path = dir.join("journal");
        save_journal(&journal_path, &ops).unwrap();
        assert_eq!(load_journal(&journal_path).unwrap(), ops);
    }

    #[test]
    fn journal_encode_bounds_oversized_labels_and_entry_counts() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("f.txt");
        fs::write(&file, b"x").unwrap();
        let oversized_entries = JournalOp {
            label: "too many".to_string(),
            entries: vec![
                JournalEntry::Created {
                    path: file.clone(),
                    is_dir: false,
                    symlink_target: None,
                };
                MAX_JOURNAL_ENTRIES_PER_OP + 1
            ],
        };
        let long_label = JournalOp {
            label: "é".repeat(MAX_LABEL_BYTES),
            entries: vec![JournalEntry::Created {
                path: tmp.path().join("./f.txt"),
                is_dir: false,
                symlink_target: None,
            }],
        };
        let encoded = encode_journal(&[oversized_entries, long_label]);
        let parsed = parse_journal(&encoded).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].label.len() <= MAX_LABEL_BYTES);
        assert_eq!(
            parsed[0].entries[0],
            JournalEntry::Created {
                path: file,
                is_dir: false,
                symlink_target: None,
            }
        );
    }

    #[test]
    fn journal_load_rejects_corruption_and_bad_paths() {
        for bad in [
            "",
            "wrong-header\n",
            "kuro-journal-v1\nop zz\nend\n",
            "kuro-journal-v1\nop 00\ne r 2f746d702f61 72656c6174697665\nend\n",
            "kuro-journal-v1\nop 00\ne r 2f746d702f612f2e2e2f62 2f746d702f63\nend\n",
            "kuro-journal-v1\nop 00\ne h 2f746d702f61 999999 644\nend\n",
            "kuro-journal-v1\nop 00\ne t 2f746d702f61 2f726f6f742f66696c65732f61 2f726f6f742f696e666f2f62\nend\n",
            "kuro-journal-v1\nop 00\n",
        ] {
            assert!(parse_journal(bad).is_err(), "expected error for {bad:?}");
        }
        let huge = format!("{JOURNAL_HEADER}\n{}", "x".repeat(MAX_JOURNAL_BYTES + 1));
        assert!(parse_journal(&huge).is_err());
    }

    #[test]
    fn journal_load_drops_stale_entries_and_keeps_conflicts_detectable() {
        let tmp = TempDir::new().unwrap();
        let ops = sample_ops(tmp.path());
        fs::remove_file(tmp.path().join("created.txt")).unwrap();
        let path = tmp.path().join("journal");
        save_journal(&path, &ops).unwrap();
        let loaded = load_journal(&path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].label, "rename");

        let original = tmp.path().join("trash-me.txt");
        let trash_root = tmp.path().join("Trash");
        fs::write(&original, b"old").unwrap();
        let record = crate::fs::trash::move_to_trash_in(&original, &trash_root).unwrap();
        fs::write(&original, b"new").unwrap();
        let trash_op = JournalOp {
            label: "trash".to_string(),
            entries: vec![JournalEntry::Trashed {
                original: record.original.clone(),
                trashed: record.trashed.clone(),
                info: record.info.clone(),
            }],
        };
        let path = tmp.path().join("trash-journal");
        save_journal(&path, std::slice::from_ref(&trash_op)).unwrap();
        let loaded = load_journal(&path).unwrap();
        assert_eq!(loaded, vec![trash_op]);

        // Persisted per-mount trash entry whose mount/trash root disappears
        // must be reported as stale via `load_journal_detailed`, never
        // silently dropped or re-created.
        let mount_root = tmp.path().join("usb/.Trash-1000");
        let mount_file = tmp.path().join("usb/clip.txt");
        fs::create_dir_all(tmp.path().join("usb")).unwrap();
        fs::write(&mount_file, b"clip").unwrap();
        let mount_rec = crate::fs::trash::move_to_trash_with_topdir(
            &mount_file,
            &mount_root,
            Some(&tmp.path().join("usb")),
        )
        .unwrap();
        let mount_op = JournalOp {
            label: "trash".to_string(),
            entries: vec![JournalEntry::Trashed {
                original: mount_rec.original,
                trashed: mount_rec.trashed,
                info: mount_rec.info,
            }],
        };
        let mount_journal = tmp.path().join("mount-journal");
        save_journal(&mount_journal, &[mount_op]).unwrap();
        fs::remove_dir_all(&mount_root).unwrap();
        let detailed = load_journal_detailed(&mount_journal).unwrap();
        assert!(detailed.ops.is_empty());
        assert_eq!(detailed.stale_count, 1);
        assert!(!mount_root.exists());
    }

    #[test]
    fn journal_save_is_bounded_to_newest_operations() {
        let tmp = TempDir::new().unwrap();
        let mut ops = Vec::new();
        let path = tmp.path().join("file");
        fs::write(&path, b"x").unwrap();
        for index in 0..(MAX_JOURNAL_OPS + 20) {
            ops.push(JournalOp {
                label: format!("op{index}"),
                entries: vec![JournalEntry::Created {
                    path: path.clone(),
                    is_dir: false,
                    symlink_target: None,
                }],
            });
        }
        let encoded = encode_journal(&ops);
        let parsed = parse_journal(&encoded).unwrap();
        assert_eq!(parsed.len(), MAX_JOURNAL_OPS);
        assert_eq!(parsed.first().unwrap().label, "op20");
        assert_eq!(
            parsed.last().unwrap().label,
            format!("op{}", MAX_JOURNAL_OPS + 19)
        );
        assert!(encoded.len() <= MAX_JOURNAL_BYTES);
    }
}
