#!/bin/sh
set -eu

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ] || [ -e "$1" ] || [ -L "$1" ]; then
    printf 'Usage: %s NEW_ABSOLUTE_TEMP_DB [THREADS]\n' "$0" >&2
    exit 2
fi
case "$1" in
    /tmp/*|/private/tmp/*) ;;
    *) printf 'Use a new fixture path under /tmp.\n' >&2; exit 2 ;;
esac
repo_dir=$(CDPATH='' cd -P -- "$(dirname -- "$0")/.." && pwd -P)
umask 077

# Generate the demo from the same SQL the Blood writer applies.
python3 - "$repo_dir/blood/mail/migrations.blood" "$1" "$repo_dir/blood/fixtures/mailbox.sql" "${2:-511}" <<'PYTHON'
import os
import pathlib
import re
import sqlite3
import sys

source = pathlib.Path(sys.argv[1]).read_text()
sql = re.findall(r'priv const SCHEMA_V(\d+): str = """(.*?)"""', source, flags=re.DOTALL)
if not re.fullmatch(r"[1-9][0-9]{0,5}", sys.argv[4]) or not 2 <= int(sys.argv[4]) <= 100000:
    sys.exit("Fixture size must be from 2 to 100000 threads")
if [int(number) for number, _ in sql] != list(range(1, 7)):
    sys.exit("Unexpected Blood migration sequence")
path = pathlib.Path(sys.argv[2])
if not path.parent.resolve(strict=True).is_relative_to("/private/tmp"):
    sys.exit("Fixture directory must be under /private/tmp")
os.close(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600))
with sqlite3.connect(sys.argv[2]) as db:
    for version, migration in sql:
        db.executescript(migration)
        db.execute(f"PRAGMA user_version = {version}")
    fixture = pathlib.Path(sys.argv[3]).read_text()
    db.executescript(fixture.replace("i < 510", f"i < {int(sys.argv[4]) - 1}", 1))
PYTHON
