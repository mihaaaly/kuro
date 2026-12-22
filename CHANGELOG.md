# Changelog

All notable changes to `kuro` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
semantic versioning.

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
