#!/bin/sh
set -eu

if [ "$#" -lt 3 ] || [ "$#" -gt 4 ]; then
    printf 'Usage: %s NEW_BUNDLE BLOOD_GUI BLOOD_CLI [BUILD]\n' "$0" >&2
    exit 2
fi
repo_dir=$(CDPATH='' cd -P -- "$(dirname -- "$0")/.." && pwd -P)
app="$1"
gui="$2"
cli="$3"
build=${4:-1}
case "$build" in
    0*|*[!0-9]*) printf 'Expected a positive build number.\n' >&2; exit 2 ;;
esac
if [ -e "$app" ] || [ -L "$app" ]; then
    printf 'Bundle already exists.\n' >&2
    exit 2
fi
resources="$app/Contents/Resources"
macos="$app/Contents/MacOS"
plist="$app/Contents/Info.plist"
version=$(sed -nE 's/^[[:space:]]*version: "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' "$repo_dir/blood/native/package.blood")
if [ -z "$version" ]; then
    printf 'Expected a Blood app version in major.minor.patch form.\n' >&2
    exit 2
fi
mkdir -p "$resources" "$macos"
cp "$gui" "$macos/bloodmail"
cp "$cli" "$macos/bloodmail-cli"
cp "$repo_dir/LICENSE" "$resources/LICENSE"
cp "$repo_dir/packaging/macos/Info.plist" "$plist"
/usr/bin/plutil -replace CFBundleIdentifier -string dev.runemail.blood "$plist"
/usr/bin/plutil -replace CFBundleDisplayName -string Bloodmail "$plist"
/usr/bin/plutil -replace CFBundleName -string Bloodmail "$plist"
/usr/bin/plutil -replace CFBundleExecutable -string bloodmail "$plist"
/usr/bin/plutil -replace CFBundleShortVersionString -string "$version" "$plist"
/usr/bin/plutil -replace CFBundleVersion -string "$build" "$plist"
/usr/bin/plutil -replace LSMinimumSystemVersion -string 15.0 "$plist"
/usr/bin/plutil -remove CFBundleURLTypes "$plist"
fixture=$(mktemp -d /tmp/rune-mail-blood-package.XXXXXX)
trap 'rm -rf -- "$fixture"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
"$repo_dir/blood/make-fixture.sh" "$fixture/fixture.db"
cp "$fixture/fixture.db" "$resources/fixture.db"
iconset="$fixture/RuneMail.iconset"
mkdir "$iconset"
export CLANG_MODULE_CACHE_PATH="$fixture/module-cache" SWIFT_MODULECACHE_PATH="$fixture/module-cache"
/usr/bin/swift -module-cache-path "$fixture/module-cache" "$repo_dir/packaging/macos/icon.swift" "$iconset" "$repo_dir/logo.png"
# Package the PNG renditions directly so the build also works in a sandbox
# where iconutil cannot use the system icon services.
python3 - "$iconset" "$resources/RuneMail.icns" <<'PYTHON'
from pathlib import Path
import struct
import sys

iconset, output = map(Path, sys.argv[1:])
types = {
    16: ("icp4", "ic11"),
    32: ("icp5", "ic12"),
    128: ("ic07", "ic13"),
    256: ("ic08", "ic14"),
    512: ("ic09", "ic10"),
}
chunks = bytearray()
for size, codes in types.items():
    for scale, code in enumerate(codes, 1):
        suffix = "@2x" if scale == 2 else ""
        png = (iconset / f"icon_{size}x{size}{suffix}.png").read_bytes()
        if png[:8] != b"\x89PNG\r\n\x1a\n" or struct.unpack(">II", png[16:24]) != (size * scale,) * 2:
            sys.exit("Invalid icon rendition")
        chunks.extend(struct.pack(">4sI", code.encode(), len(png) + 8))
        chunks.extend(png)
output.write_bytes(struct.pack(">4sI", b"icns", len(chunks) + 8) + chunks)
PYTHON
/usr/bin/plutil -lint "$plist"
/usr/bin/codesign --force --sign - --timestamp=none "$macos/bloodmail-cli"
/usr/bin/codesign --force --sign - --timestamp=none "$app"
/usr/bin/codesign --verify --deep --strict "$app"
