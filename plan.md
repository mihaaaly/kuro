# Implementation Plan — Full Terminal File Manager

**Principle:** kuro is a complete, fast, terminal-native file manager. Everything the
user opens or manages stays inside the terminal: no GUI apps, no `xdg-open`, no desktop
viewers. Text editing uses the user's terminal `$EDITOR`; images, PDFs, archives,
binaries, and metadata are handled by built-in TUI views or terminal programs running
inside the TUI's terminal.

## Current Status Snapshot

**Completed (Milestones 1–14):**
- 3-column TUI (parent | current | preview) with Vim-style navigation, hidden toggle.
- Async preview worker (`std::thread` + channels, generation-ID cancellation, LRU cache).
- Directory, text/syntax, image previews (Kitty/Sixel/iTerm2 + halfblocks fallback).
- Core CRUD, `$EDITOR` round-trip, `--cwd-file` shell `cd` integration.
- Terminal-native opening: `FileKind` classification (extension on UI, cached magic-byte
  sniffing with `infer` on the worker), view stack, fullscreen image viewer
  (zoom/pan/rotate/EXIF/orientation/size caps), read-only pager fallback, executable
  confirmation + terminal run, metadata overlays; GUI opener path removed.
- Robust terminal suspension/restore without DSR queries; bounded 250 ms capability probe.
- Async filesystem core: generation-cancelled directory worker pool with request
  coalescing and bounded channels, debounced `notify` watcher refreshing listings and
  invalidating previews, safe special-file/broken-symlink handling with capped symlink
  traversal, panic/signal terminal restore, shared suspend/resume helpers, and clean
  worker/input-thread shutdown.
- Navigation and search: independent tabs with per-tab cwd/history, back/forward
  history (`[`/`]`, `Alt+Left`/`Alt+Right`), `:cd`/`:path`/`~` jumps and breadcrumb
  titles, incremental directory filter with match highlighting, generation-cancelled
  streaming recursive search worker with results panel and jump-to-result, sort controls
  (name/size/mtime/extension, reverse, dirs-first), marks/range selection with batch
  operations, scroll indicators/truncation/responsive narrow layouts, `?` help overlay,
  and opt-in mouse support (`M` / `KURO_MOUSE=1`).
- Complete file operations: worker-threaded copy/move/delete/duplicate with byte and
  entry progress in the status bar, cancellation (`Esc`), bounded progress events, and
  free-space preflight checks; conflict modal with skip/overwrite/rename and
  apply-to-all; atomic file overwrite via temp+rename with partial-copy cleanup;
  freedesktop trash support with `.trashinfo` metadata and macOS `~/.Trash` root;
  default trash delete (`D`) and explicit permanent delete (`Shift+D`); undo/redo
  journal covering create, rename, move, copy, trash, duplicate, chmod, symlink, and
  two-phase batch rename with rollback; permissions modal (`P`), symlink modal (`L`),
  touch (`T`), batch rename live preview with templates/regex validation (`B`), and
  OSC 52 terminal clipboard path/filename copy (`Y`/`Alt+Y`).
- Rich terminal previews & viewers: text encoding detection (UTF-8/UTF-16 BOM +
  heuristic, Latin-1/CP1252 fallback), tab expansion, pager line-number/wrap toggles
  with search highlighting and configurable preview byte cap; hex viewer with
  seeked paged reads, byte/string search, cancellation and large-file support;
  archive browser for zip/tar(+gz/xz/zst)/single-stream compressed files with
  virtual directories, entry previews, guarded extraction (traversal/symlink/size
  caps) and bounded worker channels; PDF preview summary plus page rendering via
  capability-probed `pdftoppm` with `pdftotext`/metadata fallback and bounded page
  cache; image EXIF/dimension metadata overlay and bounded animated GIF frame
  stepping; pure-Rust bounded audio/video metadata probing; cache epoch
  invalidation propagated to image/GIF/PDF/classifier/archive caches.
- Configuration, themes, keymaps & handler registry: versioned TOML config
  (`~/.config/kuro/config.toml`, `--config <path>`, `--write-config`) with
  validation and UI error surfacing; options for hidden files, sort, initial tabs/pane
  toggles, preview byte/cache caps, trash vs permanent delete, editor override,
  follow-symlinks behavior, and mouse; remappable browse actions with conflict
  detection and help overlay generated from active bindings; built-in themes
  (`default`, `light`, `high-contrast`, `solarized`) with truecolor/256/16-color
  resolution and role overrides; ordered handler registry matching
  `FileKind`/extension/MIME/glob to internal viewers or terminal command templates
  (`{path}`, `{dir}`, `{name}`, `{selected}`, argv or explicit shell) with GUI-opener
  rejection.
