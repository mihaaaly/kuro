# Manual QA Checklist (real terminals)

Automated tests cover layout, PTY lifecycle, tmux sessions, and malformed inputs.
Use this checklist for release smoke testing on real terminal emulators.

## Terminal emulators & graphics protocols

- [ ] Kitty: launch, image preview/inline rendering, fullscreen image viewer zoom/pan/rotate, clean exit (no leftover graphics)
- [ ] WezTerm/Ghostty/iTerm2 (Sixel or Kitty protocol): same image checks
- [ ] Plain xterm-like (`TERM=xterm-256color`, no graphics): halfblock fallback renders images, no escape-sequence garbage
- [ ] tmux with and without passthrough: immediate halfblock fallback, no startup delay, resizing pane redraws cleanly
- [ ] GNU screen: halfblock fallback, clean quit
- [ ] `TERM=dumb`: exits with a clear message and emits no control sequences

## Terminal lifecycle

- [ ] Text file + `$EDITOR`: editor round-trip restores the TUI, no cursor-position (DSR) query hang in tmux/plain PTY
- [ ] Configured terminal command handler and custom action: TUI suspends, command runs, TUI restores with mouse state
- [ ] Executable confirmation then run in terminal; non-zero exit shows status error
- [ ] `SIGINT`/`SIGTERM`: alternate screen left, cursor visible, raw mode disabled
- [ ] Panic (e.g. temporarily injected): terminal restored before panic message
- [ ] Resize while browsing, in image/PDF/hex/archive viewers, and while a modal is open: no artifacts or panics
- [ ] Very small terminals (e.g. 20x5, 5x2, 0x0 reported size): no panic, responsive layout degrades

## Viewers & previews

- [ ] Image viewer: zoom/fit/100%, rotate, pan, next/prev image, GIF frame stepping, EXIF overlay; oversized image rejected cleanly
- [ ] Pager: line numbers, wrap, search `/` + `n`/`N`; UTF-8/UTF-16/Latin-1 text renders; 64 KB truncation notice
- [ ] Hex viewer: paged scroll on large file, offset jumps, byte/text search, cancellation on rapid key repeat
- [ ] Archive browser: virtual dir navigation, text/image entry preview, extraction traversal/symlink guard, existing-destination refusal
- [ ] PDF viewer: `pdftoppm` page rendering zoom/rotate/page navigation; without poppler falls back to `pdftotext` or metadata
- [ ] Audio/video metadata preview; optional configured terminal player runs suspended
- [ ] Directory/text/image/PDF/archive/GIF caches stay bounded under rapid navigation

## File operations & safety

- [ ] Copy/move/delete batch with progress bar and `Esc` cancellation; partial copy cleanup leaves consistent state
- [ ] Conflict modal skip/overwrite/rename and apply-to-all; overwrite uses atomic replace
- [ ] Trash delete + `Shift+D` permanent confirmation; verify `.trashinfo` metadata
- [ ] Undo/redo for create, rename, move, copy, trash, duplicate, chmod, symlink, batch rename
- [ ] Batch rename live preview and invalid regex/template errors
- [ ] Permissions modal, symlink creation, touch, duplicate
- [ ] Read-only directory, broken/cyclic symlinks, FIFO/socket: non-fatal errors, no preview hangs
- [ ] External filesystem change refreshes listing and invalidates preview

## Configuration, keymaps, handlers

- [ ] Invalid config shows readable status error and starts with defaults
- [ ] `--write-config` then edit: themes (`default`, `light`, `high-contrast`, `solarized`), color depths (auto/truecolor/256/16)
- [ ] Remapped keybindings reflected in `?` help; conflicting bindings rejected
- [ ] Handler rule precedence; invalid/GUI opener command rejected
- [ ] External previewer command (text/image), timeout, cancellation
- [ ] Optional `[external.media]`/`[external.pdf]` openers fall back when tool missing

## CLI & shell integration

- [ ] `--help`, `--version`, unknown option exit code 2, runtime error exit code 1
- [ ] `--select <path>` preselects entry; `--print-cwd` / `--print-selection` / `--cwd-file` output after restore
- [ ] Multiple start paths open as tabs
- [ ] Bash, zsh, and fish wrappers change directory on quit and clean up temp files
- [ ] Shell completions load for bash/zsh/fish

## Interaction & performance

- [ ] Marks (`Space`, `V`, `A`, `I`, `C`) and batch copy/move/delete
- [ ] Incremental filter `/` highlights matches, `n`/`N`, `Esc` clears
- [ ] Recursive search `f`: streaming results, `Enter` jump, `Esc` cancel
- [ ] Tabs `t`/`w`/`Tab`, history `[`/`]`
- [ ] Mouse toggle `M`: click, double-click, wheel; keyboard-only default unaffected
- [ ] OSC 52 clipboard copy path/filename (or clear fallback status)
- [ ] `scripts/perf-check.sh`: 100k navigation, rapid key-repeat cancellation, 1080p image, syntax highlight, idle CPU ~0%, RSS bounded

## Docs, packaging and clean-config smoke

- [ ] `man ./man/kuro.1` renders cleanly; `--help`/`--version` match `README.md` and `docs/CONFIG.md`
- [ ] With a throwaway `HOME`/`XDG_CONFIG_HOME`: `kuro --write-config`, start `kuro` using the generated config, quit cleanly
- [ ] Invalid config (bad value/unknown field) shows a readable status-bar error and still starts with defaults
- [ ] `cargo install --path . --locked` produces a working `kuro` binary and `target/release/kuro` is stripped/small
