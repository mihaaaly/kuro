# Roadmap — v0.3.0

This document is the working plan for `v0.3.0`. `v0.2.0` shipped command mode, git
awareness, content search, trash restore, session persistence, and preview/performance
polish (see `CHANGELOG.md`).

The theme of `v0.3.0` is **trust first, then reach**: make destructive operations behave
correctly on every filesystem, harden the build and parsers, pay down the largest
modules, and only then add a small set of navigation and agent-workflow features.

kuro stays a single fast Rust binary with no async runtime, no plugin engine, and no GUI
openers. Non-goals for this release:

- No Lua/Python/shell plugin runtime and no plugin package manager.
- No GUI launchers, desktop openers, or browser integrations.
- No async runtime (`tokio` etc.) and no external daemons.
- No hard dependency on external tools (`zoxide`, `du`, `tmux`); optional integrations
  must degrade to a clear status message.
- No native macOS Finder trash integration (AppleScript/`NSFileManager`); macOS keeps
  the current home-trash behavior.

Milestones are ordered M1 → M8 and grouped into three phases. Each milestone is
independently releasable and must ship with tests and documentation updates. All
specs, code, docs, and commit messages are written in English.

| Phase | Milestones | Goal |
|-------|------------|------|
| A — Trust | M1, M2, M3 | Correct trash semantics, reproducible builds, fuzzed parsers |
| B — Structure | M4 | Smaller modules and stricter lints, no behavior change |
| C — Reach | M5, M6, M7, M8 | Editor bulk rename, directory sizes, bookmarks/frecency, tmux hand-off |

