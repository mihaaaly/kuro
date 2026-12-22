# kuro

A fast, low-resource, extensible CLI/TUI file manager in Rust with asynchronous previews.

Everything `kuro` opens stays in the terminal: there are no GUI launchers or automatic
desktop openers (`xdg-open`, `open`, etc.).

## Terminal-only behavior

`Enter` dispatches by file kind:

- **Directory** — navigate into it.
- **Text/source** — open in `$EDITOR` with managed TUI suspend/restore. If `$EDITOR` is
  unset or empty, an internal read-only pager opens instead (scroll with `j`/`k`,
  `h`/`l` for horizontal scroll, `/` to search, `n`/`N` for matches, `q`/`Esc` to close).
- **Image** (`png`, `jpg`/`jpeg`, `webp`, `gif`) — built-in fullscreen terminal viewer
  with zoom (`+`/`-`), fit (`0`), 100% (`1`), rotate (`r`/`R`), pan (arrows or `hjkl`),
  next/previous image (`n`/`p`), GIF frame stepping (`,`/`.`), EXIF/details overlay
  (`i`), and close (`q`/`Esc`). Decoding and resizing run off the UI thread; EXIF
  orientation is respected and oversized images are rejected.
- **Text** — `$EDITOR`, or the internal pager with search (`/`, `n`/`N`), line-number
  (`#`) and wrap (`w`) toggles; encoding detection handles UTF-8, UTF-16 BOMs and
  Latin-1/CP1252, and tabs expand to 4 spaces. Previews stop at the configured byte cap
  (64 KB by default) with a truncation notice.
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
  bitrate, sample rate/channels, dimensions, common tags); no playback or GUI opener.
- **Special files** (FIFOs, sockets, device nodes) — content previews are skipped;
  entering shows metadata.

External filesystem changes refresh the current and parent listings automatically.

## Configuration

kuro reads `~/.config/kuro/config.toml` by default. Use `--config <path>` to point at
another file, or generate a documented default with:

```bash
kuro --write-config [--config <path>]
```

Invalid config files are reported in the status bar while kuro starts with defaults.
Supported options include:

- `hidden_files`, `follow_symlinks`, `mouse`, `editor`
- `[sort]` key/direction/dirs-first
- `[layout]` initial `tabs` (1–8), `preview` and `parent` pane toggles
- `[preview]` `text_max_bytes` (bounded, default 64 KB), cache entry limits, image and
  PDF cache limits
- `[delete]` `use_trash` (false makes the default delete action permanent)
- `[theme]` `name` (`default`, `light`, `high-contrast`, `solarized`), `depth`
  (`auto`, `truecolor`, `256`, `16`), and `[theme.colors]` role overrides
- `[keybindings]` action-name remaps such as `move_down = ["j", "Down"]` or `help = "F1"`
  (conflicts are rejected; `?` help shows active bindings)
- `[[handlers]]` ordered rules matching `kind`, `extension`, `mime`, and/or `glob` to
  either an internal viewer (`image`, `pager`, `hex`, `archive`, `pdf`, `metadata`,
  `editor`) or a terminal command template:
  - `command = ["tool", "{path}"]` runs argv directly without a shell
  - `command = "tool {path}"` with `shell = true` runs `sh -c` (values are shell-quoted)
  - placeholders: `{path}`, `{dir}`, `{name}`, `{selected}`
  - GUI openers (`xdg-open`, `open`, `gio open`, browsers, image viewers, etc.) are
    rejected at validation time; kuro stays terminal-only.
- `[[actions]]` custom commands bound to keys (or to `[keybindings]` by action name):
  `name`, optional `description`/`keys`, `command` (argv array or `shell = true` string).
  Placeholders resolve against the selected entry, marks, and current directory; the
  command runs suspended with the TUI restored afterwards and inherits the current
  working directory.
- `[[previewers]]` external-command previewers matched by `kind`, `extension`, `mime`
  and/or `glob` with `command`, `output = "text" | "image"`, `timeout_ms` (50–30000,
  default 2000), and `max_bytes` (default 64 KB text / 4 MB image, max 16 MB). Commands
  run on the preview worker with bounded output and cooperative cancellation; image
  output is decoded through the same bomb limits as built-in images.
- `[external.media]`, `[external.image]`, `[external.pdf]` optional terminal-safe
  external openers (for example `mpv --vo=tct` or `chafa`). A tool is only used when
  its program is found on `PATH`; otherwise kuro falls back to its built-in viewer.
  GUI variants (including `mpv` without a terminal `--vo=…`) are rejected.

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
runtime/terminal errors.

## Performance, memory and hardening

kuro keeps the UI responsive with generation-cancelled background workers and bounded
channels/caches: text previews read at most 64 KB (configurable), binary sniffing scans
8 KB, directory/text LRUs hold ≤ 32 entries, decoded images ≤ 8, and archive/image/PDF
extraction and decode paths enforce explicit byte, entry, pixel and time limits.
Overwrite-free moves and trash use atomic no-replace renames where supported, archive
extraction cleans up partial output and rejects traversal/symlink escapes, and external
previewer processes are killed as a process group on timeout or cancellation.

Terminal probing is skipped for non-TTY stdout, `TERM=dumb`/unknown, and tmux/screen
sessions (immediate halfblocks fallback, no startup wait); `TERM=dumb` exits with a
clear error instead of emitting control sequences. Panic and signal handlers restore
the terminal, and tiny terminals down to 0×0 render without panics.

Run the repeatable benchmark, idle-CPU and RSS check with:

```bash
scripts/perf-check.sh
```

Thresholds and recorded results are in [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md).

## Navigation and file keys

- `j`/`k` or arrows: move selection; `h`/`l` or arrows: parent / enter
- `g`/`G`: first / last; `.`: toggle hidden files
- `a`: new file (end with `/` for a directory); `r`: rename
- `y` / `d`: copy / move clipboard; `p`: paste (works on marks; destination
  conflicts prompt with `s` skip, `o` overwrite, `r` rename, `S`/`O`/`R` for
  all)
- `c`: duplicate selected/marked entries with unique names
- `D`: move to trash (freedesktop trash on Linux, `~/.Trash` on macOS);
  `Shift+D`: permanent delete with explicit confirmation
- `u` / `U`: undo / redo the operation journal (create, rename, copy, move,
  trash, duplicate, chmod, symlink, batch rename); `Esc` cancels an active
  operation from the progress bar
- `B`: batch rename marked entries with live preview
  (`{name}`/`{stem}`/`{ext}`/`{n}` templates or `s/regex/replacement/`)
- `P`: view/change permissions (octal chmod); `L`: create symlink;
  `T`: touch selected entry
- `Y` / `Alt+Y`: copy path / filename to the terminal clipboard via OSC 52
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
  off by default, or start with `KURO_MOUSE=1`
- `x`: open selected file in the hex viewer
- `?`: keybinding help overlay
- In the archive browser: `Enter`/`l` open dir, `h`/`Backspace` up, `e` extract
  selection to the current directory
- In the PDF viewer: `n`/`p` (or arrows/PageUp/PageDown) change pages; zoom/rotate/pan
  match the image viewer; `j`/`k` scroll text fallback
- `Ctrl+D` / `Ctrl+U`: scroll preview; `q` or `Ctrl+C`: quit

## Shell integration

Source the wrapper for your shell from `contrib/` to make `kuro` change the shell's
working directory on exit (using `--cwd-file` with safe temp files and cleanup), and to
install completions:

- bash: `source /path/to/contrib/kuro.bash`
- zsh: `source /path/to/contrib/kuro.zsh`
- fish: `source /path/to/contrib/kuro.fish`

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
