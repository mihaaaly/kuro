//! Text and source-code previewer with syntect syntax highlighting.

use std::collections::hash_map::DefaultHasher;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use lru::LruCache;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

use crate::fs::FileEntry;

use encoding_rs::WINDOWS_1252;

use super::{MetadataInfo, PreviewContent, Previewer};

/// Default read cap for text previews (configurable per previewer).
pub const MAX_PREVIEW_BYTES: usize = 64 * 1024;
/// Tab stop width used when expanding tabs for display.
pub const TAB_WIDTH: usize = 4;
/// Number of leading bytes scanned for NUL bytes to detect binary files.
pub const BINARY_SNIFF_BYTES: usize = 8 * 1024;
const THEME_NAME: &str = "base16-ocean.dark";
/// Number of leading lines highlighted eagerly. Preview panes are much shorter
/// than this; the margin keeps scrolling smooth without paying for syntax
/// highlighting on an entire large file.
const HIGHLIGHT_WINDOW_LINES: usize = 256;
/// Bounded cache of highlighted windows keyed by path and window content.
const HIGHLIGHT_CACHE_ENTRIES: usize = 32;
/// Lines longer than this are left plain so pathological inputs cannot make a
/// single syntect step quadratic.
const MAX_HIGHLIGHT_LINE_BYTES: usize = 4 * 1024;

#[derive(Clone, PartialEq, Eq, Hash)]
struct HighlightCacheKey {
    path: PathBuf,
    content_hash: u64,
}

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

/// Text encoding selected by the detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
}

/// A decoded text payload and its detected encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedText {
    pub text: String,
    pub encoding: TextEncoding,
}

pub struct TextPreviewer {
    max_bytes: usize,
}

impl TextPreviewer {
    pub fn new() -> Self {
        Self {
            max_bytes: MAX_PREVIEW_BYTES,
        }
    }

    /// Creates a previewer with a custom read cap (kept bounded to a sane
    /// maximum so a config mistake cannot exhaust memory).
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.clamp(1, 8 * 1024 * 1024),
        }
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
        let (bytes, truncated) = match read_limited_with(&entry.path, self.max_bytes) {
            Ok(result) => result,
            Err(err) => return PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        };
        match preview_text_bytes(&entry.path, &bytes, truncated) {
            Some(content) => content,
            None => {
                let kind = if is_binary(&bytes) {
                    "Binary file"
                } else {
                    "Binary (non-text encoding)"
                };
                PreviewContent::Metadata(MetadataInfo::from_entry(entry, kind))
            }
        }
    }
}

/// Builds text preview content from already-read bytes. Returns `None` when
/// the bytes are not decodable as text.
pub fn preview_text_bytes(path: &Path, bytes: &[u8], truncated: bool) -> Option<PreviewContent> {
    let decoded = decode_text(bytes, truncated)?;
    let expanded = expand_tabs(&decoded.text, TAB_WIDTH);
    let lines = highlight(path, &expanded);
    Some(PreviewContent::Text { lines, truncated })
}

/// Returns true if a NUL byte appears within the first [`BINARY_SNIFF_BYTES`].
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF_BYTES).any(|&byte| byte == 0)
}

/// Reads at most [`MAX_PREVIEW_BYTES`] plus one byte to detect truncation.
/// Returns the capped bytes and whether the file was longer.
#[cfg_attr(not(test), allow(dead_code))]
pub fn read_limited(path: &Path) -> io::Result<(Vec<u8>, bool)> {
    read_limited_with(path, MAX_PREVIEW_BYTES)
}

/// Reads at most `limit` bytes plus one byte to detect truncation.
pub fn read_limited_with(path: &Path, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file = File::open(path)?;
    let mut reader = file.take((limit + 1) as u64);
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf)?;
    let truncated = buf.len() > limit;
    buf.truncate(limit);
    Ok((buf, truncated))
}

/// Expands tabs to spaces using fixed tab stops, preserving line endings.
pub fn expand_tabs(text: &str, tab_width: usize) -> String {
    let tab_width = tab_width.max(1);
    let mut out = String::with_capacity(text.len());
    let mut column = 0usize;
    for ch in text.chars() {
        match ch {
            '\t' => {
                let spaces = tab_width - (column % tab_width);
                for _ in 0..spaces {
                    out.push(' ');
                }
                column += spaces;
            }
            '\n' => {
                out.push(ch);
                column = 0;
            }
            '\r' => out.push(ch),
            _ => {
                out.push(ch);
                column += 1;
            }
        }
    }
    out
}

