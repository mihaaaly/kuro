# Configuration

kuro reads `~/.config/kuro/config.toml` (or
`$XDG_CONFIG_HOME/kuro/config.toml` when `XDG_CONFIG_HOME` is set). Use
`--config <path>` to load another file, and generate a documented starter file with:

```bash
kuro --write-config
kuro --write-config --config ./kuro.toml
```

`--write-config` never overwrites an existing file. If a config file is missing at the
default location, kuro uses built-in defaults. If parsing or validation fails (including
a missing file given explicitly with `--config`), kuro starts with defaults and shows a
readable `config: …` error in the status bar. Unknown fields are rejected so typos are
caught.

The current schema is `version = 2`. Version 1 configuration files remain accepted:
keys introduced in version 2 (`[git]`, `[search]`, `[history]`, and `[session]`) fall back to
their defaults, and `kuro --write-config` generates a version 2 template.

## Complete example

```toml
version = 2
hidden_files = false
follow_symlinks = true
mouse = false                 # omit to fall back to KURO_MOUSE=1
editor = "vim"                # optional; overrides $EDITOR

[sort]
key = "name"                  # name | size | mtime | extension
reverse = false
dirs_first = true

[layout]
tabs = 1                      # 1-8
preview = true
parent = true
dir_sizes = false             # compute recursive apparent directory sizes (toggle with z)

[preview]
text_max_bytes = 65536        # 1-8388608 (default 64 KiB)
cache_entries = 32            # 1-256
image_cache_entries = 8       # 1-64
pdf_cache_pages = 4           # 1-32

[delete]
use_trash = true              # false makes the default delete key permanent
cross_device_trash = "home"   # home | refuse when per-mount trash cannot be created

[git]
show_status = false           # git status badges next to entries
# diff_preview = false        # allow Alt+g to toggle a diff preview

[search]
engine = "builtin"            # builtin | ripgrep
regex = false                 # treat queries as regex (or prefix with re:)
max_hits = 1000
max_file_bytes = 1048576
max_files = 20000

[history]
persist_journal = false       # persist undo journal across runs
frecency = false              # record visited directories for :z / :zi jumps

[session]
restore = false               # restore tabs/history/sort/theme/commands on startup

[tmux]
target = "{last}"             # default tmux pane target for Alt+s / :send
path_style = "relative"       # relative | absolute

[theme]
name = "default"              # default/dark | light | high-contrast | solarized
depth = "auto"                # auto | truecolor | 256 | 16

[theme.colors]
# Optional per-role overrides; use #rgb, #rrggbb, or ANSI color names.
# accent = "#89b4fa"
# directory = "blue"

[keybindings]
# Each value is one chord or an array; an override replaces that action's defaults.
move_down = ["j", "Down"]
help = "F1"

[[handlers]]
# First matching rule wins. Use either `viewer` or `command`.
glob = "*.log"
viewer = "pager"

[[handlers]]
extension = "mp3"
command = ["mpv", "--vo=tct", "{path}"]

[[actions]]
name = "git-status"
description = "git status in current directory"
keys = ["F2"]
command = ["git", "-C", "{dir}", "status"]

[[previewers]]
extension = "org"
command = ["head", "-n", "40", "{path}"]
output = "text"
timeout_ms = 2000
max_bytes = 65536

[external.media]
command = ["mpv", "--vo=tct", "{path}"]
```

## Top-level options

