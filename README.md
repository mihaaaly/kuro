<div align="center">

# kuro

**A fast, terminal-native file manager with asynchronous previews and built-in viewers.**

[![CI](https://github.com/mihaaaly/kuro/actions/workflows/ci.yml/badge.svg)](https://github.com/mihaaaly/kuro/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/rust-2024-orange.svg)](https://www.rust-lang.org/)

<p>
  <img src="docs/preview.gif" alt="kuro demo: browsing with previews, filtering, recursive search, copy and undo" width="860">
</p>

</div>

kuro is a three-pane, keyboard-driven file manager written in Rust. Everything it opens
stays in the terminal: no GUI launchers, no desktop openers. Directory navigation,
previews, search, file operations, and viewers all run in one fast TUI with background
workers and bounded resource usage.

## Why kuro?

I built kuro because I run coding agents in the terminal all day, and I wanted a file
manager that keeps up with that workflow. It runs happily in a tmux pane next to an agent
session or standalone in a plain terminal, so jumping between files without leaving the
keyboard or breaking focus is one keystroke away.

Most terminal file managers delegate previews and opening to scripts and external tools,
or keep to basic two-pane browsing. kuro bundles asynchronous previews, in-terminal
viewers, undoable file operations with conflict prompts, command mode, repository-aware
git status/diff previews, recursive content search, trash restoration, and opt-in session
restore into one fast Rust binary with no runtime or plugin dependencies. Everything
stays in the terminal, previews are resource-bounded, and one TOML file configures the
whole app.

If you want ranger/lf's scripting ecosystems, nnn's tiny C footprint, yazi's Lua plugins,
or mc's classic two-pane workflow, those remain great choices. kuro is for when you want
the essentials built in and fast by default.

## Highlights

- **Fast and event-driven** — asynchronous, generation-cancelled directory and preview
  workers; no async runtime; near-zero idle CPU.
- **Rich terminal previews** — syntax-highlighted text, directories, images
  (Kitty/Sixel/iTerm2/halfblock fallback), PDFs, archives, hex dumps, and media metadata.
- **Built-in viewers** — fullscreen image viewer, read-only pager, seeked hex viewer,
  archive browser with safe extraction, and PDF viewer via poppler.
- **Complete file management** — copy, move, rename, duplicate, touch, trash/permanent
  delete, batch rename and `$EDITOR` bulk rename (`E` / `:rename-editor`), chmod, symlinks,
  conflict prompts, progress with cancel, undo/redo, trash view with conflict-aware restore,
  and optional persisted undo journal.
- **Navigation tools** — tabs, history, directory bookmarks (`m` / `'` / `:bookmarks`),
  opt-in directory frecency (`:z` / `:zi`), opt-in session restore (`--restore`),
  incremental filtering, recursive filename search, built-in content search (plain text
  or `re:` regex, optional `ripgrep` engine), marks and batch operations, sortable lists,
  recursive directory sizes (`z`), command mode (`:cd`, `:tabnew`, `:sort`, `:filter`,
  `:theme`, `:trash list`, `:shell`), and optional mouse support.
- **Repository & agent workflow** — optional git status badges (`M`/`A`/`?`/`!`),
  project-root jumps (`:root` / `Alt+r`), compact diff previews for modified files,
  `{paths}` / `{paths0}` placeholders for handing marked files to commands, and
  non-suspending tmux pane hand-off (`Alt+s` / `:send [target]`) to paste shell-quoted
  paths directly into a neighbouring coding-agent pane without sending `Enter`.
- **Fast, polished previews** — 256-line syntax-highlighting window with a bounded LRU
  cache, low-priority neighbor prefetch with stale-generation cancellation, PDF
  preview-pane page stepping, and cached bounded `pdftotext` fallback output.
- **Terminal-only by design** — text opens in `$EDITOR` or the internal pager; external
  commands run only when explicitly configured through the TUI suspend/restore lifecycle.
- **Configurable** — TOML config, themes, remappable keybindings, handler rules, custom
  actions, and external previewers/terminal tools. GUI openers are rejected.

## Installation

### Quick install

Install the latest prebuilt binary into `~/.local/bin`:

```bash
curl -fsSL https://raw.githubusercontent.com/mihaaaly/kuro/refs/heads/main/scripts/install.sh | sh
```

Or install directly with Cargo:

```bash
cargo install --locked --git https://github.com/mihaaaly/kuro.git
```

The installer supports Linux x86_64/aarch64 and macOS Intel/Apple Silicon. If no
prebuilt binary is available for your platform, it falls back to building from source
with `cargo`. Pass `--dir <DIR>` or `--version <TAG>` after `sh -s --`, for example:

```bash
curl -fsSL https://raw.githubusercontent.com/mihaaaly/kuro/refs/heads/main/scripts/install.sh \
  | sh -s -- --dir ~/.local/bin --version v0.3.0
```

### Build from source

Requirements:

- Stable Rust toolchain with Rust 2024 edition support
- A C compiler and `make` for the bundled compression crates
- Optional: `poppler-utils` (`pdftoppm`, `pdftotext`, `pdfinfo`) for PDF page rendering

```bash
git clone https://github.com/mihaaaly/kuro.git
cd kuro
cargo build --release --locked
install -Dm755 target/release/kuro ~/.local/bin/kuro
```

Prebuilt packaging layouts and release notes are in
[docs/PACKAGING.md](docs/PACKAGING.md). The manual page is available at
[`man/kuro.1`](man/kuro.1) (`man ./man/kuro.1`).

### Shell integration

Shell wrappers add `cd`-on-exit and completions. Source the file for your shell from
your shell configuration:

```bash
# bash (~/.bashrc)
source /path/to/kuro/contrib/kuro.bash

# zsh (~/.zshrc)
source /path/to/kuro/contrib/kuro.zsh

# fish (~/.config/fish/config.fish)
source /path/to/kuro/contrib/kuro.fish
```

For scripts, `--cwd-file`, `--print-cwd`, and `--print-selection` report the final
directory and selection after the TUI exits.

## Usage

```bash
kuro                              # browse the current directory
kuro ~/projects                   # start in a directory
kuro ~/projects src               # open multiple paths as tabs
kuro --select src/main.rs .       # preselect an entry
kuro --print-selection            # print the final selected path on exit
kuro --write-config               # write a documented config file
kuro --restore                    # restore saved tabs/history/sort/theme
```

### CLI

```text
kuro [OPTIONS] [PATH ...]

  --select <PATH>       Preselect an entry in the first tab
  --cwd-file <PATH>     Write the final working directory to PATH on exit
  --print-cwd           Print the final working directory on exit
  --print-selection     Print the final selected path on exit (if any)
  --config <PATH>       Use an alternate config file
  --write-config        Write the default config and exit
  --restore             Restore the saved session (tabs, history, sort, theme, commands)
  -h, --help            Print help
  -V, --version         Print version
```

Multiple positional paths open as tabs; a file argument opens its parent directory with
that file selected. See [docs/KEYBINDINGS.md](docs/KEYBINDINGS.md) for the complete
keymap and viewer controls.

### Common keys

| Keys | Action |
|------|--------|
| `j` / `k` or arrows | Move selection; `h` / `l` go to parent / enter |
| `Home` / `G`, `.` | First / last entry; toggle hidden files |
| `a`, `r`, `c`, `T` | New entry, rename, duplicate, touch |
| `y` / `d` / `p` | Copy / cut / paste (works with marks) |
| `D` / `Alt+d` | Move to trash / permanent delete |
| `u` / `U` | Undo / redo operation journal |
| `Space`, `V`, `A`, `I`, `C` | Marks, range select, mark all, invert, clear |
| `B`, `P`, `L` | Batch rename, permissions, create symlink |
| `/`, `n` / `N`, `f`, `g` | Filter directory, next/previous match, recursive filename search, recursive content search |
| `s` / `S` / `o` | Cycle sort key, reverse sort, directories-first |
| `t` / `w` / `Tab` | New tab, close tab, cycle tabs |
| `[` / `]` | Back / forward navigation history |
| `:`, `~`, `Alt+r` | Command mode (`:cd`, `:tabnew`, `:sort`, `:theme`, `:trash list`, `:shell`, ...), jump home, jump to project root |
| `Alt+g` | Toggle git diff preview (requires `[git] diff_preview = true`) |
| `Enter` (content search) | Open the hit at its line in `$EDITOR` or the pager |
| `x`, `?` | Hex viewer, help overlay |
| `q` / `Ctrl+C` | Quit |

## Terminal-only behavior

`Enter` dispatches by file kind. External commands run only through `$EDITOR`,
configured terminal handlers/actions, or `[external.*]` tools found on `PATH`, using a
managed suspend/restore of the TUI.

- **Directories** navigate.
- **Text/source** opens in `$EDITOR` (or configured `editor`); without an editor, the
  built-in read-only pager opens with encoding detection, search, wrap, and line numbers.
- **Images** (`png`, `jpg`/`jpeg`, `webp`, `gif`) open in the fullscreen viewer with
  zoom, fit, rotate, pan, EXIF metadata, and GIF frame stepping.
- **Binary files** open in a seeked, paged hex viewer with byte/string search.
- **Archives** (`zip`, `tar`, `tar.gz/xz/zst`, single-stream compressed files) open in a
  browser with entry previews and guarded extraction.
- **PDFs** render pages with `pdftoppm` when available, falling back to `pdftotext` or
  metadata.
- **Audio/video** show pure-Rust metadata previews; terminal-safe external players can be
  configured.
- **Special files** (FIFOs, sockets, devices) skip content previews.

## Configuration

kuro reads `~/.config/kuro/config.toml` (or `$XDG_CONFIG_HOME/kuro/config.toml`), and
`--config <PATH>` loads another file. Generate a documented starter config with:

```bash
kuro --write-config
```

Example:

```toml
version = 2
hidden_files = false
mouse = false

[sort]
key = "name"
reverse = false
dirs_first = true

[preview]
text_max_bytes = 65536
cache_entries = 32

[session]
restore = false     # restore saved session on startup (or pass --restore)

[theme]
name = "default"    # default | light | high-contrast | solarized
depth = "auto"      # auto | truecolor | 256 | 16
```

Invalid configs are reported in the status bar while kuro starts with defaults. The
complete reference for options, themes, keybindings, handlers, custom actions, and
external previewers is in [docs/CONFIG.md](docs/CONFIG.md).

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Additional suites:

```bash
cargo test ui_snapshot
cargo test property_tests
cargo test --test pty_smoke -- --nocapture
cargo test --test tmux_integration -- --nocapture --test-threads=1
bash scripts/test-shell-wrappers.sh
scripts/perf-check.sh
```

See [docs/TESTING.md](docs/TESTING.md) for the test layout, PTY/tmux harnesses, and
snapshot workflow; [docs/MANUAL_CHECKLIST.md](docs/MANUAL_CHECKLIST.md) for real-terminal
checks; and [docs/BENCHMARKS.md](docs/BENCHMARKS.md) for performance and resource results.

## Documentation

- [docs/KEYBINDINGS.md](docs/KEYBINDINGS.md) — complete default keymap and remapping
- [docs/CONFIG.md](docs/CONFIG.md) — configuration reference and examples
- [docs/PACKAGING.md](docs/PACKAGING.md) — install layouts and release notes
- [docs/ROADMAP.md](docs/ROADMAP.md) — development roadmap
- [man/kuro.1](man/kuro.1) — manual page
- [CHANGELOG.md](CHANGELOG.md) — release history
- [CONTRIBUTING.md](CONTRIBUTING.md) — contribution guidelines

## License

MIT — see [LICENSE](LICENSE).
