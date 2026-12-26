# Changelog

All notable changes to `kuro` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
semantic versioning.

## [0.3.0] - 2026-12-27

### Added

- `$EDITOR` bulk rename (`E` / `:rename-editor`): edit marked or visible entry names
  in a `0600` temporary file with strict validation, collision checks, and two-phase
  atomic rename with rollback.
- Recursive apparent directory sizes (`z` / `[layout] dir_sizes`): asynchronous,
  same-device, hardlink-deduplicated, generation-cancelled size calculation with
  entry-count and wall-clock bounds.
- Cross-device per-mount freedesktop trash on Linux (`$topdir/.Trash/$uid` and
  `$topdir/.Trash-$uid`) with symlink/ownership/sticky-bit validation,
  `[delete] cross_device_trash` (`home` or `refuse`), and unified multi-root listing
  and restore in `:trash list`.
- Persistent directory bookmarks (`m` to set `a-z`/`0-9`, `'` to jump or return to
  previous directory, `:bookmark`, `:bookmarks`, `:jump`) stored atomically in
  `$XDG_STATE_HOME/kuro/bookmarks.toml`.
- Opt-in directory frecency (`[history] frecency`, `:z <query...>`, `:zi [query]`)
  with zoxide-style aging, token matching, and `$XDG_STATE_HOME/kuro/frecency.toml`
  persistence.
- Non-suspending tmux pane hand-off (`Alt+s` / `:send [target]`, `[tmux] target` and
  `path_style`) to paste shell-quoted paths directly into a neighbouring pane without
  sending `Enter`.
- Release `SHA256SUMS` generation in `.github/workflows/release.yml` and automatic
  checksum verification in `scripts/install.sh`.
- CI hardening: MSRV (`rust-version = "1.91"`), `cargo-deny` (`deny.toml`) with
  weekly RustSec advisory schedule, and expanded Clippy lints in `Cargo.toml`.

### Changed

- Split large monolithic modules (`src/app/views.rs`, `src/config.rs`,
  `src/fs/op_worker.rs`, `src/viewer.rs`) into focused submodules for maintainability.
- Expanded property tests, snapshot tests, and tmux integration tests covering the
  new workflows.

## [0.2.0] - 2026-12-23

### Added

- Command mode (`:`) with a no-dependency parser, Tab completion, in-memory history,
  and commands for `:cd`/`:path`, `:tabnew`, `:mkdir`, `:touch`, `:sort`, `:filter`,
  `:theme`, `:open`, `:select`, `:root`, `:trash list`, `:shell`, and `:q`/`:quit`.
- Git awareness: optional status badges in listings, project-root jump (`Alt+r` /
  `:root`), diff preview toggle (`Alt+g`), and `{paths}`/`{paths0}` command placeholders.
- Recursive content search on `g` with built-in and optional `ripgrep` engines, regex
  and bounded scan settings under `[search]`, results view, marks, and opening hits at
  line in `$EDITOR` or the pager; filename search remains on `f`.
- Trash view (`:trash list`) for browsing trashed entries and restoring them with
  skip/rename/overwrite conflict handling; bounded local-state journal persistence
  (`[history] persist_journal`) so undo survives restarts.
- Session persistence to `$XDG_STATE_HOME/kuro/session.toml` (tabs, per-tab selection
  and back/forward history, sort, theme override, command history), restored with
  `--restore` or `[session] restore = true`; clipboard and marks are never saved.
- Config schema `version = 2` with documented migration from v1 and complete v2
  `--write-config` output; filesystem watcher burst debounce and persisted-journal
  validation.
- Preview and performance polish: syntax highlighting limited to a 256-line window
  with a bounded LRU cache (64 KB Rust warm highlight < 1 ms), low-priority neighbor
  preview prefetch with stale-generation cancellation, 100k-entry list render
  virtualization check, PDF preview-pane page stepping (`PageDown`/`PageUp`), and
  bounded cached `pdftotext` fallback output.

### Changed

- `first` moved from `g` to `Home` so `g` opens content search; added
  `preview_page_next`/`preview_page_previous` actions.
- Preview, git, search, and operation workers gained bounded caches, debounce, and
  generation cancellation paths; documentation, man page, benchmarks, and tests were
  updated for the new surface.

### Fixed

- Journal restoration now validates current paths safely and avoids resurrecting
  stale entries without conflict checks.
- Watcher debounce coalesces bursts of filesystem events so agent workloads do not
  repeatedly re-queue previews; read-access events remain ignored.

## [0.1.0] - 2026-12-22

First complete terminal-native release.

### Added

- Three-column TUI (parent, current, preview) with Vim-style navigation, hidden-file
  toggle, responsive narrow layouts, tabs, history, incremental directory filter,
  recursive filename search, multi-select marks, sort controls, mouse support, and
  scroll indicators.
- Async filesystem core: generation-cancelled directory, preview, search, operation,
  archive, and watcher workers with bounded channels, coalescing, and clean shutdown;
  no async runtime.
- Preview pane with directory, text/syntax, image (Kitty/Sixel/iTerm2/halfblocks),
  archive, PDF, media metadata, and external-command previewers with bounded caches.
- Terminal-native viewers: fullscreen image viewer (zoom/pan/rotate, EXIF, GIF frame
  stepping), read-only text pager (encoding detection, line numbers, wrap, search,
  configurable truncation cap), seeked hex viewer with byte/string search, archive
  browser with guarded extraction, PDF page viewer via `pdftoppm` with
  `pdftotext`/metadata fallback, and metadata overlays. No GUI openers.
- Complete file operations: create, rename, duplicate, touch, chmod, symlink, copy,
  move, batch operations from marks, conflict resolution (skip/overwrite/rename and
  apply-to-all), worker-threaded progress with cancellation and free-space preflight,
  atomic no-replace moves, freedesktop/macOS trash, permanent delete, undo/redo
  journal, batch rename with live preview, and OSC 52 clipboard copy.
- Configuration (`~/.config/kuro/config.toml`, `--config`, `--write-config`): options
  for hidden files, sorting, layout, preview caps, delete behavior, editor, themes
  with truecolor/256/16-color fallbacks, remappable keybindings with conflict
  detection, ordered handler registry, custom actions, external previewers, and
  PATH-detected terminal-safe media/image/PDF openers.
- Shell integration: `--select`, `--cwd-file`, `--print-cwd`, `--print-selection`,
  multiple start paths as tabs, shell wrappers/completions for bash/zsh/fish, and
  documented exit codes.
- Performance, security, and reliability hardening: archive traversal/symlink/bomb
  guards, image/PDF/previewer limits, single-pass shell-quoted command expansion,
  process-group cleanup, symlink/special-file/edge-case handling, terminal restore on
  panic/signals, tmux/screen/dumb-terminal fallbacks, and repeatable benchmark/CPU/RSS
  checks.
- Test infrastructure: UI snapshots, property/fuzz-ish tests, PTY smoke harness,
  private-socket tmux integration tests, GitHub Actions CI, and a manual real-terminal
  checklist.
- Documentation and packaging: README with install/quick start/FAQ, full keybinding
  and configuration references, man page, packaging notes (cargo install, tarball,
  AUR/deb/Homebrew), license, contribution guide, and release profile with LTO and
  stripped symbols.

### Fixed

- Filesystem watcher now ignores read-access events, preventing endless preview
  refreshes and flicker caused by kuro's own file and directory reads.