| Key | Type | Default | Meaning |
|-----|------|---------|---------|
| `version` | integer | `2` | Config schema version; `1` and `2` are accepted (missing v2 keys use defaults). |
| `hidden_files` | bool | `false` | Show dotfiles on startup. Toggle at runtime with `.`. |
| `follow_symlinks` | bool | `true` | Follow symlinked directories while navigating; cycles are still guarded. |
| `mouse` | bool or omitted | unset | Enable mouse capture at startup. When omitted, `KURO_MOUSE=1`/`true`/`yes`/`on` enables it. |
| `editor` | string or omitted | `$EDITOR` | Terminal editor command for text files. Must not be blank. If neither this nor `$EDITOR` is set, text opens in the read-only pager. |
| `sort.key` | string | `"name"` | `name`, `size`, `mtime` (`modified`), or `extension` (`ext`). |
| `sort.reverse` | bool | `false` | Reverse the sort order. |
| `sort.dirs_first` | bool | `true` | List directories before files. |
| `layout.tabs` | integer | `1` | Number of tabs opened at startup, `1`–`8`. |
| `layout.preview` | bool | `true` | Show the preview pane when the terminal is wide enough. |
| `layout.parent` | bool | `true` | Show the parent column when the terminal is wide enough. |
| `preview.text_max_bytes` | integer | `65536` | Text preview/pager cap, `1`–`8388608` bytes. |
| `preview.cache_entries` | integer | `32` | Text/directory LRU capacity, `1`–`256`. |
| `preview.image_cache_entries` | integer | `8` | Decoded image/GIF cache capacity, `1`–`64`. |
| `preview.pdf_cache_pages` | integer | `4` | Rendered PDF page cache capacity, `1`–`32`. |
| `delete.use_trash` | bool | `true` | `false` makes the default delete action ask for permanent deletion. `Alt+d` is always permanent. |
| `delete.cross_device_trash` | string | `"home"` | Fallback when a per-mount trash directory cannot be created (e.g. read-only mount): `home` (copy into home trash) or `refuse` (abort and suggest permanent delete). |
| `git.show_status` | bool | `false` | Show compact git status badges (`M`, `A`, `?`, `!`) next to entries. Refreshed only on directory loads and filesystem events; ignored entries are omitted and non-repositories are a no-op. |
| `git.diff_preview` | bool | `false` | Enable diff preview for files modified in git. Toggle it at runtime with `toggle_diff` (default `Alt+g`). |
| `search.engine` | string | `"builtin"` | Content-search backend: `builtin` (default) or `ripgrep` (`rg` on `PATH`); falls back to builtin when `rg` is unavailable. |
| `search.regex` | bool | `false` | Treat content-search queries as regular expressions by default. Queries prefixed with `re:` always use regex. |
| `search.max_hits` | integer | `1000` | Maximum hits returned by one content search (`1`–`100000`). |
| `search.max_file_bytes` | integer | `1048576` | Maximum bytes read from a single file during content search (`1`–`67108864`). |
| `search.max_files` | integer | `20000` | Maximum files inspected by one content search (`1`–`1000000`). |
| `history.persist_journal` | bool | `false` | Persist the undo journal to `$XDG_STATE_HOME/kuro/journal` (fallback `~/.local/state/kuro/journal`). The file is bounded by operation count/entries/size, validated on load, and replayed through normal conflict checks. |
| `session.restore` | bool | `false` | Restore tabs, selection, sort, navigation history, theme override, and command history from the saved session on startup. Equivalent to `--restore`. |

## Content search

Pressing `g` (action `content_search`) prompts for a recursive content search starting
in the current directory. Matching is case-insensitive plain text by default; prefix
the query with `re:` or set `search.regex = true` to use a regular expression. The
built-in walker skips `.git`, honors the tab's hidden-file toggle, skips symlinks and
binary files, and applies `max_hits`, `max_file_bytes`, and `max_files` bounds while
streaming progress updates. Setting `search.engine = "ripgrep"` runs `rg` when it is
available on `PATH` using the same result model and falls back to the built-in walker
otherwise. Results open at the matched line with `Enter`; `Space` marks hit files for
batch operations.

## Trash view and per-filesystem trash

On Linux and other non-macOS Unix systems, kuro follows the freedesktop.org Trash
specification when selecting a trash root for each item:

1. Items on the same filesystem (`st_dev`) as the home trash
   (`$XDG_DATA_HOME/Trash`, or `KURO_TRASH_DIR` when set) use the home trash.
2. Items on another filesystem use `$topdir/.Trash/$uid` when `$topdir/.Trash` exists
   as a real directory with the sticky bit set, or `$topdir/.Trash-$uid` otherwise
   (created with mode `0700`, owned by the current user, never following symlinks).
   Per-mount `.trashinfo` files store `Path=` relative to `$topdir`.
3. If neither per-mount trash directory can be used (for example on a read-only or
   restricted mount), `[delete] cross_device_trash` controls the fallback: `"home"`
   (default) copies into the home trash, while `"refuse"` aborts with an error
   suggesting `delete_permanent`.

On macOS, kuro always uses `~/.Trash` (native Finder trash integration is out of
scope).

