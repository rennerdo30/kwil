"""Build Kwil with the frame harness, run one probe hidden, and write PNG captures.

The fast loop for GUI work: edit, run this, look at the PNGs.

    python -X utf8 scripts/ui-shot.py                  # usability probe (menu, zoom, settings, palette)
    python -X utf8 scripts/ui-shot.py desktop          # welcome, settings dark/light, editor
    python -X utf8 scripts/ui-shot.py markdown --file notes.md
    python -X utf8 scripts/ui-shot.py --no-build usability
    python -X utf8 scripts/ui-shot.py --list

The build goes through the shared unity-tools machine queue into its own
target directory, so it never thrashes the normal dev build. The window is
DWM-cloaked (`--hidden`), and settings, profile and workspace live in the
output directory. Each capture's SHA-256 is printed and written to
`captures.txt`, so two runs can be compared for pixel-identical output.
"""

import argparse
import hashlib
import os
from pathlib import Path
import struct
import subprocess
import sys
import time
import zlib

REPO = Path(__file__).resolve().parent.parent
QUEUE = Path("E:/Development/renner-unity-tools/scripts/unity_tools.py")
CACHE = Path("E:/Development/_cache")
TARGET_PREFIX = "kwil-uishot"
BUILD_TIMEOUT_S = 1800
RUN_TIMEOUT_S = 60
KILL_WAIT_S = 5
BUILD_JOBS = 8
QUEUE_CPU = 4
BMP_HEADER = 54
BMP_BITS = 32

SAMPLE_TEXT = """// Kwil ui-shot sample: syntax colours, long lines, Unicode.
use std::collections::HashMap;

/// Counts words in a line of text.
fn count(text: &str) -> HashMap<&str, usize> {
    let mut words = HashMap::new();
    for word in text.split_whitespace() {
        *words.entry(word).or_insert(0) += 1; // Grüße, 日本語, emoji ✓
    }
    words
}

fn main() {
    let text = "the quick brown fox jumps over the lazy dog the end";
    for (word, n) in count(text) {
        println!("{word}: {n}");
    }
}
"""

SAMPLE_MARKDOWN = """# Kwil ui-shot

Some **bold**, *italic* and `code` text, with a [link](https://example.com).

## List

- first item
- second item with a longer line that should wrap in a narrow preview pane
- third item

| Column | Value |
| --- | --- |
| alpha | 1 |
| beta | 2 |

```rust
fn main() { println!("hello"); }
```
"""

# name: (environment, sample kind, what it captures)
PROBES = {
    "usability": ({"KWIL_UI_USABILITY_CAPTURE": "1"}, "text", "menu, zoom, settings, keymap, palette"),
    "desktop": ({"KWIL_DESKTOP_WINDOW_PROBE": "1"}, "text", "welcome, file types, settings dark/light, editor"),
    "welcome": ({"KWIL_WELCOME_PROBE": "1"}, "text", "welcome pages, small window, completion"),
    "daily": ({"KWIL_DAILY_USE_PROBE": "1"}, "text", "typing, undo/redo, save, zoom"),
    "markdown": ({"KWIL_MARKDOWN_PROBE": "1"}, "markdown", "markdown source, split and preview"),
    "settings-categories": ({"KWIL_SETTINGS_CATEGORIES_CAPTURE": "1"}, "text", "every settings category"),
    "renderer": ({"KWIL_RENDERER_PROBE": "1"}, "text", "typing, scroll, repaint (frame counts)"),
}


def target_dir():
    return CACHE / "cargo-target" / f"{TARGET_PREFIX}-{REPO.name}"


def build():
    command = [
        sys.executable, "-X", "utf8", str(QUEUE), "queue", "run",
        "--game", "kwil", "--workload", "heavy", "--cpu", str(QUEUE_CPU),
        "--process-priority", "below-normal", "--timeout", str(BUILD_TIMEOUT_S), "--",
        "cargo", "build", "-p", "kwil", "--features", "kwil-ui-gpu/frame-harness",
        "--locked", "-j", str(BUILD_JOBS), "--target-dir", str(target_dir()),
    ]
    print("build: " + " ".join(command[3:]), flush=True)
    started = time.monotonic()
    result = subprocess.run(command, cwd=REPO, timeout=BUILD_TIMEOUT_S + 60)
    if result.returncode != 0:
        raise SystemExit(f"build failed with exit code {result.returncode}")
    return time.monotonic() - started


def executable():
    name = "kwil.exe" if os.name == "nt" else "kwil"
    path = target_dir() / "debug" / name
    if not path.exists():
        raise SystemExit(f"{path} does not exist; run without --no-build first")
    return path


