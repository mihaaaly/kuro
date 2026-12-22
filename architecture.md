# Architecture — Full Terminal File Manager

## Goal & Terminal-Only Policy

kuro is a fast, low-resource, extensible terminal file manager. All file interaction
happens inside the terminal:

- No GUI applications and no automatic desktop openers (`xdg-open`, `open`, etc.).
- Built-in TUI views handle images, PDFs, archives, hex/binary, metadata, help, and
  dialogs.
- Text editing uses the user's terminal `$EDITOR` with managed TUI suspension.
- External commands are allowed only when explicitly configured as terminal handlers
  (with TUI suspend/restore) or when they fail safely without taking over the terminal.

## Feature Scope

- 3-column layout: parent | current | preview, plus tabs, navigation history, filter,
  recursive search, multi-select marks, and responsive narrow-terminal layout.
- Async previews and viewers with generation-ID cancellation and bounded LRU caches:
  - Directory listings
  - Text/code with syntax highlighting, encoding detection, pager/viewer
  - Images: preview pane + fullscreen terminal viewer (zoom/pan/rotate, EXIF, GIF
    frames)
  - PDFs: page rendering in terminal via image protocols, text/metadata fallback
  - Archives: browse virtual filesystem, preview entries, safe extraction
  - Binaries: hex/ASCII viewer and metadata
  - Audio/video: metadata; optional configured terminal player command
- Complete file operations: create, rename, batch rename, copy, move, delete to trash
  or permanently, multi-source from marks, permissions/chmod, symlink creation,
  touch/duplicate, progress/cancel, conflict resolution, undo/redo, clipboard path via
  OSC 52.
- Filesystem watcher for external changes; safe handling of special files, symlink
  cycles, permission errors, and hostile archives/images. Atomic `RENAME_NOREPLACE`
  moves/trash, process-group cleanup for external previewers, and single-pass
  command placeholder expansion with shell quoting.
- Performance/resource verification: `scripts/perf-check.sh` runs release
  benchmarks and idle-CPU/RSS checks against the real binary; thresholds and
  recorded numbers live in `docs/BENCHMARKS.md`.
- Configuration: TOML config, themes with truecolor/256/16 fallbacks, remappable
  keybindings, generated help, handler registry (internal viewers or configured
  terminal commands).
- Extensibility: stable `Previewer` trait with cancellation, external-command
  previewers (text/image, timeout, output cap), config-defined custom actions bound to
  keys, and optional PATH-detected terminal media/image/PDF external openers.
- Shell integration: `--help`/`--version`/`--select`/`--print-cwd`/`--print-selection`,
  `--cwd-file`, multiple start paths as tabs, contrib bash/zsh/fish wrappers and
  completions.
- Robust terminal lifecycle: panic/signal restore, editor/terminal-command suspend and
  restore, no DSR-based clears, bounded capability probing, tmux/screen fallbacks.
- Documentation and packaging: README (install, quick start, cheat sheet, FAQ),
  `docs/KEYBINDINGS.md`, `docs/CONFIG.md`, `man/kuro.1`, `docs/PACKAGING.md`,
  `docs/TESTING.md`, `docs/BENCHMARKS.md`, `docs/RELEASE_AUDIT.md`, `CHANGELOG.md`,
  `CONTRIBUTING.md`, MIT `LICENSE`, release profile with thin LTO/stripped symbols, and
  docs consistency tests (`src/docs_tests.rs`).

## Non-Goals

- GUI launchers/openers and desktop integration that leaves the terminal.
- Embedded Lua/WASM plugin engine (use Rust `Previewer` trait + config handlers).
- Remote filesystems (SFTP/SMB) and an embedded terminal emulator.
- Built-in full text editor (terminal `$EDITOR` + internal read-only pager).
- Built-in video/audio playback (metadata + optional terminal player command).

## Tech Stack

