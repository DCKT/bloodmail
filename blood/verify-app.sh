#!/bin/sh
set -eu

repo_dir=$(CDPATH='' cd -P -- "$(dirname -- "$0")/.." && pwd -P)
exe=${1:-"$repo_dir/target/blood/Bloodmail.app/Contents/MacOS/bloodmail"}
cli="$(dirname -- "$exe")/bloodmail-cli"
work=$(mktemp -d /tmp/rune-mail-blood-verify.XXXXXX)
trap 'rm -rf -- "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
export RUNE_MAIL_OFFLINE=1 RUNE_MAIL_DB="$work/mail.db" RUNE_MAIL_KEYS="$work/keys.toml"
export RUNE_MAIL_SETTINGS="$work/settings.toml"

python3 - "$repo_dir" <<'PY'
from pathlib import Path
import re
import sys

root = Path(sys.argv[1])
rust = (root / "crates/mail-core/src/store/mod.rs").read_text()
rust = rust.split("const MIGRATIONS:", 1)[1].split("\n];", 1)[0]
blood = (root / "blood/mail/migrations.blood").read_text()
expected = re.findall(r'r#"(.*?)"#', rust, re.S)
actual = re.findall(r'priv const SCHEMA_V\d+: str = """(.*?)"""', blood, re.S)
assert len(expected) == 6
assert [source.strip() for source in expected] == [source.strip() for source in actual]
PY
"$repo_dir/blood/make-fixture.sh" "$RUNE_MAIL_DB"
nm -j "$exe" > "$work/symbols"
grep -Fxq _rmail_ui_open "$work/symbols"
if grep -Eq '^(_rune_mail_run|___rust_alloc|_rust_begin_unwind)$' "$work/symbols"; then
    printf 'Expected the standalone Blood executable.\n' >&2
    exit 1
fi
"$exe" --fixture "$RUNE_MAIL_DB" --tree "$work/tree.json"
if [ -f "$(dirname -- "$exe")/../Resources/fixture.db" ]; then
    contents="$(dirname -- "$exe")/.."
    /usr/bin/codesign --verify --deep --strict "$contents/.."
    cmp "$repo_dir/LICENSE" "$contents/Resources/LICENSE"
    python3 - "$contents/Info.plist" <<'PY'
import plistlib
import sys

with open(sys.argv[1], "rb") as file:
    info = plistlib.load(file)
assert info["CFBundleIdentifier"] == "dev.runemail.blood"
assert info["CFBundleDisplayName"] == "Bloodmail"
assert info["CFBundleName"] == "Bloodmail"
assert info["CFBundleExecutable"] == "bloodmail"
assert "CFBundleURLTypes" not in info
PY
    "$exe" --demo-tree "$work/demo.json"
    cmp "$work/tree.json" "$work/demo.json"
    printf 'Bundled demo produced the same mailbox tree as a fresh fixture.\n'
fi
python3 - "$work/tree.json" "$cli" <<'PY'
import json
import subprocess
import sys

with open(sys.argv[1], encoding="utf-8") as file:
    tree = json.load(file)
assert tree["pane"] == "mailbox"
assert tree["title"] == "Inbox"
assert len(tree["rows"]) == 511
assert tree["rows"][0]["subject"] == "Welcome to Bloodmail"
assert tree["rows"][-1]["subject"] == "Fixture thread 510"
assert tree["status"].startswith("1 unread")

cli = sys.argv[2]
def run(*arguments):
    return subprocess.check_output([cli, *arguments], timeout=20, text=True)

assert run("--help").startswith("Usage: bloodmail-cli ")
assert len(run("inbox", "--limit", "3").splitlines()) == 3
assert "Testing the Bloodmail demo." in run("thread", "welcome")
assert "Welcome to Bloodmail" in run("search", "subject:Bloodmail")
assert len(run("search", "subject:Welcome").splitlines()) == 2
assert len(run("search", "--", "-is:starred").splitlines()) == 100
print("Offline CLI inbox, thread and search passed.")
PY
python3 "$repo_dir/blood/verify-fixture.py" "$exe" "$RUNE_MAIL_DB" "$work"
printf 'Windowless inspection passed using the Rust SQLite schema.\n'
