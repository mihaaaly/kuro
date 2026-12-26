//! External-command previewers configured through `[[previewers]]`.
//!
//! Commands run on the preview worker thread with a bounded timeout, output
//! cap, and cancellation probe so key repeat never leaves processes behind.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{CommandSpec, glob_match, glob_match_ci};
use crate::fs::FileEntry;
use crate::open::{Classifier, FileKind};

use super::image::{self, ImagePreviewer};
use super::text;
use super::{PreviewContent, PreviewContext, Previewer};

/// Output format expected from an external previewer command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalOutput {
    Text,
    Image,
}

impl ExternalOutput {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "image" => Ok(Self::Image),
            other => Err(format!(
                "unknown previewer output '{other}' (expected text or image)"
            )),
        }
    }
}

/// Validated external previewer rule produced by config parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalPreviewerSpec {
    pub kind: Option<FileKind>,
    pub extensions: Vec<String>,
    pub mimes: Vec<String>,
    pub globs: Vec<String>,
    pub command: CommandSpec,
    pub output: ExternalOutput,
    pub timeout_ms: u64,
    pub max_bytes: usize,
}

/// A [`Previewer`] that runs an external terminal command and captures its
/// stdout (bounded) as text or image preview content.
pub struct ExternalPreviewer {
    spec: ExternalPreviewerSpec,
    image_previewer: Arc<ImagePreviewer>,
    classifier: Mutex<Classifier>,
}

impl ExternalPreviewer {
    pub fn new(spec: ExternalPreviewerSpec, image_previewer: Arc<ImagePreviewer>) -> Self {
        Self {
            spec,
            image_previewer,
            classifier: Mutex::new(Classifier::new()),
        }
    }

    fn matches(&self, entry: &FileEntry) -> bool {
        if entry.is_dir || entry.is_special {
            return false;
        }
        if !self.spec.extensions.is_empty() {
            let Some(ext) = entry
                .path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase)
            else {
                return false;
            };
            if !self.spec.extensions.contains(&ext) {
                return false;
            }
        }
        if !self.spec.globs.is_empty() {
            let name = entry.name.as_str();
            let full = entry.path.to_string_lossy();
            let matched = self.spec.globs.iter().any(|pattern| {
                if pattern.contains('/') {
                    glob_match(pattern, &full)
                } else {
                    glob_match(pattern, name)
                }
            });
            if !matched {
                return false;
            }
        }
        if self.spec.kind.is_none() && self.spec.mimes.is_empty() {
            return true;
        }
        let (kind, mime) = {
            let classifier = self
                .classifier
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            classifier.classify_with_mime(entry)
        };
        if let Some(expected) = self.spec.kind
            && expected != kind
        {
            return false;
        }
        if !self.spec.mimes.is_empty() {
            let Some(mime) = mime else {
                return false;
            };
            let mime = mime.to_ascii_lowercase();
            if !self
                .spec
                .mimes
                .iter()
                .any(|pattern| glob_match_ci(pattern, &mime))
            {
                return false;
            }
        }
        true
    }
}

impl Previewer for ExternalPreviewer {
    fn can_handle(&self, entry: &FileEntry) -> bool {
        self.matches(entry)
    }

    fn preview(&self, entry: &FileEntry) -> PreviewContent {
        self.preview_cancellable(entry, &PreviewContext::default(), &|| false)
    }

    fn preview_with_context(&self, entry: &FileEntry, ctx: &PreviewContext) -> PreviewContent {
        self.preview_cancellable(entry, ctx, &|| false)
    }

