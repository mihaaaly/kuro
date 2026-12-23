# Performance, Memory & Reliability Checks

All checks are repeatable with one command:

```bash
scripts/perf-check.sh
```

The script runs the ignored release benchmarks in `src/perf_tests.rs`
(`cargo test --release -- --ignored --nocapture`) and then launches the real
release binary inside a detached `tmux` session to measure idle CPU ticks and
resident memory from `/proc`, before verifying that `q` exits cleanly.

Thresholds are enforced by assertions in `src/perf_tests.rs` and by the shell
script, so regressions fail the run.

## Recorded results

Environment at recording time:

- Linux 7.3.9-200.fc44.x86_64, Intel Core i7-13650HX
- rustc 1.100.1, `cargo test --release`

| Check | Measured | Threshold |
|-------|----------|-----------|
| 100k-entry directory scan (direct) | ~82–85 ms | 5,000 ms (release), 30,000 ms (debug) |
| 100k-entry directory worker roundtrip | ~84–85 ms | 5,000 ms (release) |
| 100k-entry list render (virtualized, 120×30) | ~0.06 ms/frame (3 ms for 60 frames) | 1,500 ms |
| 500 rapid preview requests + cancel + shutdown | < 1 ms, queue bounded (≤ 8) | 2,000 ms |
| 1080p PNG decode | ~13 ms | 3,000 ms |
| 1080p halfblocks preview encode (80×24) | ~18–22 ms | 3,000 ms |
| 64 KB Rust syntax highlight (warm, cached window) | < 1 ms (cold ~33–34 ms) | 30 ms |
| Content search walk (100 files × 60 lines, built-in, 10 hits) | ~1 ms | 3,000 ms (release), 20,000 ms (debug) |
| Test-process RSS bound check | ~5.5–6.2 MiB | 512 MiB |
| Real binary idle CPU (2 s window after 1.5 s warmup) | 1–2 ticks → 0.5–1.00% | ≤ 2.00% average |
| Real binary RSS (120×30, 20-file dir, halfblocks) | ~9.5 MiB | 256 MiB |

Numbers vary with filesystem (the benchmark directory is created under
`$TMPDIR`, typically tmpfs here), CPU frequency scaling, and toolchain version.

## Adversarial / edge-case test coverage added in M12

- Archive extraction: traversal/absolute/NUL/Windows-drive paths rejected,
  symlink and hardlink entries skipped/rejected, existing destinations and
  destination symlinks never overwritten, duplicate or conflicting entries
  clean up partial output, bounded reads/extraction caps stop bombs.
- Image/PDF/hex/preview caps: dimension, allocation, byte, page-cache and
  frame-count bounds retained and asserted by `verify_memory_bounds_and_rss_ceiling`.
- Shell/handler safety: single-pass placeholder expansion (no re-expansion of
  values containing `{path}`/`{dir}`/etc.), shell-quoted values for hostile file
  names; PDF tool paths are made absolute so leading-dash names are not parsed
  as options.
- External previewer processes run in their own process group; timeout,
  cancellation, overflow, and normal exit kill leftover grandchildren so they
  cannot hold stdout open and stall the preview worker.
- Filesystem operations: overwrite-free moves/trash use atomic
  `renameat2(RENAME_NOREPLACE)` on Linux (with checked fallback); trash
  collisions never clobber existing `files/` or `info/` entries; recursive
  delete never follows directory symlinks; symlink cycles and broken links are
  handled; invalid-UTF-8, newline, ESC, unicode, and overlong names are
  handled without panics or stray temp files; sparse files copy correctly;
  permission-denied directories surface as errors.
- Terminal edge cases: 0×0, 1×1, 2×2, 5×3, 20×4 and normal sizes render every
  browse/help/modal frame without panics, and rendered cells contain no raw
  control characters; `TERM=dumb` exits with a clear error; capability probing
  is skipped for non-TTY stdout, `TERM=dumb`/unknown, and tmux/screen sessions.

## Manual terminal matrix (checked)

- tmux (`TERM=screen-256color` / `tmux-256color`, passthrough off): startup
  skips the graphics probe and falls back to halfblocks without delay; idle CPU
  0.00%; `q` exits and restores the pane.
- Plain xterm-like PTY (`TERM=xterm-256color`): startup, navigation, previews,
  and restore work without DSR replies.
- `TERM=dumb`: `kuro` prints a clear unsupported-terminal error and exits 1
  instead of emitting control sequences or hanging.
