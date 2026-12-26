//! Built-in and optional ripgrep-backed recursive content search.
//!
//! Search runs on a dedicated worker thread with generation-based
//! cancellation and streams bounded hit batches to the UI.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};
use regex::{Regex, RegexBuilder};

use crate::fs::lexical_normalize;

/// Upper bound accepted for `[search] max_hits`.
pub const MAX_SEARCH_HITS: usize = 100_000;
/// Upper bound accepted for `[search] max_file_bytes`.
pub const MAX_SEARCH_FILE_BYTES: usize = 64 * 1024 * 1024;
/// Upper bound accepted for `[search] max_files`.
pub const MAX_SEARCH_FILES: usize = 1_000_000;

/// Maximum buffered search updates before the worker applies backpressure.
pub const CONTENT_SEARCH_CHANNEL_CAPACITY: usize = 8;
/// Number of hits streamed per update.
pub const CONTENT_SEARCH_BATCH_SIZE: usize = 32;
/// Bytes inspected for a NUL byte when sniffing binary files.
const BINARY_SNIFF_BYTES: usize = 8 * 1024;
/// Context lines included before/after each hit.
const CONTEXT_LINES: usize = 2;
/// Maximum characters retained in a displayed hit line.
const MAX_SNIPPET_CHARS: usize = 240;
/// Maximum characters retained in a displayed context line.
const MAX_CONTEXT_CHARS: usize = 200;
/// Minimum interval between progress updates while no hits are being emitted.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Content search backend selected via `[search] engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchEngine {
    Builtin,
    Ripgrep,
}

impl SearchEngine {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "builtin" | "built-in" | "internal" => Ok(Self::Builtin),
            "ripgrep" | "rg" => Ok(Self::Ripgrep),
            other => Err(format!(
                "search.engine = '{other}' is invalid (expected builtin or ripgrep)"
            )),
        }
    }
}

/// Options controlling one content search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentSearchOptions {
    pub engine: SearchEngine,
    pub regex: bool,
    pub show_hidden: bool,
    pub max_hits: usize,
    pub max_file_bytes: usize,
    pub max_files: usize,
}

impl Default for ContentSearchOptions {
    fn default() -> Self {
        Self {
            engine: SearchEngine::Builtin,
            regex: false,
            show_hidden: false,
            max_hits: 1000,
            max_file_bytes: 1024 * 1024,
            max_files: 20_000,
        }
    }
}

/// One content-search match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentSearchHit {
    pub path: PathBuf,
    /// 1-based line number.
    pub line: usize,
    /// 1-based column in Unicode scalar values.
    pub column: usize,
    pub text: String,
    pub context_before: Vec<String>,
    pub context_after: Vec<String>,
}

/// Streaming update produced by the content-search worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentSearchUpdate {
    pub generation: u64,
    pub hits: Vec<ContentSearchHit>,
    /// Number of files inspected so far (cumulative).
    pub scanned_files: usize,
    /// Number of bytes inspected so far (cumulative).
    pub scanned_bytes: u64,
    pub done: bool,
    pub truncated: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
struct ContentSearchRequest {
    generation: u64,
    root: PathBuf,
    query: String,
    options: ContentSearchOptions,
}

type Scanner = dyn Fn(
        &ContentSearchRequest,
        &AtomicU64,
        &AtomicBool,
        &Sender<ContentSearchUpdate>,
    ) -> Result<(), String>
    + Send
    + Sync
    + 'static;

