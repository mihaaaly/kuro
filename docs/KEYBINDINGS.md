# Keybindings

This is the default keymap for the browse view. The `?` overlay always shows the
active bindings, including your custom remaps and custom actions (see
[`CONFIG.md`](CONFIG.md#keybindings)).

## Browse actions

| Keys | Config action name | Description |
|------|--------------------|-------------|
| `q`, `Ctrl+c` | `quit` | quit |
| `Esc` | `cancel` | cancel filter/marks/clipboard |
| `j`, `Down` | `move_down` | move selection down |
| `k`, `Up` | `move_up` | move selection up |
| `h`, `Left` | `parent` | go to parent directory |
| `l`, `Right`, `Enter` | `enter` | enter directory / open file |
| `[`, `Alt+Left` | `history_back` | history back |
| `]`, `Alt+Right` | `history_forward` | history forward |
| `Home` | `first` | first entry |
| `G` | `last` | last entry |
| `.` | `toggle_hidden` | toggle hidden files |
| `z` | `toggle_dir_sizes` | toggle directory sizes |
| `a` | `new_entry` | new file or directory |
| `r` | `rename` | rename entry |
| `y` | `copy` | copy to file clipboard |
| `Alt+y` | `copy_names` | copy filename to terminal clipboard |
| `d` | `cut` | cut to file clipboard |
| `p` | `paste` | paste clipboard |
| `c` | `duplicate` | duplicate entry |
| `D` | `trash` | delete (trash by default) |
| `Alt+d` | `delete_permanent` | permanent delete |
| `u` | `undo` | undo operation |
| `U` | `redo` | redo operation |
| `B` | `batch_rename` | batch rename marked entries |
| `E` | `bulk_rename_editor` | bulk rename in $EDITOR |
| `P` | `permissions` | change permissions |
| `L` | `symlink` | create symbolic link |
| `T` | `touch` | touch entry |
| `Y` | `copy_path` | copy path to terminal clipboard |
| `Alt+s` | `send_to_pane` | send paths to tmux pane |
| `/` | `filter` | filter current directory |
| `n` | `next_match` | next filter match |
| `N` | `previous_match` | previous filter match |
| `f` | `search` | recursive filename search |
| `g` | `content_search` | recursive content search |
| `x` | `hex_view` | open in hex viewer |
| `?` | `help` | keybinding help |
| `:` | `command` | command mode (:cd, :tabnew, :sort, ...) |
| `~` | `jump_home` | jump to home directory |
| `Alt+r` | `jump_root` | jump to project root |
| `m` | `bookmark_set` | set directory bookmark |
| `'` | `bookmark_jump` | jump to directory bookmark |
| `Alt+g` | `toggle_diff` | toggle git diff preview |
| `t` | `new_tab` | new tab |
| `w` | `close_tab` | close tab |
| `Tab` | `next_tab` | next tab |
| `Shift+Tab` | `previous_tab` | previous tab |
| `s` | `sort_key` | cycle sort key |
| `S` | `sort_reverse` | reverse sort order |
| `o` | `sort_dirs_first` | toggle directories first |
| `Space` | `toggle_mark` | toggle mark |
| `V` | `range_select` | range-select marks |
| `A` | `mark_all` | mark all visible |
| `I` | `invert_marks` | invert marks |
| `C` | `clear_marks` | clear marks |
| `M` | `toggle_mouse` | toggle mouse capture |
| `Ctrl+d` | `preview_scroll_down` | scroll preview down |
| `Ctrl+u` | `preview_scroll_up` | scroll preview up |
| `PageDown` | `preview_page_next` | next preview page |
| `PageUp` | `preview_page_previous` | previous preview page |

Notes:

- `d` and `y` share the internal file clipboard; `D` sends entries to the desktop
  trash (or `~/.Trash` on macOS), and `Alt+d` is the explicit permanent delete.
  Setting `[delete] use_trash = false` makes `D` ask for permanent deletion too.
- `Enter` uses the file-kind dispatch and configured handler registry described in
  [`README.md`](../README.md#terminal-only-behavior). `x` always opens the hex viewer.
- `Y` and `Alt+y` use OSC 52; if the terminal does not accept it, the path is shown in
  the status bar instead.
- `M` toggles mouse capture at runtime. Mouse is off by default unless
  `KURO_MOUSE=1` or `mouse = true` in config.

## Command mode

Press `:` to open the command line.

| Command | Behavior |
|---------|----------|
| `:cd <path>`, `:path <path>` | Navigate to a directory (`:cd` with no path shows the current directory). |
| `:tabnew [path]` | Open a new tab at `path` (or the current directory). |
| `:mkdir <name>` | Create a directory in the current directory. |
| `:touch <name>` | Create or update a file in the current directory. |
| `:sort <name\|size\|mtime\|extension> [reverse]` | Set the sort key, optionally reversing the order. |
| `:filter <pattern>` | Start the incremental directory filter pre-filled with `pattern`. |
| `:theme <name>` | Switch to a built-in theme at runtime (`default`, `dark`, `light`, `high-contrast`, `solarized`). |
| `:open <path>` | Navigate to a directory or open a file with the normal `Enter` dispatch. |
| `:select <path>` | Move the selection to an entry in the current directory. |
| `:root` | Jump to the nearest project root (`.git`, `Cargo.toml`, `package.json`, `pyproject.toml`, or `go.mod`). The `jump_root` action (default `Alt+r`) does the same. |
| `:trash list` | Open the trash view listing trashed entries with restore and conflict handling. |
| `:rename-editor` | Open marked entries (or all visible entries) in `$EDITOR` for bulk renaming with confirmation preview. |
| `:bookmark <char> [path]` | Save `path` (or the current directory) to bookmark slot `a-z` or `0-9`. |
| `:bookmarks` | Open the bookmarks list view (`Enter` to jump, `d` to delete). |
| `:jump <char>` | Jump to bookmark slot `a-z`/`0-9`, or `'` for the previous directory. |
| `:z <query...>` | Jump to the highest-ranked frecency directory matching all query tokens in order. |
| `:zi [query]` | Open the interactive frecency jump list, optionally pre-filtered by `query`. |
| `:send [target]` | Paste marked (or selected) paths into a tmux pane without suspending kuro or sending `Enter`. |
| `:shell <cmd>` | Suspend the TUI and run `cmd` through `sh -c` in the current directory. |
| `:q`, `:quit` | Quit kuro. |

Command input supports `Tab` completion for command names, filesystem paths, sort
keys, `reverse`, `list`, and themes. `Up`/`Down` browse the in-memory command history,
`Ctrl+U` clears the input, and `Esc` cancels. Unknown commands report near matches
or the full command list in the status bar.

### Trash view

Opened with `:trash list`.

| Keys | Action |
|------|--------|
| `j`/`k`, `Down`/`Up` | move selection |
| `g`/`G`, `Home`/`End` | first / last entry |
| `PageDown`/`PageUp` | move 10 entries |
| `Enter` | restore selected entry (conflicts prompt skip/rename/overwrite) |
| `r` | refresh from the trash root |
| `Esc`, `q` | close |

## Viewer and overlay keys

These keys are context-specific and are not remapped through `[keybindings]`.

### Text pager

| Keys | Action |
|------|--------|
| `j`/`k`, `Down`/`Up` | scroll one line |
| `Ctrl+d`/`Ctrl+u`, `PageDown`/`PageUp` | scroll one page |
| `g`/`G`, `Home`/`End` | top / bottom |
| `h`/`l`, `Left`/`Right` | horizontal scroll (8 columns) |
| `0` | reset horizontal scroll |
| `/` | search; `Enter` submit, `Esc` cancel, `Backspace`, `Ctrl+u` clear |
| `n`/`N` | next / previous match |
| `#` | toggle line numbers |
| `w` | toggle wrap |
| `q`, `Esc` | close |

### Image viewer

| Keys | Action |
|------|--------|
| `+`/`-` (`=`/`_` also work) | zoom in / out |
| `0` / `1` | fit / 100% |
| `r` / `R` | rotate clockwise / counter-clockwise |
| arrows or `h`/`j`/`k`/`l` | pan |
| `n` / `p` | next / previous image in the directory |
| `.` / `,` (`>`/`<` also work) | next / previous animated GIF frame |
| `i` | toggle EXIF/details overlay |
| `q`, `Esc` | close |

### Hex viewer

| Keys | Action |
|------|--------|
| `j`/`k`, `Down`/`Up` | scroll one row (16 bytes) |
| `PageDown`/`Space`, `PageUp` | scroll one page |
| `g`/`G`, `Home`/`End` | top / bottom of file |
| `/` | search; `Enter` submit, `Esc` cancel, `Backspace`, `Ctrl+u` clear |
| `n` | repeat search from the highlight |
| `q`, `Esc` | close |

Search queries accept literal text, `\xNN` escapes, `0x`-prefixed hex digits, or
whitespace-separated hex byte tokens such as `de ad be ef`. Searches scan at most
512 MiB in 64 KiB chunks and can be cancelled by leaving the viewer.

### Archive browser

| Keys | Action |
|------|--------|
| `j`/`k`, `Down`/`Up` | move selection |
| `g`/`G`, `Home`/`End` | first / last entry |
| `Enter`/`l`/`Right` | open virtual directory or preview file |
| `h`/`Backspace`/`Left` | go up a virtual directory |
| `e`/`x` | extract selected entry to the directory where the viewer was opened |
| `Esc` | cancel an in-progress extraction, or close the viewer |
| `q` | close |

### PDF viewer

In the browse preview pane, `PageDown`/`PageUp` step through PDF summary
pages and reuse cached `pdftotext` fallback output.

| Keys | Action |
|------|--------|
| `n`/`Right`/`PageDown` | next page |
| `p`/`Left`/`PageUp` | previous page |
| `g`/`G`, `Home`/`End` | first / last page |
| `+`/`-` (`=`/`_` also work) | zoom in / out |
| `0` / `1` | fit / 100% |
| `r` / `R` | rotate clockwise / counter-clockwise |
| arrows or `h`/`j`/`k`/`l` | pan rendered page |
| `j`/`k`, `Up`/`Down` | scroll line-by-line in `pdftotext` fallback mode |
| `q`, `Esc` | close |

### Recursive search results

| Keys | Action |
|------|--------|
| `j`/`k`, `Down`/`Up` | move selection |
| `g`/`G`, `Home`/`End` | first / last result |
| `PageDown`/`PageUp` | move 10 results |
| `Enter` | jump to the selected result |
| `Esc` | cancel search and close |

### Content search results

| Keys | Action |
|------|--------|
| `j`/`k`, `Down`/`Up`, `n`/`N` | move selection (cycles hits) |
| `g`/`G`, `Home`/`End` | first / last hit |
| `PageDown`/`PageUp` | move 10 hits |
| `Space` | mark/unmark the selected hit's file |
| `A` / `I` / `C` | mark all hit files / invert / clear marks |
| `Enter` | open the selected hit at its line (`$EDITOR` with `+line`, or the pager) |
| `Esc` | cancel the search and close |

`g` opens the content-search prompt. Queries are case-insensitive plain text by
default; prefix with `re:` or set `[search] regex = true` to use a regular expression.
Search skips `.git`, honors the hidden-file setting, skips binary files and symlinks,
and is bounded by `[search] max_hits`, `max_file_bytes`, and `max_files`. Set
`[search] engine = "ripgrep"` to use `rg` when it is on `PATH`, with automatic fallback
to the built-in search.

### Modals and inputs

- Text inputs (`a`, `r`, `f`, `g`, `:`): printable characters type, `Backspace` deletes,
  `Ctrl+u` clears the line, `Enter` submits, `Esc` cancels.
- Live filter (`/`): filters as you type, `Enter` commits the filter, `Esc` clears it.
- Delete confirmation: `y`/`Y` confirms, `n`/`N`/`Esc` cancels.
- Executable run confirmation: `y`/`Y` runs, `n`/`N`/`Esc` cancels.
- Conflict prompt: `s` skip, `o` overwrite, `r` rename, `S`/`O`/`R` apply the same
  choice to all remaining conflicts, `Esc` cancels the operation.
- Permissions (`P`): type an octal mode (`0000`–`7777`), `Enter` applies, `Esc`
  cancels.
- Symlink (`L`): `Tab`/`Shift+Tab` switch target/link-name fields, `Enter` creates,
  `Esc` cancels.
- Batch rename (`B`): edit a template (`{name}`, `{stem}`, `{ext}`, `{n}`) or regex
  substitution (`s/pattern/replacement/`) with live preview; `Enter` applies, `Esc`
  cancels.
- Metadata overlays: `Esc`, `q`, or `Enter` closes.
- Help overlay: any key closes it.
- While a file operation is running, `Esc` cancels it and `Ctrl+C` quits; other browse
  keys are ignored.

## Remapping keys

Add a `[keybindings]` table to your config. Values can be one chord string or an array
of chords; an override replaces that action's default keys:

```toml
[keybindings]
move_down = ["j", "Down"]
help = "F1"
search = ["f", "/"]
```

Chord syntax:

- Single characters such as `j`, `G`, `?`, `:`, `/`, `.`, `~`, `[`, `]`, `+` (write
  `"+"` for the plus key; uppercase letters are distinct from lowercase).
- Named keys: `Space`, `Esc`, `Enter`, `Tab`, `Shift+Tab` or `BackTab`, `Backspace`,
  `Delete`, `Insert`, `Left`, `Right`, `Up`, `Down`, `Home`, `End`, `PageUp`,
  `PageDown`, `F1`–`F12`.
- Modifiers `Ctrl`, `Alt`, `Shift` joined with `+`, for example `Ctrl+c`, `Alt+Left`,
  `Shift+D`. Modifier names and named keys are case-insensitive.

Friendly aliases are accepted for action names: `down` → `move_down`,
`up` → `move_up`, `open` → `enter`, `delete` → `trash`,
`permanent_delete` → `delete_permanent`, and `find` → `search`. Hyphens and
underscores are interchangeable in action names.

Validation:

- Unknown action names, unknown key names, empty key lists, and conflicting bindings
  are rejected with a readable config error; kuro starts with defaults and shows the
  error in the status bar.
- A binding cannot map the same chord to two different actions. Binding one chord to
  multiple chords is fine, and duplicate identical bindings are deduplicated.
- Custom actions from `[[actions]]` can set `keys` and/or be bound in
  `[keybindings]` by their action name; built-in action names are reserved.

## Mouse

When mouse capture is enabled, clicking an entry selects it, double-clicking enters a
directory or opens a file, and the wheel scrolls the current list or preview pane.
Toggle it with `M`, or start with it on via `mouse = true`, `mouse = false`, or the
`KURO_MOUSE=1` environment variable (the config value takes precedence over the
environment).