Run `:trash list` to open the trash view. On Linux it lists valid entries across the
home trash and existing per-mount trash roots on mounted non-pseudo filesystems,
newest deletion date first, with each entry's original path, deletion timestamp, and
origin trash root. `Enter` restores the selected entry; when the original path exists
again, the normal conflict modal offers skip, rename to a unique restored name, or
overwrite. `r` refreshes the listing and `Esc`/`q` closes the view. The state
directory honors `XDG_STATE_HOME` (falling back to `~/.local/state`), and
`KURO_TRASH_DIR` overrides the home trash root.

## Session persistence

On a normal exit kuro saves a bounded session snapshot to
`$XDG_STATE_HOME/kuro/session.toml` (falling back to
`~/.local/state/kuro/session.toml`). It records each tab's directory, selected
entry, navigation back/forward history, the active tab, sort configuration, any
runtime theme override, and command history. Marked sets, the clipboard, filters,
and open viewers are never persisted.

Restore the snapshot on the next launch with `kuro --restore` or by setting
`[session] restore = true`. Tabs whose directories no longer exist are skipped,
and malformed or oversize session files are rejected safely while kuro starts
normally (the error is shown in the status bar).

## Themes

`theme.name` selects a built-in palette: `default` (alias `dark`), `light`,
`high-contrast`, or `solarized` (alias `solarized-dark`).

`theme.depth` controls RGB color resolution: `auto` (detect from `COLORTERM`/`TERM`),
`truecolor` (aliases `24bit`, `24-bit`, `rgb`), `256` (aliases `256color`,
`256-color`), or `16` (aliases `16color`, `16-color`, `ansi`, `ansi16`).

`[theme.colors]` overrides individual roles. Accepted roles:

`accent`, `directory`, `mark`, `match`, `error`, `warning`, `success`, `muted`,
`border`, `status_fg`, `status_bg`, `tab_active_fg`, `tab_active_bg`, `on_accent`.

Colors accept `#rgb`, `#rrggbb`, or these ANSI names: `reset`/`default`, `black`,
`red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `gray`/`grey`,
`darkgray`/`dark_gray`/`darkgrey`/`dark_grey`, `lightred`/`light_red`,
`lightgreen`/`light_green`, `lightyellow`/`light_yellow`, `lightblue`/`light_blue`,
`lightmagenta`/`light_magenta`, `lightcyan`/`light_cyan`, and `white`.

```toml
[theme]
name = "solarized"
depth = "256"

