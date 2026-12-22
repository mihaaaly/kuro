# AGENTS.md

## Project Goal
A fast, low-resource, extensible **terminal-native** file manager in Rust with
asynchronous previews and built-in terminal viewers. Everything the user opens stays in
the terminal: no GUI applications and no desktop openers (`xdg-open`, `open`, etc.).
Text/code opens in `$EDITOR` (or the internal pager fallback); images, PDFs, archives,
and binaries open in built-in TUI viewers.

See `plan.md` for the full milestone roadmap and `architecture.md` for the target design.
Implement milestones sequentially and keep docs in sync with scope changes.

## Operating Rules (Coding Agent)

- **Terminal-only policy:** Never spawn GUI apps or automatic desktop openers. External
  commands may only run when explicitly configured as terminal handlers or via `$EDITOR`,
  through a managed suspend/restore of the TUI.
- **Dependency versioning:** Never guess crate versions from memory. Add every dependency
  via `cargo add <crate>` so the latest stable version is resolved into `Cargo.toml`, and
  verify any breaking API changes with a local build.
- **Minimalism:** Do not add `tokio` or any other async runtime. Use `std::thread` and
  channels (`std::sync::mpsc` or `crossbeam-channel`) for background work.
- **Never block the UI:** Never do file IO, directory traversal, image/PDF decoding,
  archive extraction, search, file operations, or syntax highlighting on the UI thread.
  Use generation-cancelled background workers with bounded channels; the UI thread only
  renders completed results and dispatches lightweight state transitions.
- **Idle CPU = 0%:** Keep the main loop event-driven (`crossterm::event::poll` with
  timeout or blocking reads plus a wake-up channel). Do not spin redraw loops when there
  are no input, resize, watcher, operation-progress, or preview events.
- **Terminal lifecycle:** Always restore raw mode/alternate screen on exit, panic, and
  signals. Use the shared suspend/resume helpers for `$EDITOR` and configured terminal
  commands. Avoid `Terminal::clear()`-style cursor-position (`CSI 6n`/DSR) queries on
  hot paths; keep the terminal capability probe timeout bounded (currently 250 ms).
- **Memory & resource bounds:**
  - Read at most the first **64 KB** for text previews (configurable, with hard default).
  - Detect binary files by scanning the first **8 KB** for null bytes (`0x00`) before
    UTF-8 decoding or syntax highlighting.
  - Bound every cache with a fixed-size LRU (defaults: max 32 text/directory entries,
    max 8 decoded images) and define explicit caps for new cache types.
  - Enforce size/entry/ratio limits for image decode, archive listing/extraction, and
    PDF page rendering.
- **Safety:** Guard archive extraction against path traversal and symlink escapes; never
  follow special files (FIFO/socket/device) for content previews; handle permission
  errors and symlink cycles without crashing or hanging.
- **Testing:** Add unit tests for pure logic and integration tests (`tempfile::TempDir`)
  for filesystem operations. Terminal lifecycle and viewer behavior should be covered by
  the PTY/tmux test harness where practical.

## Verification Commands
Run after completing every milestone:
- `cargo fmt --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test`

Plus the milestone-specific manual/PTY checks listed in `plan.md`.
