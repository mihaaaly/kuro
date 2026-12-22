# AGENTS.md

## Project Goal
A fast, low-resource, extensible CLI/TUI file manager in Rust with asynchronous previews for code, text, directories, and images.

## Operating Rules (Coding Agent)
- **Dependency versioning:** Never guess crate versions from memory. Add every dependency via `cargo add <crate>` so the latest stable version is resolved into `Cargo.toml`, and verify any breaking API changes with a local build.
- **Minimalism:** Do not add `tokio` or any other async runtime. Use `std::thread` and channels (`std::sync::mpsc` or `crossbeam-channel`) for background work.
- **Never block the UI:** Never read file contents, decode images, or run syntax highlighting on the main render thread. Only lightweight directory listings and completed `PreviewContent` messages from the background worker may be rendered on the main thread.
- **Idle CPU = 0%:** Keep the main loop event-driven (`crossterm::event::poll` with timeout or blocking reads plus a wake-up channel). Do not spin redraw loops when there are no input, resize, or preview events.
- **Memory bounds:**
  - Read at most the first **64 KB** for text previews.
  - Detect binary files by scanning the first **8 KB** for null bytes (`0x00`) before attempting UTF-8 decoding or syntax highlighting.
  - Bound the preview cache with a fixed-size LRU (e.g., max 32 text/directory entries, max 8 decoded images).

## Verification Commands
Run after completing every milestone:
- `cargo fmt --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test`