def bmp_to_png(bmp, png):
    data = bmp.read_bytes()
    if data[:2] != b"BM":
        raise ValueError(f"{bmp} is not a BMP")
    offset, = struct.unpack_from("<I", data, 10)
    width, height, _, bits = struct.unpack_from("<iiHH", data, 18)
    if bits != BMP_BITS:
        raise ValueError(f"{bmp}: {bits}-bit BMP, expected {BMP_BITS}")
    top_down = height < 0
    height = abs(height)
    stride = width * 4
    rows = []
    for y in range(height):
        source = y if top_down else height - 1 - y
        row = data[offset + source * stride: offset + (source + 1) * stride]
        rgb = bytearray(width * 3)
        rgb[0::3] = row[2::4]
        rgb[1::3] = row[1::4]
        rgb[2::3] = row[0::4]
        rows.append(b"\x00" + bytes(rgb))

    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    png.write_bytes(
        b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(b"".join(rows), 6)) + chunk(b"IEND", b"")
    )
    return width, height


def run(exe, probe, output, sample, renderer, extra_env):
    probe_env, kind, _ = PROBES[probe]
    output.mkdir(parents=True)
    profile = output / "profile" / "kwil"
    profile.mkdir(parents=True)
    (profile / "settings.toml").write_text("[files]\nrestore_session = false\n", encoding="utf-8")
    if sample is None:
        sample = output / ("sample.md" if kind == "markdown" else "sample.rs")
        sample.write_text(SAMPLE_MARKDOWN if kind == "markdown" else SAMPLE_TEXT, encoding="utf-8")
    env = {key: value for key, value in os.environ.items() if not key.startswith("KWIL_")}
    env.update(
        APPDATA=str(output / "profile"),
        LOCALAPPDATA=str(output / "local"),
        XDG_CONFIG_HOME=str(output / "profile"),
        KWIL_WORKSPACE_ROOT=str(output / "workspace"),
        KWIL_NO_UPDATE="1",
        KWIL_FRAME_SCRIPT="1",
        KWIL_CAPTURE_DIR=str(output),
    )
    env.update(probe_env)
    env.update(extra_env)
    flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
    started = time.monotonic()
    with (output / "stdout.txt").open("wb") as stdout, (output / "stderr.txt").open("wb") as stderr:
        process = subprocess.Popen(
            [str(exe), "--hidden", "--new-window", "--renderer", renderer, str(sample)],
            env=env, stdout=stdout, stderr=stderr, creationflags=flags,
        )
        print(f"run: started owned PID {process.pid} ({probe}, {renderer})", flush=True)
        try:
            code = process.wait(timeout=RUN_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            code = None
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=KILL_WAIT_S)
            print(f"run: closed owned PID {process.pid}", flush=True)
    elapsed = time.monotonic() - started
    failure = output / "harness-failure.txt"
    if failure.exists():
        print(f"harness failure:\n{failure.read_text(encoding='utf-8')}", file=sys.stderr)
    if code is None:
        print(f"probe timed out after {RUN_TIMEOUT_S} s; see {output}", file=sys.stderr)
    elif code != 0:
        print(f"probe exited {code}; see {output}/stderr.txt", file=sys.stderr)
    return elapsed, code == 0 and not failure.exists()


def convert(output):
    lines = []
    for bmp in sorted(output.glob("*.bmp")):
        png = bmp.with_suffix(".png")
        width, height = bmp_to_png(bmp, png)
        digest = hashlib.sha256(bmp.read_bytes()).hexdigest()
        lines.append(f"{digest}  {width}x{height}  {png.name}")
        print(f"  {png}  {width}x{height}  {digest[:12]}")
    (output / "captures.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return len(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("probe", nargs="?", default="usability", choices=sorted(PROBES))
    parser.add_argument("--file", type=Path, help="open this file instead of the built-in sample")
    parser.add_argument("--renderer", choices=["cpu", "auto", "gpu"], default="cpu")
    parser.add_argument("--no-build", action="store_true", help="reuse the last ui-shot build")
    parser.add_argument("--out", type=Path, help="output directory (default: a new folder under _cache/kwil-ui-shot)")
    parser.add_argument("--env", action="append", default=[], metavar="KEY=VALUE", help="extra probe environment")
    parser.add_argument("--list", action="store_true", help="list probes and exit")
    args = parser.parse_args()
    if args.list:
        for name, (_, _, what) in sorted(PROBES.items()):
            print(f"{name:20} {what}")
        return
    extra_env = {}
    for item in args.env:
        key, sep, value = item.partition("=")
        if not sep:
            parser.error(f"--env expects KEY=VALUE, got {item}")
        extra_env[key] = value
    total = time.monotonic()
    build_s = 0.0 if args.no_build else build()
    stamp = time.strftime("%Y%m%d-%H%M%S")
    output = (args.out or CACHE / "kwil-ui-shot" / f"{args.probe}-{stamp}-{os.getpid()}").resolve()
    sample = args.file.resolve(strict=True) if args.file else None
    run_s, ok = run(executable(), args.probe, output, sample, args.renderer, extra_env)
    print(f"captures in {output}:")
    count = convert(output)
    print(f"timing: build {build_s:.1f} s, run {run_s:.1f} s, total {time.monotonic() - total:.1f} s, {count} captures")
    if not ok:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