/// Handle to the background content-search worker.
pub struct ContentSearchWorker {
    slot: Arc<Mutex<Option<ContentSearchRequest>>>,
    wake_tx: Option<Sender<()>>,
    results_rx: Receiver<ContentSearchUpdate>,
    _results_tx_keepalive: Sender<ContentSearchUpdate>,
    current_generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ContentSearchWorker {
    /// Spawns a content-search worker using the real filesystem scanner.
    pub fn spawn() -> Self {
        Self::spawn_with_scanner(Arc::new(default_scan))
    }

    fn spawn_with_scanner(scanner: Arc<Scanner>) -> Self {
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let (results_tx, results_rx) =
            bounded::<ContentSearchUpdate>(CONTENT_SEARCH_CHANNEL_CAPACITY);
        let keepalive = results_tx.clone();
        let slot = Arc::new(Mutex::new(None));
        let current_generation = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_slot = Arc::clone(&slot);
        let thread_generation = Arc::clone(&current_generation);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("content-search-worker".into())
            .spawn(move || {
                worker_loop(
                    &scanner,
                    &wake_rx,
                    &thread_slot,
                    &results_tx,
                    &thread_generation,
                    &thread_stop,
                );
            })
            .expect("failed to spawn content search worker thread");

        Self {
            slot,
            wake_tx: Some(wake_tx),
            results_rx,
            _results_tx_keepalive: keepalive,
            current_generation,
            stop,
            handle: Some(handle),
        }
    }

    /// Starts a new search, cancelling any pending/in-flight search, and
    /// returns its generation ID.
    pub fn request(&self, root: &Path, query: &str, options: ContentSearchOptions) -> u64 {
        let generation = self.current_generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(ContentSearchRequest {
                generation,
                root: root.to_path_buf(),
                query: query.to_string(),
                options,
            });
        }
        if let Some(wake_tx) = &self.wake_tx {
            let _ = wake_tx.try_send(());
        }
        generation
    }

    /// Cancels any pending or in-flight search without starting a new one.
    pub fn cancel(&self) {
        self.current_generation.fetch_add(1, Ordering::SeqCst);
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = None;
    }

    /// Channel on which streaming search updates arrive.
    pub fn results(&self) -> &Receiver<ContentSearchUpdate> {
        &self.results_rx
    }

    /// Stops the worker thread and waits for it to exit.
    pub fn shutdown(&mut self) {
        if self.handle.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = None;
        }
        self.wake_tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ContentSearchWorker {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.stop.store(true, Ordering::SeqCst);
            self.wake_tx.take();
            self.handle.take();
        } else {
            self.shutdown();
        }
    }
}

fn worker_loop(
    scanner: &Arc<Scanner>,
    wake_rx: &Receiver<()>,
    slot: &Arc<Mutex<Option<ContentSearchRequest>>>,
    results_tx: &Sender<ContentSearchUpdate>,
    current_generation: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let request = {
                let mut slot = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.take()
            };
            let Some(request) = request else {
                break;
            };
            if request.generation != current_generation.load(Ordering::SeqCst) {
                continue;
            }
            let result = scanner(&request, current_generation, stop, results_tx);
            if let Err(error) = result
                && request.generation == current_generation.load(Ordering::SeqCst)
            {
                let _ = send_content_update(
                    results_tx,
                    ContentSearchUpdate {
                        generation: request.generation,
                        hits: Vec::new(),
                        scanned_files: 0,
                        scanned_bytes: 0,
                        done: true,
                        truncated: false,
                        error: Some(error),
                    },
                    current_generation,
                    stop,
                );
            }
        }
        if wake_rx.recv().is_err() {
            break;
        }
    }
}

fn default_scan(
    request: &ContentSearchRequest,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
    results_tx: &Sender<ContentSearchUpdate>,
) -> Result<(), String> {
    if request.options.engine == SearchEngine::Ripgrep && ripgrep_available() {
        scan_ripgrep(request, current_generation, stop, results_tx)
    } else {
        scan_builtin(request, current_generation, stop, results_tx)
    }
}

/// Splits the optional `re:` prefix and validates regex syntax.
pub fn parse_query(query: &str, default_regex: bool) -> Result<(String, bool), String> {
    let (pattern, is_regex) = match query.strip_prefix("re:") {
        Some(rest) => (rest, true),
        None => (query, default_regex),
    };
    if pattern.is_empty() {
        return Err("search query is empty".to_string());
    }
    if is_regex {
        RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .map_err(|err| format!("invalid regex: {err}"))?;
    }
    Ok((pattern.to_string(), is_regex))
}

fn build_regex(pattern: &str, is_regex: bool) -> Result<Regex, String> {
    let expression = if is_regex {
        pattern.to_string()
    } else {
        regex::escape(pattern)
    };
    RegexBuilder::new(&expression)
        .case_insensitive(true)
        .build()
        .map_err(|err| format!("invalid regex: {err}"))
}

