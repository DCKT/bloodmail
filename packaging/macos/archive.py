"""Build and check a local macOS release archive inside package.sh's private stage."""

import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def output(*args, stderr=None):
    return subprocess.check_output(args, text=True, stderr=stderr)


def release_version():
    metadata = json.loads(output(
        "cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"
    ))
    versions = [p["version"] for p in metadata["packages"] if p["name"] == "app"]
    require(len(versions) == 1 and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", versions[0]),
            "Expected an app workspace version in major.minor.patch form")
    return versions[0]


def verify_metadata(app, version, build, arch):
    contents = app / "Contents"
    with (contents / "Info.plist").open("rb") as file:
        info = plistlib.load(file)
    expected = {
        "CFBundleIdentifier": "dev.runemail.app",
        "CFBundleExecutable": "rune-mail",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": build,
        "LSMinimumSystemVersion": "14.0",
        "CFBundleIconFile": "RuneMail",
        "CFBundleURLTypes": [{
            "CFBundleURLName": "dev.runemail.app.mailto",
            "CFBundleTypeRole": "Editor",
            "CFBundleURLSchemes": ["mailto"],
        }],
    }
    for key, value in expected.items():
        require(info.get(key) == value, f"Unexpected {key}")
    executable = contents / "MacOS/rune-mail"
    require(os.access(executable, os.X_OK), "Missing executable permission")
    require(output("/usr/bin/lipo", "-archs", executable).strip() == arch,
            "Unexpected executable architecture")
    commands = output("/usr/bin/otool", "-l", executable)
    # Intel builds targeting macOS before 10.14 can use the older load command.
    minimum = re.search(
        r"cmd LC_BUILD_VERSION\s+cmdsize [0-9]+\s+platform (?:1|MACOS)\s+minos ([0-9.]+)",
        commands,
    ) or re.search(r"cmd LC_VERSION_MIN_MACOSX\s+cmdsize [0-9]+\s+version ([0-9.]+)", commands)
    require(minimum and tuple(map(int, minimum[1].split("."))) <= (14, 0, 0),
            "Expected macOS deployment target at most 14.0")
    iconset = app.parent / "check.iconset"
    output("/usr/bin/iconutil", "-c", "iconset", "-o", iconset, contents / "Resources/RuneMail.icns")
    for size in (16, 32, 128, 256, 512):
        for suffix in ("", "@2x"):
            require((iconset / f"icon_{size}x{size}{suffix}.png").is_file(),
                    "Incomplete app icon")


def verify(app, version, build, arch):
    verify_metadata(app, version, build, arch)
    output("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
    details = output("/usr/bin/codesign", "-dv", app, stderr=subprocess.STDOUT).splitlines()
    require("Signature=adhoc" in details and "Identifier=dev.runemail.app" in details,
            "Invalid local signing identity")


def archive(app, version, build, arch):
    stage = app.parent
    release = stage / "release"
    release.mkdir()
    name = f"rune-mail-{version}-{build}-{arch}.zip"
    path = release / name
    output("/usr/bin/ditto", "-c", "-k", "--keepParent", "--norsrc", app, path)
    extracted = stage / "extracted"
    output("/usr/bin/ditto", "-x", "-k", path, extracted)
    verify(extracted / app.name, version, build, arch)
    checksum = subprocess.check_output(["/usr/bin/shasum", "-a", "256", name], cwd=release)
    (release / (name + ".sha256")).write_bytes(checksum)
    subprocess.run(["/usr/bin/shasum", "-a", "256", "-c", name + ".sha256"],
                   cwd=release, check=True)


if __name__ == "__main__":
    if sys.argv[1:] == ["--version"]:
        print(release_version())
    else:
        archive(Path(sys.argv[1]), *sys.argv[2:])