    fn preview_cancellable(
        &self,
        entry: &FileEntry,
        ctx: &PreviewContext,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> PreviewContent {
        let cwd = entry
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), PathBuf::from);
        let (expanded, _paths0_guard) = match self.spec.command.prepare(&entry.path, &[], &cwd) {
            Ok(prepared) => prepared,
            Err(err) => return PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        };
        let (bytes, truncated) = match run_command_limited(
            &expanded,
            &cwd,
            self.spec.timeout_ms,
            self.spec.max_bytes,
            cancelled,
        ) {
            Ok(result) => result,
            Err(err) => return PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        };
        match self.spec.output {
            ExternalOutput::Text => {
                match text::preview_text_bytes(&entry.path, &bytes, truncated) {
                    Some(content) => content,
                    None => PreviewContent::Error(format!(
                        "{}: previewer output is not valid text",
                        entry.path.display()
                    )),
                }
            }
            ExternalOutput::Image => {
                if truncated {
                    return PreviewContent::Error(format!(
                        "{}: image previewer output exceeded {} bytes",
                        entry.path.display(),
                        self.spec.max_bytes
                    ));
                }
                let image = match image::decode_image_bytes(&bytes) {
                    Ok(image) => image,
                    Err(err) => {
                        return PreviewContent::Error(format!(
                            "{}: previewer produced an invalid image: {err}",
                            entry.path.display()
                        ));
                    }
                };
                self.image_previewer
                    .preview_dynamic_with_context(&entry.path, image, ctx)
            }
        }
    }
}

