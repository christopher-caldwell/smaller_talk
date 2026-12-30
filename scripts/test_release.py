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
        self.suite = Path("suite.json")
        self.suite.write_text("{}")
        receipt = self.r.fingerprints("tree")
        receipt["benchmark"] = {"suite": str(self.suite), "sha256": release.digest(self.suite)}
        self.r.record.write_text(json.dumps(receipt))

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
        for path in (self.r.image, release.HELPER, self.suite):
            data = path.read_bytes()
            path.write_bytes(b"changed")
            self.assertFalse(self.r.prepared("tree"))
            path.write_bytes(data)

    def test_benchmark_checks_the_measured_build_but_sets_no_memory_budget(self):
        binary = Path("app from disk image")
        binary.write_bytes(b"desktop")
        values = [70, 1024, 2048]
        summary = {
            "outcome": "completed", "offline": True, "expected_attempts": 8,
            "binaries": {"candidate": {"sha256": release.digest(binary)}},
            "groups": {**{f"{kind}/candidate": {"completed": 1} for kind in release.OFFLINE_SUITE},
                       "playback/candidate": {"completed": 3, "metrics": {
                "idle.app_footprint_median_mib": {"individual_runs": values}}}},
        }

        def measure(*args):
            self.assertEqual(args[:4], ("just", "benchmark", "--binary", binary))
            directory = args[args.index("--output") + 1]
            directory.mkdir(parents=True, exist_ok=True)
            (directory / "suite.json").write_text(json.dumps(summary))

        self.run.side_effect = measure
        result = self.r.benchmark(binary)
        self.assertEqual(result["sha256"], release.digest(Path(result["suite"])))
        summary["groups"]["resize/candidate"]["completed"] = 0
        with self.assertRaises(SystemExit):
            self.r.benchmark(binary)
        summary["groups"]["resize/candidate"]["completed"] = 1
        values[0] = None
        with self.assertRaises(SystemExit):
            self.r.benchmark(binary)
        values[0] = 70
        binary.write_bytes(b"changed")
        with self.assertRaises(SystemExit):
            self.r.benchmark(binary)

    def test_failed_benchmark_leaves_no_new_preparation_record(self):
        self.r.record.unlink()
        with patch.object(release, "smoke", return_value=Path("desktop")), \
                patch.object(self.r, "benchmark", side_effect=SystemExit()) as benchmark, \
                patch.object(release.shutil, "disk_usage", return_value=Mock(free=50_000_000_000)), \
                patch.object(release.resource, "setrlimit"):
            with self.assertRaises(SystemExit):
                self.r.build("tree")
        benchmark.assert_called_once_with(Path("desktop"))
        self.assertFalse(self.r.record.exists())

    def test_skip_requires_explicit_opt_in_on_resume(self):
        candidate = release.Release("1.2.3", skip_benchmark=True)
        with (patch.object(release, "smoke") as smoke,
              patch.object(candidate, "benchmark") as benchmark,
              patch.object(release, "clean_tree", return_value="tree"),
              patch.object(release.shutil, "disk_usage", return_value=Mock(free=50_000_000_000)),
              patch.object(release.resource, "setrlimit")):
            candidate.build("tree")
        smoke.assert_called_once()
        benchmark.assert_not_called()
        self.assertTrue(candidate.prepared("tree"))
        self.assertFalse(self.r.prepared("tree"))
        self.assertFalse(candidate.prepared("changed"))
        candidate.image.write_bytes(b"changed")
        self.assertFalse(candidate.prepared("tree"))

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
