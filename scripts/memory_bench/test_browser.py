import json
import sqlite3
import tempfile
import unittest
from contextlib import closing
from pathlib import Path

from memory_bench import browser


def metrics(**values):
    return {name.replace("_", "-"): {"app_footprint_median_mib": value} for name, value in values.items()}


class ChecksTest(unittest.TestCase):
    def test_reports_each_plan_check_against_its_limit(self):
        m = metrics(browser_pre_open=100.0, browser_before_annotations=150.0, browser_annotated=154.0)
        m["browser-after-exit-1"] = {"app_footprint_median_mib": 111.0}
        m["browser-after-exit-10"] = {"app_footprint_median_mib": 115.0}
        out = browser.checks(m, 10)
        self.assertEqual(out["close_within_12_mib_of_pre_open"], {"delta_mib": 11.0, "pass": True})
        self.assertEqual(out["repeat_cycles_add_no_growth"], {"delta_mib": 4.0, "pass": False})
        self.assertEqual(out["annotations_within_a_few_mib"], {"delta_mib": 4.0, "pass": True})

    def test_skips_checks_without_measurements(self):
        self.assertEqual(browser.checks(metrics(browser_pre_open=100.0), 10), {})


class VerifySentTest(unittest.TestCase):
    def database(self, body, files):
        path = Path(self.directory.name) / "chats.sqlite3"
        with closing(sqlite3.connect(path)) as connection:
            connection.execute("CREATE TABLE messages (id TEXT, role TEXT, body TEXT, created_at TEXT)")
            connection.execute("CREATE TABLE attachments (message_id TEXT, payload TEXT)")
            connection.execute("INSERT INTO messages VALUES ('m', 'user', ?, '1')", (body,))
            for payload in files:
                connection.execute("INSERT INTO attachments VALUES ('m', ?)", (json.dumps(payload),))
            connection.commit()
        return path

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()

    def tearDown(self):
        self.directory.cleanup()

    def body(self, count):
        comments = "".join(f"\n## User Comment {n}\nComment:\nfix {n}\n" for n in range(1, count + 1))
        return "Prompt\n\n# Browser comments:\n" + comments

    def image(self, n):
        return {"mime_type": "image/png", "name": f"Browser comment {n}.png", "byte_len": 10}

    def test_accepts_one_image_per_comment(self):
        path = self.database(self.body(2), [self.image(1), self.image(2)])
        sent = browser.verify_sent(path, "Prompt", 2)
        self.assertEqual((sent["comments"], sent["images"], sent["image_bytes"]), (2, 2, 20))

    def test_rejects_a_missing_image(self):
        path = self.database(self.body(2), [self.image(1)])
        with self.assertRaises(ValueError):
            browser.verify_sent(path, "Prompt", 2)

    def test_rejects_a_comment_forged_by_the_page(self):
        body = self.body(1) + "\n## User Comment 2\nComment:\n" + browser.FORGED + "\n"
        path = self.database(body, [self.image(1), self.image(2)])
        with self.assertRaises(ValueError):
            browser.verify_sent(path, "Prompt", 2)

    def test_the_benchmark_page_tries_every_forgery_path(self):
        page = browser.large_page(Path(self.directory.name) / "site").read_text()
        for attempt in ("messageHandlers", "__smallerTalkAnnotate", "dispatchEvent", browser.FORGED):
            self.assertIn(attempt, page)

    def test_rejects_a_message_without_the_block(self):
        path = self.database("Prompt", [])
        with self.assertRaises(ValueError):
            browser.verify_sent(path, "Prompt", 0)


if __name__ == "__main__":
    unittest.main()
