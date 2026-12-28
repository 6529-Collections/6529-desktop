"""Exercise the Client release checks without contacting GitHub or a signer."""

import hashlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location("client_review", Path(__file__).with_name("client_review.py"))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


class ClientReview(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.data = {
            "desktop_version": "0.2.0-rc.10",
            "previous": {"desktop_version": "0.2.0-rc.9", "commit": "1" * 40, "version": "0.1.0"},
            "repository": check.CLIENT,
            "repository_id": check.CLIENT_ID,
            "reviewed_main": "3" * 40,
            "commit": "2" * 40,
            "version": "0.1.0",
            "tree": "4" * 40,
            "archive_sha256": hashlib.sha256(b"archive").hexdigest(),
            "decision": "update",
            "reason": "Include a fix for the local service.",
        }
        self.write("engine/ENGINE.pin", "commit=" + self.data["commit"] + "\nversion=0.1.0\n")
        self.write("packaging/linux/release-inputs.pin",
                   f"engine_commit={self.data['commit']}\nengine_src_sha256={self.data['archive_sha256']}\n")
        self.app(self.data["desktop_version"])
        self.record()

    def write(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_bytes(text.encode("utf-8"))

    def record(self, **edits):
        self.write(check.REVIEW, json.dumps({**self.data, **edits}))

    def app(self, version):
        self.write("src-tauri/tauri.conf.json", json.dumps({"version": version}))
        self.write("src-tauri/Cargo.toml", f'[package]\nversion = "{version}"\n\n[dependencies]\n')

    def test_same_client_version_can_have_a_new_commit(self):
        self.assertEqual(check.review(self.root), self.data)
        self.record(decision="retain")
        with self.assertRaisesRegex(ValueError, "expected decision update"):
            check.review(self.root)

    def test_unchanged_client_needs_a_fresh_decision_and_reason(self):
        self.data["previous"]["commit"] = self.data["commit"]
        self.record()
        with self.assertRaisesRegex(ValueError, "expected decision retain"):
            check.review(self.root)
        self.record(decision="retain", reason="Keep the compatible version through the website update.")
        self.assertEqual(check.review(self.root)["decision"], "retain")
        self.app("0.2.0-rc.11")
        with self.assertRaisesRegex(ValueError, "record a Client review"):
            check.review(self.root, candidate=True)
        self.app(self.data["desktop_version"])
        for why in (" ", None, "TODO"):
            self.record(decision="retain", reason=why)
            with self.assertRaisesRegex(ValueError, "explain"):
                check.review(self.root)

    def test_unnumbered_review_cannot_release_or_survive_a_version_change(self):
        self.record(desktop_version=None)
        with self.assertRaisesRegex(ValueError, "record a Client review"):
            check.review(self.root, candidate=True)
        self.app(self.data["previous"]["desktop_version"])
        check.review(self.root, candidate=True)
        with self.assertRaisesRegex(ValueError, "record a Client review"):
            check.review(self.root)

    def test_missing_duplicate_and_mismatched_values_stop_packaging(self):
        (self.root / check.REVIEW).unlink()
        with self.assertRaises(FileNotFoundError):
            check.review(self.root)
        self.write(check.REVIEW, '{"commit":"a","commit":"b"}')
        with self.assertRaisesRegex(ValueError, "duplicate"):
            check.review(self.root)
        for key, wrong in (("repository_id", 1), ("repository", "other/client"), ("commit", "7" * 40),
                           ("version", "0.2.0"), ("archive_sha256", "0" * 64), ("tree", "123"),
                           ("desktop_version", "0.2.0-rc.9")):
            with self.subTest(field=key), self.assertRaises(ValueError):
                self.record(**{key: wrong})
                check.review(self.root)
        self.record()
        self.write("engine/ENGINE.pin", f"commit={self.data['commit']}\nversion=0.1.0\nversion=0.1.0\n")
        with self.assertRaisesRegex(ValueError, "duplicate"):
            check.review(self.root)

    def test_previous_tag_is_the_nearest_earlier_version(self):
        refs = "".join(f"{'f' * 40}\trefs/tags/v0.2.0-rc.{i}\n" for i in (8, 9, 10, 11))
        check.previous_tag(self.data, refs)
        self.data["previous"]["desktop_version"] = "0.2.0-rc.8"
        with self.assertRaisesRegex(ValueError, "preceding"):
            check.previous_tag(self.data, refs)

    def test_a_repository_name_alone_cannot_identify_the_client(self):
        meta = {"id": check.CLIENT_ID, "full_name": check.CLIENT, "private": False,
                "default_branch": "main", "archived": False}
        for field, value in (("id", 42), ("full_name", "other/client"), ("private", True),
                             ("default_branch", "other"), ("archived", True)):
            with self.subTest(field=field), patch.object(check, "get", return_value=json.dumps({**meta, field: value})), \
                    patch.object(check, "git") as git, self.assertRaisesRegex(ValueError, "unexpected public Client"):
                check.check_public(self.data)
            git.assert_not_called()

    def test_only_candidate_archives_can_use_the_separate_repository_check(self):
        for n, (args, separate) in enumerate([
                (["--candidate"], True), (["--candidate", "--public"], False),
                ([], False), (["--public"], False)]):
            archive = self.root / f"client{n}.tar"
            with self.subTest(args=args), patch.object(check, "ROOT", self.root), \
                    patch.object(check.sys, "argv", ["review", *args, "--archive", str(archive)]), \
                    patch.object(check.sys, "stdout", io.StringIO()), \
                    patch.object(check, "checked_archive", return_value=b"archive") as source, \
                    patch.object(check, "check_public", return_value=b"archive") as public:
                check.main()
                (source if separate else public).assert_called_once_with(self.data)
                (public if separate else source).assert_not_called()
                self.assertEqual(archive.read_bytes(), b"archive")

    def test_public_fetch_retries_only_short_transient_failures(self):
        def reply(status, wait=None):
            r = Mock(status=status)
            r.getheader.return_value = wait
            r.read.return_value = b"metadata"
            return r

        for status, wait in [(503, None), (429, "3"), (403, "1")]:
            with self.subTest(status=status), patch.object(check.time, "sleep") as pause, \
                    patch.object(check.http.client, "HTTPSConnection") as conn:
                conn.return_value.getresponse.side_effect = [reply(status, wait), reply(200)]
                self.assertEqual(check.get("example.invalid", "/test"), b"metadata")
                pause.assert_called_once_with(int(wait or "1"))
                self.assertEqual(conn.return_value.close.call_count, 2)
        for status, wait, calls in [(403, None, 1), (429, "60", 1), (302, "1", 1), (502, None, 3)]:
            with self.subTest(status=status), patch.object(check.time, "sleep") as pause, \
                    patch.object(check.http.client, "HTTPSConnection") as conn:
                conn.return_value.getresponse.return_value = reply(status, wait)
                with self.assertRaisesRegex(ValueError, f"HTTP {status}"):
                    check.get("example.invalid", "/test")
                self.assertEqual(conn.call_count, calls)
                self.assertEqual(pause.call_count, calls - 1)

    def test_compare_the_previous_pin_to_the_public_desktop_tag(self):
        meta = {"id": check.CLIENT_ID, "full_name": check.CLIENT, "private": False,
                "default_branch": "main", "archived": False}
        refs = b"abc\trefs/tags/v0.2.0-rc.9\n"
        different = b"commit=" + b"9" * 40 + b"\nversion=0.1.0\n"
        with patch.object(check, "get", side_effect=[json.dumps(meta), different]), \
                patch.object(check, "git", return_value=refs), self.assertRaisesRegex(ValueError, "previous Client"):
            check.check_public(self.data)

    def test_source_history_archive_and_both_cargo_packages(self):
        tip = self.data["reviewed_main"]
        selected = self.data["commit"]
        answers = [f"{tip}\n{selected}\n".encode(), self.data["tree"].encode(),
                   b'[workspace.package]\nversion = "0.1.0"\n',
                   b'[package]\nname = "client-cli"\nversion.workspace = true\n',
                   b'[package]\nname = "client-signer"\nversion.workspace = true\n', b"archive"]
        with patch.object(check, "git", side_effect=answers):
            self.assertEqual(check.verify_source(self.root, self.data), b"archive")
        for i, wrong in enumerate([f"{selected}\n{tip}\n".encode(), b"other", b'[workspace.package]\nversion = "9"',
                                   b"wrong CLI", b"wrong signer", b"other archive"]):
            altered = answers.copy()
            altered[i] = wrong
            with self.subTest(step=i), patch.object(check, "git", side_effect=altered), self.assertRaises(ValueError):
                check.verify_source(self.root, self.data)

    def test_build_signing_and_each_installer_must_agree(self):
        head = "9" * 40
        engine = {"commit": self.data["commit"], "version": self.data["version"]}
        built = {"desktop_commit": head, "desktop_dirty": False, "engine": engine,
                 "version": self.data["desktop_version"]}
        installers = [{"name": n, "sha256": n * 64, "size": 15} for n in ("a", "b")]
        facts = {**built, "release": {"files": installers},
                 "components_by_installer": {n: {"desktop": head, "core": engine, "sha256": n * 64}
                                             for n in ("a", "b")}}
        files = {n: (self.root / n).read_bytes() for n in
                 (check.REVIEW, "engine/ENGINE.pin", "packaging/linux/release-inputs.pin")}

        def committed(root, command, value):
            return head.encode() if command == "rev-parse" else files[value.split(":")[1]]

        with patch.object(check, "git", side_effect=committed):
            check.check_facts(self.root, self.data, built)
            check.check_facts(self.root, self.data, facts, installers)
            with self.assertRaises(KeyError):
                check.check_facts(self.root, self.data, built, installers)
            for wrong in [installers[:1], installers + installers, [{**installers[0], "sha256": "c" * 64}, installers[1]]]:
                with self.subTest(files=wrong), self.assertRaisesRegex(ValueError, "installer differs"):
                    check.check_facts(self.root, self.data, facts, wrong)
            for edit in ({"desktop_dirty": True}, {"desktop_commit": "8" * 40}, {"version": "1.0.0"},
                         {"engine": {"commit": "1" * 40, "version": "0.1.0"}}, {"components_by_installer": {}}):
                with self.subTest(edit=edit), self.assertRaises(ValueError):
                    check.check_facts(self.root, self.data, {**facts, **edit}, installers)
            self.record(reason="Edited after the commit")
            with self.assertRaisesRegex(ValueError, "uncommitted change"):
                check.check_facts(self.root, self.data, facts, installers)
            self.record()
            facts["components_by_installer"]["b"]["core"] = {**engine, "version": "0.0.1"}
            with self.assertRaisesRegex(ValueError, "installer differs"):
                check.check_facts(self.root, self.data, facts, installers)


if __name__ == "__main__":
    unittest.main()
