//! Command specifications, placeholder expansion, shell quoting, and PATH checks.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub fn command_available(spec: &CommandSpec) -> bool {
    let (program, _) = spec.program_and_args();
    if program.is_empty() {
        return false;
    }
    if program.contains('/') {
        return is_executable_file(Path::new(&program));
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths)
        .map(|dir| dir.join(&program))
        .any(|candidate| is_executable_file(&candidate))
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Built-in terminal viewers selectable from config handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InternalViewer {
    Image,
    Pager,
    Hex,
    Archive,
    Pdf,
    Metadata,
    Editor,
}

impl InternalViewer {
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "image" | "image_viewer" => Ok(Self::Image),
            "pager" | "text" | "viewer" => Ok(Self::Pager),
            "hex" | "hexviewer" | "hex_viewer" => Ok(Self::Hex),
            "archive" | "archive_viewer" => Ok(Self::Archive),
            "pdf" | "pdf_viewer" => Ok(Self::Pdf),
            "metadata" | "info" => Ok(Self::Metadata),
            "editor" => Ok(Self::Editor),
            other => Err(format!(
                "unknown internal viewer '{other}' (expected image, pager, hex, archive, pdf, metadata, or editor)"
            )),
        }
    }
}

/// Expandable terminal command template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSpec {
    /// Executed directly without a shell.
    Argv(Vec<String>),
    /// Executed with `sh -c` because `shell = true` was configured.
    Shell(String),
}

/// Temporary file holding raw NUL-terminated paths for `{paths0}`.
/// Created with `0600` permissions and removed automatically on drop.
#[derive(Debug)]
pub struct Paths0TempFile {
    path: PathBuf,
}

impl Paths0TempFile {
    pub fn create(paths: &[PathBuf]) -> io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = dir.join(format!("kuro-paths0-{pid}-{seq}"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&candidate)
            {
                Ok(mut file) => {
                    for path in paths {
                        if let Err(err) = file
                            .write_all(path.as_os_str().as_bytes())
                            .and_then(|()| file.write_all(&[0]))
                        {
                            drop(file);
                            let _ = fs::remove_file(&candidate);
                            return Err(err);
                        }
                    }
                    return Ok(Self { path: candidate });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::other("could not allocate temporary paths0 file"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Paths0TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl CommandSpec {
    /// Returns true when the unexpanded template references `{paths0}`.
    pub fn uses_paths0(&self) -> bool {
        match self {
            Self::Argv(argv) => argv.iter().any(|arg| arg.contains("{paths0}")),
            Self::Shell(command) => command.contains("{paths0}"),
        }
    }

    /// Expands placeholders and, when `{paths0}` is referenced, materializes a
    /// `0600` temporary file containing the raw NUL-terminated paths so child
    /// processes never receive illegal NUL bytes in `argv`.
    pub fn prepare(
        &self,
        entry: &Path,
        selected: &[PathBuf],
        cwd: &Path,
    ) -> io::Result<(Self, Option<Paths0TempFile>)> {
        if !self.uses_paths0() {
            return Ok((self.expand(entry, selected, cwd), None));
        }
        let items: Vec<PathBuf> = if selected.is_empty() {
            vec![entry.to_path_buf()]
        } else {
            selected.to_vec()
        };
        let file = Paths0TempFile::create(&items)?;
        let expanded = self.expand_with_paths0_file(entry, selected, cwd, Some(file.path()));
        Ok((expanded, Some(file)))
    }

    /// Expands placeholders `{path}`, `{dir}`, `{name}`, `{selected}`,
    /// `{paths}`, and `{paths0}`. Shell templates get shell-quoted values; argv
    /// templates get raw values. For `{paths0}` in executed commands, prefer
    /// [`Self::prepare`] so a temporary NUL-delimited file is supplied.
    pub fn expand(&self, entry: &Path, selected: &[PathBuf], cwd: &Path) -> Self {
        self.expand_with_paths0_file(entry, selected, cwd, None)
    }

    /// Expands placeholders with an explicit path substituted for `{paths0}`.
    pub fn expand_with_paths0_file(
        &self,
        entry: &Path,
        selected: &[PathBuf],
        cwd: &Path,
        paths0_file: Option<&Path>,
    ) -> Self {
        let path = entry.to_string_lossy().into_owned();
        let dir = entry
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(cwd)
            .to_string_lossy()
            .into_owned();
        let name = entry
            .file_name()
            .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned());
        let marked: Vec<String> = if selected.is_empty() {
            vec![path.clone()]
        } else {
            selected
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect()
        };
        let paths0_raw = paths0_file
            .map(|file| file.to_string_lossy().into_owned())
            .unwrap_or_default();
        match self {
            Self::Argv(argv) => {
                let selected = marked.join("\n");
                let paths = marked.join("\n");
                let paths0 = paths0_raw;
                Self::Argv(
                    argv.iter()
                        .map(|arg| {
                            expand_placeholders(arg, &path, &dir, &name, &selected, &paths, &paths0)
                        })
                        .collect(),
                )
            }
            Self::Shell(command) => {
                let quoted = marked
                    .iter()
                    .map(|path| shell_quote(path))
                    .collect::<Vec<_>>();
                let selected = quoted.join(" ");
                let paths = quoted.join("\n");
                let paths0 = if paths0_raw.is_empty() {
                    String::new()
                } else {
                    shell_quote(&paths0_raw)
                };
                let path = shell_quote(&path);
                let dir = shell_quote(&dir);
                let name = shell_quote(&name);
                Self::Shell(expand_placeholders(
                    command, &path, &dir, &name, &selected, &paths, &paths0,
                ))
            }
        }
    }

    /// Command words used for GUI-opener validation and PATH detection.
    pub fn program_and_args(&self) -> (String, Vec<String>) {
        match self {
            Self::Argv(argv) => (
                argv.first().cloned().unwrap_or_default(),
                argv.iter().skip(1).cloned().collect(),
            ),
            Self::Shell(command) => {
                let mut parts = command.split_whitespace();
                let program = parts.next().unwrap_or_default().to_string();
                (program, parts.map(ToString::to_string).collect())
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_placeholders(
    template: &str,
    path: &str,
    dir: &str,
    name: &str,
    selected: &str,
    paths: &str,
    paths0: &str,
) -> String {
    // Single pass: values inserted for one placeholder are never re-expanded,
    // even if a file name literally contains `{dir}`, `{paths}`, or `{selected}`.
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(index) = rest.find('{') {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        let replacement = if let Some(value) = tail.strip_prefix("{path}") {
            Some((path, value))
        } else if let Some(value) = tail.strip_prefix("{dir}") {
            Some((dir, value))
        } else if let Some(value) = tail.strip_prefix("{name}") {
            Some((name, value))
        } else if let Some(value) = tail.strip_prefix("{paths0}") {
            Some((paths0, value))
        } else if let Some(value) = tail.strip_prefix("{paths}") {
            Some((paths, value))
        } else {
            tail.strip_prefix("{selected}")
                .map(|value| (selected, value))
        };
        match replacement {
            Some((value, remaining)) => {
                out.push_str(value);
                rest = remaining;
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
