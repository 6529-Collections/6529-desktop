"""Offline checks using plain files. No macOS tools or signing inputs are needed."""

import hashlib
import importlib.util
import json
from pathlib import Path
import plistlib
import subprocess
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("verify_release", Path(__file__).with_name("verify_release.py"))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class FinalMacImage(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.folder = Path(work.name)
        data = b"fixture disk image"
        self.sha = hashlib.sha256(data).hexdigest()
        self.names = [f"6529-Desktop_0.1.0-rc.10_macos-{arch}.dmg" for arch in ("universal", "arm64")]
        for name in self.names:
            (self.folder / name).write_bytes(data)
        self.record = {
            "version": "0.1.0-rc.10", "identity": "production", "identifier": "io.6529.desktop",
            "macos": {"dmg": {"name": self.names[0], "also_listed_as": self.names[1], "sha256": "0" * 64}},
            "release": {"files": [{"name": n, "size": len(data), "sha256": self.sha} for n in self.names]},
            "components_by_installer": {n: {"sha256": self.sha} for n in self.names},
        }
        self.expected = self.write_record()

    def write_record(self):
        raw = json.dumps(self.record).encode()
        (self.folder / "release.json").write_bytes(raw)
        return hashlib.sha256(raw).hexdigest()

    def test_final_digests_and_mac_checks(self):
        with patch.object(release, "check") as check, patch.object(release, "check_app") as app:
            self.assertEqual(release.verify(self.folder, self.expected), self.sha)
        dmg = self.folder / self.names[0]
        mount = app.call_args.args[0]
        self.assertEqual([call.args for call in check.call_args_list], [
            ("/usr/sbin/spctl", "-a", "-vv", "-t", "open", "--context", "context:primary-signature", dmg),
            ("/usr/bin/xcrun", "stapler", "validate", dmg),
            ("/usr/bin/hdiutil", "attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint", mount, dmg),
            ("/usr/bin/hdiutil", "detach", "-quiet", mount),
        ])
        self.assertFalse(mount.exists())

    def test_app_checks_include_both_architectures(self):
        app = self.folder / "6529 Desktop.app"
        contents = app / "Contents"
        contents.mkdir(parents=True)
        (contents / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleIdentifier": "io.6529.desktop", "CFBundleExecutable": "desktop-6529",
        }))
        with patch.object(release, "check") as check:
            release.check_app(self.folder)
        check.assert_any_call("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
        check.assert_any_call("/usr/sbin/spctl", "-a", "-vv", "-t", "exec", app)
        for path in ("MacOS/desktop-6529", "Resources/node/bin/node",
                     "Resources/engine/c6529", "Resources/engine/client-signer"):
            check.assert_any_call("/usr/bin/lipo", contents / path, "-verify_arch", "arm64", "x86_64")

    def test_stops_before_mac_tools_on_mismatch(self):
        with patch.object(release, "check") as check:
            with self.assertRaises(ValueError):
                release.verify(self.folder, "1" * 64)
            (self.folder / self.names[1]).write_bytes(b"fixture disk imagE")
            with self.assertRaises(ValueError):
                release.verify(self.folder, self.expected)
            check.assert_not_called()

    def test_dry_run_is_never_a_release(self):
        self.record["dry_run"] = "rehearsal"
        with self.assertRaises(ValueError):
            release.images(self.folder, self.write_record())

    def test_rechecks_the_final_files_after_detach(self):
        def change_copy(_mount):
            (self.folder / self.names[1]).write_bytes(b"changed")

        with patch.object(release, "check"), patch.object(release, "check_app", side_effect=change_copy):
            with self.assertRaisesRegex(ValueError, "differs from the assembled release"):
                release.verify(self.folder, self.expected)

    def test_ticket_failure_stops_before_mount(self):
        with patch.object(release.subprocess, "run", side_effect=[
            None, subprocess.CalledProcessError(1, "stapler")
        ]) as run:
            with self.assertRaises(subprocess.CalledProcessError):
                release.verify(self.folder, self.expected)
            self.assertEqual(run.call_count, 2)
            self.assertTrue(all(call.kwargs["check"] for call in run.call_args_list))

    def test_detaches_on_app_failure(self):
        with patch.object(release, "check") as check, patch.object(
            release, "check_app", side_effect=ValueError("app check failed")
        ) as app:
            with self.assertRaisesRegex(ValueError, "app check failed"):
                release.verify(self.folder, self.expected)
            check.assert_called_with("/usr/bin/hdiutil", "detach", "-quiet", app.call_args.args[0])


if __name__ == "__main__":
    unittest.main()
