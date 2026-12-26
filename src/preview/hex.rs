//! Hex viewer page loading and byte/string search (worker-side only).
//!
//! The UI never reads file contents; it asks the preview worker for one
//! bounded page at a time and uses `seek` for large files.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Bytes shown per row in the hex viewer.
pub const HEX_BYTES_PER_ROW: usize = 16;
/// Maximum rows that can be loaded in a single page request.
pub const MAX_HEX_PAGE_ROWS: usize = 512;
/// Chunk size used when searching for bytes without loading the whole file.
const SEARCH_CHUNK_BYTES: usize = 64 * 1024;
/// Hard cap on how many bytes a single search scans.
pub const MAX_HEX_SEARCH_BYTES: u64 = 512 * 1024 * 1024;

/// One bounded page of hex data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexPage {
    pub path: PathBuf,
    pub file_size: u64,
    /// Row-aligned byte offset of `bytes[0]`.
    pub offset: u64,
    pub bytes: Vec<u8>,
}

/// Loads one page of rows from `path`, aligned to the row boundary.
pub fn read_hex_page(path: &Path, offset: u64, rows: usize) -> io::Result<HexPage> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file_size = metadata.len();
    let row_bytes = HEX_BYTES_PER_ROW as u64;
    let aligned = offset - (offset % row_bytes);
    let rows = rows.clamp(1, MAX_HEX_PAGE_ROWS);
    let want = (rows * HEX_BYTES_PER_ROW) as u64;
    let mut file = File::open(path)?;
    if aligned >= file_size {
        return Ok(HexPage {
            path: path.to_path_buf(),
            file_size,
            offset: aligned,
            bytes: Vec::new(),
        });
    }
    file.seek(SeekFrom::Start(aligned))?;
    let available = file_size.saturating_sub(aligned).min(want);
    let mut bytes = Vec::with_capacity(usize::try_from(available).unwrap_or(usize::MAX));
    file.take(available).read_to_end(&mut bytes)?;
    Ok(HexPage {
        path: path.to_path_buf(),
        file_size,
        offset: aligned,
        bytes,
    })
}

/// Parses a search query into bytes. Supports `\xNN` escapes, `0x` prefixed
/// hex, whitespace-separated hex byte tokens (`de ad be`), and literal text.
pub fn parse_hex_query(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("\\x") {
        return parse_escaped_bytes(trimmed);
    }
    if let Some(rest) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        let digits: String = rest.chars().filter(|ch| !ch.is_whitespace()).collect();
        return parse_hex_digits(&digits);
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() >= 2
        && tokens.iter().all(|token| {
            (1..=2).contains(&token.len()) && token.chars().all(|c| c.is_ascii_hexdigit())
        })
    {
        let mut bytes = Vec::with_capacity(tokens.len());
        for token in tokens {
            let mut padded = String::from(token);
            if padded.len() == 1 {
                padded.insert(0, '0');
            }
            bytes.push(u8::from_str_radix(&padded, 16).ok()?);
        }
        return Some(bytes);
    }
    Some(trimmed.as_bytes().to_vec())
}

fn parse_hex_digits(digits: &str) -> Option<Vec<u8>> {
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(digits.len() / 2);
    for chunk in digits.as_bytes().as_chunks::<2>().0 {
        let text = std::str::from_utf8(chunk).ok()?;
        bytes.push(u8::from_str_radix(text, 16).ok()?);
    }
    Some(bytes)
}

