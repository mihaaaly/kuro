# Roadmap — v0.2.0

This document is the working plan for `v0.2.0`. The theme is **the terminal file
manager that lives next to your coding agents**: still a single fast Rust binary with
no async runtime, no plugin engine, and no GUI openers, but sharper at the workflows
that happen in a tmux pane beside an agent session or in a plain terminal.

Non-goals for this release (these belong to other tools and would dilute kuro's
identity):

- No Lua/Python/shell plugin runtime and no plugin package manager.
- No GUI launchers, desktop openers, or browser integrations.
- No async runtime (`tokio` etc.) and no external daemons.
- No icon-font or theme-framework work beyond the existing TOML themes.

Priorities are ordered M1 → M6. Each milestone is independently releasable and must
ship with tests and documentation updates. All specs, code, docs, and commit messages
are written in English.

---

## M1 — Command mode and command palette

`:` currently only understands `:cd` and `:path` (`App::submit_command` in
`src/app/ops.rs`). Turn it into a small, complete command surface.

### Scope

Commands:

| Command | Behavior |
|---------|----------|
| `:cd <path>`, `:path <path>` | Existing behavior, keep as-is |
| `:tabnew [path]` | Open a new tab at path (or cwd) |
| `:mkdir <name>` | Create a directory in cwd via the operation worker |
| `:touch <name>` | Existing touch operation via the operation worker |
| `:sort <key> [reverse]` | Set sort key (`name`, `size`, `mtime`, `extension`) |
| `:filter <pattern>` | Start the incremental directory filter |
| `:theme <name>` | Switch theme at runtime, reject unknown names |
| `:open <path>` | Navigate to directory or dispatch file open |
| `:select <path>` | Move selection to a path in the current tab |
| `:root` | Jump to detected project root (see M2) |
| `:shell <cmd>` | Run a shell command using the managed suspend/restore path |
| `:q`, `:quit` | Quit |

- Tab completion: command names at the first token, filesystem paths after
  path-taking commands, sort keys/themes for their commands. Inline completion without
  a new dependency (prefix match over a static command table plus directory listing).
- Command history stored in memory (up/Down in the input modal), persisted with the
  session file from M5.
- Unknown command error message lists near matches or the full command table.
- Help text in `?` overlay and `docs/KEYBINDINGS.md` updated for the command surface.

### Implementation notes

- Add a `Command` enum + parser in `src/app/` (e.g. `command.rs`) with pure unit
  tests; keep `submit_command` as the dispatcher.
- Any filesystem mutation goes through `OperationWorker` so undo/redo keeps working.
- `:shell` reuses the same code path as configured custom actions with
  `CommandSpec::Shell`; it must suspend/restore the terminal and never re-expand
  placeholders.

### Acceptance

- Every command has unit tests for parsing and dispatch.
- Snapshot test for the input modal showing completions.
- `docs/KEYBINDINGS.md`, `README.md` (command mode mention), and the `?` overlay
  stay in sync.

---

## M2 — Repo awareness for agent workflows

The main differentiator: kuro understands when it is inside a repository and can hand
paths to whatever is running in the neighbouring pane.

### Scope

- **Git status badges** in the list: modified (`M`), added/staged (`A`), untracked
  (`?`), conflicted (`!`), ignored omitted. Opt-in `[git] show_status = true`,
  suppressed automatically when no `.git` is found, capped and bounded to the visible
  directory + marks. Implement with a small `git status --porcelain=v1 -z` runner when
  `git` is on `PATH` (in a generation-cancelled worker, never on the UI thread) plus a
  no-op fallback when git is missing. No libgit2 dependency.
- **Project root jump**: `:root` and configurable action `jump_root` (default `Alt+r`)
  navigates up to the nearest directory containing `.git`, `Cargo.toml`,
  `package.json`, `pyproject.toml`, or `go.mod`.
- **Diff preview**: when the selected file is modified in git, the preview pane can
  show a compact diff (old → new hunks) instead of the file text, toggled with a
  binding and enabled by `[git] diff_preview = true`. Capped by the existing text
  preview byte limit.
- **Marked paths placeholder**: extend custom action placeholder expansion with
  `{paths}` (newline-separated, shell-quoted per item when the command uses the shell
  form) and `{paths0}` (NUL-separated) so an action can hand the current mark set to
  an agent or any command. Single-pass expansion rules stay intact.

### Implementation notes

- New module `src/fs/git.rs` owning the status runner, root detection, and diff
  formatting; results keyed by directory generation.
- Keybinding additions must be registered in `ActionId`, `docs/KEYBINDINGS.md`, and
  covered by `docs_tests`.
- Placeholder tests must include hostile file names containing spaces, quotes, and
  literal `{paths}`.

### Acceptance

- Unit tests with temporary git repos (skipped gracefully when `git` is unavailable).
- Snapshot test for badges and diff preview.
- Idle CPU stays ~0%: no polling loop; refresh only on fs events or directory loads.
- Property tests for `{paths}` quoting and single-pass expansion.

---

## M3 — Built-in content search

Complement filename search (`f`) with content search.

### Scope

