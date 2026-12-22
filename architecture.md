# Architecture

## Scope (MVP) & Non-Goals

**MVP Scope:**
- 3-column TUI layout: parent directory | current directory | preview pane.
- Vim-style navigation (`j/k/h/l`, arrow keys, `g/G`, toggle hidden files with `.`).
- Asynchronous previews with generation-ID cancellation:
  - Directory (entry list)
  - Code and plain text (syntax highlighting)
  - Images (Kitty / Sixel / iTerm2 protocol detection + Unicode half-block fallback)
  - Binary / unknown files (metadata: size, permissions, MIME/type)
- Core file operations: create, rename, copy, move, delete (with confirmation).
- Open files in `$EDITOR` (cleanly releasing and restoring terminal raw mode).
- Shell directory change on exit via a `--cwd-file <path>` CLI argument.

**Non-Goals (do not implement in MVP):**
- Embedded Lua/WASM plugin engine (use the Rust `Previewer` trait instead, with optional external command previewers later).
- Tabs, remote filesystems (SFTP/SMB), or an embedded terminal emulator.
- Video, audio, or PDF previews (future extensions built on the `Previewer` trait).

## Tech Stack
- **Language:** Rust (edition 2021 or 2024, current stable toolchain)
- **TUI:** `ratatui`, `crossterm`
- **Image previews:** `ratatui-image`, `image` (enable only core format features: `png`, `jpeg`, `webp`, `gif`)
- **Syntax highlighting:** `syntect`
- **Concurrency & Caching:** `crossbeam-channel` (or `std::sync::mpsc`), `lru`
- **CLI arguments:** `clap` (or a minimal `std::env::args` parser if only `--cwd-file` and an optional start path are needed)

## File Structure

```text
src/
├── main.rs              # CLI args, terminal init/restore, panic hook, main loop
├── app.rs               # AppState, state transitions, key dispatch
├── event.rs             # Unified AppEvent (Input, Resize, PreviewReady, FsOpDone)
├── fs/
│   ├── mod.rs           # Directory reading, sorting, FileEntry model
│   └── ops.rs           # Copy, Move, Rename, Delete, Create (decoupled from UI)
├── preview/
│   ├── mod.rs           # Previewer trait, PreviewRegistry, PreviewContent enum
│   ├── worker.rs        # Background thread(s), generation-ID cancellation, LRU cache
│   ├── text.rs          # Text + syntect syntax highlighting (64 KB limit, binary check)
│   ├── image.rs         # Image decoding + ratatui-image StatefulProtocol preparation
│   └── dir.rs           # Directory preview
└── ui/
    ├── mod.rs           # 3-column layout + status bar + modal overlay
    ├── list.rs          # Directory list widget
    ├── preview.rs       # Preview pane renderer
    └── modal.rs         # Input / delete confirmation dialog
