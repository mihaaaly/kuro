# kuro

A fast, low-resource, extensible **terminal-native** file manager in Rust with
asynchronous previews and built-in terminal viewers.

Everything `kuro` opens stays in the terminal: there are no GUI launchers or automatic
desktop openers (`xdg-open`, `open`, etc.). Text editing uses your terminal `$EDITOR`;
images, PDFs, archives, binaries, and media metadata open in built-in TUI views.

## Installation

### Requirements

- Stable Rust toolchain with Rust 2024 edition support (`cargo`, `rustc`)
- A C compiler and `make` for the bundled compression crates
- Optional runtime tools: poppler-utils (`pdftoppm`, `pdftotext`, `pdfinfo`) for PDF
  page rendering/text fallback, and terminal tools you explicitly configure (for
  example `mpv --vo=tct` or `chafa`)

### From source

From a checkout of this repository:

```bash
cargo build --release --locked
./target/release/kuro --version

# Install into ~/.cargo/bin
cargo install --path . --locked

# Or copy manually
install -Dm755 target/release/kuro ~/.local/bin/kuro
```

The release profile uses thin LTO, one codegen unit, and stripped symbols. Packaging
layouts and tarball/AUR/deb/Homebrew notes are in
[`docs/PACKAGING.md`](docs/PACKAGING.md). The man page is at
[`man/kuro.1`](man/kuro.1) (`man ./man/kuro.1`).

### Shell wrapper and completions

Source the wrapper for your shell from `contrib/` to make `kuro` change the shell's
working directory on exit (using `--cwd-file` with safe temp files and cleanup), and to
install completions:

- bash: `source /path/to/contrib/kuro.bash`
- zsh: `source /path/to/contrib/kuro.zsh`
- fish: `source /path/to/contrib/kuro.fish`

`bash scripts/test-shell-wrappers.sh` verifies wrappers and completions for every
installed shell.

## Quick start

```bash
kuro                                  # browse the current directory
kuro ~/projects                       # start in a directory
kuro ~/projects src                    # open multiple start paths as tabs
kuro --select src/main.rs .            # preselect an entry
kuro --print-selection                 # print the final selected path on exit
kuro --write-config                    # generate a documented config file
```

Default keys (full keymap, viewer keys, modals, remapping and chord syntax in
[`docs/KEYBINDINGS.md`](docs/KEYBINDINGS.md)):

- `j`/`k` or arrows: move selection; `h`/`l` or arrows: parent / enter
- `g`/`G`: first / last; `.`: toggle hidden files
- `a`: new file (end with `/` for a directory); `r`: rename; `c`: duplicate;
  `T`: touch
- `y` / `d`: copy / cut to file clipboard; `p`: paste (works on marks; conflicts
  prompt with `s` skip, `o` overwrite, `r` rename, `S`/`O`/`R` apply-to-all)
- `D`: move to trash (freedesktop trash on Linux, `~/.Trash` on macOS);
  `Shift+D`: permanent delete with explicit confirmation
- `u` / `U`: undo / redo the operation journal; `Esc` cancels an active operation
- `B`: batch rename marked entries with live preview
  (`{name}`/`{stem}`/`{ext}`/`{n}` templates or `s/regex/replacement/`)
- `P`: view/change permissions (octal chmod); `L`: create symlink
- `Y` / `Alt+y`: copy path / filename to the terminal clipboard via OSC 52
- `Space`: toggle mark; `V`: range-select marks; `A` / `I` / `C`: mark all /
  invert / clear marks; marks are shown in the status bar and batch-aware
  copy/move/delete consume them
- `/`: incremental filter of the current directory with match highlighting;
  `n`/`N`: next/previous match; `Esc` clears the filter
- `f`: recursive filename search with a streaming, cancellable results panel;
  `Enter` jumps to the selected result
- `t` / `w`: open / close tabs; `Tab` / `Shift+Tab`: cycle tabs
- `[` / `]` or `Alt+Left` / `Alt+Right`: back/forward navigation history
- `:`: command mode (`:cd <path>`, `:path <path>`); `~`: jump to home
- `s` / `S` / `o`: cycle sort key (name/size/mtime/extension), toggle reverse,
  toggle directories-first
- `M`: toggle mouse capture (click select, double-click enter, wheel scroll);
  off by default, or start with `KURO_MOUSE=1` / config `mouse = true`
- `x`: open selected file in the hex viewer; `?`: keybinding help overlay
- `Ctrl+D` / `Ctrl+U`: scroll preview; `q` or `Ctrl+C`: quit

## Terminal-only behavior

