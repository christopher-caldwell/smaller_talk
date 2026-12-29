"""Offline checks for the suite selector and the native frame assertions."""
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from .cli import main, parser
from . import OFFLINE_SUITE
from .interactions import drag, navigate, scroll
from .scenarios import ScenarioFailure, selected_scenarios, verify_feature_capture


class SuiteTests(unittest.TestCase):
    def test_filters_do_not_start_live_codex(self):
        def selected(*args):
            return selected_scenarios(parser().parse_args(["bench", *args]))

        self.assertEqual(selected("--suite"), OFFLINE_SUITE)
        self.assertEqual(selected("--suite", "--only", "resize", "scroll", "scroll"), ("resize", "scroll"))
        self.assertEqual(selected("--only", "playback"), ("playback",))
        self.assertEqual(selected("--suite", "--browser"), ("browser",))
        self.assertEqual(selected("--commands"), ("commands",))
        self.assertEqual(selected("--offline"), ("playback",))
        self.assertEqual(selected(), ("playback", "live"))

    def test_one_failure_retains_all_eight_attempts_and_fails_the_suite(self):
        def outcome(path, kind, pair=0):
            metrics = {name: {"app_footprint_median_mib": 123}
                       for name in ("idle", "browser-annotated", "browser-after-exit-10", "post",
                                    "running-with-child", "large-settled-3", "closed")}
            return dict(kind=kind, build="candidate", pair=pair, directory=str(path),
                        outcome="product_failure" if kind == "resize" else "completed",
                        cleanup={"app_exit_code": 0}, reason="fixture",
                        metrics=metrics if kind in ("browser", "commands") else {})

        with tempfile.TemporaryDirectory() as temp, \
                patch("memory_bench.scenarios.platform.system", return_value="Darwin"), \
                patch("memory_bench.scenarios.trial",
                      side_effect=lambda path, binary, kind, *args: outcome(path, kind, args[-1])), \
                patch("memory_bench.browser.trial", side_effect=lambda path, *args: outcome(path, "browser")), \
                patch("memory_bench.commands.trial", side_effect=lambda path, *args: outcome(path, "commands")):
            base = Path(temp) / "run"
            binary = Path(temp) / "fake-app"
            binary.write_text("#!/bin/sh\nexit 1\n")
            binary.chmod(0o700)
            code = main(["bench", "--suite", "--local-results", "--output", str(base), "--binary", str(binary)])
            self.assertEqual(code, 1)
            summary = json.loads((base / "suite.json").read_text())
            self.assertEqual(summary["expected_attempts"], 8)
            self.assertEqual([t["kind"] for t in summary["trials"]], ["playback"] * 2 + list(OFFLINE_SUITE))
            self.assertEqual(summary["outcome"], "failed")
            self.assertTrue(summary["offline"])
            self.assertEqual(len(list((base / "results").glob("*.json"))), 1)

    def test_no_measurements_is_not_a_pass(self):
        args = parser().parse_args(["bench", "--suite"])
        with tempfile.TemporaryDirectory() as temp:
            result = dict(kind="browser", directory=temp, outcome="completed",
                          cleanup={"app_exit_code": 0}, metrics={})
            self.assertEqual(verify_feature_capture(result, args)["outcome"], "harness_invalid")

    def test_scroll_rejects_stalled_frames(self):
        with self.assertRaises(ScenarioFailure):
            scroll(lambda *a, **kw: dict(scroll_item=0, offset_px=0))

    def test_navigation_rejects_a_stale_project(self):
        with self.assertRaises(ScenarioFailure):
            navigate(lambda *a, **kw: dict(active_chat_id="a", project_id="wrong", message_count=1),
                     [("a", "expected", 1)], lambda seconds: None)

    def test_drag_rejects_unreleased_or_stuck_divider(self):
        def simulate(fault):
            position = 500

            def action(command, phase, delta):
                nonlocal position
                if phase == "drag" and fault != "stuck":
                    position = max(300, min(700, position + delta))
                if phase == "hover" and fault == "drift":
                    position += delta
                return dict(divider=position, dragging=phase in ("down", "drag") or fault == "stuck_down")

            return drag(action)

        self.assertEqual(simulate(None), [700, 300] * 3)
        for fault in ("stuck", "stuck_down", "drift"):
            with self.subTest(fault=fault), self.assertRaises(ScenarioFailure):
                simulate(fault)