fn parse_escaped_bytes(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'\\' && idx + 3 < bytes.len() && matches!(bytes[idx + 1], b'x' | b'X') {
            let hi = (bytes[idx + 2] as char).to_digit(16)?;
            let lo = (bytes[idx + 3] as char).to_digit(16)?;
            out.push(u8::try_from((hi << 4) | lo).ok()?);
            idx += 4;
        } else {
            // Copy one full UTF-8 scalar from the original string.
            let rest = &input[idx..];
            let ch = rest.chars().next()?;
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            idx += ch.len_utf8();
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Searches `path` for `needle` starting at `start`, reading at most
/// `max_scan` bytes in bounded chunks. `cancel` is polled between chunks
/// (returns `Ok(None)` when cancelled).
pub fn find_bytes(
    path: &Path,
    needle: &[u8],
    start: u64,
    max_scan: u64,
    cancel: impl Fn() -> bool,
) -> io::Result<Option<u64>> {
    if needle.is_empty() {
        return Ok(None);
    }
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if start >= metadata.len() || max_scan == 0 {
        return Ok(None);
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut window: Vec<u8> = Vec::new();
    let mut window_offset = start;
    let mut scanned = 0u64;
    while scanned < max_scan {
        if cancel() {
            return Ok(None);
        }
        let remaining = max_scan - scanned;
        let to_read =
            usize::try_from(remaining.min(SEARCH_CHUNK_BYTES as u64)).unwrap_or(SEARCH_CHUNK_BYTES);
        let mut chunk = vec![0u8; to_read];
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        chunk.truncate(read);
        scanned += read as u64;
        if !window.is_empty() {
            window.extend_from_slice(&chunk);
        } else {
            window = chunk;
        }
        if let Some(pos) = find_subslice(&window, needle) {
            return Ok(Some(window_offset + pos as u64));
        }
        let keep = needle.len().saturating_sub(1);
        if window.len() > keep {
            let drop_count = window.len() - keep;
            window_offset += drop_count as u64;
            window.drain(..drop_count);
        }
    }
    Ok(None)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Formats a row's offset as an 8+ digit lowercase hex column.
pub fn format_offset(offset: u64) -> String {
    format!("{offset:08x}")
}

/// Formats up to 16 bytes into fixed-width hex and ASCII columns.
#[cfg_attr(not(test), allow(dead_code))]
pub fn format_row(row: &[u8]) -> (String, String) {
    let mut hex = String::with_capacity(HEX_BYTES_PER_ROW * 3);
    let mut ascii = String::with_capacity(HEX_BYTES_PER_ROW);
    for idx in 0..HEX_BYTES_PER_ROW {
        if let Some(&byte) = row.get(idx) {
            let _ = std::fmt::Write::write_fmt(&mut hex, format_args!("{byte:02x} "));
            ascii.push(if (0x20..=0x7e).contains(&byte) {
                byte as char
            } else {
                '.'
            });
        } else {
            hex.push_str("   ");
            ascii.push(' ');
        }
    }
    (hex.trim_end().to_string(), ascii.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn reads_row_aligned_pages_from_large_seeked_file() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("sparse.bin");
        let file = File::create(&path).unwrap();
        file.set_len(1_000_000_000).unwrap();
        let mut writer = file;
        writer.seek(SeekFrom::Start(0x10000)).unwrap();
        use std::io::Write;
        writer.write_all(b"needle").unwrap();
        drop(writer);

        let page = read_hex_page(&path, 0x10003, 2).unwrap();
        assert_eq!(page.offset, 0x10000);
        assert_eq!(page.file_size, 1_000_000_000);
        assert_eq!(page.bytes.len(), 32);
        assert!(page.bytes.starts_with(b"needle"));

        let page = read_hex_page(&path, 0, 1).unwrap();
        assert_eq!(page.bytes, vec![0u8; 16]);
    }

    #[test]
    fn rejects_non_regular_files() {
        assert!(read_hex_page(Path::new("/dev/null"), 0, 4).is_err());
    }

    #[test]
    fn parses_hex_and_text_queries() {
        assert_eq!(parse_hex_query("hello"), Some(b"hello".to_vec()));
        assert_eq!(
            parse_hex_query("0xDEADBEEF"),
            Some(vec![0xde, 0xad, 0xbe, 0xef])
        );
        assert_eq!(parse_hex_query("de ad"), Some(vec![0xde, 0xad]));
        assert_eq!(parse_hex_query("\\x00\\xffA"), Some(vec![0x00, 0xff, b'A']));
        assert_eq!(parse_hex_query("   "), None);
    }

    #[test]
    fn finds_bytes_across_chunk_boundaries_and_respects_cancel() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("big.bin");
        let mut data = vec![b'a'; SEARCH_CHUNK_BYTES - 2];
        data.extend_from_slice(b"NEEDLE");
        data.extend(std::iter::repeat_n(b'b', 1024));
        fs::write(&path, &data).unwrap();

        let found = find_bytes(&path, b"NEEDLE", 0, 1024 * 1024, || false)
            .unwrap()
            .unwrap();
        assert_eq!(found, (SEARCH_CHUNK_BYTES - 2) as u64);

        let cancelled = find_bytes(&path, b"NEEDLE", 0, 1024 * 1024, || true).unwrap();
        assert_eq!(cancelled, None);

        let none = find_bytes(&path, b"MISSING", 0, 1024 * 1024, || false).unwrap();
        assert_eq!(none, None);
    }

    #[test]
    fn formats_rows() {
        assert_eq!(format_offset(0x1a), "0000001a");
        let (hex, ascii) = format_row(b"AB\x00");
        assert_eq!(hex, "41 42 00");
        assert_eq!(ascii, "AB.");
    }
}