`Enter` dispatches by file kind. External commands run only when explicitly configured
as terminal handlers or custom actions, or via `$EDITOR`, through a managed
suspend/restore of the TUI.

- **Directory** — navigate into it.
- **Text/source** — open in `$EDITOR` (or config `editor`) with managed TUI
  suspend/restore. If no editor is configured, an internal read-only pager opens
  instead (scroll with `j`/`k`, `h`/`l` for horizontal scroll, `/` to search, `n`/`N`
  for matches, `#` line numbers, `w` wrap, `q`/`Esc` to close). Encoding detection
  handles UTF-8, UTF-16 BOMs and Latin-1/CP1252; tabs expand to 4 spaces; previews stop
  at the configured byte cap (64 KB by default) with a truncation notice.
- **Image** (`png`, `jpg`/`jpeg`, `webp`, `gif`) — built-in fullscreen terminal viewer
  with zoom (`+`/`-`), fit (`0`), 100% (`1`), rotate (`r`/`R`), pan (arrows or `hjkl`),
  next/previous image (`n`/`p`), GIF frame stepping (`,`/`.`), EXIF/details overlay
  (`i`), and close (`q`/`Esc`). Decoding and resizing run off the UI thread; EXIF
  orientation is respected and oversized images are rejected. Kitty, Sixel, iTerm2,
  and halfblock fallback are supported.
- **Executable** — asks for confirmation, then runs in the terminal with the TUI
  suspended.
- **Binary** (or `x` on any regular file) — built-in hex viewer with offset/hex/ASCII
  columns, paged/row navigation, and byte/string search (`/`, `n`). Reads are seeked
  and bounded, so large files never load fully.
- **Archive** (`zip`, `tar`, `tar.gz`/`tgz`, `tar.xz`/`txz`, `tar.zst`/`tzst`,
  single-stream `gz`/`xz`/`zst`) — built-in browser with virtual directories, text/image
  entry previews, and safe extraction to the current directory (`e`). Traversal paths,
  symlinks, existing destinations, and decompression bombs are rejected.
- **PDF** — built-in terminal page viewer using `pdftoppm` when available (page
  navigation, zoom, rotate, pan), with `pdftotext` or metadata fallback when poppler
  tools are missing. Page rendering caches are bounded.
- **Audio / video** — pure-Rust metadata preview/details (container, codecs, duration,
  bitrate, sample rate/channels, dimensions, common tags); no playback or GUI opener by
  default. Optional terminal-safe `[external.media]` commands (for example
  `mpv --vo=tct`) can be configured.
- **Special files** (FIFOs, sockets, device nodes) — content previews are skipped;
  entering shows metadata.

External filesystem changes refresh the current and parent listings automatically.

## Configuration

kuro reads `~/.config/kuro/config.toml` (`$XDG_CONFIG_HOME/kuro/config.toml` when set)
by default. Use `--config <path>` to point at another file, or generate a documented
default with:

```bash
kuro --write-config [--config <path>]
```

Invalid config files are reported in the status bar while kuro starts with defaults;
unknown fields and out-of-range values are rejected. The complete reference, all
defaults/ranges, environment variables, validation rules, and examples are in
[`docs/CONFIG.md`](docs/CONFIG.md). Supported options include:

```toml
version = 1
hidden_files = false
follow_symlinks = true
mouse = false
# editor = "vim"  # overrides $EDITOR

[sort]
key = "name"        # name | size | mtime | extension
reverse = false
dirs_first = true

[layout]
tabs = 1            # 1-8
preview = true
parent = true

[preview]
text_max_bytes = 65536
cache_entries = 32
image_cache_entries = 8
pdf_cache_pages = 4

[delete]
use_trash = true

[theme]
name = "default"    # default/dark | light | high-contrast | solarized
depth = "auto"      # auto | truecolor | 256 | 16

[theme.colors]
# accent = "#89b4fa"
```

Keybindings, handlers, custom actions, and external previewers:

```toml
[keybindings]
move_down = ["j", "Down"]
help = "F1"

# Handler registry: first matching rule wins. Use either `viewer` (internal)
# or `command` (argv array without shell, or string with shell = true).
# Internal viewers: image, pager, hex, archive, pdf, metadata, editor.
# Placeholders: {path}, {dir}, {name}, {selected}.
[[handlers]]
glob = "*.log"
viewer = "pager"

[[handlers]]
extension = ["mp3", "flac", "ogg"]
command = ["mpv", "--vo=tct", "{path}"]

# Custom actions run with the TUI suspended and the current directory as cwd.
[[actions]]
name = "git-status"
description = "git status in current directory"
keys = ["F2"]
command = ["git", "-C", "{dir}", "status"]

# External-command previewers: output = "text" (default) or "image".
[[previewers]]
extension = "org"
command = ["head", "-n", "40", "{path}"]
output = "text"
timeout_ms = 2000
max_bytes = 65536

# Optional terminal-safe external openers (used only when found on PATH).
[external.media]
command = ["mpv", "--vo=tct", "{path}"]
```

