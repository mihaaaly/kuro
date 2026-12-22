//! Terminal PDF support: page rasterization through a capability-probed
//! `pdftoppm` tool, with `pdftotext`/metadata fallback.
//!
//! Commands are spawned directly (never through a shell), output is capped,
//! and all rendering/text extraction happens on worker threads.

use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use lru::LruCache;

use crate::fs::format_size;
use crate::preview::image::{
    ImagePreviewer, MAX_IMAGE_ALLOC, MAX_IMAGE_DIMENSION, ViewerImage, ViewerRenderParams,
};
use crate::preview::text::{MAX_PREVIEW_BYTES, expand_tabs};

use super::{PreviewContent, Previewer};

/// Content produced for one PDF page request.
#[derive(Debug)]
pub enum PdfPageContent {
    /// Rasterized page rendered through the terminal image protocol.
    Image(Box<ViewerImage>),
    /// Text extracted with `pdftotext`.
    Text {
        lines: Vec<ratatui::text::Line<'static>>,
        truncated: bool,
    },
    /// Metadata fallback when rendering and text extraction are unavailable.
    Metadata { lines: Vec<String> },
}

/// Resolution used when rasterizing PDF pages (the viewer then scales/zooms).
pub const PDF_RENDER_DPI: u32 = 144;
/// Maximum PNG bytes accepted from one rendered PDF page.
pub const MAX_PDF_PAGE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum page count discovered by scanning PDF bytes.
const MAX_PDF_SCAN_BYTES: u64 = 64 * 1024 * 1024;
/// Explicit cache caps for rendered PDF pages and page counts.
pub const PDF_PAGE_CACHE_CAPACITY: usize = 4;
pub const PDF_COUNT_CACHE_CAPACITY: usize = 16;

/// External terminal-safe PDF tools discovered on `PATH`.
#[derive(Debug, Clone, Default)]
pub struct PdfTools {
    pub pdftoppm: Option<PathBuf>,
    pub pdftotext: Option<PathBuf>,
    pub pdfinfo: Option<PathBuf>,
}

impl PdfTools {
    /// Detects available tools on `PATH` (worker-thread use).
    pub fn detect() -> Self {
        Self {
            pdftoppm: find_in_path("pdftoppm"),
            pdftotext: find_in_path("pdftotext"),
            pdfinfo: find_in_path("pdfinfo"),
        }
    }

    /// No external tools available (used by tests and fallback paths).
    #[allow(dead_code)]
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn has_renderer(&self) -> bool {
        self.pdftoppm.is_some()
    }
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(program);
        if let Ok(metadata) = std::fs::metadata(&candidate)
            && metadata.is_file()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            return Some(candidate);
        }
    }
    None
}

fn run_tool(program: &Path, args: &[OsString], max_stdout: usize) -> Result<Vec<u8>, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("{}: {err}", program.display()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "failed to capture tool stdout".to_string())?;
    let mut bytes = Vec::new();
    stdout
        .take((max_stdout as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;
    if bytes.len() > max_stdout {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!(
            "{} output exceeded {} byte limit",
            program.display(),
            max_stdout
        ));
    }
    let status = child.wait().map_err(|err| err.to_string())?;
    if status.success() {
        Ok(bytes)
    } else {
        Err(format!("{} exited with {status}", program.display()))
    }
}

/// Parses the `Pages:` field from `pdfinfo` output.
pub fn parse_pdfinfo_pages(bytes: &[u8]) -> Option<u32> {
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Pages:")
            && let Ok(pages) = rest.trim().parse::<u32>()
            && pages > 0
        {
            return Some(pages);
        }
    }
    None
}