- Extensibility & shell integration: stabilized `Previewer` trait with cooperative
  cancellation; configured external-command previewers with text/image output, bounds,
  timeout and cancellation; config-defined custom actions with keybindings and
  placeholder expansion run under managed TUI suspension; CLI `--help`/`--version`/
  `--select`/`--print-cwd`/`--print-selection`, multiple start tabs, and sensible exit
  codes; optional PATH-detected terminal media/image/PDF external handlers with GUI
  rejection; bash/zsh/fish wrappers and completion scripts in `contrib/`; documented
  cd workflow.
- Performance, memory, security & reliability hardening (M12): release benchmarks
  with enforced thresholds for 100k-entry directory navigation, rapid preview
  cancellation, image decode/resize, and syntax highlighting plus repeatable
  `scripts/perf-check.sh` idle-CPU/RSS checks (recorded in `docs/BENCHMARKS.md`);
  atomic no-replace rename for moves/trash, trash collision/TOCTOU hardening,
  archive extraction cleanup on partial/duplicate entries, PDF tool path
  option-injection prevention, single-pass handler placeholder expansion and
  shell-quoting tests, external previewer process-group termination so
  grandchildren cannot leak or hold stdout open; filesystem edge-case tests
  (broken/cyclic symlinks, invalid UTF-8/newline/ESC/unicode/overlong names,
  sparse files, same-source moves, read-only directories, delete never follows
  directory symlinks); terminal edge-case handling (`TERM=dumb` clear error,
  capability probe skipped for dumb/non-TTY/tmux/screen, 0×0 and tiny terminal
  rendering tests).

- Test infrastructure, QA & CI (M13): shared test utilities (`Fixture` builders,
  deterministic worker gates and `FakePreviewer`); `ratatui` `TestBackend` UI snapshot
  suite covering wide/medium/narrow layouts, tabs, status bar, modals, and all viewers
  (`tests/snapshots/`); property tests for sorting/filtering/path handling and
  fuzz-ish malformed config/image/archive/PDF inputs; real-binary PTY smoke harness
  (`openpty` + vt100 parser) covering startup latency, navigation, exit modes, editor
  round-trip, resize, signals, halfblock image fallback, and absence of DSR/Kitty
  escapes; tmux integration tests (private socket per test) for startup latency,
  image fallback, editor round-trip, resize, and SIGTERM; GitHub Actions CI workflow
  running fmt/clippy/tests on Linux and macOS plus PTY smoke and tmux jobs; documented
  testing layout (`docs/TESTING.md`) and real-terminal manual checklist
  (`docs/MANUAL_CHECKLIST.md`).
- Documentation, packaging & release (M14): README install/quick start/keybinding
  cheat sheet/FAQ, complete `docs/KEYBINDINGS.md` and `docs/CONFIG.md`, `man/kuro.1`,
  `CHANGELOG.md`, `CONTRIBUTING.md`, MIT `LICENSE`, packaging guide
  (`docs/PACKAGING.md` with cargo install/tarball/AUR/deb/Homebrew notes), release
  profile with thin LTO/single codegen unit/stripped symbols, Definition of Done audit
  (`docs/RELEASE_AUDIT.md`), docs consistency tests (`src/docs_tests.rs`), shell
  wrapper regression script wired into CI, and cleaned-up architecture/file-structure
  docs (remaining `xdg-open`/`open` references are GUI-opener rejection policy/tests
  only).

**Standing rules (every milestone):**
- No `tokio` or async runtime; `std::thread` + `crossbeam-channel`/`mpsc` only.
- Never do file IO, image decode, or syntax highlighting on the UI thread.
- Idle CPU ~0%; event-driven main loop; no spin redraws.
- Memory bounds: text preview ≤ 64 KB; binary sniff ≤ 8 KB; LRU ≤ 32 text/dir,
  ≤ 8 decoded images (new caches must define explicit caps).
