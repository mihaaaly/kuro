//! Non-suspending tmux pane path hand-off (`Alt+s` / `:send [target]`).

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::TmuxPathStyle;

const TMUX_TIMEOUT: Duration = Duration::from_secs(2);

/// POSIX shell-quotes `value` safely for pasting into a neighbouring pane.
pub fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b'.' | b'/' | b'-' | b':' | b'@' | b',' | b'+')
        })
    {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Computes `path` relative to `base` lexically when both are absolute.
/// Falls back to `path` unchanged if either path is not absolute.
pub fn compute_relative_path(path: &Path, base: &Path) -> PathBuf {
    let norm_path = crate::fs::lexical_normalize(path);
    let norm_base = crate::fs::lexical_normalize(base);
    if !norm_path.is_absolute() || !norm_base.is_absolute() {
        return norm_path;
    }
    let path_comps: Vec<Component<'_>> = norm_path.components().collect();
    let base_comps: Vec<Component<'_>> = norm_base.components().collect();
    let common = path_comps
        .iter()
        .zip(base_comps.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel = PathBuf::new();
    for _ in common..base_comps.len() {
        rel.push("..");
    }
    for comp in &path_comps[common..] {
        rel.push(comp.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        rel
    }
}

/// Formats `paths` as a space-separated, shell-quoted string according to
/// `style` and an optional `target_cwd`.
pub fn format_paths_for_pane(
    paths: &[PathBuf],
    style: TmuxPathStyle,
    target_cwd: Option<&Path>,
) -> String {
    paths
        .iter()
        .map(|path| {
            let rendered = match (style, target_cwd) {
                (TmuxPathStyle::Relative, Some(base)) => compute_relative_path(path, base),
                _ => path.clone(),
            };
            shell_quote(&rendered.to_string_lossy())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Sends `paths` literally to tmux `target` without suspending the TUI and
/// without sending `Enter`.
pub fn send_paths_to_pane(
    paths: &[PathBuf],
    target: &str,
    style: TmuxPathStyle,
) -> Result<String, String> {
    if paths.is_empty() {
        return Err("No paths selected to send".to_string());
    }
    if !std::env::var_os("TMUX").is_some_and(|val| !val.is_empty()) {
        return Err("Not inside a tmux session ($TMUX is not set)".to_string());
    }
    let target = target.trim();
    if target.is_empty() {
        return Err("tmux target must not be empty".to_string());
    }
    let target_cwd = if style == TmuxPathStyle::Relative {
        run_tmux_bounded(&["display", "-p", "-t", target, "#{pane_current_path}"])
            .ok()
            .map(|out| PathBuf::from(out.trim()))
            .filter(|path| path.is_absolute())
    } else {
        None
    };
    let text = format_paths_for_pane(paths, style, target_cwd.as_deref());
    run_tmux_bounded(&["send-keys", "-t", target, "-l", "--", &text])?;
    Ok(text)
}

fn run_tmux_bounded(args: &[&str]) -> Result<String, String> {
    let mut child = Command::new("tmux")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                "tmux is not installed or not on PATH".to_string()
            } else {
                format!("tmux: {err}")
            }
        })?;

    let deadline = Instant::now() + TMUX_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("tmux command timed out".to_string());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => return Err(format!("tmux: {err}")),
        }
    };

    let mut stdout = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    if status.success() {
        Ok(stdout)
    } else {
        let detail = stderr.trim();
        if detail.is_empty() {
            Err(format!("tmux exited with {status}"))
        } else {
            Err(format!("tmux: {detail}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quoting_handles_plain_spaces_and_single_quotes() {
        assert_eq!(shell_quote("src/main.rs"), "src/main.rs");
        assert_eq!(shell_quote("my file.txt"), "'my file.txt'");
        assert_eq!(shell_quote("it's here.txt"), "'it'\\''s here.txt'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a;rm -rf /"), "'a;rm -rf /'");
    }

    #[test]
    fn relative_path_computation_handles_nested_sibling_and_same_dir() {
        assert_eq!(
            compute_relative_path(Path::new("/a/b/c.txt"), Path::new("/a/b")),
            PathBuf::from("c.txt")
        );
        assert_eq!(
            compute_relative_path(Path::new("/a/d/e.txt"), Path::new("/a/b/c")),
            PathBuf::from("../../d/e.txt")
        );
        assert_eq!(
            compute_relative_path(Path::new("/a/b"), Path::new("/a/b")),
            PathBuf::from(".")
        );
        assert_eq!(
            compute_relative_path(Path::new("rel/file"), Path::new("/a/b")),
            PathBuf::from("rel/file")
        );
    }

    #[test]
    fn format_paths_respects_style_and_quotes_each_item() {
        let paths = vec![
            PathBuf::from("/work/repo/src/main.rs"),
            PathBuf::from("/work/repo/my doc.md"),
        ];
        assert_eq!(
            format_paths_for_pane(
                &paths,
                TmuxPathStyle::Relative,
                Some(Path::new("/work/repo"))
            ),
            "src/main.rs 'my doc.md'"
        );
        assert_eq!(
            format_paths_for_pane(
                &paths,
                TmuxPathStyle::Absolute,
                Some(Path::new("/work/repo"))
            ),
            "/work/repo/src/main.rs '/work/repo/my doc.md'"
        );
        assert_eq!(
            format_paths_for_pane(&paths, TmuxPathStyle::Relative, None),
            "/work/repo/src/main.rs '/work/repo/my doc.md'"
        );
    }
}
