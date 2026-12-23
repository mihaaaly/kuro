//! Bounded TOML persistence for the interactive session (tabs, history, sort,
//! theme override, and command history). Marked sets and clipboard contents are
//! deliberately never persisted.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const SESSION_VERSION: u32 = 1;
pub const MAX_SESSION_TABS: usize = 32;
pub const MAX_SESSION_HISTORY_PER_TAB: usize = 100;
pub const MAX_SESSION_COMMAND_HISTORY: usize = 200;
pub const MAX_SESSION_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionSort {
    pub key: String,
    pub reverse: bool,
    pub dirs_first: bool,
}

impl Default for SessionSort {
    fn default() -> Self {
        Self {
            key: "name".to_string(),
            reverse: false,
            dirs_first: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionHistoryEntry {
    pub path: PathBuf,
    pub selected: Option<String>,
}

impl Default for SessionHistoryEntry {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            selected: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionTab {
    pub cwd: PathBuf,
    pub selected: Option<String>,
    pub back: Vec<SessionHistoryEntry>,
    pub forward: Vec<SessionHistoryEntry>,
}

impl Default for SessionTab {
    fn default() -> Self {
        Self {
            cwd: PathBuf::new(),
            selected: None,
            back: Vec::new(),
            forward: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionData {
    pub version: u32,
    pub active_tab: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    pub sort: SessionSort,
    pub command_history: Vec<String>,
    pub tabs: Vec<SessionTab>,
}

impl Default for SessionData {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            active_tab: 0,
            theme: None,
            sort: SessionSort::default(),
            command_history: Vec::new(),
            tabs: Vec::new(),
        }
    }
}

fn normalize_selected(value: Option<String>) -> Option<String> {
    value.filter(|selected| !selected.is_empty() && !selected.contains('\0'))
}

fn validate_history(
    entries: &[SessionHistoryEntry],
    max: usize,
    context: &str,
) -> Result<(), String> {
    if entries.len() > max {
        return Err(format!("{context} history exceeds {max} entries"));
    }
    for entry in entries.iter() {
        if !entry.path.is_absolute() {
            return Err(format!("{context} history path is not absolute"));
        }
    }
    Ok(())
}

/// Parses and validates a session document without touching the filesystem.
pub fn parse_session(text: &str) -> Result<SessionData, String> {
    if text.len() > MAX_SESSION_BYTES {
        return Err("session exceeds size limit".to_string());
    }
    let mut data: SessionData =
        toml::from_str(text).map_err(|err| format!("invalid session TOML: {err}"))?;
    if data.version != SESSION_VERSION {
        return Err(format!(
            "unsupported session version {} (this build supports version {SESSION_VERSION})",
            data.version
        ));
    }
    if data.tabs.is_empty() {
        return Err("session contains no tabs".to_string());
    }
    if data.tabs.len() > MAX_SESSION_TABS {
        return Err(format!(
            "session contains more than {MAX_SESSION_TABS} tabs"
        ));
    }
    if data.command_history.len() > MAX_SESSION_COMMAND_HISTORY {
        return Err(format!(
            "command history exceeds {MAX_SESSION_COMMAND_HISTORY} entries"
        ));
    }
    match data.sort.key.as_str() {
        "name" | "size" | "mtime" | "modified" | "extension" | "ext" => {}
        other => return Err(format!("unknown session sort key '{other}'")),
    }
    for (index, tab) in data.tabs.iter_mut().enumerate() {
        if !tab.cwd.is_absolute() {
            return Err(format!("tabs[{index}].cwd is not absolute"));
        }
        tab.selected = normalize_selected(tab.selected.take());
        validate_history(
            &tab.back,
            MAX_SESSION_HISTORY_PER_TAB,
            &format!("tabs[{index}].back"),
        )?;
        validate_history(
            &tab.forward,
            MAX_SESSION_HISTORY_PER_TAB,
            &format!("tabs[{index}].forward"),
        )?;
        for entry in &mut tab.back {
            entry.selected = normalize_selected(entry.selected.take());
        }
        for entry in &mut tab.forward {
            entry.selected = normalize_selected(entry.selected.take());
        }
    }
    if data.active_tab >= data.tabs.len() {
        return Err(format!(
            "active_tab {} is out of range for {} tabs",
            data.active_tab,
            data.tabs.len()
        ));
    }
    data.theme = data.theme.take().filter(|name| {
        let trimmed = name.trim();
        !trimmed.is_empty() && trimmed.len() <= 128 && !trimmed.chars().any(char::is_control)
    });
    Ok(data)
}

/// Encodes a session as TOML, enforcing the same bounds applied on load.
pub fn encode_session(data: &SessionData) -> Result<String, String> {
    let mut bounded = data.clone();
    bounded.version = SESSION_VERSION;
    if bounded.tabs.len() > MAX_SESSION_TABS {
        return Err(format!(
            "session contains more than {MAX_SESSION_TABS} tabs"
        ));
    }
    if bounded.active_tab < bounded.tabs.len() {
        // keep as-is
    } else {
        bounded.active_tab = bounded.tabs.len().saturating_sub(1);
    }
    if bounded.command_history.len() > MAX_SESSION_COMMAND_HISTORY {
        let drop = bounded.command_history.len() - MAX_SESSION_COMMAND_HISTORY;
        bounded.command_history.drain(0..drop);
    }
    for tab in &mut bounded.tabs {
        if tab.back.len() > MAX_SESSION_HISTORY_PER_TAB {
            let drop = tab.back.len() - MAX_SESSION_HISTORY_PER_TAB;
            tab.back.drain(0..drop);
        }
        if tab.forward.len() > MAX_SESSION_HISTORY_PER_TAB {
            let drop = tab.forward.len() - MAX_SESSION_HISTORY_PER_TAB;
            tab.forward.drain(0..drop);
        }
    }
    let encoded = toml::to_string(&bounded).map_err(|err| format!("session encode: {err}"))?;
    if encoded.len() > MAX_SESSION_BYTES {
        return Err("session exceeds size limit".to_string());
    }
    Ok(encoded)
}

/// Loads a session file. Missing files yield `Ok(None)`.
pub fn load_session(path: &Path) -> Result<Option<SessionData>, String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    if !metadata.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    if metadata.len() > MAX_SESSION_BYTES as u64 {
        return Err("session exceeds size limit".to_string());
    }
    let text = fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))?;
    parse_session(&text).map(Some)
}

/// Persists a session file atomically, creating its parent directory.
pub fn save_session(path: &Path, data: &SessionData) -> Result<(), String> {
    let encoded = encode_session(data)?;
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

    fn sample(root: &Path) -> SessionData {
        SessionData {
            version: SESSION_VERSION,
            active_tab: 1,
            theme: Some("light".to_string()),
            sort: SessionSort {
                key: "mtime".to_string(),
                reverse: true,
                dirs_first: false,
            },
            command_history: vec![":cd sub".to_string(), ":sort size".to_string()],
            tabs: vec![
                SessionTab {
                    cwd: root.join("a"),
                    selected: Some("alpha.txt".to_string()),
                    back: vec![SessionHistoryEntry {
                        path: root.to_path_buf(),
                        selected: Some("a".to_string()),
                    }],
                    forward: Vec::new(),
                },
                SessionTab {
                    cwd: root.join("b"),
                    selected: None,
                    back: Vec::new(),
                    forward: vec![SessionHistoryEntry {
                        path: root.join("c"),
                        selected: None,
                    }],
                },
            ],
        }
    }

    #[test]
    fn session_roundtrips_through_toml_and_file() {
        let tmp = TempDir::new().unwrap();
        let data = sample(tmp.path());
        let text = encode_session(&data).unwrap();
        assert!(text.contains("version = 1"));
        assert_eq!(parse_session(&text).unwrap(), data);

        let path = tmp.path().join("state/session.toml");
        save_session(&path, &data).unwrap();
        assert_eq!(load_session(&path).unwrap(), Some(data));
    }

    #[test]
    fn session_load_missing_file_is_none_and_corrupt_is_error() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("missing.toml");
        assert_eq!(load_session(&missing).unwrap(), None);

        let bad = tmp.path().join("bad.toml");
        for text in [
            "not = [valid",
            "version = 99\ntabs = []\n",
            "version = 1\ntabs = []\n",
            "version = 1\nactive_tab = 0\n[[tabs]]\ncwd = \"relative\"\n",
            "version = 1\nactive_tab = 0\n[tabs]\ncwd = \"/tmp\"\n",
        ] {
            fs::write(&bad, text).unwrap();
            let err = load_session(&bad).unwrap_err();
            assert!(!err.is_empty());
        }
    }

    #[test]
    fn session_encode_bounds_histories_and_rejects_oversized_tabs() {
        let tmp = TempDir::new().unwrap();
        let mut data = sample(tmp.path());
        data.command_history = (0..MAX_SESSION_COMMAND_HISTORY + 50)
            .map(|index| format!(":select {index}"))
            .collect();
        data.tabs[0].back = (0..MAX_SESSION_HISTORY_PER_TAB + 20)
            .map(|index| SessionHistoryEntry {
                path: tmp.path().join(format!("dir{index}")),
                selected: None,
            })
            .collect();
        let text = encode_session(&data).unwrap();
        let parsed = parse_session(&text).unwrap();
        assert_eq!(parsed.command_history.len(), MAX_SESSION_COMMAND_HISTORY);
        assert_eq!(parsed.tabs[0].back.len(), MAX_SESSION_HISTORY_PER_TAB);

        data.tabs = vec![SessionTab::default(); MAX_SESSION_TABS + 1];
        assert!(encode_session(&data).is_err());
    }
}