- Add dependencies with `cargo add` (never guess versions).
- Every milestone must pass:
  - `cargo fmt --check`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo test`
  - plus the milestone's own manual/automated verification.

## Phase Overview

| Milestone | Theme |
|-----------|-------|
| 5 | Terminal-native opening + fullscreen image viewer |
| 6 | Async filesystem core + terminal lifecycle hardening |
| 7 | Navigation, search, multi-select, tabs |
| 8 | Complete file operations: trash, undo, progress, conflicts, permissions |
| 9 | Rich terminal previews: hex, archives, PDF, text encodings, media metadata |
| 10 | Config, themes, keymaps, handler registry |
| 11 | Extensibility, external terminal tools, shell integration |
| 12 | Performance, memory, security, reliability hardening |
| 13 | Test infrastructure, PTY/tmux harness, CI |
| 14 | Documentation, packaging, release polish |

Each milestone ships as a working, verified increment.

---

## Milestone 5 — Terminal-Native Opening & Fullscreen Viewer Framework

**Goal:** `Enter` never launches a GUI application. Files open in terminal views inside
kuro, or via terminal programs under managed TUI suspension. Images open fullscreen in
the terminal.

**Tasks:**
- Remove the default `xdg-open`/`open` external-opener path. External commands are only
  allowed if they are terminal-attached commands explicitly configured/approved.
- Introduce `FileKind` classification (`Dir`, `Text`, `Image`, `Pdf`, `Archive`,
  `Binary`, `Executable`, `Unsupported`) with cheap extension check on the UI path and
  magic-byte/MIME sniffing on the worker (`infer` crate if adopted via `cargo add`);
  cache classification per path.
- Introduce a view stack in `AppState`: `Browse` (current 3-column), plus modal
  fullscreen views (`ImageViewer`, `Pager`, later `HexViewer`, `PdfViewer`,
  `ArchiveView`, `Help`). Centralize event routing and Esc/pop behavior.
- `Enter` dispatch by `FileKind`:
  - Directory → navigate into it.
  - Text/source → `$EDITOR` (terminal suspend/restore), or internal read-only pager if
    no editor is configured.
  - Image → built-in fullscreen image viewer.
  - Binary → hex viewer (delivered in M9; interim: metadata view).
  - Archive/PDF/other → corresponding built-in viewer once available (M9); interim:
    metadata overlay with a clear "preview only in terminal" message.
  - Executable → confirmation prompt, then run in terminal with TUI suspended.
- Fullscreen image viewer:
  - Reuse `ratatui-image` `StatefulProtocol` / halfblocks protocols; decode/resize
    off the UI thread.
  - Controls: zoom/fit/100%, pan (arrows/hjkl), rotate 90°, next/previous image in
    directory, Esc/q close, resize handling.
  - Respect EXIF orientation; pixel-size cap against decompression bombs; clear
    graphics cleanly when leaving viewer.
  - Animated GIF: first frame initially; frame stepping in M9 if bounded.
- Text pager fallback: read-only scrolling line view with horizontal scroll and `/`
  search; keeps "everything in terminal" true even when `$EDITOR` is unset.
- Keep terminal robustness: no cursor-position `DSR` query on editor return; bounded
  terminal capability probe timeout; restore screen correctly after every suspended
  terminal command.

**Verification:**
- Unit tests: classification, Enter dispatch (image → viewer, text → editor, binary →
  metadata/hex, dir → navigate), viewer key handling.
- PTY/tmux manual tests: Enter on PNG/JPG/WEBP/GIF opens fullscreen in terminal, no
  external process spawned; zoom/pan/rotate/close; text editor round-trip; executable
  confirmation path.
- No regression: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`.

## Milestone 6 — Async Filesystem Core & Terminal Lifecycle Hardening

**Goal:** Navigation and external changes never freeze the UI, even on large, slow, or
weird filesystems; terminal state is always restored.

**Tasks:**
- Move directory reading and entry metadata collection off the UI thread into a
  generation-cancelled directory worker; UI receives sorted entry snapshots.
  Coalesce rapid navigation requests; bounded result channels.
- Add filesystem watcher (`notify` crate via `cargo add`) with debouncing to refresh
  the current/parent listings and invalidate previews after external changes.
- Handle special files safely: skip content previews for FIFOs, sockets, device nodes;
  guard symlink cycles; cap metadata traversal.
- Signal and lifecycle hardening: install panic hook + handle `SIGINT`/`SIGTERM`/
  `SIGWINCH` to restore terminal; clean up input thread and preview workers on exit.
- Robust editor/terminal-command suspension module: reusable `suspend_tui`/`resume_tui`
  with input-thread pause, raw-mode toggling, alternate-screen entry/exit, and clear
  without DSR queries.
