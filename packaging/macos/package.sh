#!/bin/bash
set -euo pipefail

fail() { printf '%s\n' "$*" >&2; exit 1; }
if [[ $# == 2 && $1 == --archive ]]; then
    [[ $2 =~ ^[1-9][0-9]*$ ]] || fail "Expected a positive decimal build number without leading zeros"
    build=$2
elif [[ $# != 0 && ( $# != 1 || $1 != --for-run ) ]]; then
    fail "Usage: package.sh [--for-run | --archive BUILD]"
fi
[[ ${CARGO_TARGET_DIR:-} == /* && ${TMPDIR:-} == /* ]] ||
    fail "Set absolute CARGO_TARGET_DIR and TMPDIR"
root=$(cd "$(dirname "$0")/../.." && pwd -P)
target=$(cd "$CARGO_TARGET_DIR" && pwd -P)
scratch=$(cd "$TMPDIR" && pwd -P)
workspace_target=$(python3 -c 'from pathlib import Path; import sys; print(Path(sys.argv[1]).resolve())' "$root/target")
[[ "$target" != "$workspace_target" && "$target" != "$workspace_target/release" && "$target" != "$workspace_target/release/"* ]] ||
    fail "Use a build directory separate from the workspace release"
[[ ! -L "$target/release" && ! -L "$target/release/rune-mail" ]] || fail "The release output must be inside the selected build directory"
out="$target/rune-mail.app"
if [[ ${1:-} == --archive ]]; then
    [[ ! -L "$target/archives" ]] || fail "Refusing symlinked archives directory"
    version=$(cd "$root" && python3 packaging/macos/archive.py --version)
    arch=$(/usr/bin/uname -m)
    [[ "$arch" == arm64 || "$arch" == x86_64 ]] || fail "Unexpected architecture"
    mkdir -p "$target/archives"
    out="$target/archives/rune-mail-$version-$build-$arch"
    [[ ! -e "$out" && ! -L "$out" ]] || fail "Archive already exists: $out"
elif [[ ${1:-} == --for-run ]]; then
    [[ ! -L "$target/run" ]] || fail "Refusing symlinked run directory"
    mkdir -p "$target/run"
    out="$target/run/rune-mail.app"
    [[ ! -L "$out" && ( ! -e "$out" || -f "$out/Contents/Resources/just-run" ) ]] ||
        fail "Refusing to replace an unmanaged bundle: $out"
else
    [[ ! -e "$out" && ! -L "$out" ]] || fail "Bundle already exists: $out"
fi
(cd "$root" && cargo build --locked --offline --release --target-dir "$target" -p app --bin rune-mail)

if [[ ${1:-} == --for-run && "$out/Contents/MacOS/rune-mail" -nt "$target/release/rune-mail" &&
      "$out" -nt "$root/packaging/macos/Info.plist" && "$out" -nt "$root/packaging/macos/icon.swift" &&
      "$out" -nt "$root/logo.png" && "$out" -nt "$0" ]] && /usr/bin/codesign --verify --strict "$out"; then
    exit 0
fi

stage=$(mktemp -d "$target/.rune-mail-bundle.XXXXXX")
scratch_stage=$(mktemp -d "$scratch/package-icon.XXXXXX")
trap 'rm -rf "$stage" "$scratch_stage"' EXIT
app="$stage/rune-mail.app"
resources="$app/Contents/Resources"
iconset="$scratch_stage/RuneMail.iconset"
mkdir -p "$app/Contents/MacOS" "$resources" "$iconset"
cp "$root/packaging/macos/Info.plist" "$app/Contents/Info.plist"
cp "$target/release/rune-mail" "$app/Contents/MacOS/rune-mail"
if [[ ${1:-} == --for-run ]]; then
    touch "$resources/just-run"
elif [[ ${1:-} == --archive ]]; then
    /usr/bin/plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
    /usr/bin/plutil -replace CFBundleVersion -string "$build" "$app/Contents/Info.plist"
fi
export CLANG_MODULE_CACHE_PATH="$scratch_stage/module-cache"
export SWIFT_MODULECACHE_PATH="$scratch_stage/module-cache"
/usr/bin/swift -module-cache-path "$scratch_stage/module-cache" "$root/packaging/macos/icon.swift" "$iconset" "$root/logo.png"
/usr/bin/iconutil --convert icns --output "$resources/RuneMail.icns" "$iconset"
/usr/bin/plutil -lint "$app/Contents/Info.plist"
/usr/bin/codesign --force --sign - --timestamp=none "$app"
/usr/bin/codesign --verify --strict --verbose=2 "$app"
artifact="$app"
if [[ ${1:-} == --archive ]]; then
    python3 "$root/packaging/macos/archive.py" "$app" "$version" "$build" "$arch"
    artifact="$stage/release"
fi
python3 - "$artifact" "$out" "${1:-}" <<'PY'
import ctypes
import os
import sys

rename = ctypes.CDLL(None, use_errno=True).renamex_np
rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
rename.restype = ctypes.c_int
RENAME_SWAP = 0x2
RENAME_EXCL = 0x4
# Only the managed launch copy can be exchanged with the staging directory.
flags = RENAME_SWAP if sys.argv[3] == "--for-run" and os.path.exists(sys.argv[2]) else RENAME_EXCL
if rename(os.fsencode(sys.argv[1]), os.fsencode(sys.argv[2]), flags) != 0:
    sys.exit(f"Could not publish output: {os.strerror(ctypes.get_errno())}")
PY
printf 'Created %s\n' "$out"
