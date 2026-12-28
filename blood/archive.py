"""Publish a verified, local Bloodmail bundle and its checksum as one directory."""

import ctypes
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def output(*args):
    return subprocess.check_output(args, text=True, stderr=subprocess.STDOUT)


def verify(app, version, build):
    contents = app / "Contents"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    expected = {
        "CFBundleIdentifier": "dev.runemail.blood",
        "CFBundleDisplayName": "Bloodmail",
        "CFBundleName": "Bloodmail",
        "CFBundleExecutable": "bloodmail",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": build,
        "LSMinimumSystemVersion": "15.0",
        "CFBundleIconFile": "RuneMail",
    }
    for key, value in expected.items():
        require(info.get(key) == value, f"Unexpected {key}")
    require("CFBundleURLTypes" not in info, "Unexpected demo URL registration")
    for name in ("bloodmail", "bloodmail-cli"):
        exe = contents / "MacOS" / name
        require(os.access(exe, os.X_OK), f"Missing executable permission for {name}")
        require(output("/usr/bin/lipo", "-archs", exe).strip() == "arm64", "Unexpected architecture")
        commands = output("/usr/bin/otool", "-l", exe)
        require(re.search(r"cmd LC_BUILD_VERSION\s+cmdsize [0-9]+\s+platform (?:1|MACOS)\s+minos 15\.0\s", commands),
                "Expected macOS deployment target 15.0")
    icon = contents / "Resources" / "RuneMail.icns"
    dimensions = output("/usr/bin/sips", "-g", "pixelHeight", "-g", "pixelWidth", icon)
    require("pixelHeight: 1024" in dimensions and "pixelWidth: 1024" in dimensions, "Invalid icon")
    require((contents / "Resources" / "fixture.db").is_file(), "Missing bundled mailbox")
    license_path = contents / "Resources" / "LICENSE"
    source_license = Path(__file__).resolve().parents[1] / "LICENSE"
    require(license_path.is_file() and license_path.read_bytes() == source_license.read_bytes(),
            "Missing or unexpected bundled license")
    output("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
    details = output("/usr/bin/codesign", "-dv", app).splitlines()
    require("Signature=adhoc" in details and "Identifier=dev.runemail.blood" in details,
            "Expected the local Bloodmail signature")


def archive(app, destination, build):
    manifest = Path(__file__).with_name("native") / "package.blood"
    match = re.search(r'^\s*version: "([0-9]+\.[0-9]+\.[0-9]+)"', manifest.read_text(), re.M)
    require(match and re.fullmatch(r"[1-9][0-9]*", build), "Invalid version or build number")
    version = match[1]
    name = f"bloodmail-{version}-{build}-arm64"
    final = destination / name
    require(not final.exists() and not final.is_symlink(), "Archive already exists")
    stage = app.parent
    release = stage / "release"
    release.mkdir()
    zip_file = release / (name + ".zip")
    output("/usr/bin/ditto", "-c", "-k", "--keepParent", "--norsrc", app, zip_file)
    extracted = stage / "extracted"
    output("/usr/bin/ditto", "-x", "-k", zip_file, extracted)
    verify(extracted / app.name, version, build)
    checksum = zip_file.name + ".sha256"
    (release / checksum).write_bytes(subprocess.check_output(
        ["/usr/bin/shasum", "-a", "256", zip_file.name], cwd=release
    ))
    subprocess.run(["/usr/bin/shasum", "-a", "256", "-c", checksum], cwd=release, check=True)
    destination.mkdir(exist_ok=True)
    # RENAME_EXCL publishes both files together and refuses concurrent replacements.
    rename = ctypes.CDLL(None, use_errno=True).renamex_np
    rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int
    if rename(os.fsencode(release), os.fsencode(final), 0x4) != 0:
        raise OSError(ctypes.get_errno(), "Could not publish archive")
    print(f"Published {final}")


if __name__ == "__main__":
    archive(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3])
