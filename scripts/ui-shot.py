"""Build Kwil with the frame harness, run one probe hidden, and write PNG captures.

The fast loop for GUI work: edit, run this, look at the PNGs.

    python -X utf8 scripts/ui-shot.py                  # usability probe (menu, zoom, settings, palette)
    python -X utf8 scripts/ui-shot.py desktop          # welcome, settings dark/light, editor
    python -X utf8 scripts/ui-shot.py usability --file notes.txt
    python -X utf8 scripts/ui-shot.py --no-build daily
    python -X utf8 scripts/ui-shot.py --list

Cargo builds directly with four jobs at below-normal priority in a separate
target directory, so it never thrashes the normal dev build. The window is
DWM-cloaked (`--hidden`), and settings, profile and workspace live in the
output directory. Each probe gets the fixture its harness assertions expect.
Each capture's SHA-256 is printed and written to `captures.txt`, so two runs
can be compared for pixel-identical output.

Captures are Kwil's own client-area pixels, title row and window buttons
included. Windows draws only the borders and the shadow, which cannot be read
from a cloaked window.
"""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import time
import uuid
import zlib

REPO = Path(__file__).resolve().parent.parent
CACHE = Path("E:/Development/_cache")
SMOKE = REPO / "examples" / "smoke"
TARGET_PREFIX = "kwil-uishot"
BUILD_TIMEOUT_S = 1800
RUN_TIMEOUT_S = 90
KILL_WAIT_S = 5
BUILD_JOBS = 4
PNG_LEVEL = 6
WIDE_LINES = 200
WIDE_REPEAT = 35
RENDERER_LINES = 200
WRAP_LINES = 260
WRAP_REPEAT = 60
WRAP_WORDS = 16
WRAP_FULL_LINES = 320
WRAP_FULL_REPEAT = 80
WRAP_LARGE_BYTES = 20_000_000
LETTERS = 26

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

EDITING_TEXT = """// Editing aids: guides, word highlight, change marks, column selection.
use std::collections::HashMap;

fn count(text: &str) -> HashMap<&str, usize> {
    let mut words = HashMap::new();
    for word in text.split_whitespace() {
        *words.entry(word).or_insert(0) += 1; // Grüße, 日本語

        if words.len() > 100 {
\t\t\treport(&words); // three tabs
        }
    }
    words
}

fn main() {
    let text = "the quick brown fox jumps over the lazy dog the end";
    match count(text).len() {
        0 => println!("no words"),
        // A long line that wraps: """ + "words and more words, " * 12 + """
        n => {
            println!("{n} words");
        }
    }
}
"""

FOLDER_PROBE_TEXT = "first\nkwil-native-folder-needle\n"

TAB_FILES = [
    "README.md", "a-very-long-file-name-that-has-to-be-shortened.toml", "app.log", "build.rs", "config.yaml",
    "count.rs", "deploy.sh", "index.html", "lib.rs", "main.rs", "notes.txt", "package.json", "query.sql",
    "release-notes.md", "server.log", "settings.toml", "split.rs", "style.css", "tests.rs",
]

SETTINGS_DEFAULT ="[files]\nrestore_session = false\n"
SETTINGS_NO_WRAP = SETTINGS_DEFAULT + "[editor]\nword_wrap = false\n"
SETTINGS_WRAP = SETTINGS_DEFAULT + "[editor]\nword_wrap = true\n"
# On a monitor scaled to 150%: as many characters as the usual size has at 100%.
SETTINGS_WRAP_SMALL = SETTINGS_WRAP + "[font]\nsize = 9.3\n"
SETTINGS_LIGHT = SETTINGS_DEFAULT + '[theme]\nname = "light"\n'


def sample_code(output):
    path = output / "sample.rs"
    path.write_text(SAMPLE_TEXT, encoding="utf-8")
    return path


def sample_editing(output):
    path = output / "editing.rs"
    path.write_bytes(EDITING_TEXT.encode("utf-8"))
    return path


def sample_tabs(output):
    # The title probe opens these one after another next to the sample.
    files = output / "workspace" / "files"
    files.mkdir(parents=True)
    for name in TAB_FILES:
        (files / name).write_text(f"{name}\n", encoding="utf-8")
    return sample_code(output)


def sample_wide(output):
    # Same as crates/ui-gpu/scripts/daily-use.ps1: both scrollbars must overflow.
    path = output / "example.txt"
    lines = (f"line {i} " + "wide text " * WIDE_REPEAT + f" END{i}" for i in range(WIDE_LINES))
    path.write_bytes("\n".join(lines).encode("utf-8"))
    # The save step compares the saved file with this untouched copy.
    shutil.copyfile(path, output / "original.txt")
    return path


