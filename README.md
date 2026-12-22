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
  next/previous image (`n`/`p`), and close (`q`/`Esc`). Decoding and resizing run off the
  UI thread; EXIF orientation is respected and oversized images are rejected.
- **Executable** — asks for confirmation, then runs in the terminal with the TUI
  suspended.
- **Binary / PDF / archive / other** — shows a metadata overlay with a terminal-only
  notice. Built-in hex, PDF, and archive viewers are planned for Milestone 9.
- **Special files** (FIFOs, sockets, device nodes) — content previews are skipped;
  entering shows metadata.

External filesystem changes refresh the current and parent listings automatically.

## Navigation and file keys

- `j`/`k` or arrows: move selection; `h`/`l` or arrows: parent / enter
- `g`/`G`: first / last; `.`: toggle hidden files
- `a`: new file (end with `/` for a directory); `r`: rename
- `y` / `d`: copy / move clipboard; `p`: paste; `D`: delete with confirmation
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
