"""Offline launcher checks. Pass a freshly built Benilla binary as the only argument."""

import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

PIN = "BENILLA_TBC_EXPECTED_CDHASH"
CODESIGN = "/usr/bin/codesign"
BINARY = None
if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: python3 scripts/test_integrity_macos.py <benilla>")
    BINARY = Path(sys.argv.pop()).resolve(strict=True)


def cdhash(path):
    info = subprocess.check_output(
        [CODESIGN, "-d", "--verbose=4", path], stderr=subprocess.STDOUT, text=True
    )
    match = re.search(r"^CDHash=([a-fA-F0-9]{40})$", info, re.MULTILINE)
    if not match:
        raise RuntimeError("missing CDHash")
    return match.group(1)


@unittest.skipUnless(sys.platform == "darwin" and BINARY is not None, "requires a macOS test build")
class Integrity(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def check(self, binary, expected, pin=None, success=True, offline=True):
        # Even when exercising the regular login path, no assets or account
        # are available. Any attempt to mount the archive first fails the test.
        env = dict(PATH="/usr/bin:/bin", HOME=str(self.root), BENILLA_HOME=str(self.root),
                   BENILLA_TBC_LOCAL_DATA=str(self.root / "absent"))
        if pin is not None:
            env[PIN] = pin
        command = [binary, "--verify-integrity"] if offline else [binary]
        result = subprocess.run(command, cwd=self.root, env=env, text=True,
                                capture_output=True, timeout=30)
        self.assertEqual(result.returncode, 0 if success else 1, result.stderr)
        self.assertIn(expected, result.stderr)
        self.assertNotIn("check BENILLA_TBC_LOCAL_DATA", result.stderr)
        if success:
            self.assertIn("8606 local CDHash: " + cdhash(binary), result.stderr)

    def test_launcher_requires_explicit_tbc_data(self):
        for data, unattended in [(None, False), ("", False), (None, True)]:
            with self.subTest(data=data, unattended=unattended):
                env = dict(PATH="/usr/bin:/bin", HOME=str(self.root), BENILLA_HOME=str(self.root),
                           WOW_DATA=str(self.root), WOW_INSTALL=str(self.root))
                if unattended:
                    env["WOW_UNATTENDED"] = "1"
                if data is not None:
                    env["BENILLA_TBC_LOCAL_DATA"] = data
                result = subprocess.run([BINARY], cwd=self.root, env=env, text=True,
                                        capture_output=True, timeout=30)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("set BENILLA_TBC_LOCAL_DATA", result.stderr)

    def test_probe_listing_needs_no_install(self):
        env = dict(PATH="/usr/bin:/bin", HOME=str(self.root), BENILLA_HOME=str(self.root),
                   WOW_PROBE="list")
        result = subprocess.run([BINARY], cwd=self.root, env=env, text=True,
                                capture_output=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stdout or result.stderr)

    def test_signed_build(self):
        self.check(BINARY, "no build pin")
        self.check(BINARY, "build pin matched", cdhash(BINARY).upper())

    def test_wrong_build_stops_normal_startup(self):
        pin = cdhash(BINARY)
        wrong = ("1" if pin[0] == "0" else "0") + pin[1:]
        self.check(BINARY, "running code signature or build mismatch", wrong,
                   success=False, offline=False)

    def test_bad_pin_never_becomes_unpinned(self):
        for pin in ["", "abcd", "q" * 40, "a" * 40 + " "]:
            with self.subTest(pin=pin):
                self.check(BINARY, "40 hex digits", pin, success=False)

    def test_modified_signed_resource(self):
        bundle = self.root / "SelfCheck.app"
        contents = bundle / "Contents"
        binary = contents / "MacOS" / "SelfCheck"
        resource = contents / "Resources" / "sample.txt"
        binary.parent.mkdir(parents=True)
        resource.parent.mkdir()
        shutil.copy2(BINARY, binary)
        resource.write_text("initial", encoding="utf8")
        info = dict(CFBundleIdentifier="test.benilla.selfcheck",
                    CFBundleExecutable=binary.name, CFBundlePackageType="APPL",
                    CFBundleVersion="1")
        (contents / "Info.plist").write_bytes(plistlib.dumps(info))
        subprocess.run([CODESIGN, "--force", "--sign", "-", "--timestamp=none", bundle],
                       check=True, capture_output=True)
        pin = cdhash(binary)
        self.check(binary, "build pin matched", pin)
        resource.write_text("modified", encoding="utf8")
        self.check(binary, "on-disk signature or build mismatch", pin, success=False)


if __name__ == "__main__":
    unittest.main(verbosity=2)