/// Decodes text using BOM/UTF-16 heuristics plus a conservative Latin-1
/// fallback. Returns `None` for binary content.
pub fn decode_text(bytes: &[u8], truncated: bool) -> Option<DecodedText> {
    if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        let text = decode_utf8_trimmed(rest, truncated)?;
        return Some(DecodedText {
            text: text.to_string(),
            encoding: TextEncoding::Utf8,
        });
    }
    if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let text = decode_utf16(rest, true, truncated)?;
        return Some(DecodedText {
            text,
            encoding: TextEncoding::Utf16Le,
        });
    }
    if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        let text = decode_utf16(rest, false, truncated)?;
        return Some(DecodedText {
            text,
            encoding: TextEncoding::Utf16Be,
        });
    }
    if let Some((text, encoding)) = decode_utf16_heuristic(bytes, truncated) {
        return Some(DecodedText { text, encoding });
    }
    if is_binary(bytes) {
        return None;
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(DecodedText {
            text: text.to_string(),
            encoding: TextEncoding::Utf8,
        });
    }
    if truncated && let Some(text) = decode_utf8_trimmed(bytes, true) {
        return Some(DecodedText {
            text: text.to_string(),
            encoding: TextEncoding::Utf8,
        });
    }
    if looks_like_windows1252(bytes) {
        let (decoded, _, _) = WINDOWS_1252.decode(bytes);
        return Some(DecodedText {
            text: decoded.into_owned(),
            encoding: TextEncoding::Windows1252,
        });
    }
    None
}

/// True when the leading bytes can be decoded as text (used by file
/// classification before falling back to binary).
pub fn looks_like_text(bytes: &[u8]) -> bool {
    decode_text(bytes, false).is_some()
}

/// Decodes UTF-8, tolerating a multi-byte character cut off by truncation.
fn decode_utf8_trimmed(bytes: &[u8], truncated: bool) -> Option<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(err) if truncated && err.error_len().is_none() => {
            std::str::from_utf8(&bytes[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool, truncated: bool) -> Option<String> {
    if !bytes.len().is_multiple_of(2) && !truncated {
        return None;
    }
    let even_len = bytes.len() - (bytes.len() % 2);
    let mut units = Vec::with_capacity(even_len / 2);
    for pair in bytes[..even_len].as_chunks::<2>().0 {
        units.push(if little_endian {
            u16::from_le_bytes([pair[0], pair[1]])
        } else {
            u16::from_be_bytes([pair[0], pair[1]])
        });
    }
    let mut text = String::with_capacity(units.len());
    for decoded in char::decode_utf16(units) {
        match decoded {
            Ok(ch) => text.push(ch),
            Err(_) => return None,
        }
    }
    Some(text)
}

fn decode_utf16_heuristic(bytes: &[u8], truncated: bool) -> Option<(String, TextEncoding)> {
    let sample = &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)];
    if sample.len() < 4 {
        return None;
    }
    let pairs = sample.len() / 2;
    let even_nuls = sample.iter().step_by(2).filter(|&&b| b == 0).count();
    let odd_nuls = sample
        .iter()
        .skip(1)
        .step_by(2)
        .filter(|&&b| b == 0)
        .count();
    let threshold = (pairs / 4).max(2);
    let (little_endian, encoding) =
        if odd_nuls >= threshold && odd_nuls * 5 >= pairs && even_nuls * 4 < odd_nuls {
            (true, TextEncoding::Utf16Le)
        } else if even_nuls >= threshold && even_nuls * 5 >= pairs && odd_nuls * 4 < even_nuls {
            (false, TextEncoding::Utf16Be)
        } else {
            return None;
        };
    let text = decode_utf16(bytes, little_endian, truncated)?;
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t' | '\u{feff}'))
    {
        return None;
    }
    Some((text, encoding))
}

fn looks_like_windows1252(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let sample = &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)];
    let mut suspicious = 0usize;
    for &byte in sample {
        let is_control = byte < 0x20 && !matches!(byte, b'\n' | b'\r' | b'\t' | 0x0c | 0x08);
        if is_control || byte == 0x7f {
            suspicious += 1;
        }
    }
    // Conservative: reject payloads that look like binary framing.
    suspicious * 10 <= sample.len()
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
    let (Some(syntax), Some(theme)) = (syntax, theme) else {
        return plain_lines(text);
    };

    let window_lines = text.lines().take(HIGHLIGHT_WINDOW_LINES).count();
    let mut hasher = DefaultHasher::new();
    let mut included = 0usize;
    for line in text.lines().take(window_lines) {
        line.hash(&mut hasher);
        included += 1;
    }
    included.hash(&mut hasher);
    let key = HighlightCacheKey {
        path: path.to_path_buf(),
        content_hash: hasher.finish(),
    };
    {
        let mut cache = highlight_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(lines) = cache.get(&key) {
            let mut out = lines.clone();
            append_plain_tail(&mut out, text, window_lines);
            return out;
        }
    }

    let mut lines = highlight_syntect_window(text, window_lines, syntax, theme, &assets.syntaxes);
    {
        let mut cache = highlight_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.put(key, lines.clone());
    }
    append_plain_tail(&mut lines, text, window_lines);
    lines
}

fn highlight_cache() -> &'static Mutex<LruCache<HighlightCacheKey, Vec<Line<'static>>>> {
    static CACHE: OnceLock<Mutex<LruCache<HighlightCacheKey, Vec<Line<'static>>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(HIGHLIGHT_CACHE_ENTRIES).expect("non-zero cache capacity"),
        ))
    })
}

