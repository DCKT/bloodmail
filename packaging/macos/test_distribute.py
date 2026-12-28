"""Offline simulations only. Never invoke signing, assessment or submission tools."""

import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import distribute as dist


class DistributionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"])
        self.addCleanup(temp.cleanup)
        self.target = Path(temp.name)
        self.name = "rune-mail-0.1.0-2-arm64"
        self.source = self.target / "archives" / self.name
        self.source.mkdir(parents=True)
        self.output = self.target / "distribution" / self.name
        self.zip = self.source / (self.name + ".zip")
        with zipfile.ZipFile(self.zip, "w") as archive:
            for file in ("Info.plist", "_CodeSignature/CodeResources", "MacOS/rune-mail",
                         "Resources/RuneMail.icns"):
                info = zipfile.ZipInfo("rune-mail.app/Contents/" + file)
                info.external_attr = (stat.S_IFREG | 0o644) << 16
                archive.writestr(info, "original")
        self.digest = self.source / (self.name + ".zip.sha256")
        self.digest.write_text(dist.checksum(self.zip))
        self.config = {
            "RUNE_MAIL_TEAM_ID": "TEST123456",
            "RUNE_MAIL_DEVELOPER_ID": "Developer ID Application: Example (TEST123456)",
            "RUNE_MAIL_NOTARY_PROFILE": "offline-test",
        }
        self.steps = []
        self.failure = None
        self.response = '{"status":"Accepted"}'
        self.details = """Identifier=dev.runemail.app
TeamIdentifier=TEST123456
Authority=Developer ID Application: Example (TEST123456)
CodeDirectory v=20400 flags=0x10000(runtime)
Timestamp=2026-01-01"""
        for mock in (
            patch("subprocess.Popen", side_effect=AssertionError("external command attempted")),
            patch.object(dist, "run", self.fake),
            patch.object(dist.archive, "verify", lambda *args: self.step("input")),
            patch.object(dist.archive, "verify_metadata", lambda *args: self.step("metadata")),
        ):
            mock.start()
            self.addCleanup(mock.stop)

    def step(self, action):
        self.steps.append(action)
        if self.failure == action or self.failure == (action, self.steps.count(action)):
            raise SystemExit("simulated failure")

    def fake(self, *args):
        tool = args[0]
        if tool == dist.DITTO:
            if args[1] == "-x":
                self.step("extract")
                (args[-1] / "rune-mail.app").mkdir(parents=True)
                (args[-1] / "rune-mail.app/ticket").write_bytes(args[-2].read_bytes())
            elif args[-1].name == "submit.zip":
                self.step("submission zip")
                args[-1].write_bytes(b"pending")
            else:
                self.step("final zip")
                self.assertIn("--sequesterRsrc", args)
                args[-1].write_bytes((args[-2] / "ticket").read_bytes())
        elif tool == dist.CODESIGN:
            if "--sign" in args:
                self.step("sign")
                self.assertIn("--timestamp", args)
                self.assertEqual(args[args.index("--options") + 1], "runtime")
                self.assertEqual(args[args.index("--sign") + 1], self.config["RUNE_MAIL_DEVELOPER_ID"])
            elif "-dv" in args:
                self.step("identity")
                return self.details
            else:
                self.step("verify")
                self.assertIn("--strict", args)
        elif tool == dist.XCRUN and args[1] == "notarytool":
            self.step("submit")
            self.assertEqual(args[3].read_bytes(), b"pending")
            self.assertIn("--wait", args)
            self.assertIn("--timeout", args)
            self.assertEqual(args[args.index("--keychain-profile") + 1], "offline-test")
            return self.response
        elif tool == dist.XCRUN and args[1] == "stapler":
            self.step(args[2])
            if args[2] == "staple":
                (args[-1] / "ticket").write_bytes(b"stapled")
            else:
                self.assertEqual((args[-1] / "ticket").read_bytes(), b"stapled")
        elif tool == "/usr/sbin/spctl":
            self.step("gatekeeper")
            self.assertIn("--assess", args)
        else:
            self.fail("unexpected command")

    def build(self):
        return dist.distribute(self.target, "0.1.0", "2", "arm64", self.config)

    def rejected(self):
        before = self.zip.read_bytes()
        with self.assertRaises(SystemExit):
            self.build()
        self.assertEqual(before, self.zip.read_bytes())
        self.assertFalse(self.output.exists())
        self.assertFalse(list(self.output.parent.glob(".staging-*")))

    def test_order_checksum_collision_and_preservation(self):
        original = self.zip.read_bytes()
        self.assertEqual(self.build(), self.output)
        self.assertEqual(self.steps, ["extract", "input", "sign", "verify", "identity",
                                     "submission zip", "submit", "staple", "validate",
                                     "final zip", "extract", "metadata", "verify",
                                     "identity", "validate", "gatekeeper"])
        final = self.output / self.zip.name
        self.assertEqual(final.read_bytes(), b"stapled")
        self.assertEqual((self.output / self.digest.name).read_text(), dist.checksum(final))
        self.assertEqual(self.zip.read_bytes(), original)
        self.steps.clear()
        with self.assertRaises(SystemExit):
            self.build()
        self.assertFalse(self.steps)
        self.assertEqual(final.read_bytes(), b"stapled")

    def test_missing_config(self):
        for key in list(self.config):
            value = self.config.pop(key)
            self.rejected()
            self.config[key] = value
        self.assertFalse(self.steps)

    def test_invalid_identity(self):
        original = self.details
        for word in ("TeamIdentifier", "Example", "runtime", "Timestamp"):
            self.details = original.replace(word, "wrong")
            self.rejected()
            self.assertNotIn("submit", self.steps)

    def test_rejection(self):
        for status in ("Invalid", "Rejected", "In Progress"):
            self.response = '{"status":"' + status + '"}'
            self.rejected()
            self.assertNotIn("staple", self.steps)

    def test_timeout_redacts_command(self):
        with patch("subprocess.run", side_effect=subprocess.TimeoutExpired("sensitive", 1)):
            with self.assertRaises(SystemExit) as error:
                REAL_RUN("offline")
            self.assertNotIn("sensitive", str(error.exception))
            self.assertIn("timed out", str(error.exception))

    def test_failures_leave_no_result(self):
        for step in ("input", "sign", "verify", "submit", "staple", "validate", "final zip",
                     "metadata", "gatekeeper"):
            self.failure = step
            self.rejected()

    def test_extracted_release_must_pass_fresh_checks(self):
        for action in ("extract", "verify", "identity", "validate"):
            with self.subTest(action=action):
                self.steps.clear()
                self.failure = (action, 2)
                self.rejected()
                self.assertIn("final zip", self.steps)
                self.assertNotIn("gatekeeper", self.steps)

    def test_checksum(self):
        self.zip.write_bytes(b"changed")
        self.rejected()
        self.assertFalse(self.steps)

    def test_invalid_members(self):
        original = self.zip.read_bytes()
        for filename, kind in (("../outside", stat.S_IFREG), ("rune-mail.app/other", stat.S_IFREG),
                               ("rune-mail.app/Contents/MacOS/", stat.S_IFLNK)):
            self.zip.write_bytes(original)
            with zipfile.ZipFile(self.zip, "a") as z:
                info = zipfile.ZipInfo(filename)
                info.external_attr = (kind | 0o777) << 16
                z.writestr(info, "unexpected")
            self.digest.write_text(dist.checksum(self.zip))
            self.rejected()
            self.assertFalse(self.steps)


REAL_RUN = dist.run
if __name__ == "__main__":
    unittest.main()
