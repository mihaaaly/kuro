//! Terminal PDF support: page rasterization through a capability-probed
//! `pdftoppm` tool, with `pdftotext`/metadata fallback.
//!
//! Commands are spawned directly (never through a shell), output is capped,
//! and all rendering/text extraction happens on worker threads.

use std::ffi::OsString;
use std::fs::File;
use std::io::{Cursor, Read};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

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
/// Maximum wall-clock time allowed for an external PDF tool (`pdftoppm`, `pdftotext`, `pdfinfo`).
const PDF_TOOL_TIMEOUT_MS: u64 = 15_000;
/// Explicit cache caps for rendered PDF pages and page counts.
pub const PDF_PAGE_CACHE_CAPACITY: usize = 4;
pub const PDF_COUNT_CACHE_CAPACITY: usize = 16;
/// Bounded cache for `pdftotext` fallback output per page.
pub const PDF_TEXT_CACHE_CAPACITY: usize = 16;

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

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
    {
        // SAFETY: plain kill(2) targeting the child's dedicated process group.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
}

fn terminate_child(child: &mut std::process::Child) {
    #[cfg(unix)]
    kill_process_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

fn run_tool_cancellable(
    program: &Path,
    args: &[OsString],
    max_stdout: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<u8>, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|err| format!("{}: {err}", program.display()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "failed to capture tool stdout".to_string())?;
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let overflow = Arc::new(AtomicBool::new(false));
    let reader_bytes = Arc::clone(&bytes);
    let reader_overflow = Arc::clone(&overflow);
    let reader = thread::Builder::new()
        .name("pdf-tool-reader".into())
        .spawn(move || {
            let mut stdout = stdout;
            let mut chunk = [0u8; 8192];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut buffer = reader_bytes
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let limit = max_stdout.saturating_add(1);
                        let room = limit.saturating_sub(buffer.len());
                        if room > 0 {
                            let take = room.min(n);
                            buffer.extend_from_slice(&chunk[..take]);
                        }
                        if buffer.len() > max_stdout {
                            reader_overflow.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
        .map_err(|err| format!("failed to start tool reader: {err}"))?;

    let deadline = Instant::now() + Duration::from_millis(PDF_TOOL_TIMEOUT_MS);
    let mut status = None;
    let mut timed_out = false;
    let mut was_cancelled = false;
    let mut wait_error = None;
    loop {
        if cancelled() {
            was_cancelled = true;
            terminate_child(&mut child);
            break;
        }
        if overflow.load(Ordering::SeqCst) {
            terminate_child(&mut child);
            break;
        }
        match child.try_wait() {
            Ok(Some(finished)) => {
                status = Some(finished);
                break;
            }
            Ok(None) => {}
            Err(err) => {
                wait_error = Some(err.to_string());
                terminate_child(&mut child);
                break;
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            terminate_child(&mut child);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    #[cfg(unix)]
    kill_process_group(child.id());
    let _ = reader.join();

    if was_cancelled {
        return Err("PDF tool cancelled".to_string());
    }
    if let Some(err) = wait_error {
        return Err(err);
    }
    if timed_out {
        return Err(format!(
            "{} timed out after {PDF_TOOL_TIMEOUT_MS} ms",
            program.display()
        ));
    }
    let data = bytes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if data.len() > max_stdout {
        return Err(format!(
            "{} output exceeded {} byte limit",
            program.display(),
            max_stdout
        ));
    }
    match status {
        Some(status) if status.success() => Ok(data),
        Some(status) => Err(format!("{} exited with {status}", program.display())),
        None => Err(format!("{} terminated unexpectedly", program.display())),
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
            .map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
            .into_os_string()
    }
}

/// Bounded, cancellable `pdfinfo` query with pure-Rust sniff fallback.
pub fn pdf_page_count_cancellable(
    path: &Path,
    tools: &PdfTools,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> u32 {
    if let Some(pdfinfo) = &tools.pdfinfo {
        let args = vec![tool_path_arg(path)];
        if let Ok(bytes) = run_tool_cancellable(pdfinfo, &args, 64 * 1024, cancelled)
            && let Some(pages) = parse_pdfinfo_pages(&bytes)
        {
            return pages;
        }
    }
    if cancelled() {
        return 1;
    }
    sniff_pdf_page_count(path).unwrap_or(1)
}

/// Extracts one page of text via `pdftotext`, capped at `max_bytes`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn extract_page_text(
    path: &Path,
    page: u16,
    tools: &PdfTools,
    max_bytes: usize,
) -> Option<(Vec<String>, bool)> {
    extract_page_text_cancellable(path, page, tools, max_bytes, &|| false)
}

/// Extracts one page of text via `pdftotext`, capped at `max_bytes`, polling `cancelled`.
pub fn extract_page_text_cancellable(
    path: &Path,
    page: u16,
    tools: &PdfTools,
    max_bytes: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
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
    let bytes = run_tool_cancellable(pdftotext, &args, max_bytes, cancelled).ok()?;
    let truncated = bytes.len() >= max_bytes;
    let text = String::from_utf8_lossy(&bytes);
    let lines = text
        .lines()
        .map(|line| expand_tabs(line, 4))
        .collect::<Vec<_>>();
    Some((lines, truncated))
}

type PdfTextKey = (PathBuf, u16, usize);
type PdfTextValue = (Vec<String>, bool);

/// Cached PDF page renderer shared by the preview worker.
pub struct PdfRenderer {
    tools: PdfTools,
    pages: Mutex<LruCache<(PathBuf, u16), Arc<DynamicImage>>>,
    counts: Mutex<LruCache<PathBuf, u32>>,
    texts: Mutex<LruCache<PdfTextKey, PdfTextValue>>,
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
            texts: Mutex::new(LruCache::new(
                NonZeroUsize::new(PDF_TEXT_CACHE_CAPACITY).expect("non-zero cache capacity"),
            )),
        }
    }

    pub fn tools(&self) -> &PdfTools {
        &self.tools
    }

    pub fn clear_caches(&self) {
        self.pages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.texts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Extracts page text via `pdftotext`, caching successful fallback output
    /// within the bounded page cache.
    pub fn extract_page_text_cancellable(
        &self,
        path: &Path,
        page: u16,
        max_bytes: usize,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Option<(Vec<String>, bool)> {
        let key = (path.to_path_buf(), page, max_bytes);
        {
            let mut cache = self
                .texts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(text) = cache.get(&key) {
                return Some(text.clone());
            }
        }
        let extracted =
            extract_page_text_cancellable(path, page, &self.tools, max_bytes, cancelled);
        if let Some(text) = &extracted
            && !cancelled()
        {
            let mut cache = self
                .texts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.put(key, text.clone());
        }
        extracted
    }

    /// Builds browse-pane PDF summary lines for `page`, using cached page
    /// counts and page text output.
    pub fn preview_summary_lines_page_cancellable(
        &self,
        path: &Path,
        page: u16,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<(Vec<String>, bool), String> {
        preview_summary_lines_impl(
            path,
            page,
            &self.tools,
            &|| self.page_count_cancellable(path, cancelled),
            &|target| {
                self.extract_page_text_cancellable(path, target, MAX_PREVIEW_BYTES, cancelled)
            },
        )
    }

    pub fn page_count_cancellable(
        &self,
        path: &Path,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> u32 {
        {
            let mut cache = self
                .counts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(count) = cache.get(path) {
                return *count;
            }
        }
        let count = pdf_page_count_cancellable(path, &self.tools, cancelled);
        if !cancelled() {
            let mut cache = self
                .counts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.put(path.to_path_buf(), count);
        }
        count
    }

    fn page_source(
        &self,
        path: &Path,
        page: u16,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Arc<DynamicImage>, String> {
        let key = (path.to_path_buf(), page);
        {
            let mut cache = self
                .pages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let bytes = run_tool_cancellable(pdftoppm, &args, MAX_PDF_PAGE_BYTES, cancelled)?;
        let image = decode_pdf_png(&bytes)?;
        let image = Arc::new(image);
        let mut cache = self
            .pages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.put(key, Arc::clone(&image));
        Ok(image)
    }

    /// Renders `page` into a terminal viewer image using the shared image
    /// pipeline (fit/zoom/pan/rotate).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn render_page(
        &self,
        image_previewer: &ImagePreviewer,
        path: &Path,
        page: u16,
        params: &ViewerRenderParams,
    ) -> Result<ViewerImage, String> {
        self.render_page_cancellable(image_previewer, path, page, params, &|| false)
    }

    /// Renders `page` with cooperative cancellation and applies `params.rotation`.
    pub fn render_page_cancellable(
        &self,
        image_previewer: &ImagePreviewer,
        path: &Path,
        page: u16,
        params: &ViewerRenderParams,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<ViewerImage, String> {
        let source = self.page_source(path, page, cancelled)?;
        let rotated = match params.rotation % 4 {
            0 => source,
            1 => Arc::new(source.rotate90()),
            2 => Arc::new(source.rotate180()),
            3 => Arc::new(source.rotate270()),
            _ => unreachable!("rotation is modulo 4"),
        };
        image_previewer.render_viewer_dynamic(path, &rotated, params)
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
#[cfg_attr(not(test), allow(dead_code))]
pub fn preview_summary_lines(path: &Path, tools: &PdfTools) -> Result<(Vec<String>, bool), String> {
    preview_summary_lines_cancellable(path, tools, &|| false)
}

pub fn preview_summary_lines_cancellable(
    path: &Path,
    tools: &PdfTools,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(Vec<String>, bool), String> {
    preview_summary_lines_impl(
        path,
        0,
        tools,
        &|| pdf_page_count_cancellable(path, tools, cancelled),
        &|page| extract_page_text_cancellable(path, page, tools, MAX_PREVIEW_BYTES, cancelled),
    )
}

fn preview_summary_lines_impl(
    path: &Path,
    page: u16,
    tools: &PdfTools,
    count_pages: &dyn Fn() -> u32,
    extract: &dyn Fn(u16) -> Option<(Vec<String>, bool)>,
) -> Result<(Vec<String>, bool), String> {
    if !path.is_file() {
        return Err("not a regular file".to_string());
    }
    let size = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let mut header = sniff_pdf_header(path);
    let pages = count_pages();
    let page_count = pages.max(1);
    let max_page = u16::try_from(page_count - 1).unwrap_or(u16::MAX);
    let page = page.min(max_page);
    let mut lines = vec![format!("PDF — {} page(s), {}", pages, format_size(size))];
    if let Some(version) = header.take() {
        let _ = std::fmt::Write::write_fmt(&mut lines[0], format_args!(", PDF {version}"));
    }
    if tools.pdftotext.is_some()
        && let Some((text_lines, truncated)) = extract(page)
    {
        lines.push(String::new());
        lines.push(format!("Page {} of {} text:", page + 1, page_count));
        lines.extend(text_lines);
        return Ok((lines, truncated));
    }
    lines.push(String::new());
    if tools.pdftoppm.is_some() {
        lines.push("Press Enter to render pages; PageUp/PageDown step preview pages.".to_string());
    } else {
        lines.push(
            "Page rendering unavailable (pdftoppm/pdftotext not found); showing metadata only."
                .to_string(),
        );
    }
    Ok((lines, false))
}

fn sniff_pdf_header(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(32);
    file.take(32).read_to_end(&mut buf).ok()?;
    let first_line = buf.split(|&b| b == b'\n' || b == b'\r').next()?;
    let text = std::str::from_utf8(first_line).ok()?;
    let version = text.trim().strip_prefix("%PDF-")?.to_string();
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

/// Preview pane provider for PDFs.
pub struct PdfPreviewer {
    renderer: PdfRenderer,
}

impl PdfPreviewer {
    pub fn new() -> Self {
        Self {
            renderer: PdfRenderer::new(PdfTools::detect()),
        }
    }

    pub fn clear_caches(&self) {
        self.renderer.clear_caches();
    }
}

impl Default for PdfPreviewer {
    fn default() -> Self {
        Self::new()
    }
}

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
        self.preview_cancellable(entry, &super::PreviewContext::default(), &|| false)
    }

    fn preview_cancellable(
        &self,
        entry: &crate::fs::FileEntry,
        ctx: &super::PreviewContext,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> PreviewContent {
        match self.renderer.preview_summary_lines_page_cancellable(
            &entry.path,
            ctx.pdf_page,
            cancelled,
        ) {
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
    fn fallback_text_output_is_cached_per_page() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("doc.pdf");
        fs::write(&path, b"%PDF-1.7\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let count = tmp.path().join("count");
            let script = tmp.path().join("fake_pdftotext");
            fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho x >> '{}'\nprintf 'page text\\n'\n",
                    count.display()
                ),
            )
            .unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            let renderer = PdfRenderer::new(PdfTools {
                pdftotext: Some(script),
                ..PdfTools::disabled()
            });
            let first = renderer
                .extract_page_text_cancellable(&path, 0, MAX_PREVIEW_BYTES, &|| false)
                .unwrap();
            let second = renderer
                .extract_page_text_cancellable(&path, 0, MAX_PREVIEW_BYTES, &|| false)
                .unwrap();
            assert_eq!(first, second);
            assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 1);
            let third = renderer
                .extract_page_text_cancellable(&path, 1, MAX_PREVIEW_BYTES, &|| false)
                .unwrap();
            assert_eq!(third.0, vec!["page text"]);
            assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 2);
            assert_eq!(
                renderer.texts.lock().unwrap().cap().get(),
                PDF_TEXT_CACHE_CAPACITY
            );
        }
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

    #[test]
    fn sniff_pdf_header_is_bounded_for_newline_free_files() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("fake.pdf");
        fs::write(&path, vec![b'X'; 128 * 1024]).unwrap();
        assert_eq!(sniff_pdf_header(&path), None);
    }

    #[test]
    fn render_page_applies_rotation() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("doc.pdf");
        fs::write(&path, b"%PDF-1.7\n").unwrap();
        let renderer = PdfRenderer::new(PdfTools::disabled());
        let img = DynamicImage::new_rgba8(40, 20);
        renderer
            .pages
            .lock()
            .unwrap()
            .put((path.clone(), 0), Arc::new(img));

        let previewer = ImagePreviewer::default();
        let params = ViewerRenderParams {
            viewport: ratatui::layout::Size::new(40, 20),
            rotation: 1,
            zoom: crate::preview::image::ZoomMode::Fit,
            pan: (0, 0),
            frame: 0,
        };
        let rendered = renderer.render_page(&previewer, &path, 0, &params).unwrap();
        assert_eq!(rendered.image_size, (20, 40));
    }
}
