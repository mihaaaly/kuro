# Testing & QA

kuro keeps a layered test suite so regressions are caught without needing a human
at a terminal for every change, while real-terminal behavior remains covered by an
explicit manual checklist.

## Layers

| Layer | Location | What it covers |
|-------|----------|----------------|
| Unit & integration tests | inline `#[cfg(test)]` modules in `src/` | Pure logic, filesystem operations with `tempfile`, previews, config, themes, handlers, terminal helpers |
| Shared test utilities | `src/test_support.rs` | `Fixture` builders, deterministic perms/content, app settling, `WorkerGate` deterministic worker gates, `FakePreviewer`, snapshot rendering |
| UI snapshots | `src/ui_snapshot_tests.rs`, `tests/snapshots/` | `ratatui` `TestBackend` layouts (wide/medium/narrow/tabs), status bar indicators, modals, viewers, help, search |
| Property & fuzz-ish tests | `src/property_tests.rs` | Sorting invariants, filter case-insensitivity, lexical path normalization, placeholder shell quoting, config/key-chord/command/git-porcelain/ripgrep/trashinfo/session/journal/batch-rename/hex-query parsers, and malformed image/archive/PDF bytes |
| PTY smoke tests | `tests/common/mod.rs`, `tests/pty_smoke.rs` | Real binary under a pseudoterminal (`TERM=xterm-256color`): startup latency, navigation, exit modes, editor round-trip, resize, signals, halfblock image fallback, no DSR/Kitty escape regressions |
| tmux integration tests | `tests/tmux_integration.rs` | Real binary inside a private tmux server: startup latency, image fallback, editor round-trip, resize, SIGTERM exit |
| Documentation consistency | `src/docs_tests.rs` | CLI flags match `--help`/README/man page; keybinding actions/defaults/descriptions match `docs/KEYBINDINGS.md`; config keys/roles/env vars match `docs/CONFIG.md`; all documented TOML examples parse; local doc links resolve |
| Shell wrappers | `scripts/test-shell-wrappers.sh` | `contrib/kuro.{bash,zsh,fish}` cd-on-exit, exit-code propagation, temp-file cleanup, and completion loading (skips missing shells; CI installs bash/zsh/fish on Linux) |
| Performance & resources | `src/perf_tests.rs`, `scripts/perf-check.sh`, `docs/BENCHMARKS.md` | Release benchmarks with thresholds, idle CPU and RSS checks under tmux |
| Manual checklist | `docs/MANUAL_CHECKLIST.md` | Features that need real terminal emulators (Kitty/Sixel/iTerm2, passthrough, clipboard, shell wrappers) |

## Running

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Focused runs:

```bash
cargo test ui_snapshot
cargo test property_tests
PROPTEST_CASES=512 cargo test property_tests   # raise case count locally (CI uses 64)
cargo test --test pty_smoke -- --nocapture
cargo test --test tmux_integration -- --nocapture --test-threads=1
cargo test docs_tests
bash scripts/test-shell-wrappers.sh
scripts/perf-check.sh
```

tmux integration tests use a private tmux socket per test and skip cleanly when
`tmux` is not installed.

## UI snapshots

Snapshots are plain-text files in `tests/snapshots/`. The test helpers virtualize
fixture paths to `/project` so output is independent of random temp-directory names.
Regenerate snapshots after intentional UI changes and review the diff:

```bash
UPDATE_SNAPSHOTS=1 cargo test ui_snapshot
git diff tests/snapshots
```

A missing snapshot fails the test and prints the command to create it.

## PTY harness

`tests/common/mod.rs` opens a real PTY with `openpty`, sets the window size, spawns
the `kuro` binary with a controlling terminal, pumps output into a `vt100` screen
parser, and exposes helpers for waiting on screen text, sending keys, resizing
(`TIOCSWINSZ` + `SIGWINCH`), signals, and exit status. It also records the raw byte
stream so tests can assert alternate-screen enter/leave sequences and the absence
of DSR cursor queries or Kitty graphics commands in fallback mode.

## Determinism

- No sleeps are used to coordinate internal workers: tests use channel gates
  (`WorkerGate`) and result channels.
- External process/terminal tests use bounded deadlines with clear failure dumps
  of the rendered screen and raw output tail.
- Property tests use fixed seeds/regressions saved by proptest only on failure.

## CI

`.github/workflows/ci.yml` runs on Linux and macOS:

1. `cargo fmt --check`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test`
4. `cargo test --test pty_smoke` with `TERM=xterm-256color`
5. `cargo test --test tmux_integration` on Linux (tmux installed)