- Directory-level error surfaces (permission denied, unreadable entries) and non-fatal
  recovery; test read-only directories and broken symlinks.
- Establish bounded channels/backpressure for preview requests and results.

**Verification:**
- Unit tests for directory worker cancellation/coalescing, watcher debounce, special
  file handling.
- Manual: 100k-entry directory stays responsive; slow/FUSE mount navigation is
  cancellable; `Terminal::clear`/editor return works in tmux and plain PTY without DSR
  replies; resize during drawing restores cleanly.

## Milestone 7 — Navigation, Search, Multi-Select & Tabs

**Goal:** Normal file-manager navigation at speed, with findability and batch selection.

**Tasks:**
- Tabs: independent cwd/selection/history per tab; open/close/cycle (`t`, `w`, `Tab`/
  `Shift+Tab` or configurable bindings); status/tab bar integration.
- Per-tab navigation history (back/forward, `Alt+Left`/`Alt+Right` or keys); `:cd`,
  `:path`, `~` jump; path breadcrumb/title bar.
- Incremental filter in current directory (`/`) with match highlighting and next/prev;
  recursive filename search in a worker with streaming results panel, cancelable, jump
  to result.
- Sort controls: cycle by name/size/mtime/extension, reverse toggle, directories-first
  toggle; persist per session/config.
- Multi-select: mark/unmark (`Space`), range selection (`V`), mark all/invert; marked
  count in status bar; batch operations consume marks.
- List UX: scroll indicators, truncation/ellipsis for long names, responsive layout
  for narrow terminals, `?` help overlay listing keybindings.
- Optional mouse support: click select, double-click enter, wheel scroll; behind config
  toggle so keyboard-only remains default.
- Fix list/pane scroll semantics and make preview scroll indicators explicit.

**Verification:**
- Unit tests: sorting modes, filter matching, range/mark logic, tab history.
- Manual: large-directory filter/search stays responsive and cancellable; marks apply
  across copy/move/delete; tabs preserve independent state.

## Milestone 8 — Complete File Operations (Trash, Undo, Progress, Conflicts, Permissions)

**Goal:** File operations match a full-featured file manager safely and transparently.

**Tasks:**
- Trash support: move to desktop trash (freedesktop spec on Linux, `~/.Trash`-style on
  macOS) with metadata file; permanent delete requires explicit confirmation; config to
  choose default delete behavior.
- Operation journal + undo/redo stack for reversible operations (create, rename, move,
  copy, trash delete), with conflict checks; redo/undo keys and status feedback.
- Worker-threaded copy/move/delete/extract with progress UI, byte counts, cancellation,
  and preflight free-space checks. Bounded channel progress updates.
- Conflict resolution modal: skip/overwrite/rename/apply-to-all; define overwrite as
  atomic/safe where possible; never silently clobber.
- Batch operations from marks; multi-source copy/move into target dir.
- Permissions modal: view/change mode bits (`chmod`), symlink creation (`s`), touch,
  duplicate entry; preserve symlinks and sensible mode/timestamps on copy.
- Batch rename with live preview (numbered/pattern/regex replacement) and validation.
- Copy path/filename to terminal clipboard using OSC 52, with fallback status message.
- Undo/redo edge cases: partial copy cleanup, cross-device moves, failure rollback.

**Verification:**
- Integration tests with `TempDir`: trash round-trip, undo/redo of every operation,
  conflict modes, recursive copy/move/delete, permission changes, symlink ops, partial
  failure cleanup.
- Manual: copy a large tree with progress + cancel leaves consistent state; overwrite
  prompt works; trash restore externally visible; marks batch operations.

## Milestone 9 — Rich Terminal Previews & Viewers

**Goal:** Nearly every file type has a useful terminal presentation; no GUI fallback.

**Tasks:**
- Text preview enhancements: encoding detection (UTF-8/UTF-16 BOM, Latin-1 heuristic),
  line numbers toggle, wrap toggle, tab expansion, in-preview search; keep 64 KB cap
  configurable with truncation notice.
- Hex viewer: offset/hex/ASCII columns, page/scroll navigation, search bytes/strings,
  large-file seeking without reading whole file; used for binary files and `x` key.
- Archive browser: list entries for zip/tar/gz/xz/zst/7z where crates support;
  virtual directory navigation inside archive; preview text/image entries; extract
  selection to cwd with path-traversal/symlink-escape protection and size limits.