- **Language:** Rust (edition 2024, stable toolchain)
- **TUI:** `ratatui`, `crossterm`
- **Previews/Viewers:** `ratatui-image`, `image` (`png`, `jpeg`, `webp`, `gif` only
  initially; extend deliberately)
- **Syntax highlighting:** `syntect`
- **Concurrency & Caching:** `std::thread`, `crossbeam-channel`, `lru`
- **Config:** `serde` + `toml` (added via `cargo add`)
- **Watcher:** `notify` (debounced, off the UI thread)
- **Classification:** extension checks + magic-byte sniffing (`infer` 0.22)
- **Archives:** `zip`, `tar`, `flate2`, `xz2`, `zstd` (feature-scoped; size/traversal
  guards mandatory)
- **PDF:** terminal-safe poppler CLI (`pdftoppm` page rendering with bounded page
  cache, `pdftotext` and metadata fallback); no GUI viewers
- **CLI:** std-only parser (`--help`, `--version`, `--select`, `--cwd-file`,
  `--print-cwd`, `--print-selection`, `--config`, `--write-config`); no new dependency

## Concurrency & State Model

- **UI thread:** render + key dispatch + view state only. Never performs file content
  IO, directory traversal, decode, or highlighting.
- **Directory worker:** reads/metadata listings with generation cancellation and
  coalescing; UI receives snapshots.
- **Preview worker pool:** bounded requests/results; generation ID marks stale work;
  LRU caches with explicit caps (text/dir 32, images 8, plus per-viewer caps).
- **Operation worker:** copy/move/delete/trash/duplicate/chmod/symlink/touch/batch rename
  with bounded progress events, conflict prompts, cancellation, free-space preflight,
  and a reversible undo/redo journal.
- **Input thread:** crossterm events with pause/resume gating for `$EDITOR` and
  configured terminal commands.
- **Watcher worker:** debounced `notify` events trigger refresh/invalidation.
- **View stack:** `Browse`, `ImageViewer`, `Pager`, `HexViewer`, `ArchiveView`,
  `PdfViewer`, `Help`, plus modal dialogs; all event routing goes through `AppState`.

## Memory & Resource Budgets

- Text preview: read ≤ 64 KB (configurable); binary sniff ≤ 8 KB.
- LRU caps enforced per cache type; image decode pixel limit against bombs.
- Archive entry extraction caps (bytes/entries/ratio); PDF page cache cap.
- Bounded channels and coalesced requests to keep memory stable under key repeat.
- Idle CPU ~0% via event-driven `select!`/`poll`; no busy loops. Verified by
  `scripts/perf-check.sh` (0.00% idle CPU, < 10 MiB RSS in the checked scenario).

## Terminal Lifecycle

- `suspend_tui`/`resume_tui` helper owns raw-mode toggle, alternate screen, input
  pause/resume, and non-DSR screen clear.
- Panic hook and SIGINT/SIGTERM handlers restore terminal state.
- Capability probe (`Picker`) uses a short bounded timeout (250 ms) before halfblocks
  fallback; the probe is skipped entirely for non-TTY stdout, `TERM=dumb`/unknown,
  and tmux/screen sessions so unsupported/passthrough-off environments fall back
  immediately. `TERM=dumb` exits with a clear error instead of emitting control
  sequences.
- Viewer graphics are cleared when leaving a view or resizing to avoid artifacts.

## Testing & QA

- Unit/integration tests live beside modules (`#[cfg(test)]`), sharing deterministic
  fixtures/fake previewers/gates from `src/test_support.rs`.
- UI snapshots render into `ratatui` `TestBackend` (`src/ui_snapshot_tests.rs`,
  `tests/snapshots/`).
- Property/fuzz-ish tests cover sorting/filtering/path normalization, config parser,
  and malformed image/archive/PDF inputs (`src/property_tests.rs`).