def sample_wrap(output):
    # About 5 KB of short lines and one that wraps.
    path = output / "wrap.rs"
    lines = [f"let short = {i};" for i in range(WRAP_LINES)]
    lines[1] = "let long = " + "word and " * WRAP_REPEAT + ";"
    path.write_bytes("\n".join(lines).encode("utf-8"))
    return path


def sample_wrap_full(output):
    # Lines so long that every row of a very large window is full.
    path = output / "wrap-full.rs"
    # No word twice, or the marks for the word at the caret repaint every row.
    lines = [
        f"let line{i} = " + " ".join(f"value{i}_{k} + call{i}_{k}({k}{i});" for k in range(WRAP_FULL_REPEAT))
        for i in range(WRAP_FULL_LINES)
    ]
    lines = ["fn main() {", *lines, "}"]
    path.write_bytes("\n".join(lines).encode("utf-8"))
    return path


def sample_wrap_wide(output):
    path = output / "wrap-wide.txt"
    lines = [f"{i} " + "\u65e5\u672c\u8a9e\u306e\u6587\u7ae0\u3068 word " * WRAP_FULL_REPEAT for i in range(WRAP_FULL_LINES)]
    path.write_bytes("\n".join(lines).encode("utf-8"))
    return path


def sample_wrap_large(output):
    # 20 MB of ordinary lines, some of which wrap.
    path = output / "wrap-large.txt"
    block = "\n".join(f"line {i} " + "ordinary words " * (i % WRAP_WORDS) for i in range(WRAP_LINES)) + "\n"
    path.write_bytes((block * (WRAP_LARGE_BYTES // len(block) + 1)).encode("utf-8"))
    return path


def sample_renderer(output):
    # Same as scripts/measure-renderer.py: the typing step expects "line AA ...".
    path = output / "renderer.txt"
    lines = (
        f"line {chr(65 + i // LETTERS)}{chr(65 + i % LETTERS)} plain ASCII renderer fixture" for i in range(RENDERER_LINES)
    )
    path.write_text("\n".join(lines), encoding="utf-8")
    return path


def sample_smoke(output):
    # The markdown probe also opens example.log.gz from the workspace root and
    # expects exactly one folder-search hit on line two of folder-probe.txt.
    workspace = output / "workspace"
    shutil.copytree(SMOKE, workspace)
    # Bytes, not text: the probe expects LF line endings (line two starts at offset 6).
    (workspace / "folder-probe.txt").write_bytes(FOLDER_PROBE_TEXT.encode("utf-8"))
    return workspace / "README.md"


def sample_folder(output):
    # A small project: a few files that share words, one level of folders. It
    # is not the workspace root, where the hidden run keeps its recovery files.
    workspace = output / "word-tools"
    source = workspace / "src"
    source.mkdir(parents=True)
    (workspace / "logs").mkdir()
    path = source / "count.rs"
    path.write_bytes(SAMPLE_TEXT.encode("utf-8"))
    (source / "main.rs").write_bytes(b"mod count;\n\nfn main() {\n    // Splits the words again.\n    let words = count::count(TEXT);\n}\n")
    (source / "split.rs").write_bytes(b"/// Splits text into words.\npub fn split(text: &str) -> Vec<&str> {\n    text.split(' ').collect()\n}\n")
    (workspace / "README.md").write_bytes(b"# word-tools\n\nCounts words. All words.\n")
    (workspace / "Cargo.toml").write_bytes(b'[package]\nname = "word-tools"\n')
    (workspace / "logs" / "today.log").write_bytes(b"2026-12-28 10:00:00 INFO counted 9 words\n")
    # What the folder list shows and the searches leave out.
    (workspace / ".gitignore").write_bytes(b"target/\n.env\n")
    (workspace / ".env").write_bytes(b"MODE=test\n")
    (workspace / "target").mkdir()
    (workspace / "target" / "words.txt").write_bytes(b"words\n")
    if os.name == "nt":
        import _winapi

        _winapi.CreateJunction(str(workspace / "logs"), str(workspace / "linked-logs"))
    else:
        (workspace / "linked-logs").symlink_to(workspace / "logs", target_is_directory=True)
    return path


# name: (environment, fixture, settings, what it captures)
PROBES = {
    "search": ({"KWIL_SEARCH_PROBE": "1"}, sample_folder, SETTINGS_DEFAULT, "find card, replace, docked folder search, preview, narrow and 100%"),
    "folder": ({"KWIL_FOLDER_PROBE": "1"}, sample_folder, SETTINGS_DEFAULT, "folder list with finder, search, vertical tabs, 800 px, narrow, 100%, hidden and shown again"),
    "folder-light": ({"KWIL_FOLDER_PROBE": "1"}, sample_folder, SETTINGS_LIGHT, "the folder probe in the light theme"),
    "search-light": ({"KWIL_SEARCH_PROBE": "1"}, sample_folder, SETTINGS_LIGHT, "the search probe in the light theme"),
    "usability": ({"KWIL_UI_USABILITY_CAPTURE": "1"}, sample_code, SETTINGS_DEFAULT, "menu, zoom, settings, keymap, palette"),
    "menus": ({"KWIL_MENUS_PROBE": "1"}, sample_code, SETTINGS_DEFAULT, "every menu, word wrap and whitespace toggles, context menu"),
    "compare": ({"KWIL_COMPARE_PROBE": "1"}, sample_code, SETTINGS_DEFAULT, "compare with the saved file"),
    "tab-menu": ({"KWIL_TAB_MENU_PROBE": "1"}, sample_code, SETTINGS_DEFAULT, "tab context menu"),
    "desktop": ({"KWIL_DESKTOP_WINDOW_PROBE": "1"}, sample_code, SETTINGS_DEFAULT, "welcome, file types, settings dark/light, editor"),
    "welcome": ({"KWIL_WELCOME_PROBE": "dismiss"}, sample_code, SETTINGS_DEFAULT, "welcome page and dismissal"),
    "daily": ({"KWIL_DAILY_USE_PROBE": "1"}, sample_wide, SETTINGS_NO_WRAP, "typing, undo/redo, save, zoom"),
    "editing": ({"KWIL_EDITING_PROBE": "1"}, sample_editing, SETTINGS_NO_WRAP, "guides, word highlight, change marks, column selection, wrapped, dark and light"),
    "markdown": ({"KWIL_MARKDOWN_PROBE": "1"}, sample_smoke, SETTINGS_DEFAULT, "markdown split, menu, preview, sections (later gzip/folder/presenter checks fail on CPU)"),
    "title": ({"KWIL_TITLE_PROBE": "1"}, sample_tabs, SETTINGS_DEFAULT, "title row: 1/4/20 tabs, window buttons, narrow, maximised, vertical, both themes, hit codes"),
    "settings-categories": ({"KWIL_SETTINGS_CATEGORIES_CAPTURE": "1"}, sample_code, SETTINGS_DEFAULT, "every settings category"),
    "wrap-input": ({"KWIL_WRAP_PROBE": "1"}, sample_wrap, SETTINGS_WRAP, "clicks, drags, keys and typing with word wrap: times and repaints in wrap-input.txt"),
    "wrap-window": ({"KWIL_WRAP_PROBE": "1", "KWIL_WRAP_WINDOW": "2560x1440"}, sample_wrap_full, SETTINGS_WRAP, "the same in a full 2560 x 1440 window"),
    "wrap-window-largest": ({"KWIL_WRAP_PROBE": "1", "KWIL_WRAP_WINDOW": "5120x2880-8"}, sample_wrap_full, SETTINGS_WRAP_SMALL, "the same in a full 5120 x 2880 window at the smallest zoom"),
    "wrap-window-wide": ({"KWIL_WRAP_PROBE": "1", "KWIL_WRAP_WINDOW": "5120x2880-8"}, sample_wrap_wide, SETTINGS_WRAP_SMALL, "the same with wide characters"),
    "wrap-input-large": ({"KWIL_WRAP_PROBE": "1"}, sample_wrap_large, SETTINGS_WRAP, "the same in a 20 MB file"),
    "renderer": ({"KWIL_RENDERER_PROBE": "1"}, sample_renderer, SETTINGS_NO_WRAP, "typing, scroll, repaint (frame counts)"),
}


def target_dir():
    return CACHE / "cargo-target" / f"{TARGET_PREFIX}-{REPO.name}"


def build():
    command = [
        "cargo", "build", "-p", "kwil", "--features", "kwil-ui-gpu/frame-harness",
        "--locked", "-j", str(BUILD_JOBS), "--target-dir", str(target_dir()),
    ]
    print("build: " + subprocess.list2cmdline(command), flush=True)
    started = time.monotonic()
    process = subprocess.Popen(
        command, cwd=REPO, stdin=subprocess.DEVNULL,
        creationflags=subprocess.BELOW_NORMAL_PRIORITY_CLASS | subprocess.CREATE_NO_WINDOW,
    )
    try:
        print(f"build: started owned PID {process.pid}", flush=True)
        code = process.wait(timeout=BUILD_TIMEOUT_S)
    except subprocess.TimeoutExpired:
        raise SystemExit(f"build timed out after {BUILD_TIMEOUT_S} s") from None
    finally:
        if process.poll() is None:
            # Cargo may be a rustup proxy. Stop its compiler tree before the proxy exits.
            try:
                subprocess.run(
                    ["taskkill", "/PID", str(process.pid), "/T", "/F"],
                    timeout=KILL_WAIT_S, check=True, creationflags=subprocess.CREATE_NO_WINDOW,
                )
            finally:
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=KILL_WAIT_S)
    if code != 0:
        raise SystemExit(f"build failed with exit code {code}")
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
        raise ValueError("not a BMP")
    offset, = struct.unpack_from("<I", data, 10)
    width, height, _, bits = struct.unpack_from("<iiHH", data, 18)
    if bits not in (24, 32):
        raise ValueError(f"{bits}-bit BMP is not supported")
    channels = bits // 8
    stride = (width * channels + 3) & ~3
    top_down = height < 0
    height = abs(height)
    rows = []
    for y in range(height):
        start = offset + (y if top_down else height - 1 - y) * stride
        row = data[start: start + width * channels]
        rgb = bytearray(width * 3)
        rgb[0::3] = row[2::channels]
        rgb[1::3] = row[1::channels]
        rgb[2::3] = row[0::channels]
        rows.append(b"\x00" + bytes(rgb))

    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    idat = zlib.compress(b"".join(rows), PNG_LEVEL)
    png.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", idat) + chunk(b"IEND", b""))
    return width, height


def run(exe, probe, output, file, renderer, extra_env):
    probe_env, fixture, settings, _ = PROBES[probe]
    profile = output / "profile" / "kwil"
    profile.mkdir(parents=True)
    (profile / "settings.toml").write_text(settings, encoding="utf-8")
    sample = fixture(output)
    if file is not None:
        sample = output / file.name
        shutil.copyfile(file, sample)
    env = {key: value for key, value in os.environ.items() if not key.startswith("KWIL_")}
    env.update(
        APPDATA=str(output / "profile"),
        LOCALAPPDATA=str(output / "local"),
        XDG_CONFIG_HOME=str(output / "profile"),
        KWIL_WORKSPACE_ROOT=str(output / "workspace"),
        # Hidden IPC requires this prefix and caps the namespace at 48 bytes.
        KWIL_INSTANCE_NAMESPACE=f"kwil-test-{uuid.uuid4().hex}",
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
        print(f"probe exited {code}; see {output / 'stderr.txt'}", file=sys.stderr)
    return elapsed, code == 0 and not failure.exists()


def convert(output):
    lines = []
    failed = 0
    for bmp in sorted(output.glob("*.bmp")):
        png = bmp.with_suffix(".png")
        try:
            width, height = bmp_to_png(bmp, png)
        except (ValueError, struct.error) as error:
            failed += 1
            print(f"  {bmp.name}: not converted ({error})", file=sys.stderr)
            continue
        digest = hashlib.sha256(bmp.read_bytes()).hexdigest()
        lines.append(f"{digest}  {width}x{height}  {png.name}")
        print(f"  {png}  {width}x{height}  {digest[:12]}")
    (output / "captures.txt").write_text("".join(line + "\n" for line in lines), encoding="utf-8")
    return len(lines), failed


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("probe", nargs="?", default="usability", choices=sorted(PROBES))
    parser.add_argument("--file", type=Path, help="open a copy of this file instead of the probe's fixture")
    parser.add_argument("--renderer", choices=["cpu", "auto", "gpu"], default="cpu")
    parser.add_argument("--no-build", action="store_true", help="reuse the last ui-shot build")
    parser.add_argument("--out", type=Path, help="new output directory (default: a new folder under _cache/kwil-ui-shot)")
    parser.add_argument("--env", action="append", default=[], metavar="KEY=VALUE", help="extra probe environment")
    parser.add_argument("--list", action="store_true", help="list probes and exit")
    args = parser.parse_args()
    if args.list:
        for name, (_, _, _, what) in sorted(PROBES.items()):
            print(f"{name:20} {what}")
        return
    if os.name != "nt":
        parser.error("ui-shot drives the DWM-cloaked Windows window only")
    extra_env = {}
    for item in args.env:
        key, sep, value = item.partition("=")
        if not sep:
            parser.error(f"--env expects KEY=VALUE, got {item}")
        extra_env[key] = value
    stamp = time.strftime("%Y%m%d-%H%M%S")
    output = (args.out or CACHE / "kwil-ui-shot" / f"{args.probe}-{stamp}-{os.getpid()}").resolve()
    if output.exists():
        parser.error(f"{output} already exists; choose a new --out folder")
    file = args.file.resolve(strict=True) if args.file else None
    total = time.monotonic()
    build_s = 0.0 if args.no_build else build()
    output.mkdir(parents=True)
    run_s, ok = run(executable(), args.probe, output, file, args.renderer, extra_env)
    print(f"captures in {output}:")
    count, failed = convert(output)
    print(f"timing: build {build_s:.1f} s, run {run_s:.1f} s, total {time.monotonic() - total:.1f} s, {count} captures")
    if not ok or failed or count == 0:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
