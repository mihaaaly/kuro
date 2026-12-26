//! User state-directory helpers shared by persistent journal and session data.

use std::io;
use std::path::PathBuf;

/// Resolves `$XDG_STATE_HOME/kuro` (falling back to `~/.local/state/kuro`).
pub fn state_dir() -> io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME")
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir).join("kuro"));
    }
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("HOME is not set; cannot locate state directory"))?;
    Ok(home.join(".local").join("state").join("kuro"))
}

/// Path of the persistent undo journal file.
pub fn journal_path() -> io::Result<PathBuf> {
    Ok(state_dir()?.join("journal"))
}

/// Path of the saved session file.
pub fn session_path() -> io::Result<PathBuf> {
    Ok(state_dir()?.join("session.toml"))
}

/// Path of the directory bookmarks file.
pub fn bookmarks_path() -> io::Result<PathBuf> {
    Ok(state_dir()?.join("bookmarks.toml"))
}

/// Path of the frecency database file.
pub fn frecency_path() -> io::Result<PathBuf> {
    Ok(state_dir()?.join("frecency.toml"))
}
