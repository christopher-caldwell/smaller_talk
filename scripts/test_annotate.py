"""The browser annotation script against a real WKWebView (macOS only, opens a small window)."""

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


@unittest.skipUnless(sys.platform == "darwin" and shutil.which("swiftc"), "needs WebKit and swiftc")
class AnnotationTracking(unittest.TestCase):
    def test_marks_follow_their_targets_and_stay_on_their_page(self):
        with tempfile.TemporaryDirectory() as directory:
            binary = str(Path(directory) / "check")
            subprocess.run(
                ["swiftc", str(ROOT / "scripts/annotate_check/check.swift"), "-o", binary],
                check=True,
            )
            result = subprocess.run(
                [binary, str(ROOT / "crates/desktop/src/browser/annotate.js")],
                capture_output=True,
                text=True,
                timeout=180,
            )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
