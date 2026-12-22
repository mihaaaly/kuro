# kuro

A fast, low-resource, terminal-native file manager written in Rust with asynchronous
previews and built-in terminal viewers.

Everything stays inside the terminal. kuro never launches GUI apps or desktop openers
(`xdg-open`, `open`, etc.): text opens in `$EDITOR` (or the built-in pager), while
images, PDFs, archives, binaries, and media metadata open in TUI viewers.

## Features

- Three-pane browse view (parent, current, preview) with Vim-style navigation,
  tabs, history, incremental filtering, recursive search, marks, sorting, and
  optional mouse support.
- Asynchronous, generation-cancelled preview and directory workers using
  `std::thread` and bounded channels; near-zero idle CPU and bounded caches.
- Built-in viewers for images (Kitty, Sixel, iTerm2, halfblock fallback), text
  (syntax highlighting, encodings), hex dumps, archives (`zip`, `tar`, `tar.gz/xz/zst`),
  PDFs (via poppler when available), and audio/video metadata.
- File operations: create, rename, duplicate, copy, move, trash, permanent delete,
  batch rename, permissions, symlinks, undo/redo, conflict prompts, and progress
  with cancellation.
- Configurable TOML settings, themes, remappable keys, handler rules, custom
  actions, and external previewers/terminal tools.
- Safe archive extraction with traversal/symlink/bomb guards, and terminal restore on
  exit, signals, panic, and external command return.

## Installation

Requirements:

- Stable Rust toolchain with Rust 2024 edition support
- A C compiler and `make` for the bundled compression crates
- Optional: `poppler-utils` (`pdftoppm`, `pdftotext`, `pdfinfo`) for PDF rendering

Build and install from source:

```bash
cargo install --path . --locked
# or:
cargo build --release --locked
install -Dm755 target/release/kuro ~/.local/bin/kuro
```

See [docs/PACKAGING.md](docs/PACKAGING.md) and the manual page at
[`man/kuro.1`](man/kuro.1) for packaging details.

## Usage

```bash
kuro                                  # browse the current directory
kuro ~/projects                       # start in a directory
kuro ~/projects src                   # open multiple paths as tabs
kuro --select src/main.rs .           # preselect an entry
kuro --print-selection                # print the final selected path on exit
kuro --write-config                   # write a documented config file
```

CLI options:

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

Common keys:

- `j`/`k` or arrows: move; `h`/`l`: parent/enter; `g`/`G`: first/last; `.`: hidden
- `a`: new entry; `r`: rename; `c`: duplicate; `T`: touch; `P`: permissions; `L`: symlink
- `y`/`d`/`p`: copy/cut/paste; `D`: trash; `Shift+D`: permanent delete; `u`/`U`: undo/redo
- `Space`/`V`/`A`/`I`/`C`: marks and marking; `B`: batch rename
- `/`: filter; `n`/`N`: matches; `f`: recursive search; `s`/`S`/`o`: sorting
- `t`/`w`/`Tab`: tabs; `[`/`]`: history; `:`: command mode; `~`: home
- `x`: hex viewer; `?`: help overlay; `q`/`Ctrl+C`: quit

Full keymap and viewer controls: [docs/KEYBINDINGS.md](docs/KEYBINDINGS.md).

## Terminal-only behavior

`Enter` dispatches by file kind. External programs run only through `$EDITOR`,
configured terminal handlers/actions, or `[external.*]` tools found on `PATH`; the TUI
suspends and restores around them.

- Directories navigate; text files open in `$EDITOR` or the built-in pager.
- Images open in the fullscreen viewer with zoom, pan, rotate, EXIF, and GIF frames.
- Binaries open in a seeked hex viewer; archives open in a browser with safe extraction.
- PDFs use `pdftoppm`/`pdftotext` when available, with metadata fallback.
- Audio/video metadata is probed in pure Rust; optional terminal players can be configured.
- Special files (FIFOs, sockets, devices) skip content previews.

## Configuration

Create `~/.config/kuro/config.toml` (`$XDG_CONFIG_HOME/kuro/config.toml` when set), or
generate a starter file with `kuro --write-config`. Use `--config <PATH>` for another
file. See [docs/CONFIG.md](docs/CONFIG.md) for all options, themes, keybindings,
handlers, custom actions, and external previewers.

## Shell integration

Shell wrappers and completions are in [`contrib/`](contrib). Source the wrapper for
your shell to make `kuro` change the shell's working directory on exit:

```bash
# bash (~/.bashrc)
source /path/to/kuro/contrib/kuro.bash
# zsh (~/.zshrc)
source /path/to/kuro/contrib/kuro.zsh
# fish (~/.config/fish/config.fish)
source /path/to/kuro/contrib/kuro.fish
```

For scripts, `--cwd-file`, `--print-cwd`, and `--print-selection` provide the final
directory/selection after the TUI exits.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

See [docs/TESTING.md](docs/TESTING.md) for test layers, PTY/tmux harnesses, and
snapshots, [docs/MANUAL_CHECKLIST.md](docs/MANUAL_CHECKLIST.md) for real-terminal
checks, and [docs/BENCHMARKS.md](docs/BENCHMARKS.md) for performance/resource results.
`scripts/perf-check.sh` runs the repeatable benchmark and idle CPU/RSS checks.

## Documentation

- [docs/KEYBINDINGS.md](docs/KEYBINDINGS.md) — full keymap and remapping
- [docs/CONFIG.md](docs/CONFIG.md) — configuration reference
- [man/kuro.1](man/kuro.1) — manual page (`man ./man/kuro.1`)
- [docs/PACKAGING.md](docs/PACKAGING.md) — packaging and release notes
- [CHANGELOG.md](CHANGELOG.md) — release history
- [CONTRIBUTING.md](CONTRIBUTING.md) — contribution guidelines

## License

MIT — see [LICENSE](LICENSE).
