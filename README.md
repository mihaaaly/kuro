# kuro

A fast, low-resource, extensible CLI/TUI file manager in Rust with asynchronous previews.

`Enter` opens directories inline, text/source files in `$EDITOR`, and images or other
non-text files with the system opener (`xdg-open` on Linux, `open` on macOS). Override
the opener with the `OPENER` environment variable.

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
