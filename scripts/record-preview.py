#!/usr/bin/env python3
"""Record a short kuro session in tmux and render it to an animated GIF.

Developer tool used to regenerate docs/preview.gif.
Requires: tmux, python3, pyte, Pillow (pip install pyte pillow), Liberation fonts.
Usage: python3 scripts/record-preview.py target/release/kuro docs/preview.gif
"""
import os
import re
import shutil
import subprocess
import sys
import threading
import time

import pyte
from PIL import Image, ImageDraw, ImageFont

SESSION = "kuro-preview"
COLS, ROWS = 124, 34
DEMO_ROOT = "/tmp/demo"
PROJECT = os.path.join(DEMO_ROOT, "kuro")
DEMO_CONFIG = "/tmp/kuro-preview-config.toml"

# Catppuccin Mocha palette used for the terminal's 16 ANSI colors.
ANSI16 = [
    (69, 71, 90), (243, 139, 168), (166, 227, 161), (249, 226, 175),
    (137, 180, 250), (245, 194, 231), (148, 226, 213), (186, 194, 222),
    (108, 112, 134), (243, 139, 168), (166, 227, 161), (249, 226, 175),
    (137, 180, 250), (245, 194, 231), (148, 226, 213), (205, 214, 244),
]
DEFAULT_FG = "#cdd6f4"
DEFAULT_BG = "#1e1e2e"