Notes:

- Command strings require `shell = true` and run through `sh -c` with placeholder
  values shell-quoted; argv arrays run directly without a shell and are preferred.
- GUI openers (`xdg-open`, `open`, `gio open`, browsers, GUI image viewers, media
  players without a terminal output, etc.) are rejected at validation time, including
  `mpv` without a terminal `--vo=…` such as `--vo=tct`. kuro stays terminal-only.
- Handler rules take precedence over `[external.*]` openers, which take precedence
  over built-in dispatch for that file kind.
- `[[actions]]` names may be bound with `keys` or in `[keybindings]`; built-in action
  names are reserved and conflicts are rejected. `?` shows active bindings.
- External previewers run on the preview worker with bounded output, timeout, and
  cooperative cancellation; image output goes through the same bomb limits as built-in
  images.

## CLI

```text
kuro [OPTIONS] [PATH ...]
  --select <PATH>       Preselect an entry in the first tab
  --cwd-file <PATH>     Write the final working directory to PATH on exit
  --print-cwd           Print the final working directory on exit
  --print-selection     Print the final selected path on exit (if any)
  --config <PATH>       Use an alternate config file
  --write-config        Write the default config and exit
  -h, --help            Print help
  -V, --version         Print version
```

Multiple positional paths open as tabs; a file argument starts in its parent directory
with that file selected. Exit codes: `0` success/help/version, `2` usage errors, `1`
runtime/terminal errors. See [`man/kuro.1`](man/kuro.1) for the full manual page.

## Shell integration

For scripts, `--print-cwd` and `--print-selection` print results to stdout after the
TUI restores, and `--select <path>` preselects an entry on startup:

```bash
kuro --print-selection --select src/main.rs "$PWD"
selected="$(kuro --print-selection)"
```

### Minimal wrapper

```bash
kuro() {
  local tmp rc dir
  tmp=$(mktemp "${TMPDIR:-/tmp}/kuro-cwd.XXXXXX") || return 1
  command kuro --cwd-file "$tmp" "$@"
  rc=$?
  if [ -s "$tmp" ]; then
    dir=$(cat -- "$tmp") && [ -d "$dir" ] && builtin cd -- "$dir"
  fi
  rm -f -- "$tmp"
  return "$rc"
}
```

## Performance, memory and hardening

kuro keeps the UI responsive with generation-cancelled background workers and bounded
channels/caches: text previews read at most 64 KB (configurable, hard cap 8 MiB),
binary sniffing scans 8 KB, directory/text LRUs hold ≤ 32 entries, decoded images ≤ 8,
and archive/image/PDF extraction and decode paths enforce explicit byte, entry, pixel
and time limits. Overwrite-free moves and trash use atomic no-replace renames where
supported, archive extraction cleans up partial output and rejects traversal/symlink
escapes, and external previewer processes are killed as a process group on timeout or
cancellation.

Terminal probing is skipped for non-TTY stdout, `TERM=dumb`/unknown, and tmux/screen
sessions (immediate halfblocks fallback, no startup wait); `TERM=dumb` exits with a
clear error instead of emitting control sequences. Panic and signal handlers restore
the terminal, and tiny terminals down to 0×0 render without panics.

Run the repeatable benchmark, idle-CPU and RSS check with:

```bash
scripts/perf-check.sh
```

Thresholds and recorded results are in [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md).

## Testing and CI

`cargo test` runs unit/integration tests, UI snapshot tests (`ratatui` `TestBackend`),
property/fuzz-ish tests for sorting, filtering, path handling, config parsing, and
malformed media/archives/PDFs, docs consistency tests, plus real-binary PTY and tmux
integration tests. Snapshots live in `tests/snapshots/` (regenerate with
`UPDATE_SNAPSHOTS=1 cargo test ui_snapshot`). CI runs fmt, clippy, tests, a PTY smoke
suite with `TERM=xterm-256color`, tmux integration tests, and shell wrapper tests on
Linux; real-terminal manual checks are in
[`docs/MANUAL_CHECKLIST.md`](docs/MANUAL_CHECKLIST.md). See
[`docs/TESTING.md`](docs/TESTING.md) for the full test layout.

## Documentation