Design defaults (key bindings, config names, limits) are finalized in
[Design decisions](#design-decisions).

---

## M1 — Per-filesystem trash (freedesktop compliance)

### Problem

`default_trash_root()` (`src/fs/trash.rs`) always returns the home trash
(`$XDG_DATA_HOME/Trash`). Trashing a file on another filesystem (USB stick, second
partition, network mount) falls back to copy + delete through
`move_across_devices_noreplace`. That is slow for large trees, can fail for lack of
space in `$HOME`, and violates the
[freedesktop.org Trash spec](https://specifications.freedesktop.org/trash-spec/latest/),
which expects per-mount trash directories. Other file managers will not see or restore
those items correctly.

### Scope (Linux and other non-macOS Unix)

- **Top-directory detection**: new `fs::mounts::topdir(path) -> io::Result<PathBuf>`
  walks up from the item's parent while `st_dev` stays equal, returning the highest
  directory on the same device. Reuse/extract the private `same_device` helper from
  `src/fs/op_worker.rs`. No `/proc/self/mountinfo` parsing is needed for trashing.
- **Trash root selection** for an item on device `D`:
  1. If `D` equals the device of the home trash, use the home trash (current behavior).
  2. Else, if `$topdir/.Trash` exists, is a directory, is **not** a symlink, and has
     the sticky bit set, use `$topdir/.Trash/$uid` (create with `0700` if missing).
  3. Else use `$topdir/.Trash-$uid`, creating it with `0700` if missing; verify owner
     is the current uid and it is not a symlink.
  4. If 2 and 3 fail (read-only mount, permission denied), fall back according to
     `[delete] cross_device_trash`: `"home"` (copy into home trash, today's behavior,
     default) or `"refuse"` (abort with a clear error suggesting `delete_permanent`).
- **`.trashinfo` paths**: per-mount trash entries store `Path=` relative to `$topdir`
  (allowed by the spec, and required for removable media whose mount point changes).
  `parse_trash_info`/`list_trash` currently skip relative paths; they must resolve
  relative `Path=` against the trash root's topdir.
- **Trash view**: `open_trash_view` lists the home trash plus per-mount trash roots of
  currently mounted filesystems. Mount discovery uses `/proc/self/mountinfo` on Linux
  (bounded read, skip pseudo filesystems such as `proc`, `sysfs`, `tmpfs`, `overlay`,
  `cgroup*`) and is skipped elsewhere. Entries show their origin root in a column.
  `MAX_TRASH_LISTINGS` applies across all roots.
- **Undo/redo/journal**: `JournalEntry::Trashed` already stores absolute `trashed` and
  `info` paths and redo derives the root via `info.parent().parent()`;
  `validate_trash_paths` does not pin the root. Verify this works unchanged for
  per-mount roots and add tests; a persisted journal entry whose mount is gone must be
  reported as stale, never silently dropped or re-created.
- **macOS**: unchanged (`~/.Trash`), documented as a known limitation.

### Related correctness fix

- `apply_rename_batch` phase 2 (`src/fs/op_worker.rs`) checks `symlink_metadata(to)`
  and then calls `fs::rename`, leaving a TOCTOU window that can clobber a file created
  between the check and the rename. Switch to `ops::rename_noreplace` and roll back on
  `AlreadyExists`, matching the rest of the operation layer.

### Acceptance

- Unit tests with a fake topdir resolver (inject `dev` lookups) covering: same device,
  `.Trash` with sticky bit, `.Trash` without sticky bit (rejected), `.Trash` symlink
  (rejected), `.Trash-$uid` creation, wrong owner (rejected), read-only fallback in both
  `cross_device_trash` modes.
- Relative `Path=` round trip through `list_trash` and `restore_from_trash`.
- EXDEV test for the home-fallback path (use `KURO_TRASH_DIR` on a different tmpfs when
  available; `#[ignore]` with a manual checklist entry otherwise).
- Batch rename TOCTOU regression test (target created between plan and execution must
  abort and roll back).
- `docs/CONFIG.md`, `docs/MANUAL_CHECKLIST.md` (USB stick scenario), and the man page
  document trash root selection.

---

## M2 — Build and supply-chain hygiene

### Scope

- Declare `rust-version = "1.88"` in `Cargo.toml` (edition 2024 needs 1.85; the code
  uses stable let-chains, which need 1.88). Verify the exact floor with
  `cargo +1.88 check --all-targets` before committing.
- CI: add an `msrv` job (Linux only) running `cargo +<msrv> check --all-targets
  --locked`.
- Add `cargo-deny` with a checked-in `deny.toml`:
  - `advisories`: deny vulnerabilities and unmaintained crates, with explicit,
    commented ignores only.
  - `licenses`: allow-list compatible with MIT distribution (MIT, Apache-2.0,
    BSD-2/3-Clause, ISC, Zlib, Unicode-3.0, …).
  - `bans`: warn on duplicate versions; deny wildcard requirements.
  - `sources`: crates.io only.
- CI: run `cargo deny check` on every push/PR and on a weekly `schedule:` so new
  advisories surface without code changes.
- Release workflow: build with `--locked` (already done) and attach a `SHA256SUMS`
  file to releases; `scripts/install.sh` verifies the checksum when `sha256sum` or
  `shasum` is available.

### Acceptance

- CI green with the new jobs on Linux and macOS.
- `CONTRIBUTING.md` documents MSRV policy (bumps are minor-version changes noted in
  `CHANGELOG.md`) and how to run `cargo deny check` locally.
- `docs/PACKAGING.md` mentions MSRV and checksums.

---

## M3 — Property tests for parsers

`src/property_tests.rs` covers sorting, filtering, path normalization, placeholders,
and no-panic checks for config and archive input. The remaining parsers only have
example-based tests.

### Scope

| Parser | Location | Properties |
|--------|----------|------------|
| `KeyChord::parse` / `Display` | `src/config.rs` | `parse(display(k)) == k` for generated chords; arbitrary input never panics |
| `command::parse` / `complete` | `src/app/command.rs` | never panics; every completion of a command name parses; `:sort` key aliases are case-insensitive |
| `parse_porcelain_status` | `src/fs/git.rs` | never panics on arbitrary bytes; generated well-formed records round-trip (including renames with two NUL fields and non-UTF-8 paths) |
| ripgrep `--vimgrep --null` line parser | `src/fs/content_search.rs` | **extract** the inline parsing in `scan_ripgrep` into `parse_rg_line(&[u8]) -> Option<RawHit>`; round-trip generated lines, including `:` in paths and content |
| `percent_encode_path` / `percent_decode`, `parse_trash_info` | `src/fs/trash.rs` | encode/decode round trip for arbitrary `OsStr` bytes; parser never panics |
| `encode_session` / `parse_session` | `src/session.rs` | round trip within limits; truncated input never panics |
| journal encode / `parse_journal` | `src/fs/journal.rs` | round trip; truncated or bit-flipped input never panics and never yields entries outside validated paths |
| `plan_batch_rename` | `src/fs/rename.rs` | targets are unique, valid names, and never collide with non-source existing names; unchanged names are skipped |
| `parse_hex_query` | `src/preview/hex.rs` | never panics; hex/ASCII queries round trip |

- Keep the 64-case default for CI; allow `PROPTEST_CASES` to raise it locally.
- Any minimized failing case found during this work becomes a regular regression test.

### Acceptance

- All properties pass on CI; `docs/TESTING.md` lists the property suite and how to run
  it with more cases.

---

## M4 — Module split and lint tightening (no behavior change)

### Scope

Split the largest files along existing section boundaries. Public paths used by other
modules are re-exported from the new `mod.rs` so call sites change minimally.

| File (lines) | Target layout |
|--------------|---------------|
| `src/config.rs` (2579) | `src/config/{mod,schema,load,keymap,command,handlers,glob}.rs` |
| `src/app/mod.rs` (1912) | extract `tabs.rs`, `selection.rs`, `input.rs` (key/mouse dispatch), `results.rs` (worker result application), `nav.rs` (load_dir + history) |
| `src/viewer.rs` (1712) | `src/viewer/{mod,search,content_search,trash,image,hex,archive,pdf,pager}.rs` |
| `src/fs/op_worker.rs` (1646) | `src/fs/op_worker/{mod,types,transfer,rename,journal_apply}.rs` |
| `src/app/views.rs` (1472) | split per-view key handlers into `src/app/views/*.rs` |

Lints:

- Add a `[lints.clippy]` table in `Cargo.toml` enabling a curated subset of
  `clippy::pedantic` that is cheap to satisfy and catches real bugs, e.g.
  `redundant_closure_for_method_calls`, `needless_pass_by_value`,
  `map_unwrap_or`, `unnested_or_patterns`, `format_push_string`,
  `cast_possible_truncation`, `cast_sign_loss`, `cast_possible_wrap`.
- Every cast warning is reviewed individually: fix with `try_from`/saturating math, or
  `#[allow]` with a one-line justification. No blanket allows.

### Constraints

- `src/docs_tests.rs` uses relative `include_str!("../…")`; moved modules must keep
  these paths valid (keep `docs_tests.rs` at `src/`).
- Pure moves and lint fixes land in separate commits so `git log --follow` and review
  stay readable.
- Snapshots, PTY, tmux, and perf checks must be unchanged (no snapshot updates allowed
  in this milestone).

### Acceptance

- No file in `src/` above ~1000 lines except test modules.
- `cargo clippy --all-targets -- -D warnings` green with the new lint table.
- `scripts/perf-check.sh` numbers within noise of `docs/BENCHMARKS.md`.

---

## M5 — Bulk rename in `$EDITOR`

The existing batch rename (`B`) covers template and `s/pat/repl/` renames. Arbitrary
per-file edits are easier in a text editor (vidir/`qmv`-style).

### Scope

- New action `bulk_rename_editor` (default key `E`) and command `:rename-editor`.
- Input set: marked entries in the current tab; if nothing is marked, all visible
  entries (respecting filter and hidden-file toggle).
- Write a `0600` temp file in the state/runtime dir with one name per line, in display
  order, and open it through the existing `suspend_and_run` editor path
  (`open::configured_editor`).
- After the editor exits with status 0:
  - Line count must equal input count; otherwise abort with an error, no changes.
  - Unchanged lines are skipped; empty lines are an error (deletion is out of scope).
  - Names containing `/` or NUL, or failing `validate_name`, are errors.
  - Validate with the same rules as `plan_batch_rename` (unique targets, no collision
    with non-source entries; swaps and cycles allowed).
  - Show the existing batch-rename preview modal with the resulting plan; `Enter`
    confirms, `Esc` aborts.
- Execution reuses `OpKind::BatchRename` (two-phase, rollback, single journal entry,
  undo/redo).
- Non-zero editor exit or unchanged file aborts with a status message. The temp file
  is always removed.
- Names containing newlines cannot be represented; such entries are excluded with a
  status warning.

### Acceptance

- Unit tests for the parse/validate step (count mismatch, empty line, duplicates,
  swap, cycle, invalid names, newline-in-name exclusion).
- App test with a fake editor script (`EDITOR=sh -c 'sed -i …'`) through the
  `suspend_and_run` path; undo restores original names.
- tmux test: editor round trip restores the TUI (extend
  `tmux_editor_round_trip_restores_tui`).
- `docs/KEYBINDINGS.md`, help overlay snapshot, man page, README updated.

---

## M6 — Directory sizes

`FileEntry.size` for directories is the inode size; `ops::measure_tree` is synchronous,
uncancellable, and only used for operation progress.

### Scope

- New `fs::dir_size::DirSizeWorker` following the `SearchWorker` pattern (single
  request slot, generation cancellation, bounded result channel, send timeout).
- Toggle action `toggle_dir_sizes` (default key `z`) and `[layout] dir_sizes = false`
  config key for the default.
- When enabled, the worker computes recursive apparent size (sum of `st_size`, not
  following symlinks, hard links counted once per walk by `(dev, ino)`) for directory
  entries in the **current** directory only, nearest-to-selection first.
- Bounds (configurable with sane caps): max 200k entries and 2 s wall-clock per
  directory; on hitting a bound show the partial size with a `+` suffix (e.g. `1.2G+`).
- Stays on one filesystem (does not cross `st_dev`).
- Cache keyed by `(path, mtime)` with an LRU cap; invalidated by watcher events for
  the subtree.
- While computing, the size column shows `…`. Size sort uses computed sizes when
  available and falls back to inode size otherwise; re-sorting as results arrive must
  not move the selection.
- Idle CPU must remain ~0% once all visible sizes are computed or cancelled.

### Acceptance

- Unit tests: nested tree totals, symlink not followed, hard link counted once, bound
  hit yields partial flag, cancellation on directory change.
- App test: toggle, sort by size with computed values, selection stability.
- Perf: add a 100k-file tree row to `docs/BENCHMARKS.md`; idle CPU check unchanged.

---

## M7 — Bookmarks and frecency jumps

### Scope

- **Bookmarks** (vim-style marks for directories):
  - `bookmark_set` (default key `m`) followed by a character `a-z0-9` stores
    the current directory.
  - `bookmark_jump` (default key `'`) followed by a character jumps; `'` then
    `'` returns to the previous directory (history back).
  - Commands: `:bookmark <char> [path]`, `:bookmarks` (list view with delete),
    `:jump <char>`.
  - Stored in `$XDG_STATE_HOME/kuro/bookmarks.toml`, versioned, bounded (36 slots),
    written atomically. Missing directories are reported, never auto-deleted.
- **Frecency**:
  - Every successful `load_dir` records a visit in
    `$XDG_STATE_HOME/kuro/frecency.toml` (opt-in via `[history] frecency = true`,
    default `false`), capped at 1000 entries with zoxide-style aging (rank decay when
    the total exceeds a threshold).
  - `:z <query...>` jumps to the best match (all query tokens must match the path in
    order, last token matching the final component is preferred).
  - `:zi [query]` opens an interactive list view of matching candidates.
  - No dependency on `zoxide`; importing its database is out of scope.
- Paths under `/tmp` and the trash roots are never recorded.

### Acceptance

- Unit tests: bookmark persistence round trip and corruption handling; frecency
  ranking, aging, cap, and matching rules (property test for "best match always
  contains all tokens").
- App tests for set/jump/jump-back and `:z`.
- `docs/CONFIG.md` privacy note (what is stored, where, how to disable/clear).

---

## M8 — Send paths to a tmux pane

The `{paths}` placeholder lets custom actions hand marked files to a command, but every
action suspends the TUI. Agent workflows want to paste paths into the neighbouring pane
without leaving kuro.

### Scope

- New action `send_to_pane` (default key `Alt+s`) and command `:send [target]`.
- Only active when `$TMUX` is set and `tmux` is on `PATH`; otherwise a status error.
- Sends the marked paths (or the selected path when nothing is marked), shell-quoted
  and space-separated, via
  `tmux send-keys -t <target> -l -- <text>` executed **without** suspending the TUI
  (spawned with null stdio, bounded wait, error surfaced in the status line).
- `[tmux] target = "{last}"` (tmux's last active pane); `:send` accepts any tmux
  target syntax.
- `[tmux] path_style = "relative"`: paths relative to the target pane's current
  directory (queried with `tmux display -p -t <target> '#{pane_current_path}'`) when
  possible, absolute otherwise; `"absolute"` always sends absolute paths.
- Never sends `Enter`; the user confirms in the target pane.
- Deferred beyond `v0.3.0`: generic `background = true` on `[[actions]]` (keeps M8
  focused and avoids background command stdout/lifecycle complexity).

### Acceptance

- Unit tests for quoting and relative-path computation.
- tmux integration test: two panes, send marked paths, assert the target pane's input
  line via `capture-pane`, and assert no `Enter` was sent.
- Docs: KEYBINDINGS, CONFIG (`[tmux]`), README agent-workflow section, man page.

---

## Design decisions

Locked choices for `v0.3.0`:

1. **M1**: `[delete] cross_device_trash = "home"` by default (`"home"` | `"refuse"`).
   Keeps backward compatibility on read-only/restricted mounts while offering an
   explicit opt-out from cross-device copies.
2. **M5**: key `E`, command `:rename-editor`; empty mark set targets all visible
   entries (matching `vidir`/`qmv` ergonomics; confirmation modal + undo keep it safe).
3. **M6**: key `z`, `[layout] dir_sizes = false`, bounds 200k entries / 2 s per
   directory, and stay on one filesystem (`st_dev`) to avoid stalling on nested mounts.
4. **M7**: keys `m` / `'` (`''` jumps back), `[history] frecency = false` (privacy-first
   opt-in, matching `persist_journal` and `session.restore`), files
   `bookmarks.toml` / `frecency.toml` under `$XDG_STATE_HOME/kuro/`, and `:zi` is in
   scope.
5. **M8**: key `Alt+s`, `[tmux] target = "{last}"`, `[tmux] path_style = "relative"`
   (cleaner for neighbouring coding-agent panes), and generic `background = true`
   actions are deferred past `v0.3.0`.

---

## Release checklist for v0.3.0

1. All milestones complete with tests: `cargo fmt --check`,
   `cargo clippy --all-targets -- -D warnings`, `cargo test`,
   `cargo test --test tmux_integration -- --nocapture --test-threads=1`,
   `cargo deny check`, the MSRV check, and `scripts/perf-check.sh`.
2. Bump `Cargo.toml` to `0.3.0`; add a `[0.3.0]` section to `CHANGELOG.md`
   (added/changed/fixed, including the trash behavior change and MSRV).
3. Refresh `README.md`, `docs/KEYBINDINGS.md`, `docs/CONFIG.md`,
   `docs/MANUAL_CHECKLIST.md`, `docs/BENCHMARKS.md`, `docs/TESTING.md`,
   `docs/PACKAGING.md`, `CONTRIBUTING.md`, and `man/kuro.1`.
4. Tag the release; verify release artifacts, `SHA256SUMS`, and the one-line installer
   against the new tag.
