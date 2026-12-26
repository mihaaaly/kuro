#!/bin/sh
# Install kuro from a GitHub release, falling back to `cargo install` when no
# prebuilt binary matches this platform or the download fails.
set -eu

REPO="${KURO_REPO:-mihaaaly/kuro}"
VERSION="${KURO_VERSION:-latest}"
DEST="${KURO_INSTALL_DIR:-}"
BASE_URL="${KURO_DOWNLOAD_BASE_URL:-https://github.com/${REPO}/releases}"

usage() {
  cat <<'USAGE'
Install kuro.

Usage: install.sh [OPTIONS]

Options:
  -v, --version <TAG>   Install a specific release (e.g. v0.3.0); default: latest
  -d, --dir <DIR>       Install directory (default: $HOME/.local/bin)
  -h, --help            Show this help

Environment:
  KURO_INSTALL_DIR           Default install directory
  KURO_VERSION               Default release tag
  KURO_REPO                  GitHub repo (owner/name)
  KURO_DOWNLOAD_BASE_URL     Override the release download base URL

Examples:
  curl -fsSL https://raw.githubusercontent.com/mihaaaly/kuro/refs/heads/main/scripts/install.sh | sh
  sh scripts/install.sh --dir ~/.local/bin --version v0.3.0
USAGE
}

die() {
  printf 'kuro install: %s\n' "$*" >&2
  exit 1
}

while [ $# -gt 0 ]; do
  case "$1" in
    -v|--version)
      [ $# -ge 2 ] || die "$1 requires a version"
      VERSION="$2"
      shift 2
      ;;
    -d|--dir)
      [ $# -ge 2 ] || die "$1 requires a directory"
      DEST="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown option: $1 (try --help)"
      ;;
  esac
done

if [ -z "$DEST" ]; then
  [ -n "${HOME:-}" ] || die "HOME is not set; pass --dir <DIR>"
  DEST="${HOME}/.local/bin"
fi

case "$(uname -s):$(uname -m)" in
  Linux:x86_64|Linux:amd64)        TARGET="x86_64-unknown-linux-gnu" ;;
  Linux:aarch64|Linux:arm64)       TARGET="aarch64-unknown-linux-gnu" ;;
  Darwin:x86_64)                   TARGET="x86_64-apple-darwin" ;;
  Darwin:arm64)                    TARGET="aarch64-apple-darwin" ;;
  *)                               TARGET="" ;;
esac

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/kuro-install.XXXXXX")" || die "could not create temp directory"
cleanup() {
  rm -rf -- "$TMP_DIR"
}
trap cleanup EXIT HUP INT TERM

download() {
  url="$1"
  out="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$url" -o "$out"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$out" "$url"
  else
    return 1
  fi
}

install_binary() {
  src="$1"
  mkdir -p "$DEST" || die "could not create $DEST"
  if command -v install >/dev/null 2>&1; then
    install -m 755 "$src" "$DEST/kuro" || die "could not install to $DEST/kuro"
  else
    cp "$src" "$DEST/kuro" || die "could not copy to $DEST/kuro"
    chmod 755 "$DEST/kuro" || die "could not chmod $DEST/kuro"
  fi
}

INSTALLED=0

case "$VERSION" in
  latest|"")
    TAG=""
    ;;
  v*)
    TAG="$VERSION"
    ;;
  *)
    TAG="v${VERSION}"
    ;;
esac

verify_checksum() {
  archive="$1"
  asset_name="$2"
  sums_file="$3"
  expected="$(awk -v name="$asset_name" '$2 == name || $2 == "*" name { print $1; exit }' "$sums_file")"
  if [ -z "$expected" ]; then
    return 0
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$archive" | awk '{ print $1 }')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$archive" | awk '{ print $1 }')"
  else
    printf 'Warning: sha256sum/shasum not found; skipping checksum verification.\n' >&2
    return 0
  fi
  if [ "$actual" != "$expected" ]; then
    die "SHA256 checksum mismatch for ${asset_name} (expected ${expected}, got ${actual})"
  fi
  printf 'Verified SHA256 checksum for %s\n' "$asset_name"
}

if [ -n "$TARGET" ]; then
  ASSET="kuro-${TARGET}.tar.gz"
  if [ -z "$TAG" ]; then
    URL="${BASE_URL}/latest/download/${ASSET}"
    SUMS_URL="${BASE_URL}/latest/download/SHA256SUMS"
  else
    URL="${BASE_URL}/download/${TAG}/${ASSET}"
    SUMS_URL="${BASE_URL}/download/${TAG}/SHA256SUMS"
  fi

  printf 'Downloading kuro (%s) for %s...\n' "$VERSION" "$TARGET"
  if download "$URL" "$TMP_DIR/kuro.tar.gz" 2>/dev/null; then
    if download "$SUMS_URL" "$TMP_DIR/SHA256SUMS" 2>/dev/null; then
      verify_checksum "$TMP_DIR/kuro.tar.gz" "$ASSET" "$TMP_DIR/SHA256SUMS"
    else
      printf 'Warning: SHA256SUMS not available for %s; skipping checksum verification.\n' "$VERSION" >&2
    fi
    mkdir -p "$TMP_DIR/extract"
    if tar -xzf "$TMP_DIR/kuro.tar.gz" -C "$TMP_DIR/extract" 2>/dev/null \
      && [ -f "$TMP_DIR/extract/kuro" ]; then
      install_binary "$TMP_DIR/extract/kuro"
      INSTALLED=1
    fi
  fi
fi

if [ "$INSTALLED" -eq 0 ]; then
  if command -v cargo >/dev/null 2>&1; then
    printf 'No prebuilt binary available for this platform/release; building from source with cargo...\n'
    if [ -n "$TAG" ]; then
      cargo install --locked --git "https://github.com/${REPO}.git" --tag "$TAG" \
        --root "$TMP_DIR/cargo-root" || die "cargo install failed"
    else
      cargo install --locked --git "https://github.com/${REPO}.git" \
        --root "$TMP_DIR/cargo-root" || die "cargo install failed"
    fi
    install_binary "$TMP_DIR/cargo-root/bin/kuro"
    INSTALLED=1
  else
    die "no prebuilt binary for this platform/release and cargo is not installed; install Rust from https://rustup.rs or see https://github.com/${REPO}/releases"
  fi
fi

printf 'Installed kuro to %s\n' "$DEST/kuro"
case ":${PATH:-}:" in
  *":$DEST:"*) ;;
  *)
    printf 'Note: %s is not in your PATH. Add it with:\n' "$DEST"
    printf '  export PATH="%s:$PATH"\n' "$DEST"
    ;;
esac
printf 'Shell wrappers and completions: https://github.com/%s/tree/main/contrib\n' "$REPO"