- PDF support: render pages in terminal via an image protocol using a capability-probed
  terminal-safe renderer (preferred: pure-Rust/embedded renderer; fallback: optional
  `pdftoppm`/`pdftotext` converted to terminal images/text when available). Page
  navigation, zoom, page count; metadata/text fallback when rendering unavailable.
- Image metadata/EXIF details overlay; animated GIF frame stepping with bounded cache.
- Audio/video: metadata only by default (duration/codec/tags via pure-Rust probing
  where practical); optional user-configured terminal player command integration
  (e.g. `mpv --vo=tct`) in M11; no GUI.
- Preview cache epoch propagation into image/other caches; invalidate on watcher events;
  explicit cache size caps per content type.

**Verification:**
- Unit/integration tests: malformed archives/large entries (traversal guards,
  decompression bomb limits), hex offsets, encoding cases, PDF fallback paths.
- Manual: archive browse/extract; PDF page rendering in Kitty/Sixel/halfblocks; hex
  viewer on large binary; switching content types leaves no terminal artifacts.

## Milestone 10 — Configuration, Themes, Keymaps & Handler Registry

**Goal:** Users can make kuro theirs without code changes.

**Tasks:**
- Config file support (`~/.config/kuro/config.toml`, `--config <path>`) using
  `serde`/`toml` via `cargo add`; validate and report errors in UI.
- Options: hidden files default, sort mode/direction, tabs/panes layout, preview
  toggles and size caps, cache limits, trash vs permanent delete, editor, terminal
  command handlers, follow-symlinks behavior, mouse on/off.
- Keybinding remap system with action registry; conflict detection; help overlay
  generated from active bindings.
- Theme system: built-in palettes + truecolor/256/16-color fallback; styles for lists,
  previews, status bar, modals, viewers; configurable accent colors.
- Handler registry mapping `FileKind`/extension/MIME/glob to:
  - internal viewer (image/pager/hex/archive/PDF/metadata), or
  - terminal command template executed with TUI suspended (placeholders like
    `{path}`, `{dir}`, `{name}`, `{selected}`; argv array, no shell unless requested).
  - Explicitly reject GUI openers by default; document terminal-only policy.
- Config migration/defaults and first-run config generation (`--write-config`).

**Verification:**
- Unit tests: config parsing/validation, keybinding conflict detection, handler
  resolution precedence.
- Manual: remap keys, switch themes, add a custom terminal handler, invalid config
  shows readable error without breaking startup.

## Milestone 11 — Extensibility, External Terminal Tools & Shell Integration

**Goal:** Easy to extend and composable with the shell, while staying terminal-only.

**Tasks:**
- Stabilize `Previewer` trait; add external-command previewers configured in config
  (text/image output, timeout, cancellation, output size cap).
- Custom actions/commands from config and keybindings; working-directory passed through;
  commands run suspended safely with input pausing/restore.
- CLI improvements: `--help`, `--version`, `--cwd-file`, `--select <path>`,
  `--print-cwd`/`--print-selection` exit modes, optional multiple start args; sensible
  exit codes.
- Shell integration: improved bash/zsh/fish wrappers that handle errors and temp files
  safely; documented `cd` workflow; optional shell completion scripts.
- Optional configurable terminal media/PDF external handlers (e.g. `mpv --vo=tct`,
  `chafa`, `viu`) detected via PATH; never launch GUI variants.
- Keep non-goals explicit: no Lua/WASM engine (Rust trait + config commands instead).

**Verification:**
- Unit tests for command template expansion, previewer timeout/cancel, CLI parsing.
- Manual: external terminal handler applies to selected file and restores TUI; shell
  wrappers change directory on quit; `--select` preselects entry.

## Milestone 12 — Performance, Memory, Security & Reliability Hardening

**Goal:** Trustworthy under real-world load, weird files, and hostile inputs.

**Tasks:**
- Performance benchmarks: 100k-entry directory navigation, rapid key repeat preview
  cancellation, image decode/resize latency, syntax highlight CPU, memory RSS ceilings.
- Ensure all workers use generation cancellation, coalescing, bounded channels, and
  clean shutdown; no detached unbounded queues.
- Security: archive extraction traversal/symlink guards, decompression/image/PDF size
  limits, no shell interpolation in handler templates, safe temp files, trash
  collisions, permission-denied handling, no following symlinks unexpectedly during
  recursive delete.
- Filesystem edge cases: broken symlinks, symlink loops, read-only media, sparse files,
  unicode/invalid-UTF-8 names, names with newlines, max path lengths, case-insensitive
  collisions, same-name copy/move, cross-device fallback.
