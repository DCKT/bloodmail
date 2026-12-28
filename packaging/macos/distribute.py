"""Owner-operated signing and notarization of a trusted local M20A build."""

import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import stat
import sys
import zipfile
import tempfile

import archive
from archive import require

ROOT = Path(__file__).resolve().parents[2]
CODESIGN = "/usr/bin/codesign"
XCRUN = "/usr/bin/xcrun"
DITTO = "/usr/bin/ditto"


def run(*args):
    # Avoid echoing tool diagnostics, profile names or notary submission IDs.
    try:
        result = subprocess.run(args, capture_output=True, text=True, check=True,
                                stdin=subprocess.DEVNULL, timeout=3600)
    except subprocess.TimeoutExpired:
        raise SystemExit("Distribution step timed out. Check Apple status before retrying.") from None
    except (OSError, subprocess.CalledProcessError):
        raise SystemExit(f"Distribution failed during {Path(args[0]).name}") from None
    return result.stdout + result.stderr if args[:2] == (CODESIGN, "-dv") else result.stdout


def verify_identity(app, identity, team):
    run(CODESIGN, "--verify", "--deep", "--strict", app)
    details = run(CODESIGN, "-dv", "--verbose=4", app).splitlines()
    require("Identifier=dev.runemail.app" in details and
            f"TeamIdentifier={team}" in details and
            next((line for line in details if line.startswith("Authority=")), "") == f"Authority={identity}",
            "Unexpected Developer ID signature")
    require(any(line.startswith("CodeDirectory ") and "(runtime)" in line for line in details)
            and any(re.fullmatch(r"Timestamp=(?!none$).+", line) for line in details),
            "Missing hardened runtime or secure timestamp")


def checksum(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return f"{digest.hexdigest()}  {path.name}\n"


def check_members(path):
    # This application currently has no frameworks, plugins or helper binaries.
    prefix = "rune-mail.app/Contents/"
    files = {prefix + item for item in (
        "Info.plist", "_CodeSignature/CodeResources", "MacOS/rune-mail", "Resources/RuneMail.icns"
    )}
    directories = {"rune-mail.app/", prefix, prefix + "_CodeSignature/",
                   prefix + "MacOS/", prefix + "Resources/"}
    try:
        with zipfile.ZipFile(path) as package:
            for entry in package.infolist():
                allowed = directories if entry.is_dir() else files
                kind = stat.S_IFDIR if entry.is_dir() else stat.S_IFREG
                require(entry.orig_filename in allowed and stat.S_IFMT(entry.external_attr >> 16) == kind,
                        "Unexpected entry in local archive")
                allowed.remove(entry.orig_filename)
    except zipfile.BadZipFile:
        raise SystemExit("Invalid local ZIP") from None
    require(not files, "Missing local archive contents")


def publish(staged, output):
    rename = ctypes.CDLL(None, use_errno=True).renamex_np
    rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
    if rename(os.fsencode(staged), os.fsencode(output), 0x4) != 0:  # RENAME_EXCL
        raise SystemExit("Could not publish distribution directory exclusively")


def distribute(target, version, build, arch, config):
    identity = config.get("RUNE_MAIL_DEVELOPER_ID", "")
    team = config.get("RUNE_MAIL_TEAM_ID", "")
    profile = config.get("RUNE_MAIL_NOTARY_PROFILE", "")
    require(re.fullmatch(r"[A-Z0-9]{10}", team), "Set RUNE_MAIL_TEAM_ID")
    require(re.fullmatch(r"Developer ID Application: [^\r\n]+ \(" + team + r"\)", identity),
            "Set RUNE_MAIL_DEVELOPER_ID to the full certificate name for the expected team")
    require(profile.strip() and profile.isprintable() and not profile.startswith("-"),
            "Set RUNE_MAIL_NOTARY_PROFILE to an existing profile name")
    require(re.fullmatch(r"[1-9][0-9]*", build), "Expected a positive build number")
    require(arch in ("arm64", "x86_64"), "Unsupported architecture")
    name = f"rune-mail-{version}-{build}-{arch}"
    source = target / "archives" / name
    releases = target / "distribution"
    destination = releases / name
    zip_name = name + ".zip"
    digest_name = zip_name + ".sha256"
    for path in (source.parent, source, source / zip_name, source / digest_name, releases, destination):
        require(not path.is_symlink(), "Refusing symlinked distribution path")
    require(not destination.exists(), "Distribution already exists")
    releases.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".staging-", dir=releases) as directory:
        stage = Path(directory)
        original = stage / zip_name
        shutil.copyfile(source / zip_name, original)
        require(checksum(original) == (source / digest_name).read_text(), "Invalid input checksum")
        check_members(original)
        run(DITTO, "-x", "-k", original, stage / "input")
        app = stage / "input/rune-mail.app"
        require(not any(p.is_symlink() for p in (stage / "input").rglob("*")), "Unexpected link in bundle")
        archive.verify(app, version, build, arch)
        run(CODESIGN, "--force", "--sign", identity, "--options", "runtime", "--timestamp", app)
        verify_identity(app, identity, team)
        submission = stage / "submit.zip"
        run(DITTO, "-c", "-k", "--keepParent", app, submission)
        reply = run(XCRUN, "notarytool", "submit", submission, "--keychain-profile", profile,
                    "--wait", "--timeout", "45m", "--output-format", "json")
        result = json.loads(reply)
        require(isinstance(result, dict) and result.get("status") == "Accepted",
                "Notarization was not accepted. Review the submission with Apple.")
        run(XCRUN, "stapler", "staple", app)
        run(XCRUN, "stapler", "validate", app)
        release = stage / "release"
        release.mkdir()
        final = release / zip_name
        run(DITTO, "-c", "-k", "--sequesterRsrc", "--keepParent", app, final)
        run(DITTO, "-x", "-k", final, stage / "final")
        extracted = stage / "final/rune-mail.app"
        archive.verify_metadata(extracted, version, build, arch)
        verify_identity(extracted, identity, team)
        run(XCRUN, "stapler", "validate", extracted)
        run("/usr/sbin/spctl", "--assess", "--type", "execute", extracted)
        (release / digest_name).write_text(checksum(final))
        publish(release, destination)
    return destination


def main():
    require(len(sys.argv) == 3 and sys.argv[1] == "--sign-and-submit",
            "Usage: distribute.py --sign-and-submit BUILD")
    os.chdir(ROOT)
    for key in ("CARGO_TARGET_DIR", "TMPDIR"):
        directory = Path(os.environ.get(key, ""))
        require(directory.is_absolute() and directory.is_dir(), f"Set {key} to an absolute directory")
    target = Path(os.environ["CARGO_TARGET_DIR"]).resolve()
    workspace = (ROOT / "target").resolve()
    require(target != workspace and workspace / "release" not in (target, *target.parents),
            "Choose a separate build directory")
    try:
        result = distribute(target, archive.release_version(), sys.argv[2], os.uname().machine, os.environ)
    except (OSError, ValueError, subprocess.SubprocessError):
        raise SystemExit("Distribution failed during input, output or metadata verification") from None
    print(f"Verified distribution archive in {result}")


if __name__ == "__main__":
    main()
