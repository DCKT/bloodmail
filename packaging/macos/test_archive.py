"""Check an archive made by package.sh without launching the app."""

import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import unittest

import archive


SCRIPT = Path(__file__).resolve().with_name("package.sh")
ROOT = SCRIPT.parents[2]


class ArchiveTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"])
        self.addCleanup(temp.cleanup)
        self.scratch = Path(temp.name)

    def rejected(self, *args, target=None):
        env = dict(os.environ, TMPDIR=str(self.scratch))
        if target:
            env["CARGO_TARGET_DIR"] = str(target)
        result = subprocess.run([SCRIPT, "--archive", *args], env=env, cwd=ROOT,
                                text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        return result.stderr

    def test_build_numbers(self):
        for number in ("", "0", "03", "-1", "+1", "2.0", "x", "1/2", "1 ", "1\n"):
            with self.subTest(number=number):
                self.assertIn("positive decimal", self.rejected(number))
        self.assertIn("Usage", self.rejected())
        self.assertIn("Usage", self.rejected("1", "2"))

    def test_symlink(self):
        target = self.scratch / "fake"
        target.mkdir()
        (target / "archives").symlink_to(self.scratch)
        self.assertIn("symlinked archives", self.rejected("5", target=target))

    def test_contents_and_no_overwrite(self):
        version = archive.release_version()
        arch = archive.output("/usr/bin/uname", "-m").strip()
        name = f"rune-mail-{version}-{BUILD}-{arch}"
        folder = Path(os.environ["CARGO_TARGET_DIR"]) / "archives" / name
        checksum = (folder / (name + ".zip.sha256")).read_bytes()
        self.assertIn("Archive already exists", self.rejected(BUILD))
        self.assertEqual(checksum, (folder / (name + ".zip.sha256")).read_bytes())
        subprocess.run(["/usr/bin/shasum", "-a", "256", "-c", name + ".zip.sha256"],
                       cwd=folder, check=True)
        (self.scratch / (name + ".zip")).write_bytes(b"damaged")
        (self.scratch / (name + ".zip.sha256")).write_bytes(checksum)
        damaged = subprocess.run(["/usr/bin/shasum", "-a", "256", "-c", name + ".zip.sha256"],
                                 cwd=self.scratch, capture_output=True)
        self.assertNotEqual(damaged.returncode, 0)
        self.assertIn(b"FAILED", damaged.stdout)
        archive.output("/usr/bin/ditto", "-x", "-k", folder / (name + ".zip"), self.scratch)
        app = self.scratch / "rune-mail.app"
        archive.verify(app, version, BUILD, arch)
        plist = app / "Contents/Info.plist"
        info = plistlib.loads(plist.read_bytes())
        for key in ("CFBundleIdentifier", "CFBundleVersion", "CFBundleShortVersionString",
                    "CFBundleURLTypes", "LSMinimumSystemVersion", "CFBundleIconFile"):
            plist.write_bytes(plistlib.dumps({**info, key: "bad"}))
            with self.assertRaisesRegex(SystemExit, key):
                archive.verify(app, version, BUILD, arch)


if __name__ == "__main__":
    if len(sys.argv) != 2 or not sys.argv[1].isascii() or not sys.argv[1].isdigit():
        sys.exit("Usage: python3 -B packaging/macos/test_archive.py BUILD")
    BUILD = sys.argv.pop()
    os.chdir(ROOT)
    unittest.main()