- Terminal edge cases: very small terminals, rapid resizes, tmux/screen passthrough
  off, terminals without DSR/graphics, TERM=dumb behavior; verify restore on panic and
  signals.
- Idle CPU measurement and memory cap verification in a repeatable script.

**Verification:**
- Benchmarks recorded with thresholds; valgrind/massif or `/proc` RSS checks for cache
  bounds; adversarial tests for traversal/bombs; manual matrix across kitty/tmux/plain
  xterm-like terminals.

## Milestone 13 — Test Infrastructure, QA & CI

**Goal:** Confidence that every milestone stays green.

**Tasks:**
- Shared test utilities: fixture builders, temp dirs, fake previewers, deterministic
  worker gates.
- UI snapshot tests using `ratatui` `TestBackend` for layout, modals, viewers, status
  bar, narrow/wide terminals.
- PTY test harness (Rust or Python) for real binary: launch, send keys, assert exit
  codes, screen contents; tmux integration tests for startup latency, image protocol
  fallback, editor round-trip, resize, signal restore.
- Property tests for sorting/filtering/path handling where useful; fuzz-ish tests for
  malformed image/archive/PDF inputs and config parser.
- GitHub Actions/CI workflow running fmt, clippy `-D warnings`, tests on Linux (and
  macOS if supported), plus a PTY smoke test with `TERM=xterm-256color`.
- Keep manual checklist in docs for features that require real terminals.

**Verification:**
- CI green from clean checkout; PTY suite covers terminal lifecycle and dispatch;
  `cargo test` deterministic (no sleeps where gated channels suffice).

## Milestone 14 — Documentation, Packaging & Release

**Goal:** Ready for daily use and distribution.

**Tasks:**
- README: install, quick start, keybinding cheat sheet, terminal-only behavior,
  shell wrappers, config example, handler examples, FAQ/troubleshooting.
- `--help`/`--version` output, man page or generated docs, `docs/KEYBINDINGS.md`,
  `docs/CONFIG.md`, changelog.
- Packaging: release build profile (LTO/strip optional), `cargo install` instructions,
  optional AUR/deb/homebrew notes; license and contribution guide.
- Final "definition of done" audit against this plan; remove obsolete `xdg-open`/M5
  remnants and update architecture.md.

**Verification:**
- Fresh clone builds and passes all checks; manual smoke test on clean config; docs
  match keybindings/config; shell wrappers work in bash, zsh, and fish.

---

## Cross-Cutting Design Decisions (to confirm before/during M5–M9)

1. **Text opening:** Keep `$EDITOR` as the default editor (terminal), plus internal
   read-only pager fallback. No built-in full editor planned.
2. **PDF rendering:** Prefer embedded/pure-Rust page rasterizer if feasible; otherwise
   optional terminal-safe CLI (`pdftoppm`) with text/metadata fallback. Decide during
   M9 spike.
3. **Media:** Metadata only by default; optional user-configured terminal player command
   (e.g. `mpv --vo=tct`) rather than built-in decoding/playback.
4. **Default delete:** Move to trash by default, permanent delete behind explicit key
   (`Shift+D`) with confirmation.
5. **Tabs/keybindings:** Finalize exact key map in M7/M10; keep Vim-like defaults and
   make everything remappable.
6. **Terminal program policy:** Only commands explicitly configured as handlers or
   `$EDITOR` may suspend the TUI; no automatic GUI openers, no PATH-based GUI fallback.
7. **Existing working-tree code:** Resolved in M5 — the `xdg-open`/`OPENER` external
   path was removed and replaced by terminal-native classification/dispatch; the
   terminal-lifecycle robustness fixes were kept.

## Definition of Done ("Full Terminal File Manager")

- Navigate large/slow directories without UI stalls; search/filter/multi-select/tabs.
- Every common file type opens usefully inside the terminal: text via `$EDITOR`/pager,
  images fullscreen, PDFs pages, archives browsable/extractable, binaries in hex,
  metadata for media; zero automatic GUI launches.
- Complete safe file ops: create, rename, copy, move, trash/permanent delete, batch
  rename, permissions, symlinks, undo/redo, conflict prompts, progress/cancel.
- External changes reflected automatically; terminal state always restored on exit,
  panic, signals, editor/terminal-handler return, and resize.
- Config/themes/keymaps/handlers work; docs cover everything; CI green; idle CPU ~0%;
  memory bounds enforced; benchmarks recorded.
