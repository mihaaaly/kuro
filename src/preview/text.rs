//! Text and source-code previewer with syntect syntax highlighting.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

use crate::fs::FileEntry;

use super::{MetadataInfo, PreviewContent, Previewer};

/// Hard read cap for text previews.
pub const MAX_PREVIEW_BYTES: usize = 64 * 1024;
/// Number of leading bytes scanned for NUL bytes to detect binary files.
pub const BINARY_SNIFF_BYTES: usize = 8 * 1024;
const THEME_NAME: &str = "base16-ocean.dark";

struct SyntaxAssets {
    syntaxes: SyntaxSet,
    themes: ThemeSet,
}

/// Loads syntect's default syntaxes and themes lazily on the worker thread so
/// startup and the UI thread never pay for it.
fn assets() -> &'static SyntaxAssets {
    static ASSETS: OnceLock<SyntaxAssets> = OnceLock::new();
    ASSETS.get_or_init(|| SyntaxAssets {
        syntaxes: SyntaxSet::load_defaults_nonewlines(),
        themes: ThemeSet::load_defaults(),
    })
}

pub struct TextPreviewer;

impl TextPreviewer {
    pub fn new() -> Self {
        Self
    }
}

impl Default for TextPreviewer {
    fn default() -> Self {
        Self::new()
    }
}

impl Previewer for TextPreviewer {
    fn can_handle(&self, entry: &FileEntry) -> bool {
        !entry.is_dir && !entry.is_special
    }

    fn preview(&self, entry: &FileEntry) -> PreviewContent {
        if entry.is_special {
            return PreviewContent::Metadata(MetadataInfo::from_entry(
                entry,
                crate::open::FileKind::Special.label(),
            ));
        }
        let (bytes, truncated) = match read_limited(&entry.path) {
            Ok(result) => result,
            Err(err) => return PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        };
        if is_binary(&bytes) {
            return PreviewContent::Metadata(MetadataInfo::from_entry(entry, "Binary file"));
        }
        let text = match decode_utf8(&bytes, truncated) {
            Some(text) => text,
            None => {
                return PreviewContent::Metadata(MetadataInfo::from_entry(
                    entry,
                    "Binary (non-UTF-8)",
                ));
            }
        };
        let lines = highlight(&entry.path, text);
        PreviewContent::Text { lines, truncated }
    }
}

/// Returns true if a NUL byte appears within the first [`BINARY_SNIFF_BYTES`].
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF_BYTES).any(|&byte| byte == 0)
}

/// Reads at most [`MAX_PREVIEW_BYTES`] plus one byte to detect truncation.
/// Returns the capped bytes and whether the file was longer.
pub fn read_limited(path: &Path) -> io::Result<(Vec<u8>, bool)> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file = File::open(path)?;
    let mut reader = file.take((MAX_PREVIEW_BYTES + 1) as u64);
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf)?;
    let truncated = buf.len() > MAX_PREVIEW_BYTES;
    buf.truncate(MAX_PREVIEW_BYTES);
    Ok((buf, truncated))
}

