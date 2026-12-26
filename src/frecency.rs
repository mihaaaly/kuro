//! Opt-in directory frecency database with zoxide-style aging and token matching.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::bookmarks::write_atomic_0600;

pub const FRECENCY_VERSION: u32 = 1;
pub const MAX_FRECENCY_ENTRIES: usize = 1000;
pub const MAX_FRECENCY_BYTES: usize = 512 * 1024;
/// When total rank across all entries exceeds this threshold, all ranks age by 0.9x.
pub const AGING_THRESHOLD: f64 = 10_000.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FrecencyEntry {
    pub path: PathBuf,
    pub score: f64,
    pub last_access: i64,
}

impl Default for FrecencyEntry {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            score: 0.0,
            last_access: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FrecencyFile {
    version: u32,
    entries: Vec<FrecencyEntry>,
}

impl Default for FrecencyFile {
    fn default() -> Self {
        Self {
            version: FRECENCY_VERSION,
            entries: Vec::new(),
        }
    }
}

/// Returns current Unix timestamp in seconds.
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// Returns true when `path` should never be recorded in frecency (under `/tmp`
/// or any trash root).
pub fn is_excluded_path(path: &Path, trash_roots: &[PathBuf]) -> bool {
    if path.starts_with(Path::new("/tmp")) {
        return true;
    }
    trash_roots.iter().any(|root| path.starts_with(root))
}

/// Computes the zoxide-style frecency rank of an entry at `now`.
pub fn frecency_rank(entry: &FrecencyEntry, now: i64) -> f64 {
    let age = now.saturating_sub(entry.last_access);
    let factor = if age < 3600 {
        4.0
    } else if age < 86_400 {
        2.0
    } else if age < 604_800 {
        0.5
    } else {
        0.25
    };
    entry.score * factor
}

/// In-memory frecency database.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrecencyStore {
    entries: Vec<FrecencyEntry>,
}

impl FrecencyStore {
    /// Records a visit to `path` at `now`, applying zoxide-style aging and the
    /// 1000-entry cap. Returns `false` if the path was excluded.
    pub fn record_visit(&mut self, path: &Path, now: i64, trash_roots: &[PathBuf]) -> bool {
        if !path.is_absolute() || is_excluded_path(path, trash_roots) {
            return false;
        }
        if let Some(existing) = self.entries.iter_mut().find(|entry| entry.path == path) {
            existing.score += 1.0;
            existing.last_access = now.max(existing.last_access);
        } else {
            self.entries.push(FrecencyEntry {
                path: path.to_path_buf(),
                score: 1.0,
                last_access: now,
            });
        }
        self.apply_aging_and_cap(now);
        true
    }

    fn apply_aging_and_cap(&mut self, now: i64) {
        let total_score: f64 = self.entries.iter().map(|entry| entry.score).sum();
        if total_score > AGING_THRESHOLD {
            for entry in &mut self.entries {
                entry.score *= 0.9;
            }
            self.entries.retain(|entry| entry.score >= 1.0);
        }
        if self.entries.len() > MAX_FRECENCY_ENTRIES {
            self.entries.sort_by(|a, b| {
                frecency_rank(b, now)
                    .total_cmp(&frecency_rank(a, now))
                    .then_with(|| a.path.cmp(&b.path))
            });
            self.entries.truncate(MAX_FRECENCY_ENTRIES);
        }
    }

    /// Returns all matching entries sorted by rank descending.
    ///
    /// Every query token must match the lowercased path in order. Matches where
    /// the last token appears in the final path component are preferred.
    pub fn query(&self, raw_query: &str, now: i64) -> Vec<(&FrecencyEntry, f64)> {
        let tokens: Vec<String> = raw_query
            .split_whitespace()
            .filter(|token| !token.is_empty())
            .map(str::to_lowercase)
            .collect();
        let mut results: Vec<(&FrecencyEntry, bool, f64)> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let path_str = entry.path.to_string_lossy().to_lowercase();
                if !tokens_match_in_order(&path_str, &tokens) {
                    return None;
                }
                let final_match = tokens.last().is_some_and(|last| {
                    entry
                        .path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_lowercase())
                        .is_some_and(|name| name.contains(last.as_str()))
                });
                let rank = frecency_rank(entry, now);
                Some((entry, final_match, rank))
            })
            .collect();
        results.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.total_cmp(&a.2))
                .then_with(|| a.0.path.cmp(&b.0.path))
        });
        results
            .into_iter()
            .map(|(entry, _, rank)| (entry, rank))
            .collect()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn entries(&self) -> &[FrecencyEntry] {
        &self.entries
    }
}

/// Returns true when every token in `tokens` occurs in `haystack` in order
/// (non-overlapping left-to-right).
pub fn tokens_match_in_order(haystack: &str, tokens: &[String]) -> bool {
    let mut cursor = 0;
    for token in tokens {
        let Some(pos) = haystack[cursor..].find(token.as_str()) else {
            return false;
        };
        cursor += pos + token.len();
    }
    true
}