fn scan_builtin(
    request: &ContentSearchRequest,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
    results_tx: &Sender<ContentSearchUpdate>,
) -> Result<(), String> {
    let (pattern, is_regex) = parse_query(&request.query, request.options.regex)?;
    let regex = build_regex(&pattern, is_regex)?;
    let generation = request.generation;
    let options = &request.options;

    let mut queue = VecDeque::from([request.root.clone()]);
    let mut batch = Vec::new();
    let mut total_hits = 0usize;
    let mut scanned_files = 0usize;
    let mut scanned_bytes = 0u64;
    let mut truncated = false;
    let mut last_progress = Instant::now();

    'walk: while let Some(dir) = queue.pop_front() {
        if cancelled(generation, current_generation, stop) {
            return Ok(());
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                if dir == request.root {
                    return Err(format!("{}: {err}", request.root.display()));
                }
                continue;
            }
        };
        for entry in entries {
            if cancelled(generation, current_generation, stop) {
                return Ok(());
            }
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || (!options.show_hidden && name.starts_with('.')) {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                queue.push_back(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            if scanned_files >= options.max_files {
                truncated = true;
                break 'walk;
            }
            scanned_files += 1;

            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if metadata.len() > options.max_file_bytes as u64 {
                continue;
            }
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(_) => continue,
            };
            let mut bytes = Vec::with_capacity(metadata.len().min(64 * 1024) as usize);
            let max_read = options.max_file_bytes as u64 + 1;
            if file.take(max_read).read_to_end(&mut bytes).is_err() {
                continue;
            }
            if bytes.len() > options.max_file_bytes || looks_binary(&bytes) {
                continue;
            }
            scanned_bytes += bytes.len() as u64;
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();

            for (line_index, line) in lines.iter().enumerate() {
                if cancelled(generation, current_generation, stop) {
                    return Ok(());
                }
                for matched in regex.find_iter(line) {
                    if total_hits >= options.max_hits {
                        truncated = true;
                        break 'walk;
                    }
                    let (before, after) = surrounding_lines(&lines, line_index);
                    batch.push(ContentSearchHit {
                        path: path.clone(),
                        line: line_index + 1,
                        column: line[..matched.start()].chars().count() + 1,
                        text: truncate_chars(line, MAX_SNIPPET_CHARS),
                        context_before: before,
                        context_after: after,
                    });
                    total_hits += 1;
                }
            }

            let should_flush = batch.len() >= CONTENT_SEARCH_BATCH_SIZE
                || last_progress.elapsed() >= PROGRESS_INTERVAL;
            if should_flush {
                let update = ContentSearchUpdate {
                    generation,
                    hits: std::mem::take(&mut batch),
                    scanned_files,
                    scanned_bytes,
                    done: false,
                    truncated: false,
                    error: None,
                };
                if !send_content_update(results_tx, update, current_generation, stop) {
                    return Ok(());
                }
                last_progress = Instant::now();
            }
        }
    }

    let update = ContentSearchUpdate {
        generation,
        hits: batch,
        scanned_files,
        scanned_bytes,
        done: true,
        truncated,
        error: None,
    };
    let _ = send_content_update(results_tx, update, current_generation, stop);
    Ok(())
}

/// Parsed fields from one ripgrep `--vimgrep --null` output line
/// (`<path>\0<line>:<col>:<text>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawHit {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub text: String,
}

/// Parses one ripgrep `--vimgrep --null` record (`<path>\0<line>:<col>:<text>`,
/// with optional trailing `\r`/`\n`).
pub fn parse_rg_line(record: &[u8]) -> Option<RawHit> {
    let trimmed = record.strip_suffix(b"\n").unwrap_or(record);
    let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
    let nul = trimmed.iter().position(|&b| b == 0)?;
    if nul == 0 {
        return None;
    }
    let path_bytes = &trimmed[..nul];
    let rest_bytes = &trimmed[nul + 1..];
    let rest = String::from_utf8_lossy(rest_bytes);
    let mut parts = rest.splitn(3, ':');
    let line = parts.next()?.parse::<usize>().ok()?;
    let column = parts.next()?.parse::<usize>().ok()?;
    let text = parts.next()?.to_string();
    Some(RawHit {
        path: PathBuf::from(OsString::from_vec(path_bytes.to_vec())),
        line,
        column,
        text,
    })
}