/// Decodes UTF-8, tolerating a multi-byte character cut off by truncation.
/// Returns `None` for genuinely invalid UTF-8.
fn decode_utf8(bytes: &[u8], truncated: bool) -> Option<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(err) if truncated && err.error_len().is_none() => {
            std::str::from_utf8(&bytes[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

fn highlight(path: &Path, text: &str) -> Vec<Line<'static>> {
    let assets = assets();
    let syntax = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .and_then(|ext| assets.syntaxes.find_syntax_by_extension(&ext));
    let theme = assets
        .themes
        .themes
        .get(THEME_NAME)
        .or_else(|| assets.themes.themes.values().next());
    match (syntax, theme) {
        (Some(syntax), Some(theme)) => highlight_syntect(text, syntax, theme, &assets.syntaxes),
        _ => plain_lines(text),
    }
}

fn highlight_syntect(
    text: &str,
    syntax: &SyntaxReference,
    theme: &Theme,
    syntaxes: &SyntaxSet,
) -> Vec<Line<'static>> {
    let mut highlighter = HighlightLines::new(syntax, theme);
    let mut lines = Vec::new();
    for line in text.lines() {
        match highlighter.highlight_line(line, syntaxes) {
            Ok(ranges) => {
                let spans: Vec<Span<'static>> = ranges
                    .into_iter()
                    .map(|(style, piece)| Span::styled(piece.to_string(), convert_style(style)))
                    .collect();
                lines.push(Line::from(spans));
            }
            Err(_) => lines.push(Line::raw(line.to_string())),
        }
    }
    lines
}

fn convert_style(style: syntect::highlighting::Style) -> Style {
    let mut out = Style::default().fg(Color::Rgb(
        style.foreground.r,
        style.foreground.g,
        style.foreground.b,
    ));
    if style.font_style.contains(FontStyle::BOLD) {
        out = out.add_modifier(Modifier::BOLD);
    }
    if style.font_style.contains(FontStyle::ITALIC) {
        out = out.add_modifier(Modifier::ITALIC);
    }
    if style.font_style.contains(FontStyle::UNDERLINE) {
        out = out.add_modifier(Modifier::UNDERLINED);
    }
    out
}

fn plain_lines(text: &str) -> Vec<Line<'static>> {
    text.lines()
        .map(|line| Line::raw(line.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn entry_for(path: &Path) -> FileEntry {
        let meta = fs::metadata(path).unwrap();
        FileEntry {
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path: path.to_path_buf(),
            is_dir: false,
            size: meta.len(),
            mode: meta.permissions().mode() & 0o7777,
            is_symlink: false,
            is_special: false,
            mtime: 0,
        }
    }

    fn preview_text(path: &Path) -> (Vec<Line<'static>>, bool) {
        match TextPreviewer.preview(&entry_for(path)) {
            PreviewContent::Text { lines, truncated } => (lines, truncated),
            other => panic!("expected text preview, got {other:?}"),
        }
    }

    #[test]
    fn binary_detection_scans_only_first_8kb() {
        assert!(is_binary(b"abc\0def"));
        let mut with_late_nul = vec![b'a'; BINARY_SNIFF_BYTES];
        with_late_nul.push(0);
        assert!(!is_binary(&with_late_nul));
        assert!(!is_binary(b"hello world"));
    }

    #[test]
    fn null_byte_file_falls_back_to_metadata() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("data.bin");
        fs::write(&path, b"abc\0def").unwrap();
        match TextPreviewer.preview(&entry_for(&path)) {
            PreviewContent::Metadata(info) => assert_eq!(info.kind, "Binary file"),
            other => panic!("expected metadata, got {other:?}"),
        }
    }

    #[test]
    fn invalid_utf8_falls_back_to_metadata() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("latin1.txt");
        fs::write(&path, [0xff, 0xfe, b'a']).unwrap();
        match TextPreviewer.preview(&entry_for(&path)) {
            PreviewContent::Metadata(info) => assert!(info.kind.contains("non-UTF-8")),
            other => panic!("expected metadata, got {other:?}"),
        }
    }

    #[test]
    fn truncates_reads_at_64kb() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("big.txt");
        fs::write(&path, "a".repeat(MAX_PREVIEW_BYTES * 3)).unwrap();

        let (bytes, truncated) = read_limited(&path).unwrap();
        assert!(truncated);
        assert_eq!(bytes.len(), MAX_PREVIEW_BYTES);

        let (lines, truncated) = preview_text(&path);
        assert!(truncated);
        let total: usize = lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.len()).sum::<usize>())
            .sum();
        assert_eq!(total, MAX_PREVIEW_BYTES);
    }

    #[test]
    fn small_file_is_not_truncated() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("small.txt");
        fs::write(&path, "hello\nworld\n").unwrap();
        let (lines, truncated) = preview_text(&path);
        assert!(!truncated);
        let text: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        assert_eq!(text, vec!["hello", "world"]);
    }

    #[test]
    fn truncated_multibyte_character_is_trimmed() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("multibyte.txt");
        let mut content = "a".repeat(MAX_PREVIEW_BYTES - 1);
        content.push('€'); // 3 bytes; only the first lands inside the 64 KB cap
        fs::write(&path, content).unwrap();
        let (lines, truncated) = preview_text(&path);
        assert!(truncated);
        let total: usize = lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.len()).sum::<usize>())
            .sum();
        assert_eq!(total, MAX_PREVIEW_BYTES - 1);
    }

    #[test]
    fn code_file_gets_syntax_highlighting() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("main.rs");
        fs::write(&path, "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
        let (lines, truncated) = preview_text(&path);
        assert!(!truncated);
        assert_eq!(lines.len(), 3);
        let has_color = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .any(|span| span.style.fg.is_some());
        assert!(has_color, "expected syntax-highlighted spans");
    }

    #[test]
    fn empty_file_produces_no_lines() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("empty.txt");
        fs::write(&path, "").unwrap();
        let (lines, truncated) = preview_text(&path);
        assert!(lines.is_empty());
        assert!(!truncated);
    }

    #[test]
    #[cfg(unix)]
    fn special_files_are_not_read() {
        assert!(read_limited(Path::new("/dev/null")).is_err());
    }

    #[test]
    fn missing_file_is_an_error() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("missing.txt");
        let entry = FileEntry {
            name: "missing.txt".to_string(),
            path,
            is_dir: false,
            size: 0,
            mode: 0o644,
            is_symlink: false,
            is_special: false,
            mtime: 0,
        };
        assert!(matches!(
            TextPreviewer.preview(&entry),
            PreviewContent::Error(_)
        ));
    }
}