/// Parses and validates a frecency TOML document.
pub fn parse_frecency(text: &str) -> Result<FrecencyStore, String> {
    if text.len() > MAX_FRECENCY_BYTES {
        return Err("frecency file exceeds size limit".to_string());
    }
    let file: FrecencyFile =
        toml::from_str(text).map_err(|err| format!("invalid frecency TOML: {err}"))?;
    if file.version != FRECENCY_VERSION {
        return Err(format!(
            "unsupported frecency version {} (expected {FRECENCY_VERSION})",
            file.version
        ));
    }
    let mut entries: Vec<FrecencyEntry> = file
        .entries
        .into_iter()
        .filter(|entry| entry.path.is_absolute() && entry.score.is_finite() && entry.score > 0.0)
        .collect();
    if entries.len() > MAX_FRECENCY_ENTRIES {
        entries.truncate(MAX_FRECENCY_ENTRIES);
    }
    Ok(FrecencyStore { entries })
}

/// Encodes `store` as versioned TOML.
pub fn encode_frecency(store: &FrecencyStore) -> Result<String, String> {
    let file = FrecencyFile {
        version: FRECENCY_VERSION,
        entries: store.entries.clone(),
    };
    toml::to_string_pretty(&file).map_err(|err| format!("encode frecency: {err}"))
}

/// Loads frecency from `path`; returns an empty store if the file does not exist.
pub fn load_frecency(path: &Path) -> Result<FrecencyStore, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(FrecencyStore::default()),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    let mut text = String::new();
    file.take(MAX_FRECENCY_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    parse_frecency(&text)
}

/// Writes `store` atomically to `path` with mode `0600`.
pub fn save_frecency(path: &Path, store: &FrecencyStore) -> Result<(), String> {
    let encoded = encode_frecency(store)?;
    write_atomic_0600(path, encoded.as_bytes()).map_err(|err| format!("{}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn excludes_tmp_and_trash_roots() {
        let mut store = FrecencyStore::default();
        let trash = vec![PathBuf::from("/home/u/.local/share/Trash")];
        assert!(!store.record_visit(Path::new("/tmp/foo"), 1000, &trash));
        assert!(!store.record_visit(Path::new("/home/u/.local/share/Trash/files"), 1000, &trash));
        assert!(store.record_visit(Path::new("/home/u/projects/kuro"), 1000, &trash));
        assert_eq!(store.entries().len(), 1);
    }

    #[test]
    fn ranking_prefers_final_component_and_recency() {
        let mut store = FrecencyStore::default();
        let now = 1_000_000;
        // High score but "kuro" is not the final component.
        for _ in 0..10 {
            store.record_visit(Path::new("/home/u/kuro/sub/other"), now, &[]);
        }
        // Lower score but "kuro" is the final component.
        store.record_visit(Path::new("/home/u/work/kuro"), now, &[]);
        // Older visit.
        store.record_visit(Path::new("/home/u/old/kuro"), now - 1_000_000, &[]);

        let matches = store.query("kuro", now);
        assert_eq!(matches.len(), 3);
        assert_eq!(matches[0].0.path, PathBuf::from("/home/u/work/kuro"));
        assert_eq!(matches[1].0.path, PathBuf::from("/home/u/old/kuro"));
        assert_eq!(matches[2].0.path, PathBuf::from("/home/u/kuro/sub/other"));
    }

    #[test]
    fn aging_decays_scores_and_cap_bounds_entries() {
        let mut store = FrecencyStore::default();
        let now = 10_000;
        for i in 0..(MAX_FRECENCY_ENTRIES + 50) {
            store.record_visit(
                &PathBuf::from(format!("/work/dir_{i}")),
                now + i64::try_from(i).unwrap(),
                &[],
            );
        }
        assert_eq!(store.entries().len(), MAX_FRECENCY_ENTRIES);

        // Trigger aging by pushing total score over AGING_THRESHOLD.
        store.entries[0].score = AGING_THRESHOLD + 100.0;
        store.record_visit(Path::new("/work/trigger"), now + 5000, &[]);
        let aged = store
            .entries()
            .iter()
            .find(|e| e.path == Path::new("/work/dir_0") || e.score > 5000.0)
            .unwrap();
        assert!(aged.score < AGING_THRESHOLD);
    }

    #[test]
    fn persistence_round_trip() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("frecency.toml");
        let mut store = FrecencyStore::default();
        store.record_visit(Path::new("/work/alpha"), 1000, &[]);
        store.record_visit(Path::new("/work/beta"), 2000, &[]);
        save_frecency(&path, &store).unwrap();
        let loaded = load_frecency(&path).unwrap();
        assert_eq!(loaded, store);
    }
}
