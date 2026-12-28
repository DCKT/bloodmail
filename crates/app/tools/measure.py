#!/usr/bin/env python3
"""Measure a tooling release binary against an existing synthetic fixture."""
import json
import math
import os
from pathlib import Path
import re
import sqlite3
import statistics
import subprocess
import sys
import tempfile

densities = ("comfortable", "compact")
if sys.argv[-1] == "--compact-first":
    densities = densities[::-1]
    sys.argv.pop()
if len(sys.argv) != 4:
    sys.exit("usage: measure.py TOOLING_BINARY SYNTHETIC_DB OUTPUT_PARENT [--compact-first]")
binary, fixture, parent = (Path(arg).resolve() for arg in sys.argv[1:])
scratch = (Path(__file__).resolve().parents[3] / "target" / "tmp").resolve()
if not fixture.is_relative_to(scratch) or not parent.is_relative_to(scratch):
    sys.exit("Keep the synthetic fixture and reports under this checkout's target/tmp")
if not binary.is_file() or not os.access(binary, os.X_OK) or b"rune-first-pixels" not in binary.read_bytes():
    sys.exit("Build rune-mail with --release --features tooling before measuring")
if not fixture.is_file():
    sys.exit("Provide a generated fixture database")
with fixture.open("rb") as file:
    if file.read(16) != b"SQLite format 3\0":
        sys.exit("Provide a generated SQLite fixture")
try:
    with sqlite3.connect(fixture.as_uri() + "?mode=ro", uri=True) as db:
        row = db.execute("SELECT subject FROM threads WHERE id = 't00000'").fetchone()
        count = db.execute("SELECT COUNT(*) FROM thread_labels WHERE label_id = 'INBOX'").fetchone()[0]
except sqlite3.Error:
    sys.exit("Could not read the generated fixture")
if row != ("Welcome to rune-mail",) or count != 100000:
    sys.exit("Use a synthetic database from make-fixture --threads 100000")
parent.mkdir(parents=True, exist_ok=True)
output = Path(tempfile.mkdtemp(prefix="measurement-", dir=parent))
print(f"Raw measurements: {output}", flush=True)
script = Path(__file__).resolve().parents[1] / "scripts" / "performance.json"
env = dict(
    os.environ,
    TMPDIR=str(output),
    RUNE_MAIL_DB=str(fixture),
    RUNE_MAIL_OFFLINE="1",
    RUNE_MAIL_KEYS=str(output / "absent-keys.toml"),
    RUNE_MAIL_SETTINGS=str(output / "settings.toml"),
)

def run(*args):
    return subprocess.run(
        ["/usr/bin/time", "-l", str(binary), "--size", "1180x720", *map(str, args)],
        env=env, text=True, capture_output=True, check=True,
    )

def quantile(values, q):
    return sorted(values)[math.ceil(len(values) * q) - 1]

def check_view(tree, density, position):
    rows = json.loads(tree.read_text())["elements"]
    elements = {row["key"]: row for row in rows if "key" in row}
    label = f"{density} at {position} in {tree.name}"
    selected = f"t{position - 1:05d}"
    if elements["status-pos"]["text"] != f"{position}/100000" or selected not in elements:
        sys.exit(f"Wrong selection for {label}")
    _, top, _, height = elements["list-viewport"]["rect"]
    bottom = top + height
    _, y, _, step = elements[selected]["rect"]
    if y < top - 0.1 or y + step > bottom + 0.1:
        sys.exit(f"Selected thread is clipped for {label}")
    # Check every intersecting slot, including partial rows at either edge.
    for offset in range(math.floor((top - y + 0.1) / step), math.ceil((bottom - y - 0.1) / step)):
        key = f"t{position - 1 + offset:05d}"
        row = elements.get(key)
        if not row or abs(row["rect"][1] - y - offset * step) > 0.1:
            sys.exit(f"Missing or misplaced {key} for {label}")
        children = [el for el in rows if el["path"].startswith(row["path"] + "/")]
        index = position - 1 + offset
        fixed = ("Welcome to rune-mail", "HTML only newsletter", "A long read")
        has_button = any(el["role"] == "button" for el in children)
        has_subject = any(
            el.get("text") and (
                el["text"] == fixed[index] if index < len(fixed)
                else re.search(rf"#{index}(?:$|:)", el["text"])
            )
            for el in children
        )
        if not has_button or not has_subject:
            sys.exit(f"Missing action or subject for {key} for {label}")


print("First means first sample per density. Binary and fixture preflight warm caches. No cache flush.")
for density in densities:
    (output / "settings.toml").write_text(f'density = "{density}"\n')
    startup = []
    for trial in range(5):
        tree = output / f"{density}-launch-{trial}.json"
        result = run("--first-pixels", "--tree", tree, "--tree-at", "0")
        raw = result.stdout + result.stderr
        (output / f"{density}-startup-{trial}.log").write_text(raw)
        match = re.search(r"rune-first-pixels (\{[^\n]*\})", raw)
        entry = json.loads(match[1])
        if not entry["pixel_bytes"]:
            sys.exit("Empty first frame")
        check_view(tree, density, 1)
        entry["rss_mib"] = int(re.search(r"(\d+)\s+maximum resident set size", raw)[1]) / 2**20
        startup.append(entry)
    print(density)
    for field in ("headless_ms", "state_ms", "frame_cpu_ms", "readback_ms", "rss_mib"):
        first, *again = [entry[field] for entry in startup]
        print(f"  {field}: first {first:.2f}, next 4 median {statistics.median(again):.2f}, max {max(again):.2f}")
    trace = output / f"{density}.jsonl"
    result = run("--script", script, "--trace", trace)
    raw = result.stdout + result.stderr
    (output / f"{density}-trace.log").write_text(raw)
    rss_mib = int(re.search(r"(\d+)\s+maximum resident set size", raw)[1]) / 2**20
    print(f"  scripted peak RSS: {rss_mib:.1f} MiB")
    frames = [json.loads(line) for line in trace.read_text().splitlines()]
    frames = [frame for frame in frames if "quality" in frame]
    for label, lo, hi in (
        ("ordinary", 300, 1030), ("first G", 1300, 1599), ("first 20000j", 2150, 2449),
        ("repeat G", 2900, 3199), ("repeat 20000j", 3750, 4049),
    ):
        values = [f["quality"]["cpu_ms"] for f in frames if lo <= f["t"] <= hi]
        print(f"  {label} frame CPU: p50 {statistics.median(values):.3f}, p95 {quantile(values, .95):.3f}, max {max(values):.3f} ms")
    tree = output / f"{density}-selection.json"
    run("--script", script, "--tree", tree, "--tree-at",
        "mark:ordinary,mark:bottom,mark:jump,mark:bottom-again,mark:jump-again")
    for i, position in enumerate((21, 100000, 20001, 100000, 20001)):
        check_view(tree.with_name(f"{tree.stem}.{i}.json"), density, position)
    print("  All 5 launches and 5 navigation checkpoints passed")