/// Pure-Rust page count sniffing for when `pdfinfo` is unavailable.
/// Scans bounded chunks for the largest `/Count N` value and `/Type /Page`.
pub fn sniff_pdf_page_count(path: &Path) -> Option<u32> {
    let mut file = File::open(path).ok()?;
    let mut buffer = vec![0u8; 256 * 1024];
    let mut carry: Vec<u8> = Vec::new();
    let mut scanned = 0u64;
    let mut max_count = 0u32;
    let mut page_hits = 0u32;
    loop {
        if scanned >= MAX_PDF_SCAN_BYTES {
            break;
        }
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        scanned += read as u64;
        let mut data = Vec::with_capacity(carry.len() + read);
        data.extend_from_slice(&carry);
        data.extend_from_slice(&buffer[..read]);
        scan_pdf_count(&data, &mut max_count, &mut page_hits);
        let keep = 64.min(data.len());
        carry = data[data.len() - keep..].to_vec();
    }
    if max_count > 0 {
        Some(max_count)
    } else if page_hits > 0 {
        Some(page_hits)
    } else {
        None
    }
}

fn scan_pdf_count(data: &[u8], max_count: &mut u32, page_hits: &mut u32) {
    let mut index = 0usize;
    while index < data.len() {
        if data[index..].starts_with(b"/Count") {
            let mut pos = index + 6;
            while pos < data.len() && data[pos].is_ascii_whitespace() {
                pos += 1;
            }
            let start = pos;
            while pos < data.len() && data[pos].is_ascii_digit() {
                pos += 1;
            }
            if pos > start
                && let Ok(text) = std::str::from_utf8(&data[start..pos])
                && let Ok(value) = text.parse::<u32>()
            {
                *max_count = (*max_count).max(value);
            }
            index = pos.max(index + 1);
            continue;
        }
        let page_end = if data[index..].starts_with(b"/Type/Page") {
            Some(index + 10)
        } else if data[index..].starts_with(b"/Type /Page") {
            Some(index + 11)
        } else {
            None
        };
        if let Some(after) = page_end {
            if after >= data.len() || !matches!(data[after], b's' | b'S') {
                *page_hits = page_hits.saturating_add(1);
            }
            index = after.max(index + 1);
            continue;
        }
        index += 1;
    }
}

/// Passes paths to CLI tools as absolute paths so names beginning with `-`
/// cannot be interpreted as command-line options.
fn tool_path_arg(path: &Path) -> OsString {
    if path.is_absolute() {
        path.as_os_str().to_os_string()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
            .into_os_string()
    }
}

/// Bounded `pdfinfo` query with pure-Rust sniff fallback.
pub fn pdf_page_count(path: &Path, tools: &PdfTools) -> u32 {
    if let Some(pdfinfo) = &tools.pdfinfo {
        let args = vec![tool_path_arg(path)];
        if let Ok(bytes) = run_tool(pdfinfo, &args, 64 * 1024)
            && let Some(pages) = parse_pdfinfo_pages(&bytes)
        {
            return pages;
        }
    }
    sniff_pdf_page_count(path).unwrap_or(1)
}

/// Extracts one page of text via `pdftotext`, capped at `max_bytes`.
pub fn extract_page_text(
    path: &Path,
    page: u16,
    tools: &PdfTools,
    max_bytes: usize,
) -> Option<(Vec<String>, bool)> {
    let pdftotext = tools.pdftotext.as_ref()?;
    let page_number = page.saturating_add(1).to_string();
    let args = vec![
        OsString::from("-f"),
        OsString::from(&page_number),
        OsString::from("-l"),
        OsString::from(&page_number),
        OsString::from("-layout"),
        tool_path_arg(path),
        OsString::from("-"),
    ];
    let bytes = run_tool(pdftotext, &args, max_bytes).ok()?;
    let truncated = bytes.len() >= max_bytes;
    let text = String::from_utf8_lossy(&bytes);
    let lines = text
        .lines()
        .map(|line| expand_tabs(line, 4))
        .collect::<Vec<_>>();
    Some((lines, truncated))
}

/// Cached PDF page renderer shared by the preview worker.
pub struct PdfRenderer {
    tools: PdfTools,
    pages: Mutex<LruCache<(PathBuf, u16), Arc<DynamicImage>>>,
    counts: Mutex<LruCache<PathBuf, u32>>,
}

impl PdfRenderer {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(tools: PdfTools) -> Self {
        Self::with_page_capacity(tools, PDF_PAGE_CACHE_CAPACITY)
    }

