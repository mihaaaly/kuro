# Release Audit (Milestone 14)

Final audit against the plan's Definition of Done and the M14 task list.

## Definition of Done

| Requirement | Evidence |
|-------------|----------|
| Navigate large/slow directories without UI stalls; search/filter/multi-select/tabs. | Generation-cancelled directory/search workers with bounded channels; 100k-entry benchmark thresholds in `src/perf_tests.rs` and `docs/BENCHMARKS.md`; UI snapshot and PTY tests cover filter/search/marks/tabs. |
| Every common file type opens usefully inside the terminal: text via `$EDITOR`/pager, images fullscreen, PDFs pages, archives browsable/extractable, binaries in hex, metadata for media; zero automatic GUI launches. | `src/open.rs` classification/dispatch, viewers in `src/viewer.rs`/`src/ui/viewer.rs`, archive/PDF/hex/media previewers; GUI opener command rejection in `src/config.rs`; manual matrix in `docs/MANUAL_CHECKLIST.md`. |
| Complete safe file operations: create, rename, copy, move, trash/permanent delete, batch rename, permissions, symlinks, undo/redo, conflict prompts, progress/cancel. | `src/fs/op_worker.rs`, `src/fs/ops.rs`, `src/fs/trash.rs`, `src/fs/rename.rs`, and integration tests in `src/app.rs`/`tests/`; operations docs in `README.md`. |
| External changes reflected automatically; terminal state always restored on exit, panic, signals, editor/terminal-handler return, and resize. | Debounced `notify` watcher (`src/fs/watcher.rs`); `src/terminal.rs` suspend/resume and panic/signal hooks; PTY/tmux integration tests (`tests/pty_smoke.rs`, `tests/tmux_integration.rs`). |
| Config/themes/keymaps/handlers work; docs cover everything; CI green; idle CPU ~0%; memory bounds enforced; benchmarks recorded. | `src/config.rs`, `src/ui/theme.rs`, `src/ui/help.rs`; `docs/CONFIG.md`, `docs/KEYBINDINGS.md`, `man/kuro.1`, `README.md`, `CONTRIBUTING.md`, `CHANGELOG.md`; docs consistency tests in `src/docs_tests.rs`; `.github/workflows/ci.yml`; `scripts/perf-check.sh` and `docs/BENCHMARKS.md`. |

## Milestone 14 tasks

- [x] README covers install, quick start, keybinding cheat sheet, terminal-only behavior,
  shell wrappers, config example, handler examples, FAQ/troubleshooting.
- [x] `--help`/`--version` match CLI parser; man page added at `man/kuro.1`; full
  `docs/KEYBINDINGS.md` and `docs/CONFIG.md`; `CHANGELOG.md`.
- [x] Release profile (`lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`),
  `cargo install` instructions, packaging notes in `docs/PACKAGING.md` (tarball,
  AUR/deb/Homebrew skeletons), `LICENSE` (MIT), and `CONTRIBUTING.md`.
- [x] Definition of Done audit recorded here; obsolete M5 external-opener path removed
  (remaining `xdg-open`/`open` references are policy rejections and their tests);
  `architecture.md` updated with the implemented viewers, tests, docs, and layout.
- [x] Docs consistency tests verify every CLI flag, browse action/default key and
  description, config section/field/theme/role/env var, all TOML examples parse, and
  local documentation links resolve.
- [x] Shell wrapper regression script `scripts/test-shell-wrappers.sh` runs the
  `cd`-on-exit wrappers and completion loading for bash, zsh, and fish (skipping
  shells not installed); wired into CI on Linux.

## Verification runs for this release

- `cargo fmt --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test`
- `TERM=xterm-256color cargo test --test pty_smoke -- --nocapture`
- `cargo test --test tmux_integration -- --nocapture --test-threads=1`
- `bash scripts/test-shell-wrappers.sh`
- Clean-config smoke test (`HOME`/`XDG_CONFIG_HOME` in a temp dir):
  `kuro --help`, `kuro --version`, `kuro --write-config`, and launch under tmux
  with the generated config.
- `groff -man -Tutf8 man/kuro.1` renders without errors.
