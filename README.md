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

Most terminal file managers are either script-driven preview browsers that delegate
previews and opening to external programs, or classic two-pane commanders. kuro aims for
a batteries-included middle ground: a three-pane browser with asynchronous,
resource-bounded previews and viewers built in, real file operations with undo/redo, and
no runtime or plugin dependencies beyond a single Rust binary.

- **Previews without a script zoo.** Ranger's `scope.sh`, lf's preview scripts, and nnn's
  plugins are flexible, but kuro ships syntax-highlighted text, directories, images
  (Kitty/Sixel/iTerm2/halfblocks), PDFs, archives, hex dumps, and media metadata as
  first-class, generation-cancelled workers with bounded memory.
- **Viewers that stay in the terminal.** Long text, hex dumps, archives, images, and PDFs
  open in built-in viewers instead of external GUI apps or helper programs, so `Enter`
  never leaves your session or assumes a desktop environment.
- **File operations you can take back.** Copy, move, rename, batch rename, trash,
  permissions, symlinks, conflict prompts, and cancellable progress are backed by an
  undo/redo journal — a combination that is rare among TUI file managers.
- **Safe by default.** Archive extraction rejects traversal and symlink entries, previews
  enforce byte/dimension/frame caps, and moves avoid clobbering existing targets. External
  commands only run through explicit configuration, and GUI openers are rejected.
- **Fast and predictable.** No async runtime; bounded channels, generation-cancelled
  workers, ~7 MiB resident memory, ~0.00% idle CPU, and ~90 ms to scan a 100k-entry
  directory on the benchmark machine ([docs/BENCHMARKS.md](docs/BENCHMARKS.md)).
- **Simple to configure.** One TOML file covers themes, keybindings, handler rules,
  custom actions, and external tools — no Python or Node runtime, no plugin manager.

### How it compares

Out-of-the-box defaults; every tool below is extensible, and plugins or scripts can close
many gaps.

| | kuro | ranger | lf | nnn | yazi | mc |
|---|---|---|---|---|---|---|
| Runtime | Rust, single binary, no async runtime | Python | Go, single binary | C, single binary | Rust, async runtime | C |
| Layout | Three-pane + tabs | Three-pane | Configurable panes + previewer | Single-pane | Three-pane | Two-pane |
| Previews | Built-in async workers | `scope.sh` + external tools | `lfrc` previewers + external tools | Plugins required | Built-in previews | Limited |
| Viewers | Built-in pager, hex, image, archive, PDF | External/`rifle` openers | External openers | External/plugins | Openers/plugins | Internal text viewer/editor |
| Undo/redo | Operation journal | Not built in | Not built in | Not built in | Not built in | Not built in |
| Config | TOML + custom actions | `rc.conf` + Python plugins | `lfrc` shell scripting | Env/flags + plugins | `yazi.toml` + Lua plugins | Menu files |

Choose another tool when you want ranger/lf's mature scripting ecosystems, nnn's minimal
C footprint, yazi's Lua plugin stack, or mc's classic two-pane commander with an
integrated editor. Choose kuro when you want a fast, terminal-only browser that previews
and opens common files itself and lets you undo file operations when a paste goes to the
wrong place.

## Highlights

- **Fast and event-driven** — asynchronous, generation-cancelled directory and preview
  workers; no async runtime; near-zero idle CPU.
- **Rich terminal previews** — syntax-highlighted text, directories, images
  (Kitty/Sixel/iTerm2/halfblock fallback), PDFs, archives, hex dumps, and media metadata.
- **Built-in viewers** — fullscreen image viewer, read-only pager, seeked hex viewer,
  archive browser with safe extraction, and PDF viewer via poppler.
- **Complete file management** — copy, move, rename, duplicate, touch, trash/permanent
  delete, batch rename, chmod, symlinks, conflict prompts, progress with cancel, and
  undo/redo.
- **Navigation tools** — tabs, history, incremental filtering, recursive search, marks
  and batch operations, sortable lists, and optional mouse support.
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
  | sh -s -- --dir ~/.local/bin --version v0.1.0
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
| `g` / `G`, `.` | First / last entry; toggle hidden files |
| `a`, `r`, `c`, `T` | New entry, rename, duplicate, touch |
| `y` / `d` / `p` | Copy / cut / paste (works with marks) |
| `D` / `Alt+d` | Move to trash / permanent delete |
| `u` / `U` | Undo / redo operation journal |
| `Space`, `V`, `A`, `I`, `C` | Marks, range select, mark all, invert, clear |
| `B`, `P`, `L` | Batch rename, permissions, create symlink |
| `/`, `n` / `N`, `f` | Filter directory, next/previous match, recursive search |
| `s` / `S` / `o` | Cycle sort key, reverse sort, directories-first |
| `t` / `w` / `Tab` | New tab, close tab, cycle tabs |
| `[` / `]` | Back / forward navigation history |
| `:`, `~` | Command mode (`:cd`, `:path`), jump home |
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
version = 1
hidden_files = false
mouse = false

[sort]
key = "name"
reverse = false
dirs_first = true

[preview]
text_max_bytes = 65536
cache_entries = 32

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
- [man/kuro.1](man/kuro.1) — manual page
- [CHANGELOG.md](CHANGELOG.md) — release history
- [CONTRIBUTING.md](CONTRIBUTING.md) — contribution guidelines

## License

MIT — see [LICENSE](LICENSE).