    /// Creates a PDF renderer with a bounded page cache size.
    pub fn with_page_capacity(tools: PdfTools, page_cache: usize) -> Self {
        let page_cache = page_cache.clamp(1, 32);
        Self {
            tools,
            pages: Mutex::new(LruCache::new(
                NonZeroUsize::new(page_cache).expect("non-zero cache capacity"),
            )),
            counts: Mutex::new(LruCache::new(
                NonZeroUsize::new(PDF_COUNT_CACHE_CAPACITY).expect("non-zero cache capacity"),
            )),
        }
    }

    pub fn tools(&self) -> &PdfTools {
        &self.tools
    }

    pub fn clear_caches(&self) {
        self.pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    pub fn page_count(&self, path: &Path) -> u32 {
        {
            let mut cache = self
                .counts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(count) = cache.get(path) {
                return *count;
            }
        }
        let count = pdf_page_count(path, &self.tools);
        let mut cache = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.put(path.to_path_buf(), count);
        count
    }

    fn page_source(&self, path: &Path, page: u16) -> Result<Arc<DynamicImage>, String> {
        let key = (path.to_path_buf(), page);
        {
            let mut cache = self
                .pages
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(image) = cache.get(&key) {
                return Ok(Arc::clone(image));
            }
        }
        let pdftoppm = self
            .tools
            .pdftoppm
            .as_ref()
            .ok_or_else(|| "pdftoppm is not available".to_string())?;
        let page_number = page.saturating_add(1).to_string();
        let dpi = PDF_RENDER_DPI.to_string();
        let args = vec![
            OsString::from("-f"),
            OsString::from(&page_number),
            OsString::from("-l"),
            OsString::from(&page_number),
            OsString::from("-r"),
            OsString::from(&dpi),
            OsString::from("-png"),
            OsString::from("-singlefile"),
            tool_path_arg(path),
            OsString::from("-"),
        ];
        let bytes = run_tool(pdftoppm, &args, MAX_PDF_PAGE_BYTES)?;
        let image = decode_pdf_png(&bytes)?;
        let image = Arc::new(image);
        let mut cache = self
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.put(key, Arc::clone(&image));
        Ok(image)
    }

    /// Renders `page` into a terminal viewer image using the shared image
    /// pipeline (fit/zoom/pan/rotate).
    pub fn render_page(
        &self,
        image_previewer: &ImagePreviewer,
        path: &Path,
        page: u16,
        params: &ViewerRenderParams,
    ) -> Result<ViewerImage, String> {
        let source = self.page_source(path, page)?;
        image_previewer.render_viewer_dynamic(path, source, params)
    }
}

fn decode_pdf_png(bytes: &[u8]) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC);
    reader.limits(limits);
    reader.decode().map_err(|err| err.to_string())
}

/// Worker-side preview summary used by the browse preview pane.
pub fn preview_summary_lines(path: &Path, tools: &PdfTools) -> Result<(Vec<String>, bool), String> {
    if !path.is_file() {
        return Err("not a regular file".to_string());
    }
    let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let mut header = sniff_pdf_header(path);
    let pages = pdf_page_count(path, tools);
    let mut lines = vec![format!("PDF — {} page(s), {}", pages, format_size(size))];
    if let Some(version) = header.take() {
        lines[0].push_str(&format!(", PDF {version}"));
    }
    if tools.pdftotext.is_some()
        && let Some((text_lines, truncated)) = extract_page_text(path, 0, tools, MAX_PREVIEW_BYTES)
    {
        lines.push(String::new());
        lines.push("Page 1 text:".to_string());
        lines.extend(text_lines);
        return Ok((lines, truncated));
    }
    lines.push(String::new());
    if tools.pdftoppm.is_some() {
        lines.push("Press Enter to render pages in the terminal viewer.".to_string());
    } else {
        lines.push(
            "Page rendering unavailable (pdftoppm/pdftotext not found); showing metadata only."
                .to_string(),
        );
    }
    Ok((lines, false))
}

