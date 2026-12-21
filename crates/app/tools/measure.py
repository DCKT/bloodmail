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

if len(sys.argv) != 4:
    sys.exit("usage: measure.py TOOLING_BINARY SYNTHETIC_DB OUTPUT_PARENT")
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

for density in ("comfortable", "compact"):
    (output / "settings.toml").write_text(f'density = "{density}"\n')
    startup = []
    for trial in range(5):
        result = run("--first-pixels")
        raw = result.stdout + result.stderr
        (output / f"{density}-startup-{trial}.log").write_text(raw)
        match = re.search(r"rune-first-pixels (\{[^\n]*\})", raw)
        entry = json.loads(match[1])
        entry["rss_mib"] = int(re.search(r"(\d+)\s+maximum resident set size", raw)[1]) / 2**20
        startup.append(entry)
    print(density)
    for field in ("headless_ms", "state_ms", "rss_mib"):
        values = [entry[field] for entry in startup]
        print(f"  {field}: median {statistics.median(values):.2f}, max {max(values):.2f}")
    trace = output / f"{density}.jsonl"
    result = run("--script", script, "--trace", trace)
    raw = result.stdout + result.stderr
    (output / f"{density}-trace.log").write_text(raw)
    rss_mib = int(re.search(r"(\d+)\s+maximum resident set size", raw)[1]) / 2**20
    print(f"  scripted peak RSS: {rss_mib:.1f} MiB")
    frames = [json.loads(line) for line in trace.read_text().splitlines()]
    frames = [frame for frame in frames if "quality" in frame]
    for label, lo, hi in (("ordinary", 300, 1030), ("bottom", 1300, 1599), ("jump", 2150, 2449)):
        values = [f["quality"]["cpu_ms"] for f in frames if lo <= f["t"] <= hi]
        print(f"  {label} frame CPU: p50 {statistics.median(values):.3f}, p95 {quantile(values, .95):.3f}, max {max(values):.3f} ms")
    tree = output / f"{density}-selection.json"
    run("--script", script, "--tree", tree, "--tree-at", "mark:ordinary,mark:bottom,mark:jump")
    for i, (position, key) in enumerate(((21, "t00020"), (100000, "t99999"), (20001, "t20000"))):
        result = json.loads(tree.with_name(f"{tree.stem}.{i}.json").read_text())
        elements = {row.get("key"): row for row in result["elements"]}
        if elements["status-pos"]["text"] != f"{position}/100000" or key not in elements:
            sys.exit(f"Selection check failed for {density} at position {position}")
        _, y, _, height = elements[key]["rect"]
        if y >= 694 or y + height <= 0:
            sys.exit(f"Selected row is offscreen for {density} at position {position}")
