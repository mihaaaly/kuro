# Contributing to kuro

Thanks for helping improve `kuro`. It is a terminal-native file manager in Rust:
everything opened stays in the terminal, and there are no GUI launchers or automatic
desktop openers.

## Development setup

Build requirements:

- A stable Rust toolchain meeting the MSRV (`rust-version = "1.91"` in `Cargo.toml`, Rust 2024 edition)
- A C compiler and `make` (used by the bundled compression crates)
- Optional: `cargo-deny` (`cargo install --locked cargo-deny`) to run `cargo deny check` locally
- Optional: `tmux` for integration tests and `scripts/perf-check.sh`
- Optional: `zsh` and `fish` to exercise every shell wrapper locally
- Optional: poppler-utils (`pdftoppm`, `pdftotext`, `pdfinfo`) for PDF rendering and
  text extraction

```bash
cargo build
cargo run -- --help
```

Dependencies must be added with `cargo add <crate>` so the latest compatible version
is recorded in `Cargo.toml`; do not hand-write guessed versions.

## Ground rules

- **Terminal-only:** never spawn GUI apps or automatic desktop openers. External
  commands may only run when explicitly configured as terminal handlers/actions or via
  `$EDITOR`, using managed TUI suspension and restore.
- **No async runtime:** use `std::thread` and `crossbeam-channel`/`mpsc`. Do not add
  `tokio` or another runtime.
- **Never block the UI thread:** file IO, directory reads, decoding, traversal,
  search, operations, archive extraction, and syntax highlighting belong on worker
  threads. Workers use generation cancellation, coalescing, bounded channels, and
  bounded caches.
- **Idle CPU is ~0%:** keep the event loop event-driven; no spin redraws when nothing
  changed.
- **Bounded resources:** text previews default to 64 KB (hard cap enforced by config
  validation), binary sniffing scans 8 KB, LRU caches define explicit caps, and
  image/archive/PDF/previewer paths enforce byte/entry/pixel/time limits.
- **Safety:** archive extraction must reject traversal and symlink escapes; never
  follow special files for previews; recursive delete never follows directory
  symlinks; shell templates get shell-quoted values; single-pass placeholder expansion
  must not re-expand inserted file names.
- **Terminal lifecycle:** always restore raw mode/alternate screen on exit, panic,
  signals, and after editor/external-command suspension. Avoid cursor-position (DSR)
  queries on hot paths and keep the capability probe bounded.

## MSRV policy

`kuro` declares its Minimum Supported Rust Version (`rust-version`) in `Cargo.toml`
(currently **1.91**, enforced on Linux in CI with `cargo check --all-targets --locked`).
MSRV bumps are treated as minor-version changes and noted in `CHANGELOG.md`.

## Checks

Run these before opening a pull request:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo deny check
```

Additional suites:

```bash
cargo test ui_snapshot
cargo test property_tests
cargo test --test pty_smoke -- --nocapture
cargo test --test tmux_integration -- --nocapture --test-threads=1
bash scripts/test-shell-wrappers.sh
scripts/perf-check.sh          # release benchmarks, idle CPU/RSS
```

Real-terminal manual checks that cannot be automated live in
[`docs/MANUAL_CHECKLIST.md`](docs/MANUAL_CHECKLIST.md).

## Tests and documentation

- Add unit tests for pure logic and `tempfile::TempDir` integration tests for
  filesystem behavior.
- Use the shared helpers in `src/test_support.rs` (fixtures, deterministic worker
  gates, fake previewers) and bounded deadlines; avoid sleep-based coordination.
- Snapshot tests use `ratatui` `TestBackend`; regenerate intentionally with
  `UPDATE_SNAPSHOTS=1 cargo test ui_snapshot` and review the diff.
- Keep user-facing docs in sync with behavior: `README.md`, `docs/KEYBINDINGS.md`,
  `docs/CONFIG.md`, `man/kuro.1`, and `CHANGELOG.md`. `src/docs_tests.rs` checks that
  keybinding action names, config options, example TOML blocks, CLI flags, and local
  documentation links stay accurate.

## Submitting changes

1. Keep commits focused and explain the user-visible effect.
2. Include tests for new behavior and bug fixes.
3. Update docs/changelog when keys, config fields, CLI flags, handlers, or viewer
   behavior change.
4. Confirm `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and
   `cargo test` pass.