fn sniff_pdf_header(path: &Path) -> Option<String> {
    let mut file = BufReader::new(File::open(path).ok()?);
    let mut line = String::new();
    file.read_line(&mut line).ok()?;
    let version = line.trim().strip_prefix("%PDF-")?.to_string();
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

/// Preview pane provider for PDFs.
pub struct PdfPreviewer;

impl Previewer for PdfPreviewer {
    fn can_handle(&self, entry: &crate::fs::FileEntry) -> bool {
        !entry.is_dir
            && !entry.is_special
            && entry
                .path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    }

    fn preview(&self, entry: &crate::fs::FileEntry) -> PreviewContent {
        let tools = PdfTools::detect();
        match preview_summary_lines(&entry.path, &tools) {
            Ok((lines, truncated)) => PreviewContent::Text {
                lines: lines.into_iter().map(ratatui::text::Line::raw).collect(),
                truncated,
            },
            Err(err) => PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn parses_pdfinfo_pages() {
        let output = b"Title: Test\nPages:           12\nEncrypted: no\n";
        assert_eq!(parse_pdfinfo_pages(output), Some(12));
        assert_eq!(parse_pdfinfo_pages(b"Title: Test\n"), None);
    }

    #[test]
    fn tool_paths_are_made_absolute_to_avoid_option_injection() {
        let arg = tool_path_arg(Path::new("-evil.pdf"));
        let text = arg.to_string_lossy();
        assert!(text.starts_with('/'), "{text}");
        assert!(!text.starts_with('-'));
        let absolute = tool_path_arg(Path::new("/tmp/a.pdf"));
        assert_eq!(absolute, OsString::from("/tmp/a.pdf"));
    }

    #[test]
    fn sniffs_page_count_from_pdf_objects() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("doc.pdf");
        let content = b"%PDF-1.7\n1 0 obj << /Type /Pages /Count 3 >> endobj\n2 0 obj << /Type /Page >> endobj\n3 0 obj << /Type /Page >> endobj\n";
        fs::write(&path, content).unwrap();
        assert_eq!(sniff_pdf_page_count(&path), Some(3));
        assert_eq!(sniff_pdf_page_count(&tmp.path().join("missing.pdf")), None);
    }

    #[test]
    fn preview_summary_falls_back_to_metadata_without_tools() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("doc.pdf");
        fs::write(
            &path,
            b"%PDF-1.4\n1 0 obj << /Type /Pages /Count 2 >> endobj\n",
        )
        .unwrap();
        let (lines, truncated) = preview_summary_lines(&path, &PdfTools::disabled()).unwrap();
        assert!(!truncated);
        assert!(lines[0].contains("2 page(s)"));
        assert!(lines[0].contains("1.4"));
        assert!(lines.iter().any(|line| line.contains("pdftoppm")));
    }

    #[test]
    fn renderer_reports_missing_pdftoppm() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("doc.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let renderer = PdfRenderer::new(PdfTools::disabled());
        let previewer = ImagePreviewer::default();
        let params = ViewerRenderParams {
            viewport: ratatui::layout::Size::new(40, 20),
            rotation: 0,
            zoom: crate::preview::image::ZoomMode::Fit,
            pan: (0, 0),
            frame: 0,
        };
        let err = renderer
            .render_page(&previewer, &path, 0, &params)
            .unwrap_err();
        assert!(err.contains("pdftoppm"));
    }

    #[test]
    fn page_count_and_text_use_fake_tools() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("doc.pdf");
        fs::write(&path, b"%PDF-1.7\n").unwrap();
        let script = tmp.path().join("fake_pdftotext");
        fs::write(
            &script,
            "#!/bin/sh\nprintf 'hello from page\\nsecond line\\n'\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let tools = PdfTools {
            pdftotext: Some(script),
            ..PdfTools::disabled()
        };
        let (lines, truncated) = extract_page_text(&path, 0, &tools, 1024).unwrap();
        assert!(!truncated);
        assert_eq!(lines, vec!["hello from page", "second line"]);
    }

    #[test]
    fn page_cache_is_bounded() {
        let renderer = PdfRenderer::new(PdfTools::disabled());
        assert_eq!(
            renderer.pages.lock().unwrap().cap().get(),
            PDF_PAGE_CACHE_CAPACITY
        );
        assert_eq!(
            renderer.counts.lock().unwrap().cap().get(),
            PDF_COUNT_CACHE_CAPACITY
        );
    }
}
