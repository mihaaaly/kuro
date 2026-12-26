# Packaging and Release

`kuro` is a single native binary with no runtime data files required. Packaging should
ship the binary, man page, license, and the shell wrappers/completions from `contrib/`.

### One-line install

`scripts/install.sh` downloads the latest GitHub release asset for the current platform
into `~/.local/bin`, falling back to `cargo install --locked --git` when no prebuilt
binary is available:

```bash
curl -fsSL https://raw.githubusercontent.com/mihaaaly/kuro/refs/heads/main/scripts/install.sh | sh
```

Pushing a `v*` tag triggers `.github/workflows/release.yml`, which builds
`kuro-<target>.tar.gz` archives with `--locked` for Linux (x86_64 and aarch64) and
macOS (Intel and Apple Silicon), generates a `SHA256SUMS` file, and attaches them to
the GitHub release. `scripts/install.sh` verifies the downloaded tarball against
`SHA256SUMS` whenever `sha256sum` or `shasum` is available.

## Build and install

The release profile uses thin LTO, single codegen unit, and symbol stripping for a
smaller optimized binary:

```bash
cargo build --release --locked
./target/release/kuro --version

# Install into ~/.cargo/bin
cargo install --path . --locked

# Or copy manually
install -Dm755 target/release/kuro ~/.local/bin/kuro
```

Requirements for building:

- Stable Rust toolchain meeting the MSRV (`rust-version = "1.91"` in `Cargo.toml`)
- C compiler and `make` for bundled compression crates (`flate2`, `xz2`, `zstd`)
- Optional runtime tools: `pdftoppm`/`pdftotext`/`pdfinfo` (poppler-utils) for PDF
  rendering/text fallback, and terminal players/viewers only if you configure them
  (for example `mpv --vo=tct` or `chafa`).

For a source tarball, include at minimum:

```text
kuro-<version>/
├── Cargo.toml
├── Cargo.lock
├── LICENSE
├── README.md
├── CHANGELOG.md
├── CONTRIBUTING.md
├── src/
├── docs/
├── man/kuro.1
├── contrib/kuro.{bash,zsh,fish}
└── scripts/
```

`git archive --prefix=kuro-0.3.0/ HEAD | gzip > kuro-0.3.0.tar.gz` creates a clean
archive from a tagged commit (or use `cargo package` if publishing to crates.io).

## System install layout

- Binary: `/usr/bin/kuro` or `/usr/local/bin/kuro`
- Man page: `/usr/share/man/man1/kuro.1` (optionally gzip to `kuro.1.gz`)
- License: `/usr/share/licenses/kuro/LICENSE` (or `/usr/share/doc/kuro/copyright`)
- Shell integration: install `contrib/kuro.bash`, `contrib/kuro.zsh`, and
  `contrib/kuro.fish` under `/usr/share/kuro/` with instructions in the package
  description, or split the completion functions into the standard completion
  directories (`/usr/share/bash-completion/completions/kuro`,
  `/usr/share/zsh/site-functions/_kuro`,
  `/usr/share/fish/vendor_completions.d/kuro.fish`). Each file currently contains both
  the `cd`-on-exit wrapper function and completions, so sourcing it from the user's
  shell rc file is the simplest setup.

```bash
install -Dm755 target/release/kuro "$DESTDIR/usr/bin/kuro"
install -Dm644 man/kuro.1 "$DESTDIR/usr/share/man/man1/kuro.1"
install -Dm644 LICENSE "$DESTDIR/usr/share/licenses/kuro/LICENSE"
install -Dm644 contrib/kuro.bash contrib/kuro.zsh contrib/kuro.fish \
  "$DESTDIR/usr/share/kuro/"
```

The man page renders with `man ./man/kuro.1` (or `groff -man -Tutf8 man/kuro.1`).

## Distribution notes

### Arch Linux / AUR (PKGBUILD skeleton)

```bash
# Maintainer: Your Name <you@example.com>
pkgname=kuro
pkgver=0.3.0
pkgrel=1
pkgdesc="Fast terminal-native file manager with asynchronous previews"
arch=('x86_64' 'aarch64')
url="https://github.com/mihaaaly/kuro"
license=('MIT')
depends=()
makedepends=('cargo')
source=("kuro-${pkgver}.tar.gz")
sha256sums=('SKIP')

build() {
  cd "kuro-${pkgver}"
  cargo build --release --locked
}

package() {
  cd "kuro-${pkgver}"
  install -Dm755 target/release/kuro "$pkgdir/usr/bin/kuro"
  install -Dm644 man/kuro.1 "$pkgdir/usr/share/man/man1/kuro.1"
  install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
  install -Dm644 -t "$pkgdir/usr/share/kuro" contrib/kuro.bash contrib/kuro.zsh contrib/kuro.fish
}
```

Replace `url`/`source`/`sha256sums` with the real release archive and checksum, and
vendor crates or use `cargo fetch --locked` as appropriate for reproducible offline
builds. Optional runtime dependencies can be listed as `optdepends=('poppler: PDF
rendering/text fallback' 'mpv: terminal media playback via [external.media]')`.

### Debian/Ubuntu (notes)

Use `debhelper-compat (= 13)` with `cargo`/`rustc` in `Build-Depends` and vendor the
crates for offline builds (`cargo vendor`, plus Debian's cargo packaging glue). A
minimal `debian/control` binary stanza:

```text
Package: kuro
Architecture: any
Depends: ${shlibs:Depends}, ${misc:Depends}
Recommends: poppler-utils
Description: terminal-native file manager with async previews
 Fast, low-resource TUI file manager with built-in terminal viewers for
 images, PDFs, archives, hex/binary data, and media metadata.
```

`debian/rules` can call `cargo build --release --locked` and install the binary, man
page, license/copyright, and `contrib/` files using the layout above. `Recommends:
poppler-utils` enables PDF page rendering and text extraction; without it the PDF
viewer falls back to metadata.

### Homebrew (formula skeleton)

```ruby
class Kuro < Formula
  desc "Fast terminal-native file manager with asynchronous previews"
  homepage "https://github.com/mihaaaly/kuro"
  url "https://github.com/mihaaaly/kuro/archive/refs/tags/v0.3.0.tar.gz"
  sha256 "REPLACE_WITH_ARCHIVE_SHA256"
  license "MIT"

  depends_on "rust" => :build

  def install
    system "cargo", "install", *std_cargo_args(path: ".")
    man1.install "man/kuro.1"
    pkgshare.install "contrib"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/kuro --version")
    assert_match "--print-cwd", shell_output("#{bin}/kuro --help")
  end
end
```

Replace the placeholder URL/checksum with the release tarball. The release tarball
must include `Cargo.lock`, `man/`, and `contrib/` for the formula steps above.

## Release checklist

1. `cargo fmt --check`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test`
4. `cargo test --test pty_smoke -- --nocapture` with `TERM=xterm-256color`
5. `cargo test --test tmux_integration -- --nocapture --test-threads=1` (Linux/tmux)
6. `bash scripts/test-shell-wrappers.sh`
7. `scripts/perf-check.sh`
8. Manual checklist in [`MANUAL_CHECKLIST.md`](MANUAL_CHECKLIST.md) on real terminals
9. Confirm `docs/KEYBINDINGS.md`, `docs/CONFIG.md`, `man/kuro.1`, and `README.md`
   match behavior (docs consistency tests run as part of `cargo test`)
10. Tag the release and update [`CHANGELOG.md`](../CHANGELOG.md)