fn append_plain_tail(lines: &mut Vec<Line<'static>>, text: &str, window_lines: usize) {
    if text.lines().count() <= window_lines {
        return;
    }
    lines.extend(
        text.lines()
            .skip(window_lines)
            .map(|line| Line::raw(line.to_string())),
    );
}

fn highlight_syntect_window(
    text: &str,
    window_lines: usize,
    syntax: &SyntaxReference,
    theme: &Theme,
    syntaxes: &SyntaxSet,
) -> Vec<Line<'static>> {
    let mut highlighter = HighlightLines::new(syntax, theme);
    let mut lines = Vec::with_capacity(window_lines);
    for line in text.lines().take(window_lines) {
        if line.len() > MAX_HIGHLIGHT_LINE_BYTES {
            lines.push(Line::raw(line.to_string()));
            continue;
        }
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
        match TextPreviewer::new().preview(&entry_for(path)) {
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
        match TextPreviewer::new().preview(&entry_for(&path)) {
            PreviewContent::Metadata(info) => assert!(info.kind.contains("Binary")),
            other => panic!("expected metadata, got {other:?}"),
        }
    }

    #[test]
    fn invalid_utf8_falls_back_to_metadata() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("broken.txt");
        fs::write(&path, [0xff, 0xfe, b'a']).unwrap();
        match TextPreviewer::new().preview(&entry_for(&path)) {
            PreviewContent::Metadata(info) => assert!(info.kind.contains("Binary")),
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
    fn detects_utf16_bom_and_decodes_text() {
        let mut bytes = vec![0xff, 0xfe];
        for unit in "hi €".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let decoded = decode_text(&bytes, false).unwrap();
        assert_eq!(decoded.text, "hi €");
        assert_eq!(decoded.encoding, TextEncoding::Utf16Le);

        let mut be = vec![0xfe, 0xff];
        for unit in "ok".encode_utf16() {
            be.extend_from_slice(&unit.to_be_bytes());
        }
        let decoded = decode_text(&be, false).unwrap();
        assert_eq!(decoded.text, "ok");
        assert_eq!(decoded.encoding, TextEncoding::Utf16Be);

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("wide.txt");
        fs::write(&path, &bytes).unwrap();
        let (lines, truncated) = preview_text(&path);
        assert!(!truncated);
        assert_eq!(line_chars(&lines[0]), 4);
    }

    #[test]
    fn decodes_latin1_when_utf8_is_invalid() {
        let decoded = decode_text(b"caf\xe9", false).unwrap();
        assert_eq!(decoded.text, "café");
        assert_eq!(decoded.encoding, TextEncoding::Windows1252);
        assert!(looks_like_text(b"caf\xe9"));
        assert!(!looks_like_text(&[0, 1, 2, 3, 4, 5]));
    }

    #[test]
    fn expands_tabs_to_fixed_stops() {
        assert_eq!(expand_tabs("a\tb\tc", 4), "a   b   c");
        assert_eq!(expand_tabs("\tX\n\tY", 4), "    X\n    Y");
        assert_eq!(expand_tabs("ab\tcd", 2), "ab  cd");
    }

    #[test]
    fn custom_preview_cap_is_applied_and_reported() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("big.txt");
        fs::write(&path, "a".repeat(100)).unwrap();
        let previewer = TextPreviewer::with_max_bytes(16);
        match previewer.preview(&entry_for(&path)) {
            PreviewContent::Text { lines, truncated } => {
                assert!(truncated);
                let total: usize = lines
                    .iter()
                    .map(|line| {
                        line.spans
                            .iter()
                            .map(|span| span.content.len())
                            .sum::<usize>()
                    })
                    .sum();
                assert_eq!(total, 16);
            }
            other => panic!("expected text preview, got {other:?}"),
        }
    }

    fn line_chars(line: &Line<'_>) -> usize {
        line.spans
            .iter()
            .map(|span| span.content.chars().count())
            .sum()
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
    fn large_preview_highlights_leading_window_and_reuses_cache() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("large.rs");
        let mut content = String::new();
        for index in 0..(HIGHLIGHT_WINDOW_LINES + 40) {
            let _ = std::fmt::Write::write_fmt(
                &mut content,
                format_args!("fn generated_{index}() -> u32 {{ {index} }}\n"),
            );
        }
        fs::write(&path, &content).unwrap();
        let first = preview_text(&path);
        let second = preview_text(&path);
        assert_eq!(first.1, second.1);
        assert_eq!(first.0.len(), HIGHLIGHT_WINDOW_LINES + 40);
        assert!(
            first.0[0].spans.iter().any(|span| span.style.fg.is_some()),
            "leading window should be highlighted"
        );
        let tail_line = &first.0[HIGHLIGHT_WINDOW_LINES + 10];
        assert_eq!(tail_line.spans.len(), 1);
        assert!(tail_line.spans[0].style.fg.is_none());
        assert_eq!(line_chars(&first.0[0]), line_chars(&second.0[0]));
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
            TextPreviewer::new().preview(&entry),
            PreviewContent::Error(_)
        ));
    }
}
