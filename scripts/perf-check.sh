#!/usr/bin/env bash
# Repeatable performance, idle-CPU, and memory checks for kuro.
#
# Usage: scripts/perf-check.sh
#
# 1. Runs the ignored release benchmarks (`src/perf_tests.rs`) with thresholds.
# 2. Launches the real binary in a detached tmux session (when available),
#    measures idle CPU ticks and peak RSS from /proc, and verifies it quits
#    cleanly on `q`.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

echo "== Benchmarks (release, ignored tests) =="
cargo test --release -- --ignored --nocapture

if ! command -v tmux >/dev/null 2>&1; then
    echo "SKIP idle CPU/RSS check: tmux is not installed"
    exit 0
fi

echo
echo "== Idle CPU and RSS check (real binary under tmux) =="
cargo build --release >/dev/null
binary="$repo_root/target/release/kuro"

tmp="$(mktemp -d)"
session="kuro-perf-$$"
cleanup() {
    tmux kill-session -t "$session" 2>/dev/null || true
    rm -rf "$tmp"
}
trap cleanup EXIT

# Prepare a small working directory and an explicit config file.
mkdir -p "$tmp/work/subdir"
for index in $(seq 1 20); do
    printf 'line %s\n' "$index" >"$tmp/work/file-$index.txt"
done
"$binary" --config "$tmp/config.toml" --write-config >/dev/null

tmux new-session -d -s "$session" -x 120 -y 30 \
    "$binary --config '$tmp/config.toml' '$tmp/work'"
# Warm up startup, first directory load, and first preview before sampling.
sleep 1.5

pane_pid="$(tmux list-panes -t "$session" -F '#{pane_pid}' | head -n 1)"
if [[ -z "$pane_pid" ]] || [[ ! -r "/proc/$pane_pid/stat" ]]; then
    echo "ERROR: could not find kuro process under tmux" >&2
    exit 1
fi

read_cpu_ticks() {
    # utime + stime fields (14 and 15) from /proc/<pid>/stat; comm may contain
    # spaces, so split after the final ')'.
    awk '{ sub(/^.*\) /, ""); print $12 + $13 }' "/proc/$pane_pid/stat"
}

read_rss_kib() {
    awk '/^VmRSS:/ { print $2 }' "/proc/$pane_pid/status"
}

clk_tck="$(getconf CLK_TCK)"
start_ticks="$(read_cpu_ticks)"
sleep 2
end_ticks="$(read_cpu_ticks)"
rss_kib="$(read_rss_kib)"
delta_ticks=$((end_ticks - start_ticks))
cpu_basis_points=$((delta_ticks * 10000 / (clk_tck * 2)))

cpu_limit_bp=200       # <= 2.00% average CPU while idle
rss_limit_kib=262144   # <= 256 MiB RSS

echo "idle_cpu_ticks=${delta_ticks} interval_s=2 cpu_percent=$(awk -v bp="$cpu_basis_points" 'BEGIN { printf "%.2f", bp / 100 }')"
echo "rss_kib=${rss_kib} rss_limit_kib=${rss_limit_kib}"

if (( delta_ticks < 0 )); then
    echo "ERROR: CPU tick counter moved backwards" >&2
    exit 1
fi
if (( cpu_basis_points > cpu_limit_bp )); then
    echo "ERROR: idle CPU ${cpu_basis_points}bp exceeds ${cpu_limit_bp}bp" >&2
    exit 1
fi
if (( rss_kib > rss_limit_kib )); then
    echo "ERROR: RSS ${rss_kib} KiB exceeds ${rss_limit_kib} KiB" >&2
    exit 1
fi

# Verify clean quit on `q` and that the tmux pane process exits.
tmux send-keys -t "$session" q
for _ in $(seq 1 30); do
    if ! kill -0 "$pane_pid" 2>/dev/null; then
        break
    fi
    sleep 0.1
done
if kill -0 "$pane_pid" 2>/dev/null; then
    echo "ERROR: kuro did not exit on 'q'" >&2
    exit 1
fi
echo "idle/exit checks passed"