[theme.colors]
accent = "#89b4fa"
directory = "lightcyan"
error = "lightred"
```

## Keybindings

`[keybindings]` maps a browse action name to one chord string or an array of chords.
The full default keymap, chord syntax, aliases, and viewer-specific keys are documented
in [`KEYBINDINGS.md`](KEYBINDINGS.md).

```toml
[keybindings]
move_down = ["j", "Down"]
help = "F1"
toggle_hidden = [".", "H"]
```

Built-in action names are:

`quit`, `cancel`, `move_down`, `move_up`, `parent`, `enter`, `history_back`,
`history_forward`, `first`, `last`, `toggle_hidden`, `new_entry`, `rename`, `copy`,
`copy_names`, `cut`, `paste`, `duplicate`, `trash`, `delete_permanent`, `undo`,
`redo`, `batch_rename`, `bulk_rename_editor`, `permissions`, `symlink`, `touch`, `copy_path`, `send_to_pane`, `filter`,
`next_match`, `previous_match`, `search`, `content_search`, `hex_view`, `help`, `command`, `jump_home`,
`jump_root`, `bookmark_set`, `bookmark_jump`, `toggle_diff`, `new_tab`, `close_tab`, `next_tab`, `previous_tab`, `sort_key`, `sort_reverse`,
`sort_dirs_first`, `toggle_mark`, `range_select`, `mark_all`, `invert_marks`,
`clear_marks`, `toggle_mouse`, `preview_scroll_down`, `preview_scroll_up`,
`preview_page_next`, `preview_page_previous`.

Validation rejects unknown action names, empty key lists, and any chord bound to two
different actions (`keybinding conflict: …`). The `?` overlay renders the active
bindings, including custom actions.

## Handler registry

`[[handlers]]` rules are evaluated in file order and the first matching rule wins. Each
rule needs at least one matcher (`kind`, `extension`, `mime`, or `glob`) and exactly
one action (`viewer` or `command`); all specified matchers on a rule must match.

- `kind`: `dir`, `text`, `image`, `pdf`, `archive`, `audio`, `video`, `binary`,
  `executable`, `special`, or `unsupported`.
- `extension`: one string or array; leading dots are ignored, matching is
  case-insensitive (`"log"` or `["log", ".txt"]`).
- `mime`: one string or array of shell-style glob patterns (`*`, `?`) matched against
  the sniffed MIME type, case-insensitively (for example `"text/*"`).
- `glob`: one string or array of `*`/`?` patterns matched against the entry name, or
  against the full path when the pattern contains `/` (`"*.log"`, `"dir/*.txt"`).
- `viewer`: internal viewer: `image`, `pager` (aliases `text`, `viewer`), `hex`
  (aliases `hexviewer`, `hex_viewer`), `archive` (alias `archive_viewer`), `pdf`
  (alias `pdf_viewer`), `metadata` (alias `info`), or `editor`.
- `command`: argv array or command string. With an argv array values are passed
  directly without a shell. A string requires `shell = true` and runs through `sh -c`
  with placeholder values shell-quoted. `shell = true` is rejected for argv arrays.

Opening precedence for `Enter` on a regular file:

1. First matching `[[handlers]]` rule.
2. `[external.media]`, `[external.image]`, or `[external.pdf]` if configured and its
   program is available on `PATH`.
3. Built-in dispatch by file kind (viewer, `$EDITOR`/pager, executable prompt, or
   metadata overlay).

Placeholders available in `handler`, `action`, `previewer`, and `external.*` commands:

| Placeholder | Value |
|-------------|-------|
| `{path}` | Full path of the selected/target entry. |
| `{dir}` | Parent directory of `{path}` (or the current directory fallback). |
| `{name}` | File name of `{path}`. |
| `{selected}` | Newline-joined marked paths (or the selected path if no marks). In shell templates, each path is shell-quoted and space-joined. |
| `{paths}` | Marked paths (or the selected path if no marks), newline-separated. In shell templates, each item is shell-quoted before joining. |
| `{paths0}` | Path to a private temporary file (`0600`, removed after the command exits) containing the marked paths (or the selected path if no marks) terminated by NUL bytes (`\0`), for tools such as `xargs -0 -a {paths0}`, `xargs -0 < {paths0}`, or `du --files0-from={paths0}`. Shell templates shell-quote the temporary file path. |

Expansion is single-pass: values inserted for a placeholder are never re-expanded,
even if a file name contains `{dir}`, `{paths}`, or `{selected}`.

GUI openers are rejected at validation time, including `xdg-open`, `open`, `gio
open`/`launch`, desktop file managers, browsers, image viewers, and media players.
`mpv` is only accepted with a terminal video output such as `--vo=tct`, `--vo=kitty`,
`--vo=sixel`, `--vo=caca`, or `--vo=aa`.

```toml
[[handlers]]
glob = "*.log"
viewer = "pager"

[[handlers]]
extension = ["mp3", "flac", "ogg"]
command = ["mpv", "--vo=tct", "{path}"]

[[handlers]]
mime = "text/*"
extension = "md"
command = ["sh", "-c", "sed -n '1,80p' \"$1\"", "sh", "{path}"]
```

Note that the last example passes the path as a positional argument rather than
interpolating it into shell text; prefer argv arrays (or `shell = true` with
placeholders) for arbitrary file names.

## Custom actions

`[[actions]]` defines terminal commands bound to keys. Fields:

| Field | Meaning |
|-------|---------|
| `name` | Unique action name (letters, digits, `_` or `-`; normalized to lowercase). Built-in action names are reserved. |
| `description` | Optional text shown in the `?` help overlay. |
| `keys` | Optional chord or array of chords; can also be bound or overridden in `[keybindings]` using the action name. |
| `command` | Required argv array (no shell) or string with `shell = true`. |
| `shell` | Must be `true` for a command string; omitted/`false` for argv arrays. |

Commands run with the current directory as their working directory while the TUI is
suspended, then the terminal is restored and the listing refreshed. Placeholders
resolve against the selected entry, marked entries (`{selected}`), and current
directory.

```toml
[[actions]]
name = "git-status"
description = "git status in current directory"
keys = ["F2"]
command = ["git", "-C", "{dir}", "status"]