fn scan_ripgrep(
    request: &ContentSearchRequest,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
    results_tx: &Sender<ContentSearchUpdate>,
) -> Result<(), String> {
    let (pattern, is_regex) = parse_query(&request.query, request.options.regex)?;
    if is_regex {
        // Validate with the same regex crate so error formatting is stable.
        build_regex(&pattern, true)?;
    }
    if let Err(err) = fs::read_dir(&request.root) {
        return Err(format!("{}: {err}", request.root.display()));
    }
    let generation = request.generation;
    let options = &request.options;

    let mut command = Command::new("rg");
    command
        .current_dir(&request.root)
        .arg("--vimgrep")
        .arg("--no-heading")
        .arg("--line-number")
        .arg("--column")
        .arg("--color=never")
        .arg("--null")
        .arg("--no-messages")
        .arg("--no-config")
        .arg("--no-ignore")
        .arg("--ignore-case")
        .arg("--max-filesize")
        .arg(options.max_file_bytes.to_string())
        .arg("--glob")
        .arg("!.git")
        .arg("--glob")
        .arg("!.git/**");
    if options.show_hidden {
        command.arg("--hidden");
    }
    if is_regex {
        command.arg("--").arg(&pattern).arg(".");
    } else {
        command
            .arg("--fixed-strings")
            .arg("--")
            .arg(&pattern)
            .arg(".");
    }
    command.stdout(Stdio::piped()).stderr(Stdio::null());

    let mut child = command
        .spawn()
        .map_err(|err| format!("failed to start ripgrep: {err}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "failed to read ripgrep output".to_string())?;
    let mut reader = BufReader::new(stdout);

    let mut batch = Vec::new();
    let mut total_hits = 0usize;
    let mut scanned_files = 0usize;
    let mut scanned_bytes = 0u64;
    let mut seen_files = HashSet::new();
    let mut truncated = false;
    let mut killed = false;
    let mut context_cache: Option<(PathBuf, Vec<String>)> = None;
    let mut last_progress = Instant::now();
    let mut path_buffer = Vec::new();
    let mut rest_buffer = Vec::new();

    loop {
        if !wait_for_reader_or_cancel(&reader, generation, current_generation, stop) {
            kill_child(&mut child);
            return Ok(());
        }
        // With `--null --vimgrep`, every match record is `<path>\0<line>:<col>:<text>\n`.
        // Reading the NUL-terminated path first preserves filenames containing newlines.
        path_buffer.clear();
        let path_read = reader
            .read_until(0, &mut path_buffer)
            .map_err(|err| format!("failed reading ripgrep output: {err}"))?;
        if path_read == 0 {
            break;
        }
        if path_buffer.last() != Some(&0) {
            continue;
        }

        rest_buffer.clear();
        let rest_read = reader
            .read_until(b'\n', &mut rest_buffer)
            .map_err(|err| format!("failed reading ripgrep output: {err}"))?;
        if rest_read == 0 && rest_buffer.is_empty() {
            break;
        }
        path_buffer.extend_from_slice(&rest_buffer);
        let Some(raw) = parse_rg_line(&path_buffer) else {
            continue;
        };
        let path = lexical_normalize(&request.root.join(raw.path));
        let line_number = raw.line;
        let column = raw.column;
        let matched_text = raw.text;

        if seen_files.insert(path.clone()) {
            if scanned_files >= options.max_files {
                truncated = true;
                kill_child(&mut child);
                killed = true;
                break;
            }
            scanned_files += 1;
            scanned_bytes += fs::metadata(&path).map_or(0, |meta| meta.len());
        }
        if total_hits >= options.max_hits {
            truncated = true;
            kill_child(&mut child);
            killed = true;
            break;
        }
        total_hits += 1;

        let cache_matches = context_cache
            .as_ref()
            .is_some_and(|(cached_path, _)| cached_path == &path);
        if !cache_matches {
            let lines = read_context_lines(&path, options.max_file_bytes);
            context_cache = Some((path.clone(), lines));
        }
        let lines = context_cache
            .as_ref()
            .map_or(&[][..], |(_, lines)| lines.as_slice());
        let line_index = line_number.saturating_sub(1);
        let (text, before, after) = if let Some(line) = lines.get(line_index) {
            let (before, after) = surrounding_owned(lines, line_index);
            (truncate_chars(line, MAX_SNIPPET_CHARS), before, after)
        } else {
            (
                truncate_chars(&matched_text, MAX_SNIPPET_CHARS),
                Vec::new(),
                Vec::new(),
            )
        };
        batch.push(ContentSearchHit {
            path,
            line: line_number,
            column,
            text,
            context_before: before,
            context_after: after,
        });

        let should_flush = batch.len() >= CONTENT_SEARCH_BATCH_SIZE
            || last_progress.elapsed() >= PROGRESS_INTERVAL;
        if should_flush {
            let update = ContentSearchUpdate {
                generation,
                hits: std::mem::take(&mut batch),
                scanned_files,
                scanned_bytes,
                done: false,
                truncated: false,
                error: None,
            };
            if !send_content_update(results_tx, update, current_generation, stop) {
                kill_child(&mut child);
                return Ok(());
            }
            last_progress = Instant::now();
        }
    }

    let mut error = None;
    if !killed {
        let status = child
            .wait()
            .map_err(|err| format!("failed waiting for ripgrep: {err}"))?;
        // rg exits 0 (matches), 1 (no matches), or 2 (partial/non-fatal read
        // errors such as permission-denied subdirectories, even after printing
        // valid hits). Treat 0/1/2 as completed rather than discarding hits.
        if !status.success() && !matches!(status.code(), Some(1 | 2)) {
            error = Some(format!("ripgrep exited with status {status}"));
        }
    }

    let update = ContentSearchUpdate {
        generation,
        hits: batch,
        scanned_files,
        scanned_bytes,
        done: true,
        truncated,
        error,
    };
    let _ = send_content_update(results_tx, update, current_generation, stop);
    Ok(())
}

/// Polls the ripgrep stdout fd in short slices so cancellation/shutdown kills
/// the child even while it is scanning without emitting matches.
fn wait_for_reader_or_cancel<R: Read + AsRawFd>(
    reader: &BufReader<R>,
    generation: u64,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
) -> bool {
    if cancelled(generation, current_generation, stop) {
        return false;
    }
    if !reader.buffer().is_empty() {
        return true;
    }
    let fd = reader.get_ref().as_raw_fd();
    loop {
        if cancelled(generation, current_generation, stop) {
            return false;
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a valid `libc::pollfd` for 1 descriptor.
        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if rc > 0 {
            return true;
        }
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return true;
        }
    }
}

fn kill_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn read_context_lines(path: &Path, max_file_bytes: usize) -> Vec<String> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    if file
        .take(max_file_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > max_file_bytes
        || looks_binary(&bytes)
    {
        return Vec::new();
    }
    String::from_utf8_lossy(&bytes)
        .lines()
        .map(str::to_string)
        .collect()
}

fn surrounding_lines(lines: &[&str], index: usize) -> (Vec<String>, Vec<String>) {
    let start = index.saturating_sub(CONTEXT_LINES);
    let before = lines[start..index]
        .iter()
        .map(|line| truncate_chars(line, MAX_CONTEXT_CHARS))
        .collect();
    let end = (index + 1 + CONTEXT_LINES).min(lines.len());
    let after = lines[index + 1..end]
        .iter()
        .map(|line| truncate_chars(line, MAX_CONTEXT_CHARS))
        .collect();
    (before, after)
}

fn surrounding_owned(lines: &[String], index: usize) -> (Vec<String>, Vec<String>) {
    let start = index.saturating_sub(CONTEXT_LINES);
    let before = lines[start..index]
        .iter()
        .map(|line| truncate_chars(line, MAX_CONTEXT_CHARS))
        .collect();
    let end = (index + 1 + CONTEXT_LINES).min(lines.len());
    let after = lines[index + 1..end]
        .iter()
        .map(|line| truncate_chars(line, MAX_CONTEXT_CHARS))
        .collect();
    (before, after)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut result: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    result.push('…');
    result
}

fn looks_binary(bytes: &[u8]) -> bool {
    let sniff = &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)];
    sniff.contains(&0)
}