- Real-binary PTY smoke suite (`tests/pty_smoke.rs`, `tests/common/mod.rs`) and tmux
  integration suite (`tests/tmux_integration.rs`); shell wrapper/completion regression
  script (`scripts/test-shell-wrappers.sh`); docs consistency tests
  (`src/docs_tests.rs`) verify CLI flags, keybindings, config schema, TOML examples,
  and local doc links. CI runs fmt, clippy, tests, PTY, tmux, and shell wrapper checks
  on Linux/macOS. Manual checklist: `docs/MANUAL_CHECKLIST.md`.

## File Structure

```text
src/
├── main.rs                 # CLI args, terminal init/restore, signals, main loop
├── app.rs                  # AppState, tabs/history, marks, view stack, key dispatch
├── event.rs                # Unified AppEvent (Input, Resize, Preview, FsChange, OpProgress)
├── config.rs               # TOML config, keymaps, handler registry, custom actions
├── open.rs                 # FileKind classification + terminal open dispatch
├── viewer.rs               # View stack, viewer state, pager/hex/archive/PDF state
├── signals.rs              # Signal handling for terminal restore
├── terminal.rs             # Raw mode/alternate screen, capability probe, suspend/resume
├── perf_tests.rs           # Ignored release benchmark thresholds
├── property_tests.rs       # Property/fuzz-ish tests
├── docs_tests.rs           # Documentation/CLI/keymap/config consistency tests
├── test_support.rs         # Fixtures, WorkerGate, FakePreviewer, snapshot helpers
├── ui_snapshot_tests.rs    # ratatui TestBackend snapshot suite
├── fs/
│   ├── mod.rs              # FileEntry model, sorting, filtering, path utils
│   ├── dir.rs              # Async directory reader worker
│   ├── ops.rs              # create/rename/copy/move/delete/chmod/symlink/touch
│   ├── op_worker.rs        # progress/conflict/cancel events + undo/redo journal
│   ├── rename.rs           # batch-rename templates/regex planning & validation
│   ├── trash.rs            # Freedesktop-style/macOS trash handling
│   ├── watcher.rs          # Debounced filesystem watcher
│   └── search.rs           # Incremental filter + recursive search worker
├── preview/
│   ├── mod.rs              # Previewer trait, registry, PreviewContent
│   ├── worker.rs           # Generation cancellation, bounded channels, LRU caches
│   ├── text.rs             # Text/encoding/highlight (64 KB cap, 8 KB sniff)
│   ├── external.rs         # Configured external-command previewers
│   ├── image.rs            # Image decode/resize, GIF frames, EXIF metadata
│   ├── hex.rs              # Hex/binary paged reads and bounded byte search
│   ├── archive.rs          # Archive listing/preview/extract with guards
│   ├── archive_worker.rs   # Coalesced archive listing/preview + extract worker
│   ├── pdf.rs              # PDF page rendering/text fallback + bounded page cache
│   ├── media.rs            # Audio/video metadata probing
│   └── dir.rs              # Directory preview
└── ui/
    ├── mod.rs              # Layouts, status/tab bar, key hints
    ├── list.rs             # Lists with marks, scroll indicators, truncation
    ├── preview.rs          # Preview pane renderer
    ├── viewer.rs           # Fullscreen image/pager/hex/pdf/archive viewers
    ├── modal.rs            # Input/confirm/conflict/permission/batch-rename modals
    ├── help.rs             # Generated keybinding/help overlay
    └── theme.rs            # Theme application and color fallbacks
tests/
├── common/mod.rs           # PTY harness (openpty + vt100)
├── pty_smoke.rs            # Real-binary PTY smoke tests
├── tmux_integration.rs     # Private-socket tmux integration tests
└── snapshots/              # UI snapshot fixtures
docs/                       # KEYBINDINGS, CONFIG, PACKAGING, TESTING, BENCHMARKS,
                            # MANUAL_CHECKLIST, RELEASE_AUDIT
man/kuro.1                  # Manual page
contrib/kuro.{bash,zsh,fish} # Shell wrappers + completions
scripts/                    # perf-check.sh, test-shell-wrappers.sh
```