[[actions]]
name = "count-lines"
description = "count lines in selected file"
keys = "F3"
command = ["wc", "-l", "{path}"]
```

## External previewers

`[[previewers]]` rules run configured commands on the preview worker thread. Matchers
are the same as handlers (`kind`, `extension`, `mime`, `glob`, at least one required);
rules are tried before built-in previewers. Fields:

| Field | Type | Default | Meaning |
|-------|------|---------|---------|
| `command` / `shell` | array or string / bool | — | Same command rules as handlers. |
| `output` | string | `"text"` | `"text"` or `"image"`. Images are decoded through the same pixel/allocation limits as built-in images. |
| `timeout_ms` | integer | `2000` | Process timeout, `50`–`30000` ms. |
| `max_bytes` | integer | `65536` text / `4194304` image | Output cap, `1`–`16777216` bytes. |

Commands run in their own process group with bounded stdout capture and cooperative
cancellation; timeouts, cancellation, and oversized output terminate the process group
so grandchildren cannot hold the worker open.

```toml
[[previewers]]
kind = "text"
extension = "org"
command = ["head", "-n", "40", "{path}"]
output = "text"
timeout_ms = 2000
max_bytes = 65536

[[previewers]]
kind = "image"
extension = "svg"
command = ["rsvg-convert", "-w", "800", "{path}"]
output = "image"
timeout_ms = 5000
max_bytes = 4194304
```

## Optional external openers

`[external.media]`, `[external.image]`, and `[external.pdf]` configure optional
terminal-safe external handlers for audio/video, images, and PDFs. Each takes
`command` and optional `shell` with the same rules as handlers.

Unlike `[[handlers]]`, these tools are only used when their program is found on `PATH`;
otherwise kuro falls back to its built-in viewer (`mpv` requires a terminal `--vo=…`
value and GUI variants are rejected). Handler rules take precedence over these
sections, which take precedence over built-in dispatch.

```toml
[external.media]
command = ["mpv", "--vo=tct", "{path}"]

[external.image]
command = ["chafa", "{path}"]

[external.pdf]
command = ["pdftoppm", "-png", "-singlefile", "{path}", "/tmp/kuro-pdf"]
```

## Bookmarks & frecency (privacy note)

- **Bookmarks** are written on demand (when you press `m <key>` or run `:bookmark`) to
  `$XDG_STATE_HOME/kuro/bookmarks.toml` (mode `0600`, max 36 slots `a-z`/`0-9`). Delete
  individual entries in `:bookmarks` (`d`) or remove the file to clear them all.
- **Frecency** is **opt-in** (`[history] frecency = false` by default). When enabled,
  visited directory paths, visit scores, and last-access timestamps are stored in
  `$XDG_STATE_HOME/kuro/frecency.toml` (mode `0600`, capped at 1000 entries with
  zoxide-style aging). Paths under `/tmp` and trash roots are never recorded. To disable
  or clear frecency history, set `frecency = false` and remove `frecency.toml`.

## Environment variables

| Variable | Used for |
|----------|----------|
| `EDITOR` | Fallback text editor when `editor` is not configured (terminal editor command). |
| `KURO_MOUSE` | `1`, `true`, `yes`, or `on` enables mouse capture when `mouse` is omitted. |
| `KURO_TRASH_DIR` | Overrides the trash root (primarily for tests/custom trash locations). |
| `XDG_CONFIG_HOME` | Base directory for the default config path (`$XDG_CONFIG_HOME/kuro/config.toml`). |
| `XDG_DATA_HOME` | Base directory for the freedesktop trash on non-macOS (`$XDG_DATA_HOME/Trash`). |
| `HOME` | Default config/trash/`~` expansion base; on macOS trash is `~/.Trash`. |
| `PATH` | Locates optional `pdftoppm`/`pdftotext`/`pdfinfo`, `[external.*]` tools, and handler/previewer programs. |
| `COLORTERM`, `TERM` | Theme color-depth auto-detection and terminal-capability checks (`TERM=dumb` is rejected). |
| `TMUX`, `STY` | Skip terminal graphics probing and use halfblocks immediately inside multiplexers. |
