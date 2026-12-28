#!/bin/sh
set -eu

verify=0
archive=""
case "${1-}" in
    --verify) verify=1; shift ;;
    --archive)
        case "${2-}" in
            ""|0*|*[!0-9]*) printf 'Expected a positive build number.\n' >&2; exit 2 ;;
        esac
        archive="$2"
        verify=1
        shift 2
        ;;
esac
if [ "$#" -ne 0 ]; then
    printf 'Usage: %s [--verify | --archive BUILD]\n' "$0" >&2
    exit 2
fi

repo_dir=$(CDPATH='' cd -P -- "$(dirname -- "$0")/.." && pwd -P)
cd "$repo_dir/blood"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-15.0}"
export RUNE_MAIL_OFFLINE=1
build_dir="$repo_dir/target/blood"
mkdir -p "$build_dir"
work=$(mktemp -d "$build_dir/build.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
./blood --version
if [ "$verify" -eq 1 ]; then
    ./blood test --engine native
    ./blood check
    ./blood lint
fi
./blood build rune_mail.native.main -o "$work/bloodmail"
./blood build bloodmail_cli.main -o "$work/bloodmail-cli"
bundle='Bloodmail.app'
"$repo_dir/blood/package-app.sh" "$work/$bundle" "$work/bloodmail" "$work/bloodmail-cli" "${archive:-1}"
if [ "$verify" -eq 1 ]; then
    "$repo_dir/blood/verify-app.sh" "$work/$bundle/Contents/MacOS/bloodmail"
fi
if [ -n "$archive" ]; then
    python3 -B "$repo_dir/blood/archive.py" "$work/$bundle" "$build_dir/archives" "$archive"
    exit 0
fi
mv "$work/bloodmail" "$build_dir/bloodmail"
mv "$work/bloodmail-cli" "$build_dir/bloodmail-cli"
python3 - "$work/$bundle" "$build_dir/$bundle" <<'PYTHON'
import ctypes
import os
import pathlib
import sys

source, target = map(pathlib.Path, sys.argv[1:])
rename = ctypes.CDLL(None, use_errno=True).renamex_np
rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
rename.restype = ctypes.c_int
if target.is_symlink() or (target.exists() and not (target / "Contents" / "Resources" / "fixture.db").is_file()):
    sys.exit("Refusing to replace an unmanaged bundle")
flags = 0x2 if target.exists() else 0x4
if rename(os.fsencode(source), os.fsencode(target), flags) != 0:
    raise OSError(ctypes.get_errno(), "Could not publish Bloodmail.app")
PYTHON
printf 'Built %s/bloodmail, %s/bloodmail-cli and %s/%s\n' "$build_dir" "$build_dir" "$build_dir" "$bundle"
