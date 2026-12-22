# Implementation Plan (Milestones)

Implement milestones sequentially. Each milestone must compile cleanly and pass its verification checks before moving on.

## 1. Core Skeleton & 3-Column Navigation
**Tasks:**
- Initialize the Cargo project and add `ratatui` and `crossterm` (`cargo add`).
- Implement terminal lifecycle management (raw mode, alternate screen, panic hook) and the event-driven main loop.
- `src/fs/mod.rs`: directory reading, sorting (directories first, alphabetical), hidden file filtering.
- 3-column UI: parent directory, current directory, right-hand placeholder pane + bottom status bar (path, permissions, size).
- Vim navigation (`j/k/h/l`, arrow keys, `g/G`, `.`, `q`).

**Verification:**
- `cargo test` (unit tests for sorting and parent/child directory navigation).
- Idle CPU usage is ~0%; fast navigation handles `PermissionDenied` directories without crashing or freezing.

## 2. Async Preview Pipeline + Directory & Text/Code Previews
**Tasks:**
- Implement `Previewer` trait, `PreviewRegistry`, and `PreviewWorker` (`std::thread` + `AtomicU64` generation-ID cancellation + `lru` cache).
- `DirPreviewer`: preview contents of the selected subdirectory.
- `TextPreviewer`: 64 KB read cap, 8 KB null-byte binary detection, `syntect` syntax highlighting by file extension, fallback to plain text or `Metadata`.
- Preview pane scrolling (`Ctrl+d` / `Ctrl+u`).

**Verification:**
- Unit tests: binary detection, 64 KB truncation, stale `gen_id` dropping.
- Manual check: holding `j` in a 100+ file codebase stays responsive and the preview pane catches up cleanly to the final selection.

## 3. Image Previews (Protocol Detection + Fallback)
**Tasks:**
- Add `ratatui-image` and `image` (with only `png`, `jpeg`, `webp`, `gif` features enabled).
- Startup terminal capability detection (`Picker::from_query_stdio()` -> fallback `Picker::halfblocks()`).
- Register `ImagePreviewer` in `PreviewRegistry` with higher priority than `TextPreviewer`.
- Decode and resize images on the worker thread; render via `StatefulImage` in the UI.
- Handle `Event::Resize` by recalculating the active image preview for the new pane dimensions.

**Verification:**
- Unit test: `ImagePreviewer::can_handle` matches supported image extensions, and corrupt/invalid image files return `PreviewContent::Error` without panicking.
- Manual check: selecting PNG/JPG files renders the image; moving to a text file leaves no graphical artifacts on screen.

## 4. File Operations (CRUD), `$EDITOR`, and Shell `cd` Integration
**Tasks:**
- `src/fs/ops.rs`: create file/dir (`a`), rename (`r`), copy (`y` + `p`), move (`d` + `p`), delete with confirmation modal (`D`).
- `src/ui/modal.rs`: lightweight input and yes/no confirmation overlay.
- `Enter` on text files: open in `$EDITOR` (fallback `vi`), cleanly suspending and restoring the TUI.
- `--cwd-file <path>` CLI flag: write the final working directory to the given file on exit (include a 5-line bash/zsh/fish wrapper snippet in `README.md`).

**Verification:**
- Integration tests using `tempfile::TempDir` covering all `fs::ops` operations (name collisions, recursive directory copy/delete, error paths).
- Manual check: editing a file in `$EDITOR` and quitting redraws the TUI cleanly; `--cwd-file` outputs the expected final path.
