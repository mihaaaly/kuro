#!/usr/bin/env bash
# Exercise the contrib shell wrappers (cd-on-exit, exit code propagation,
# temp-file cleanup) and completion loading for every shell available locally.
#
# Usage: scripts/test-shell-wrappers.sh
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

tmp="$(mktemp -d)"
trap 'rm -rf -- "$tmp"' EXIT

mkdir -p "$tmp/bin" "$tmp/target"
target="$tmp/target/selected-dir"

# Fake kuro: writes the target path to --cwd-file and exits with a chosen code.
cat >"$tmp/bin/kuro" <<'EOF'
#!/bin/sh
cwd_file=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --cwd-file)
            shift
            cwd_file="$1"
            ;;
    esac
    shift
done
if [ -n "$cwd_file" ]; then
    printf '%s' "$KURO_FAKE_TARGET" >"$cwd_file"
fi
exit "${KURO_FAKE_RC:-0}"
EOF
chmod +x "$tmp/bin/kuro"

run_shell_case() {
    local name="$1"
    local shell_bin="$2"
    local wrapper="$repo_root/contrib/kuro.$name"
    if ! command -v "$shell_bin" >/dev/null 2>&1; then
        echo "SKIP $name ($shell_bin not installed)"
        return 0
    fi
    local shell_tmp="$tmp/tmpdir-$name"
    mkdir -p "$shell_tmp"
    (
        cd "$tmp"
        export PATH="$tmp/bin:$PATH"
        export KURO_FAKE_TARGET="$target"
        export KURO_FAKE_RC=7
        export TMPDIR="$shell_tmp"
        export KURO_WRAPPER="$wrapper"
        case "$name" in
            bash)
                bash -c '
                    source "$KURO_WRAPPER"
                    kuro || status=$?
                    status=${status:-0}
                    test "$status" -eq "$KURO_FAKE_RC" || exit 1
                    test "$PWD" = "$KURO_FAKE_TARGET" || exit 1
                    complete -p kuro >/dev/null || exit 1
                '
                ;;
            zsh)
                zsh -c '
                    autoload -U compinit
                    compinit -d "$TMPDIR/zcompdump"
                    source "$KURO_WRAPPER"
                    status=0
                    kuro || status=$?
                    [[ $status -eq $KURO_FAKE_RC ]] || exit 1
                    [[ $PWD == $KURO_FAKE_TARGET ]] || exit 1
                    whence -w _kuro >/dev/null || exit 1
                '
                ;;
            fish)
                fish -c '
                    source "$KURO_WRAPPER"
                    kuro
                    set -l status_code $status
                    test "$status_code" -eq "$KURO_FAKE_RC"
                    and test "$PWD" = "$KURO_FAKE_TARGET"
                '
                ;;
        esac
        if find "$shell_tmp" -maxdepth 1 -name 'kuro-cwd.*' | grep -q .; then
            echo "FAIL $name: leftover temp file" >&2
            exit 1
        fi
    ) || {
        echo "FAIL $name" >&2
        return 1
    }
    echo "PASS $name"
}

run_fish_completion() {
    if ! command -v fish >/dev/null 2>&1; then
        echo "SKIP fish completion (fish not installed)"
        return 0
    fi
    if ! KURO_WRAPPER="$repo_root/contrib/kuro.fish" fish -c '
        source "$KURO_WRAPPER"
        complete -c kuro | string match -q "*config*"
    '; then
        echo "FAIL fish completion" >&2
        return 1
    fi
    echo "PASS fish completion"
}

run_bash_syntax() {
    bash -n "$repo_root/contrib/kuro.bash"
    echo "PASS bash syntax"
}

run_bash_syntax
run_shell_case bash bash
run_shell_case zsh zsh
run_shell_case fish fish
run_fish_completion