fn build_command(spec: &CommandSpec) -> Result<Command, String> {
    let mut command = match spec {
        CommandSpec::Argv(argv) => {
            let Some((program, args)) = argv.split_first() else {
                return Err("empty previewer command".to_string());
            };
            let mut command = Command::new(program);
            command.args(args);
            command
        }
        CommandSpec::Shell(line) => {
            let mut command = Command::new("sh");
            command.arg("-c").arg(line);
            command
        }
    };
    // Put the command in its own process group so timeouts/cancellation kill
    // grandchildren (`sh -c` children, pipelines) instead of leaking them.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    Ok(command)
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
    {
        // SAFETY: plain kill(2) syscall with a negative pid targeting the
        // child's dedicated process group created above.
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

/// Runs a command with bounded output, timeout, and cooperative cancellation.
/// Returns the captured bytes and whether output was truncated at the cap.
pub fn run_command_limited(
    spec: &CommandSpec,
    cwd: &std::path::Path,
    timeout_ms: u64,
    max_bytes: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(Vec<u8>, bool), String> {
    let mut command = build_command(spec)?;
    command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|err| format!("failed to start previewer: {err}"))?;

    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let overflow = Arc::new(AtomicBool::new(false));
    let stdout = child.stdout.take();
    let reader_bytes = Arc::clone(&bytes);
    let reader_overflow = Arc::clone(&overflow);
    let reader = thread::Builder::new()
        .name("external-previewer".into())
        .spawn(move || {
            let Some(mut stdout) = stdout else {
                return;
            };
            let mut chunk = [0u8; 8192];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut buffer = reader_bytes
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let limit = max_bytes.saturating_add(1);
                        let room = limit.saturating_sub(buffer.len());
                        if room > 0 {
                            let take = room.min(n);
                            buffer.extend_from_slice(&chunk[..take]);
                        }
                        if buffer.len() > max_bytes {
                            reader_overflow.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
        .map_err(|err| format!("failed to start previewer reader: {err}"))?;

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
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
    // Reap any grandchildren still holding the stdout pipe so the reader
    // thread cannot block on a leaked descriptor after the main child exits.
    #[cfg(unix)]
    kill_process_group(child.id());
    let _ = reader.join();

    let mut data = bytes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let truncated = data.len() > max_bytes;
    data.truncate(max_bytes);
    if was_cancelled {
        return Err("previewer cancelled".to_string());
    }
    if let Some(err) = wait_error {
        return Err(format!("previewer wait failed: {err}"));
    }
    if timed_out {
        return Err(format!("previewer timed out after {timeout_ms} ms"));
    }
    if let Some(status) = status
        && !status.success()
        && !truncated
    {
        return Err(format!("previewer exited with {status}"));
    }
    Ok((data, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;

    use ratatui::layout::Size;
    use ratatui_image::picker::Picker;
    use tempfile::TempDir;

    fn entry(path: &Path) -> FileEntry {
        let metadata = fs::metadata(path).ok();
        FileEntry {
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path: path.to_path_buf(),
            is_dir: metadata.as_ref().is_some_and(std::fs::Metadata::is_dir),
            size: metadata.as_ref().map_or(0, std::fs::Metadata::len),
            mode: 0o644,
            is_symlink: false,
            is_special: false,
            mtime: 0,
        }
    }

    fn make_previewer(
        command: Vec<&str>,
        output: ExternalOutput,
        timeout_ms: u64,
        max_bytes: usize,
    ) -> ExternalPreviewer {
        let spec = ExternalPreviewerSpec {
            kind: None,
            extensions: vec!["txt".to_string()],
            mimes: Vec::new(),
            globs: Vec::new(),
            command: CommandSpec::Argv(command.into_iter().map(ToString::to_string).collect()),
            output,
            timeout_ms,
            max_bytes,
        };
        let image_previewer = Arc::new(ImagePreviewer::new(Picker::halfblocks()));
        ExternalPreviewer::new(spec, image_previewer)
    }

    #[test]
    fn text_output_expands_placeholders_and_caps_output() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("note.txt");
        fs::write(&path, b"data").unwrap();
        let entry = entry(&path);

        let previewer = make_previewer(
            vec!["sh", "-c", "printf 'name={name}\\nhello'"],
            ExternalOutput::Text,
            2000,
            1024,
        );
        match previewer.preview(&entry) {
            PreviewContent::Text { lines, truncated } => {
                assert!(!truncated);
                let text: Vec<String> =
                    lines.iter().map(std::string::ToString::to_string).collect();
                assert_eq!(text, vec!["name=note.txt", "hello"]);
            }
            other => panic!("expected text preview, got {other:?}"),
        }

        let capped = make_previewer(
            vec!["sh", "-c", "yes line | head -c 1024"],
            ExternalOutput::Text,
            2000,
            32,
        );
        match capped.preview(&entry) {
            PreviewContent::Text { lines, truncated } => {
                assert!(truncated);
                assert!(!lines.is_empty());
            }
            other => panic!("expected truncated text preview, got {other:?}"),
        }
    }

    #[test]
    fn image_output_decodes_to_image_preview() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("pic.png");
        let image = ::image::DynamicImage::new_rgb8(4, 3);
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, ::image::ImageFormat::Png).unwrap();
        fs::write(&path, png.into_inner()).unwrap();
        let entry = entry(&path);
        let previewer = make_previewer(
            vec!["cat", "{path}"],
            ExternalOutput::Image,
            2000,
            1024 * 1024,
        );
        match previewer.preview_with_context(
            &entry,
            &PreviewContext {
                image_size: Size::new(20, 10),
                pdf_page: 0,
            },
        ) {
            PreviewContent::Image(image) => assert_eq!(image.path, path),
            other => panic!("expected image preview, got {other:?}"),
        }
    }

    #[test]
    fn timeout_and_cancellation_stop_the_command_promptly() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("slow.txt");
        fs::write(&path, b"data").unwrap();
        let entry = entry(&path);

        let slow = make_previewer(vec!["sh", "-c", "sleep 5"], ExternalOutput::Text, 50, 1024);
        let start = Instant::now();
        match slow.preview(&entry) {
            PreviewContent::Error(message) => assert!(message.contains("timed out"), "{message}"),
            other => panic!("expected timeout error, got {other:?}"),
        }
        assert!(start.elapsed() < Duration::from_secs(2));

        let poll_counter = Arc::new(AtomicUsize::new(0));
        let poll = Arc::clone(&poll_counter);
        let cancel = move || poll.fetch_add(1, Ordering::SeqCst) >= 3;
        let cancellable = make_previewer(
            vec!["sh", "-c", "sleep 5"],
            ExternalOutput::Text,
            5000,
            1024,
        );
        let start = Instant::now();
        match cancellable.preview_cancellable(
            &entry,
            &PreviewContext {
                image_size: Size::new(20, 10),
                pdf_page: 0,
            },
            &cancel,
        ) {
            PreviewContent::Error(message) => assert!(message.contains("cancelled"), "{message}"),
            other => panic!("expected cancellation error, got {other:?}"),
        }
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn exiting_command_does_not_wait_for_background_children_holding_stdout() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("bg.txt");
        fs::write(&path, b"data").unwrap();
        let entry = entry(&path);
        let previewer = make_previewer(
            vec!["sh", "-c", "sleep 30 & echo done"],
            ExternalOutput::Text,
            2000,
            1024,
        );
        let start = Instant::now();
        match previewer.preview(&entry) {
            PreviewContent::Text { lines, .. } => {
                let text: Vec<String> =
                    lines.iter().map(std::string::ToString::to_string).collect();
                assert_eq!(text, vec!["done"]);
            }
            other => panic!("expected text preview, got {other:?}"),
        }
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