- [`docs/KEYBINDINGS.md`](docs/KEYBINDINGS.md) — complete default keymap, viewer and
  modal keys, chord syntax, remapping and mouse behavior
- [`docs/CONFIG.md`](docs/CONFIG.md) — every option, handler/action/previewer/external
  opener schema, placeholders, validation, examples, and environment variables
- [`man/kuro.1`](man/kuro.1) — manual page
- [`docs/PACKAGING.md`](docs/PACKAGING.md) — build/install layout, tarball, AUR/deb/
  Homebrew notes, release checklist
- [`docs/TESTING.md`](docs/TESTING.md) — test layers, commands, snapshots, PTY harness
- [`docs/MANUAL_CHECKLIST.md`](docs/MANUAL_CHECKLIST.md) — real-terminal smoke checklist
- [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md) — recorded performance and resource checks
- [`docs/RELEASE_AUDIT.md`](docs/RELEASE_AUDIT.md) — Definition of Done audit
- [`CONTRIBUTING.md`](CONTRIBUTING.md) — development setup and contribution rules
- [`CHANGELOG.md`](CHANGELOG.md) — release history
- [`LICENSE`](LICENSE) — MIT license

## FAQ / troubleshooting

**`cd` inside kuro does not change my shell's directory.**
kuro is a child process; source the wrapper from `contrib/` (or use `--cwd-file` /
`--print-cwd` in your own wrapper) to change the shell's directory on exit.

**Why is `kuro` never launching my desktop app for images/PDFs/media?**
By design. kuro is terminal-only and rejects GUI openers in config. Images, PDFs,
archives, and binaries use built-in viewers; text uses `$EDITOR` or the pager. You can
configure terminal-safe commands (for example `mpv --vo=tct`, `chafa`) via
`[external.media]`/`[external.image]`/`[external.pdf]` or `[[handlers]]`.

**Images look blocky instead of high resolution.**
The terminal is using the halfblock fallback. Kitty/Sixel/iTerm2 graphics are chosen
when capability probing succeeds; probing is intentionally skipped inside tmux/screen
(where passthrough is often off) and for non-TTY/dumb terminals. Ensure graphics
passthrough is enabled or run in a graphics-capable terminal outside tmux.

**PDFs show text or metadata instead of pages.**
Page rendering uses poppler-utils' `pdftoppm`; text fallback uses `pdftotext`, then
PDF metadata. Install poppler-utils (or your distribution's equivalent) to enable page
rendering. A configured `[external.pdf]` tool that is missing from `PATH` also falls
back to the built-in viewer.

**No editor opens for text files.**
Set `EDITOR` (for example `export EDITOR=vim`) or `editor = "vim"` in config. With no
editor configured, kuro opens its built-in read-only pager.

**Config error at startup / I expected a different default.**
kuro reports `config: …` in the status bar and starts with defaults. Check
[`docs/CONFIG.md`](docs/CONFIG.md), unknown fields are rejected, and use
`kuro --write-config` (which never overwrites an existing file) for a known-good
starter. Explicit `--config` paths must exist.

**Trash delete fails or goes somewhere unexpected.**
On Linux freedesktop systems the trash root is `$XDG_DATA_HOME/Trash`
(`~/.local/share/Trash` by default); on macOS it is `~/.Trash`. `KURO_TRASH_DIR`
overrides the root. If trashing is unavailable or you prefer permanent deletion, set
`[delete] use_trash = false` or use `Shift+D` (confirmed permanent delete); read-only
directories and permission errors are reported in the status bar.

**Clipboard copy (OSC 52) does not reach my system clipboard.**
Clipboard support depends on the terminal emulator accepting OSC 52 (sometimes enabled
in settings or disabled inside tmux/screen). When unavailable, kuro shows the copied
path in the status bar instead of failing silently.

**A configured terminal command does not run.**
Handler/action/previewer commands must be argv arrays or a string with `shell = true`.
`[external.*]` tools are only used when found on `PATH`; if missing, kuro falls back to
its built-in viewer. For `mpv`, include a terminal video output such as `--vo=tct`.
Config validation rejects GUI openers and `mpv` without a terminal output.

**`kuro` exits immediately saying the terminal is unsupported.**
`TERM=dumb` is rejected instead of emitting control sequences. Run in a real terminal
(or with a sane `TERM=xterm-256color`). Non-TTY stdout and tmux/screen sessions skip
graphics probing and use halfblock previews.

**The build fails in a compression dependency.**
Install a C compiler/make toolchain for the bundled compression crates and ensure
`--locked` builds use the committed `Cargo.lock`. Optional PDF rendering needs
poppler-utils at runtime only.