def ansi256_rgb(n):
    if n < 16:
        return ANSI16[n]
    if n < 232:
        n -= 16
        levels = [0, 95, 135, 175, 215, 255]
        return (levels[n // 36], levels[(n // 6) % 6], levels[n % 6])
    v = 8 + (n - 232) * 10
    return (v, v, v)


SGR_RE = re.compile(r"\x1b\[([0-9;]*)m")


def rewrite_ansi(text):
    def repl(match):
        params = match.group(1).split(";") if match.group(1) else []
        out = []
        i = 0
        while i < len(params):
            p = params[i]
            if p in ("38", "48") and i + 2 < len(params) and params[i + 1] == "5":
                try:
                    r, g, b = ansi256_rgb(int(params[i + 2]))
                except ValueError:
                    out.append(p)
                    i += 1
                    continue
                out.extend([p, "2", str(r), str(g), str(b)])
                i += 3
                continue
            out.append(p)
            i += 1
        return "\x1b[" + ";".join(out) + "m"

    return SGR_RE.sub(repl, text)


def tmux(*args):
    return subprocess.run(["tmux", *args], check=True, capture_output=True)


def prepare_demo():
    shutil.rmtree(DEMO_ROOT, ignore_errors=True)
    os.makedirs(os.path.join(PROJECT, "src"))
    os.makedirs(os.path.join(PROJECT, "docs"))
    files = {
        "src/main.rs": 'fn main() {\n    println!("hello from kuro");\n}\n',
        "src/app.rs": (
            "use std::path::PathBuf;\n\n"
            "/// Holds the state of one browser tab.\n"
            "pub struct Tab {\n"
            "    pub cwd: PathBuf,\n"
            "    pub selected: usize,\n"
            "}\n\n"
            "impl Tab {\n"
            "    pub fn new(cwd: PathBuf) -> Self {\n"
            "        Self { cwd, selected: 0 }\n"
            "    }\n\n"
            "    pub fn next(&mut self, len: usize) {\n"
            "        if len > 0 {\n"
            "            let next = self.selected + 1;\n"
            "            self.selected = next % len;\n"
            "        }\n"
            "    }\n"
            "}\n"
        ),
        "src/config.rs": (
            "use serde::Deserialize;\n\n"
            "#[derive(Debug, Clone, Deserialize)]\n"
            "pub struct Config {\n"
            "    pub hidden_files: bool,\n"
            "    pub mouse: bool,\n"
            "    pub preview_cache: usize,\n"
            "}\n\n"
            "impl Default for Config {\n"
            "    fn default() -> Self {\n"
            "        Self {\n"
            "            hidden_files: false,\n"
            "            mouse: false,\n"
            "            preview_cache: 32,\n"
            "        }\n"
            "    }\n"
            "}\n"
        ),
        "Cargo.toml": (
            "[package]\n"
            'name = "kuro-demo"\n'
            'version = "0.1.0"\n'
            'edition = "2024"\n\n'
            "[dependencies]\n"
            'ratatui = "0.30"\n'
            'crossterm = "0.29"\n'
        ),
        "notes.txt": (
            "Todo\n"
            "----\n"
            "- [x] async preview workers\n"
            "- [x] built-in pager and hex viewer\n"
            "- [ ] try marks + batch rename\n"
        ),
        "README.md": (
            "# kuro demo\n\n"
            "Fast terminal-native file manager.\n\n"
            "## Features\n\n"
            "- three panes: parent, current, preview\n"
            "- syntax-highlighted previews\n"
            "- marks, tabs, dir sizes, undo/redo\n"
        ),
        "docs/guide.md": (
            "# Guide\n\n"
            "Press `?` to see every keybinding.\n"
            "Press `:` for command mode.\n"
        ),
    }
    for rel, content in files.items():
        with open(os.path.join(PROJECT, rel), "w") as fh:
            fh.write(content)

    with open(DEMO_CONFIG, "w") as fh:
        fh.write("version = 2\n\n[git]\nshow_status = true\n")

    # Initialize a tiny git repo so status badges (M / ?) appear in the demo.
    git_env = {
        **os.environ,
        "GIT_AUTHOR_NAME": "kuro",
        "GIT_AUTHOR_EMAIL": "kuro@example.com",
        "GIT_COMMITTER_NAME": "kuro",
        "GIT_COMMITTER_EMAIL": "kuro@example.com",
    }
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=PROJECT, check=True, env=git_env)
    subprocess.run(
        ["git", "add", "Cargo.toml", "README.md", "docs/guide.md", "src/"],
        cwd=PROJECT,
        check=True,
        env=git_env,
    )
    subprocess.run(["git", "commit", "-q", "-m", "init"], cwd=PROJECT, check=True, env=git_env)
    with open(os.path.join(PROJECT, "src/app.rs"), "a") as fh:
        fh.write("\n// Ready for async previews.\n")


class Recorder:
    def __init__(self):
        self.screens = []  # list of (timestamp, grid)
        self.stop = threading.Event()
        self.last_grid = None
        self.thread = None
        self.screen = pyte.Screen(COLS, ROWS)

    def snapshot(self):
        raw = subprocess.check_output(
            ["tmux", "capture-pane", "-t", SESSION, "-e", "-p"]
        ).decode("utf-8", "replace")
        # `tmux capture-pane -p` appends a trailing newline; strip it so pyte
        # does not scroll row 0 (the top pane border and titles) off-screen.
        lines = raw.splitlines()[:ROWS]
        text = rewrite_ansi("\r\n".join(lines))
        screen = pyte.Screen(COLS, ROWS)
        stream = pyte.Stream(screen)
        stream.feed(text)
        grid = []
        for y in range(ROWS):
            row = screen.buffer[y]
            cells = []
            for x in range(COLS):
                cell = row[x]
                ch = cell.data
                if not ch:
                    ch = " "
                cells.append(
                    (
                        ch[0],
                        cell.fg,
                        cell.bg,
                        bool(cell.bold),
                        bool(cell.reverse),
                    )
                )
            grid.append(tuple(cells))
        return tuple(grid)

    def capture_loop(self):
        while not self.stop.is_set():
            now = time.monotonic()
            try:
                grid = self.snapshot()
            except subprocess.CalledProcessError:
                return
            if grid != self.last_grid:
                self.screens.append((now, grid))
                self.last_grid = grid
            time.sleep(0.04)

    def start(self):
        self.thread = threading.Thread(target=self.capture_loop, daemon=True)
        self.thread.start()

    def finish(self):
        self.stop.set()
        self.thread.join()
        return self.screens


def send(*keys):
    tmux("send-keys", "-t", SESSION, *keys)


def main():
    binary = os.path.abspath(sys.argv[1])
    output = os.path.abspath(sys.argv[2])
    prepare_demo()
    subprocess.run(["tmux", "kill-session", "-t", SESSION], capture_output=True)
    tmux(
        "new-session",
        "-d",
        "-s",
        SESSION,
        "-x",
        str(COLS),
        "-y",
        str(ROWS),
        f"cd {PROJECT}/src && TERM=xterm-256color {binary} --config {DEMO_CONFIG}",
    )
    time.sleep(0.7)
    rec = Recorder()
    rec.start()

    def wait(seconds):
        time.sleep(seconds)

    wait(0.55)
    send("j"); wait(0.6)          # app.rs -> config.rs
    send("j"); wait(0.6)          # -> main.rs
    send("h"); wait(0.6)          # parent: src selected
    send("z"); wait(0.75)         # toggle recursive dir sizes
    send("j"); wait(0.55)         # Cargo.toml
    send("j"); wait(0.55)         # notes.txt
    send("j"); wait(0.65)         # README.md
    send("/"); wait(0.25)
    send("-l", "re"); wait(0.65)  # filter: README.md only
    send("Escape"); wait(0.55)
    send("f"); wait(0.25)
    send("-l", "main"); wait(0.25)
    send("Enter"); wait(0.95)     # search results
    send("Enter"); wait(0.7)      # jump to src/main.rs
    send("y"); wait(0.55)         # copy to clipboard
    send("h"); wait(0.5)          # parent: src selected
    send("k"); wait(0.5)          # docs/
    send("l"); wait(0.6)          # enter docs/
    send("p"); wait(0.9)          # paste main.rs
    send("u"); wait(0.95)         # undo paste
    end_time = time.monotonic()
    time.sleep(0.1)
    screens = rec.finish()
    # Hold the final frame for a moment so the loop is readable.
    subprocess.run(["tmux", "kill-session", "-t", SESSION], capture_output=True)

    # Drop async "Loading…" transient frames and keep the last screen of each state.
    cleaned = []
    for i, (ts, grid) in enumerate(screens):
        has_loading = any(
            "".join(c[0] for c in row).lstrip().startswith("│Loading…")
            or "│Loading…" in "".join(c[0] for c in row)
            for row in grid
        )
        if has_loading and i + 1 < len(screens):
            # skip only if this loading frame is very short-lived
            if screens[i + 1][0] - ts < 0.35:
                continue
        cleaned.append((ts, grid))

    frames = []
    for i, (ts, grid) in enumerate(cleaned):
        if i + 1 < len(cleaned):
            duration = cleaned[i + 1][0] - ts
        else:
            duration = max(1.0, end_time - ts)
        frames.append([ts, duration, grid])
    # Merge duplicate consecutive grids (can happen after dropping loading frames).
    merged = []
    for ts, duration, grid in frames:
        if merged and merged[-1][2] == grid:
            merged[-1][1] += duration
        else:
            merged.append([ts, duration, grid])
    merged[-1][1] = max(merged[-1][1], 1.2)

    rendered = render_frames([f[2] for f in merged])
    save_gif(rendered, [f[1] for f in merged], output)
    print(f"wrote {output}: {len(rendered)} frames, {sum(f[1] for f in merged):.1f}s")


def color_to_hex(value, default):
    if value == "default":
        return default
    if value.startswith("#"):
        return value
    return "#" + value


BOX_SEGMENTS = {
    "─": ("l", "r"),
    "│": ("u", "d"),
    "┌": ("r", "d"),
    "┐": ("l", "d"),
    "└": ("r", "u"),
    "┘": ("l", "u"),
    "╭": ("r", "d"),
    "╮": ("l", "d"),
    "╰": ("r", "u"),
    "╯": ("l", "u"),
    "├": ("u", "d", "r"),
    "┤": ("u", "d", "l"),
    "┬": ("l", "r", "d"),
    "┴": ("l", "r", "u"),
    "┼": ("l", "r", "u", "d"),
}


def draw_box_char(draw, ch, x, y, w, h, color):
    segs = BOX_SEGMENTS[ch]
    cx = x + w / 2
    cy = y + h / 2
    lw = 2
    if "l" in segs:
        draw.line([(x, cy), (cx, cy)], fill=color, width=lw)
    if "r" in segs:
        draw.line([(cx, cy), (x + w, cy)], fill=color, width=lw)
    if "u" in segs:
        draw.line([(cx, y), (cx, cy)], fill=color, width=lw)
    if "d" in segs:
        draw.line([(cx, cy), (cx, y + h)], fill=color, width=lw)


def render_frames(grids):
    mono_path = "/usr/share/fonts/liberation-mono-fonts/LiberationMono-Regular.ttf"
    mono_bold_path = "/usr/share/fonts/liberation-mono-fonts/LiberationMono-Bold.ttf"
    sans_path = "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf"
    font = ImageFont.truetype(mono_path, 15)
    font_bold = ImageFont.truetype(mono_bold_path, 15)
    title_font = ImageFont.truetype(sans_path, 13)

    probe = Image.new("RGB", (1, 1))
    cell_w = ImageDraw.Draw(probe).textlength("M", font=font)
    ascent, descent = font.getmetrics()
    cell_h = ascent + descent + 3

    pad_left = 20
    pad_right = 20
    title_h = 34
    pad_top = 8
    pad_bottom = 12
    win_w = int(round(COLS * cell_w)) + pad_left + pad_right
    win_h = title_h + pad_top + ROWS * cell_h + pad_bottom
    margin = 12
    canvas_w = win_w + 2 * margin
    canvas_h = win_h + 2 * margin

    results = []
    for grid in grids:
        img = Image.new("RGB", (canvas_w, canvas_h), "#11111b")
        draw = ImageDraw.Draw(img)
        # window
        draw.rounded_rectangle(
            [margin, margin, margin + win_w - 1, margin + win_h - 1],
            radius=12,
            fill=DEFAULT_BG,
            outline="#313244",
            width=2,
        )
        # title bar
        draw.rounded_rectangle(
            [margin + 1, margin + 1, margin + win_w - 2, margin + title_h],
            radius=11,
            fill="#181825",
        )
        draw.rectangle(
            [margin + 1, margin + title_h - 10, margin + win_w - 2, margin + title_h],
            fill="#181825",
        )
        cy = margin + title_h // 2
        for i, color in enumerate(["#f38ba8", "#f9e2af", "#a6e3a1"]):
            cx = margin + 20 + i * 18
            draw.ellipse([cx - 5.5, cy - 5.5, cx + 5.5, cy + 5.5], fill=color)
        title = "kuro"
        tw = draw.textlength(title, font=title_font)
        draw.text(
            (margin + win_w / 2 - tw / 2, cy),
            title,
            font=title_font,
            fill="#a6adc8",
            anchor="lm",
        )

        origin_x = margin + pad_left
        origin_y = margin + title_h + pad_top
        for r, row in enumerate(grid):
            y = origin_y + r * cell_h
            baseline = y + (cell_h + ascent - descent) / 2 - 1
            c = 0
            while c < COLS:
                ch, fg_raw, bg_raw, bold, reverse = row[c]
                fg = color_to_hex(fg_raw, DEFAULT_FG)
                bg = color_to_hex(bg_raw, DEFAULT_BG)
                if reverse:
                    fg, bg = bg, fg
                run_end = c + 1
                while run_end < COLS:
                    ch2, fg2_raw, bg2_raw, bold2, reverse2 = row[run_end]
                    fg2 = color_to_hex(fg2_raw, DEFAULT_FG)
                    bg2 = color_to_hex(bg2_raw, DEFAULT_BG)
                    if reverse2:
                        fg2, bg2 = bg2, fg2
                    if (fg2, bg2, bold2) != (fg, bg, bold):
                        break
                    run_end += 1
                x0 = origin_x + c * cell_w
                x1 = origin_x + run_end * cell_w
                if bg != DEFAULT_BG:
                    draw.rectangle([x0, y, x1 - 0.5, y + cell_h - 1], fill=bg)
                # Draw box-drawing glyphs as vector lines so pane borders stay connected.
                seg_start = None
                for i in range(c, run_end + 1):
                    ch = row[i][0] if i < run_end else None
                    if ch in BOX_SEGMENTS:
                        if seg_start is not None and i > seg_start:
                            text = "".join(row[j][0] for j in range(seg_start, i))
                            if text.strip():
                                draw.text(
                                    (origin_x + seg_start * cell_w, baseline),
                                    text,
                                    font=font_bold if bold else font,
                                    fill=fg,
                                    anchor="ls",
                                )
                        seg_start = None
                        draw_box_char(
                            draw, ch, origin_x + i * cell_w, y, cell_w, cell_h, fg
                        )
                    else:
                        if seg_start is None:
                            seg_start = i
                if seg_start is not None and seg_start < run_end:
                    text = "".join(row[j][0] for j in range(seg_start, run_end))
                    if text.strip():
                        draw.text(
                            (origin_x + seg_start * cell_w, baseline),
                            text,
                            font=font_bold if bold else font,
                            fill=fg,
                            anchor="ls",
                        )
                c = run_end
        results.append(img)
    return results


def save_gif(images, durations, output):
    # Build a shared 256-color palette from a montage of representative frames.
    sample_indices = sorted(
        set([0, len(images) // 4, len(images) // 2, (3 * len(images)) // 4, len(images) - 1])
    )
    w, h = images[0].size
    montage = Image.new("RGB", (w, h * len(sample_indices)))
    for i, idx in enumerate(sample_indices):
        montage.paste(images[idx], (0, i * h))
    palette_src = montage.quantize(colors=256, method=Image.Quantize.MEDIANCUT)

    p_frames = []
    ms = []
    for img, duration in zip(images, durations):
        q = img.quantize(palette=palette_src, dither=Image.Dither.NONE)
        p_frames.append(q)
        ms.append(max(20, int(round(duration * 1000 / 10.0)) * 10))
    p_frames[0].save(
        output,
        save_all=True,
        append_images=p_frames[1:],
        duration=ms,
        loop=0,
        optimize=True,
        disposal=1,
    )


if __name__ == "__main__":
    main()