- `g` (configurable action `content_search`) opens a content-search prompt.
- Query syntax supports plain text by default; regex when the built-in engine is
  available (`regex` crate is already a dependency). Interpret queries as regex only
  with a prefix or config toggle to avoid surprises.
- Search strategy: streaming walk with the existing skip rules (skip `.git`, respect
  hidden-file setting, never follow special files), bounded by max file size and
  per-file binary sniffing, cancellable by generation, with progress in the status
  bar.
- Optional faster path: if `[search] engine = "ripgrep"` and `rg` is on `PATH`, run
  it; otherwise use the built-in scanner. Both produce the same result model.
- Results view: list of `path:line:col` hits with a context preview; `Enter` opens the
  file at that line in the editor or pager, `n`/`N` cycle hits, marks can be applied
  to result files for batch operations.

### Implementation notes

- Reuse the generation/coalescing pattern from `src/fs/search.rs` and the preview
  worker; add `src/fs/content_search.rs`.
- Bounded: max hits, max bytes scanned per file, max total files scanned, all
  configurable with sane caps.
- Never block the UI thread; results are streamed in chunks and rendered
  virtualized.

### Acceptance

- Unit tests including binary files, invalid UTF-8, huge files, symlink loops, and
  cancellation.
- PTY/tmux smoke test: search, navigate to a hit, cancel with `Esc`.
- Bench check added to `docs/BENCHMARKS.md`.

---

## M4 — Trust and small missing operations

- **Trash restore**: the undo journal already records `Trashed { original, trashed,
  info }`. Add `:trash list` / a trash view that lists trashed entries and restores
  them with conflict handling (skip/rename/overwrite), reusing the journal entries
  and trash helpers in `src/fs/trash.rs`.
- **Undo journal persistence**: optional `[history] persist_journal = true` writing
  journal ops to the state directory so undo survives restarts; bounded size and
  per-path validation on load (never resurrect entries whose paths changed outside
  kuro without conflict checks).
- **Watcher debounce**: coalesce bursts of filesystem events (agent runs touching many
  files) with a short debounce window so previews aren't re-queued repeatedly; keep
  the existing "ignore read-access events" fix.
- **Config version migration**: introduce `version = 2` only when M1–M3 add new keys,
  with a documented migration path in `docs/CONFIG.md` and `--write-config` output.

### Acceptance

- Trash restore roundtrip tests (including name collisions and cross-device cases where
  supported).
- Journal persistence tests for corruption, stale paths, and bounded growth.
- Watcher debounce test using a synthetic event burst.

---

## M5 — Session persistence

- Save on exit: tabs (cwd, selection, sort config, history back/forward), theme
  override, and command history to `$XDG_STATE_HOME/kuro/session.toml` (fallback
  `~/.local/state/kuro/session.toml`).
- Restore via `--restore` (explicit, no surprise behavior) or `[session] restore =
  true`; missing directories are skipped with a status message.
- Never persist marked sets or clipboard, and cap history length.
- CLI flag `--restore` must be added to `usage_text`, `README.md`, `man/kuro.1`, and
  `CLI_FLAGS` in `src/docs_tests.rs`.

### Acceptance

- Roundtrip and corrupt-session tests; integration test that `--restore` reopens tabs.
- `docs/CONFIG.md` documents the state file path and privacy note.

---

## M6 — Preview and performance polish

- **Faster syntax highlighting**: keep the syntect line highlighter, but cache parsed
  syntax/theme assets across previews, highlight only the visible window + margin, and
  add an LRU for highlighted lines. Target: < 30 ms for the 64 KB Rust benchmark
  (currently ~110 ms warm).
- **Neighbour preview prefetch**: after a preview completes, prefetch the next and
  previous directory entries at low priority in the same worker, cancelling stale
  generations. Must keep queue bounds and idle CPU at ~0%.
- **List virtualization audit**: ensure only visible rows are laid out and drawn for
  100k-entry directories; add a render timing check to `scripts/perf-check.sh`.
- **PDF preview improvements**: page stepping in the preview pane and caching of
  `pdftotext` fallback output; keep all bounds intact.

### Acceptance

- Update `docs/BENCHMARKS.md` with before/after numbers.
- `scripts/perf-check.sh` passes; memory bounds tests still pass.
- No increase in idle CPU ticks in the tmux measurement.

---

## Release checklist for v0.2.0

1. All milestones complete with tests: `cargo fmt --check`,
   `cargo clippy --all-targets -- -D warnings`, `cargo test`, plus
   `cargo test --test tmux_integration -- --nocapture --test-threads=1` and
   `scripts/perf-check.sh`.
2. Update `Cargo.toml` version to `0.2.0`, `CHANGELOG.md` with a `[0.2.0]` section
   summarizing added/changed/fixed items.
3. Refresh `README.md` highlights and the `Why kuro?` section, `docs/KEYBINDINGS.md`,
   `docs/CONFIG.md`, `docs/MANUAL_CHECKLIST.md`, `docs/BENCHMARKS.md`, and
   `man/kuro.1`.
4. Tag the release and let the release workflow publish binaries and notes; verify the
   one-line installer against the new tag.
