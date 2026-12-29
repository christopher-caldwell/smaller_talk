"""Offline release tests. Never invoke the user's credential store or remote."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, call, patch

import release


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(work.name)
        self.patch("run")
        self.patch("output")
        self.r = release.Release("1.2.3")
        release.HELPER.parent.mkdir(parents=True)
        release.HELPER.write_bytes(b"helper")
        self.r.image.write_bytes(b"image")
        Path("release.pub").write_text("test")
        self.r.record.write_text(json.dumps(self.r.fingerprints("tree")))

    def patch(self, name):
        mock = patch.object(release, name)
        self.addCleanup(mock.stop)
        setattr(self, name, mock.start())

    def test_invalid_versions(self):
        for version in ("v1.2.3", "1.2", "01.2.3", "1.2.3; exit", "../key"):
            with self.assertRaises(SystemExit):
                release.Release(version)

    def test_receipt_requires_tree_and_both_files(self):
        self.assertTrue(self.r.prepared("tree"))
        self.assertFalse(self.r.prepared("changed"))
        for path in (self.r.image, release.HELPER):
            data = path.read_bytes()
            path.write_bytes(b"changed")
            self.assertFalse(self.r.prepared("tree"))
            path.write_bytes(data)

    def test_tag_conflicts(self):
        for replies in (["v1.2.3", "other"], ["", "other\trefs/tags/v1.2.3"]):
            self.output.side_effect = replies
            with self.assertRaises(SystemExit):
                self.r.tags("commit")
        self.run.assert_not_called()

    def test_key_cleanup_even_on_failure(self):
        def fake(*args, **kwargs):
            if args[0] == "op":
                self.assertEqual(kwargs["stdout"], subprocess.DEVNULL)
                args[-1].write_bytes(b"fixture")
            else:
                self.assertTrue(args[-1].is_file())
                raise subprocess.CalledProcessError(1, "minisign")

        self.run.side_effect = fake
        with patch.object(Path, "home", return_value=Path.cwd()):
            with self.assertRaises(subprocess.CalledProcessError):
                self.r.sign()
        self.assertFalse(self.run.call_args.args[-1].exists())

    def setup_publish(self, state):
        self.output.side_effect = lambda *args: (
            f"git@github.com:{release.REPO}.git" if args[1] == "remote" else "commit"
        )
        self.patch("clean_tree")
        self.clean_tree.return_value = "tree"
        self.r.state = Mock(return_value=state)
        self.r.tags = Mock(return_value=(False, state != "new"))
        for name in ("preflight", "build", "sign", "verify", "resume", "public_check"):
            setattr(self.r, name, Mock())

    def test_prepared_build_signed_before_push(self):
        self.setup_publish("new")
        self.r.publish("tree")
        self.r.build.assert_not_called()
        self.r.sign.assert_called_once()
        self.r.verify.assert_called_once()
        self.assertEqual(self.run.call_args_list, [
            call("git", "tag", "v1.2.3", "commit"),
            call("git", "push", "origin", "refs/tags/v1.2.3"),
            call("bash", "scripts/publish_release.sh", "v1.2.3"),
        ])
        self.r.public_check.assert_called_once_with("commit")

    def test_failed_signature_prevents_tag(self):
        self.setup_publish("new")
        self.r.verify.side_effect = SystemExit()
        with self.assertRaises(SystemExit):
            self.r.publish("tree")
        self.run.assert_not_called()

    def test_public_only_verifies(self):
        self.setup_publish("public")
        self.r.publish("tree")
        self.r.public_check.assert_called_once_with("commit")
        self.r.sign.assert_not_called()
        self.run.assert_not_called()

    def test_signed_draft_skips_key(self):
        self.setup_publish("draft")
        for asset in self.r.assets[1:]:
            asset.touch()
        self.r.publish("tree")
        self.r.resume.assert_called_once()
        self.r.sign.assert_not_called()
        self.run.assert_not_called()

    def test_draft_resumes_only_missing_files_and_checks_downloads(self):
        for asset in self.r.assets[1:]:
            asset.write_text(asset.name)
        uploaded = {self.r.image.name: b"conflict"}

        def fake(*args):
            if args[2] == "download":
                for name, data in uploaded.items():
                    (Path(args[-1]) / name).write_bytes(data)
            elif args[2] == "upload":
                for path in args[6:]:
                    self.assertNotIn(path.name, uploaded)
                    uploaded[path.name] = path.read_bytes()
            else:
                self.assertEqual(args[2], "edit")
                self.assertEqual(len(uploaded), 4)

        self.output.side_effect = lambda *args: json.dumps(
            {"isDraft": True, "assets": [{"name": n} for n in uploaded]}
        )
        self.run.side_effect = fake
        with self.assertRaises(SystemExit):
            self.r.resume()
        self.assertEqual(self.run.call_count, 1)
        uploaded[self.r.image.name] = self.r.image.read_bytes()
        self.r.resume()
        self.assertEqual(self.run.call_args.args[2], "edit")


if __name__ == "__main__":
    unittest.main()
