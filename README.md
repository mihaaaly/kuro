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
  - GUI openers (`xdg-open`, `open`, `gio open`, browsers, etc.) are rejected at
    validation time; kuro stays terminal-only.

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

Use `--cwd-file <path>` so kuro writes its final working directory on exit, then `cd` to it in your shell.

### bash / zsh

```bash
kuro() {
  local tmp; tmp=$(mktemp)
  command kuro --cwd-file "$tmp" "$@"
  cd "$(cat "$tmp")" && rm -f "$tmp"
}
```

### fish

```fish
function kuro
    set -l tmp (mktemp)
    command kuro --cwd-file $tmp $argv
    cd (cat $tmp); rm -f $tmp
end
```
