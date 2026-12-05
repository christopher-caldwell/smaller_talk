import json
import os
import sqlite3
import subprocess
import tempfile
import unittest
from contextlib import closing
from pathlib import Path

from memory_bench import commands
from memory_bench.cli import parser


def result(command, status, output):
    return f"{commands.HEADING}\n\nCommand:\n```bash\n{command}\n```\nExit: {status}\n\n```text\n{output}\n```\n"


class VerifyResultsTest(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.large = result(commands.LARGE, "0", f"[9 lines omitted]\nbenchmark line {commands.LARGE_LINES}")
        self.bodies = [result(commands.SHORT, "0", "benchmark-short"), self.large,
                       result(commands.STOPPED, "stopped by the user", "ready\n^C")]

    def tearDown(self):
        self.directory.cleanup()

    def database(self, bodies, status="completed"):
        path = Path(self.directory.name) / "chats.sqlite3"
        path.unlink(missing_ok=True)
        with closing(sqlite3.connect(path)) as connection, connection:
            connection.execute("CREATE TABLE messages (chat_id TEXT, role TEXT, body TEXT, created_at INTEGER)")
            connection.execute("CREATE TABLE turns (chat_id TEXT, status TEXT)")
            connection.execute("CREATE TABLE message_queue (chat_id TEXT)")
            connection.execute("INSERT INTO messages VALUES (?, 'user', 'How do I run these?', 0)", (commands.CHAT_ID,))
            for index, body in enumerate(bodies, 1):
                connection.execute("INSERT INTO messages VALUES (?, 'user', ?, ?)", (commands.CHAT_ID, body, index))
                connection.execute("INSERT INTO turns VALUES (?, ?)", (commands.CHAT_ID, status))
        return path

    def test_accepts_the_three_results_and_repeated_large_runs(self):
        self.assertEqual(commands.verify_results(self.database(self.bodies), 1)["results"], 3)
        self.assertEqual(commands.verify_results(self.database(self.bodies + [self.large]), 2)["results"], 4)

    def test_rejects_missing_wrong_oversized_and_unanswered_results(self):
        wrong = [self.bodies[0], self.bodies[1], result(commands.STOPPED, "0", "ready")]
        oversized = [self.bodies[0], self.large + "x" * commands.MESSAGE_LIMIT, self.bodies[2]]
        whole = [self.bodies[0], result(commands.LARGE, "0", f"benchmark line {commands.LARGE_LINES}"), self.bodies[2]]
        for bodies in (self.bodies[:2], wrong, oversized, whole):
            with self.assertRaises(ValueError):
                commands.verify_results(self.database(bodies), 1)
        with self.assertRaises(ValueError):
            commands.verify_results(self.database(self.bodies, "failed"), 1)


class ProcessTest(unittest.TestCase):
    def test_tells_a_running_process_from_an_exited_one(self):
        self.assertTrue(commands.alive(os.getpid()))
        child = subprocess.Popen(["true"])
        child.wait()
        self.assertFalse(commands.alive(child.pid))

    def test_reads_pids_only_once_both_are_written(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / commands.PID_FILE
            self.assertEqual(commands.read_pids(path), [])
            path.write_text("12\n")
            self.assertEqual(commands.read_pids(path), [])
            path.write_text("12 34\n")
            self.assertEqual(commands.read_pids(path), [12, 34])


class ChecksTest(unittest.TestCase):
    def test_reports_whether_memory_settles(self):
        metrics = {name: {"app_footprint_median_mib": value} for name, value in
                   (("closed-unrun", 100.0), ("large-settled-1", 120.0), ("large-settled-3", 130.0), ("closed", 110.0))}
        out = commands.checks(metrics, 3)
        self.assertEqual(out["repeated_large_runs_add_little"], {"delta_mib": 10.0, "pass": False})
        self.assertEqual(out["close_within_12_mib_of_closed_unrun"], {"delta_mib": 10.0, "pass": True})
        metrics["closed"]["app_footprint_median_mib"] = 113.0
        self.assertFalse(commands.checks(metrics, 3)["close_within_12_mib_of_closed_unrun"]["pass"])
        self.assertEqual(commands.checks({}, 3), {})


class OptionsTest(unittest.TestCase):
    def test_runs_one_feature_scenario_at_a_time(self):
        self.assertTrue(parser().parse_args(["bench", "--commands"]).commands)
        with self.assertRaises(SystemExit):
            parser().parse_args(["bench", "--commands", "--browser"])