fn cancelled(generation: u64, current_generation: &AtomicU64, stop: &AtomicBool) -> bool {
    stop.load(Ordering::SeqCst) || generation != current_generation.load(Ordering::SeqCst)
}

fn send_content_update(
    tx: &Sender<ContentSearchUpdate>,
    mut update: ContentSearchUpdate,
    current_generation: &AtomicU64,
    stop: &AtomicBool,
) -> bool {
    loop {
        if cancelled(update.generation, current_generation, stop) {
            return false;
        }
        match tx.send_timeout(update, Duration::from_millis(25)) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(returned)) => update = returned,
            Err(SendTimeoutError::Disconnected(_)) => return false,
        }
    }
}

/// True when `rg` is available on `PATH`.
pub fn ripgrep_available() -> bool {
    Command::new("rg")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::Instant;

    use crossbeam_channel::unbounded;
    use tempfile::TempDir;

    fn run_scanner(
        root: &Path,
        query: &str,
        options: ContentSearchOptions,
    ) -> (Vec<ContentSearchHit>, ContentSearchUpdate) {
        let (tx, rx) = unbounded();
        let request = ContentSearchRequest {
            generation: 1,
            root: root.to_path_buf(),
            query: query.to_string(),
            options,
        };
        let current = AtomicU64::new(1);
        let stop = AtomicBool::new(false);
        let result = if request.options.engine == SearchEngine::Ripgrep && ripgrep_available() {
            scan_ripgrep(&request, &current, &stop, &tx)
        } else {
            scan_builtin(&request, &current, &stop, &tx)
        };
        if let Err(error) = result {
            tx.send(ContentSearchUpdate {
                generation: 1,
                hits: Vec::new(),
                scanned_files: 0,
                scanned_bytes: 0,
                done: true,
                truncated: false,
                error: Some(error),
            })
            .expect("test channel open");
        }
        let mut hits = Vec::new();
        let mut final_update = None;
        for update in rx.try_iter() {
            hits.extend(update.hits.clone());
            if update.done {
                final_update = Some(update);
            }
        }
        (hits, final_update.expect("done update"))
    }

    fn recv_until_done(
        worker: &ContentSearchWorker,
        generation: u64,
    ) -> (Vec<ContentSearchHit>, ContentSearchUpdate) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut hits = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let update = worker
                .results()
                .recv_timeout(remaining)
                .expect("content search update should arrive");
            if update.generation != generation {
                continue;
            }
            hits.extend(update.hits.clone());
            if update.done {
                return (hits, update);
            }
        }
    }

    #[test]
    fn plain_search_finds_nested_text_and_skips_hidden_git_binary_and_large() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::write(root.join("a.txt"), b"hello\nNeedle here\n").unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/b.txt"), b"one\nneedle second\nthree\n").unwrap();
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join(".hidden/h.txt"), b"needle hidden dir\n").unwrap();
        fs::write(root.join(".hidden.txt"), b"needle hidden file\n").unwrap();
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::write(root.join(".git/objects/config"), b"needle git\n").unwrap();
        fs::write(root.join("bin.dat"), b"\0needle binary\n").unwrap();
        fs::write(root.join("bad.txt"), b"caf\xe9 needle utf8\n").unwrap();
        fs::write(root.join("huge.txt"), vec![b'x'; 128]).unwrap();

        let options = ContentSearchOptions {
            max_file_bytes: 64,
            ..ContentSearchOptions::default()
        };
        let (mut hits, update) = run_scanner(root, "needle", options.clone());
        assert!(update.error.is_none());
        assert!(update.done);
        hits.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        let mut names: Vec<String> = hits
            .iter()
            .map(|hit| hit.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["a.txt", "b.txt", "bad.txt"]);
        let a_hit = hits.iter().find(|hit| hit.path.ends_with("a.txt")).unwrap();
        assert_eq!(a_hit.line, 2);
        assert_eq!(a_hit.column, 1);
        assert_eq!(a_hit.text, "Needle here");
        assert_eq!(a_hit.context_before, vec!["hello"]);
        let b_hit = hits
            .iter()
            .find(|hit| hit.path.ends_with("sub/b.txt"))
            .unwrap();
        assert_eq!(b_hit.line, 2);
        assert_eq!(b_hit.context_after, vec!["three"]);
        let bad_hit = hits
            .iter()
            .find(|hit| hit.path.ends_with("bad.txt"))
            .unwrap();
        assert_eq!(bad_hit.column, 6, "column counts Unicode scalar values");

        let hidden_options = ContentSearchOptions {
            show_hidden: true,
            max_file_bytes: 64,
            ..ContentSearchOptions::default()
        };
        let (hidden_hits, _) = run_scanner(root, "needle", hidden_options);
        assert!(
            hidden_hits
                .iter()
                .any(|hit| hit.path.ends_with(".hidden/h.txt"))
        );
        assert!(
            hidden_hits
                .iter()
                .any(|hit| hit.path.ends_with(".hidden.txt"))
        );
        assert!(
            !hidden_hits
                .iter()
                .any(|hit| hit.path.to_string_lossy().contains(".git"))
        );
    }

    #[test]
    fn regex_prefix_config_toggle_and_invalid_regex() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::write(root.join("a.txt"), b"needle neeedle neadle dot.\n").unwrap();

        let (hits, _) = run_scanner(root, "re:ne+dle", ContentSearchOptions::default());
        assert_eq!(hits.len(), 2);

        let options = ContentSearchOptions {
            regex: true,
            ..ContentSearchOptions::default()
        };
        let (hits, _) = run_scanner(root, "ne+dle", options.clone());
        assert_eq!(hits.len(), 2);

        let (hits, _) = run_scanner(root, ".", ContentSearchOptions::default());
        assert_eq!(hits.len(), 1, "plain query should match a literal dot");
        assert_eq!(hits[0].column, 26);

        let (_, update) = run_scanner(root, "re:(", options);
        let err = update.error.expect("invalid regex should report an error");
        assert!(err.contains("invalid regex"), "error: {err}");
    }

    #[test]
    fn max_hits_max_files_and_huge_files_are_bounded() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        for index in 0..5 {
            fs::write(
                root.join(format!("f{index}.txt")),
                b"needle needle needle\n",
            )
            .unwrap();
        }
        let options = ContentSearchOptions {
            max_hits: 2,
            ..ContentSearchOptions::default()
        };
        let (hits, update) = run_scanner(root, "needle", options);
        assert_eq!(hits.len(), 2);
        assert!(update.truncated);

        let options = ContentSearchOptions {
            max_files: 1,
            ..ContentSearchOptions::default()
        };
        let (hits, update) = run_scanner(root, "needle", options);
        assert_eq!(hits.len(), 3, "one file can yield multiple hits");
        assert!(update.truncated);
        assert_eq!(update.scanned_files, 1);

        let huge_dir = TempDir::new().unwrap();
        fs::write(
            huge_dir.path().join("huge.txt"),
            format!("needle {}", "x".repeat(256)),
        )
        .unwrap();
        let options = ContentSearchOptions {
            max_file_bytes: 128,
            ..ContentSearchOptions::default()
        };
        let (hits, _) = run_scanner(huge_dir.path(), "needle", options);
        assert!(hits.is_empty(), "oversized files should be skipped");
    }

    #[test]
    fn symlink_loops_are_not_followed() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/hit.txt"), b"needle\n").unwrap();
        symlink(root, root.join("sub/loop")).unwrap();

        let worker = ContentSearchWorker::spawn();
        let generation = worker.request(root, "needle", ContentSearchOptions::default());
        let (hits, update) = recv_until_done(&worker, generation);
        assert!(update.error.is_none());
        assert_eq!(hits.len(), 1);
        assert_eq!(update.scanned_files, 1);
    }

    #[test]
    fn missing_root_reports_error() {
        let tmp = TempDir::new().unwrap();
        let worker = ContentSearchWorker::spawn();
        let generation = worker.request(
            &tmp.path().join("missing"),
            "x",
            ContentSearchOptions::default(),
        );
        let (_, update) = recv_until_done(&worker, generation);
        assert!(update.done);
        assert!(update.error.is_some());
    }

    #[test]
    fn streaming_search_reports_progress_and_done() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        for index in 0..40 {
            fs::write(
                root.join(format!("file-{index:02}.txt")),
                format!("line\nneedle {index}\n"),
            )
            .unwrap();
        }
        let worker = ContentSearchWorker::spawn();
        let generation = worker.request(root, "needle", ContentSearchOptions::default());
        let (hits, update) = recv_until_done(&worker, generation);
        assert!(update.error.is_none());
        assert!(update.done);
        assert_eq!(hits.len(), 40);
        assert_eq!(update.scanned_files, 40);
        assert!(update.scanned_bytes > 0);
    }

    #[test]
    fn cancelling_drops_in_flight_updates() {
        let scanner = Arc::new(
            |request: &ContentSearchRequest,
             current: &AtomicU64,
             stop: &AtomicBool,
             tx: &Sender<ContentSearchUpdate>| {
                for index in 0..100 {
                    if cancelled(request.generation, current, stop) {
                        return Ok(());
                    }
                    let update = ContentSearchUpdate {
                        generation: request.generation,
                        hits: vec![ContentSearchHit {
                            path: request.root.join(format!("{index}")),
                            line: 1,
                            column: 1,
                            text: request.query.clone(),
                            context_before: Vec::new(),
                            context_after: Vec::new(),
                        }],
                        scanned_files: index,
                        scanned_bytes: 0,
                        done: false,
                        truncated: false,
                        error: None,
                    };
                    if !send_content_update(tx, update, current, stop) {
                        return Ok(());
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            },
        );
        let worker = ContentSearchWorker::spawn_with_scanner(scanner);
        let first = worker.request(Path::new("/tmp"), "x", ContentSearchOptions::default());
        let second = worker.request(Path::new("/tmp"), "y", ContentSearchOptions::default());
        assert!(second > first);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let update = worker
                .results()
                .recv_timeout(remaining)
                .expect("update should arrive");
            assert_ne!(
                update.generation, first,
                "stale content-search updates must be dropped"
            );
            if update.generation == second {
                break;
            }
        }
        worker.cancel();
    }

    #[test]
    fn ripgrep_engine_matches_result_model_when_available() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.txt"), b"hello\nNeedle here\n").unwrap();
        fs::write(root.join("sub/b.rs"), b"let x = needle;\n").unwrap();
        fs::write(root.join(".hidden.txt"), b"needle hidden\n").unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/config"), b"needle git\n").unwrap();

        let rg = ripgrep_available();
        let options = ContentSearchOptions {
            engine: SearchEngine::Ripgrep,
            ..ContentSearchOptions::default()
        };
        let (mut hits, update) = run_scanner(root, "needle", options.clone());
        assert!(update.error.is_none(), "error: {:?}", update.error);
        assert!(update.done);
        hits.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        let labels: Vec<(String, usize, usize, String)> = hits
            .iter()
            .map(|hit| {
                (
                    hit.path.file_name().unwrap().to_string_lossy().into_owned(),
                    hit.line,
                    hit.column,
                    hit.text.clone(),
                )
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                ("a.txt".to_string(), 2, 1, "Needle here".to_string()),
                ("b.rs".to_string(), 1, 9, "let x = needle;".to_string()),
            ],
            "ripgrep available={rg}"
        );

        let (builtin_hits, _) = run_scanner(root, "needle", ContentSearchOptions::default());
        assert_eq!(builtin_hits.len(), hits.len());
    }

    #[test]
    fn ripgrep_handles_newline_filenames_and_unreadable_subdirs() {
        if !ripgrep_available() {
            return;
        }
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let newline_name = "line1\nline2.txt";
        fs::write(root.join(newline_name), b"needle in newline file\n").unwrap();
        let denied = root.join("denied");
        fs::create_dir(&denied).unwrap();
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();

        let options = ContentSearchOptions {
            engine: SearchEngine::Ripgrep,
            ..ContentSearchOptions::default()
        };
        let (hits, update) = run_scanner(root, "needle", options);
        let _ = fs::set_permissions(&denied, fs::Permissions::from_mode(0o700));
        assert!(update.done);
        assert!(update.error.is_none(), "error: {:?}", update.error);
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].path.file_name().unwrap().to_string_lossy(),
            newline_name
        );
    }

    #[test]
    fn parses_engine_names() {
        assert_eq!(
            SearchEngine::parse("builtin").unwrap(),
            SearchEngine::Builtin
        );
        assert_eq!(SearchEngine::parse("rg").unwrap(), SearchEngine::Ripgrep);
        assert!(SearchEngine::parse("bogus").is_err());
    }
}
